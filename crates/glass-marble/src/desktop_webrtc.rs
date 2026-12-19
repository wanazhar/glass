//! Owner-only WebRTC desktop media and input sessions.
//!
//! The host is deliberately the passive SDP answerer. The paired client's
//! offer selects the video transceiver and opens the `input` data channel;
//! this module only accepts authenticated signaling from the owner-facing API.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::format::Codec;
use str0m::media::MediaTime;
use str0m::media::Mid;
use str0m::media::{KeyframeRequest, MediaKind};
use str0m::net::{Protocol, Receive};
use str0m::rtp::Extension;
use str0m::{Candidate, Event, Input, Output, Rtc, RtcConfig};
use tracing::debug;

use crate::desktop::DesktopProxy;

const MAX_OFFER_BYTES: usize = 128 * 1024;
const MAX_CANDIDATE_BYTES: usize = 2048;
// Keep the ordered channel bounded while leaving ample room for a 64 KiB
// clipboard payload in ordinary UTF-8 JSON.
const MAX_CHANNEL_MESSAGE_BYTES: usize = 256 * 1024;
const VIDEO_WIDTH: u32 = 1280;
const VIDEO_HEIGHT: u32 = 800;
const VIDEO_FPS: u32 = 30;
const DEFAULT_VIDEO_BITRATE: u32 = 1_500_000;
const MIN_VIDEO_BITRATE: u32 = 300_000;
const MAX_VIDEO_BITRATE: u32 = 4_000_000;
const INPUT_CHANNEL_LABEL: &str = "input";
const MOTION_CHANNEL_LABEL: &str = "motion";
// Receiver-driven keyframe requests (PLI/FIR) can arrive in bursts on lossy
// links. IDRs are large; answering every request would congest the link the
// receiver is trying to recover on. Correctness-driven host keyframes (queue
// drops, reference-chain resets) do not pass through this throttle.
const KEYFRAME_REQUEST_MIN_INTERVAL: Duration = Duration::from_millis(250);
// Header extension id 5 is free in the standard map (1-4, 10, 11, 13 are
// taken). The answerer remaps to whatever id the offer used, so the local
// choice only matters when the peer mirrors our session-level ids.
const PLAYOUT_DELAY_EXTENSION_ID: u8 = 5;
const MAX_INTERFACES: usize = 8;
const WORK_QUEUE_DEPTH: usize = 256;
const INPUT_QUEUE_DEPTH: usize = 256;
/// Droppable hover moves may occupy at most this many slots of the shared
/// input queue, reserving the rest for ordered clicks, keys, and control.
const MOTION_QUEUE_ALLOWANCE: usize = 64;
const OWNER_CONTROL_DISCONNECT_GRACE: Duration = Duration::from_secs(5);
const CONNECT_NETWORK_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECTED_NETWORK_TIMEOUT: Duration = Duration::from_secs(10);
const UDP_READ_TIMEOUT: Duration = Duration::from_millis(100);
const CONTROL_STATE_INTERVAL: Duration = Duration::from_millis(25);

const PHASE_CONNECTING: u8 = 0;
const PHASE_CONNECTED: u8 = 1;
const PHASE_CLOSED: u8 = 2;

#[derive(Debug)]
pub(crate) struct WebRtcFailure {
    pub(crate) status: u16,
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

pub(crate) fn capability() -> Value {
    json!({
        "supported":true,
        "codec":"h264",
        "width":VIDEO_WIDTH,
        "height":VIDEO_HEIGHT,
        "fps":VIDEO_FPS,
        "inputChannel":INPUT_CHANNEL_LABEL,
        "motionChannel":MOTION_CHANNEL_LABEL,
        "inputFocus":true,
        "signaling":{
            "offer":"/api/desktop/webrtc/offer",
            "candidate":"/api/desktop/webrtc/candidate",
            "close":"/api/desktop/webrtc/close",
        },
    })
}

impl WebRtcFailure {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            code: "invalid_desktop_webrtc_request",
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: 404,
            code: "desktop_webrtc_session_not_found",
            message: message.into(),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: 409,
            code: "desktop_webrtc_session_closed",
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: 502,
            code: "desktop_webrtc_failed",
            message: message.into(),
        }
    }

    pub(crate) fn response(&self) -> Value {
        json!({"error":self.code,"message":self.message})
    }
}

/// Owns the single active desktop WebRTC viewer. A new owner offer replaces a
/// previous session rather than sharing one stateful H.264 reference chain
/// between independent decoders.
pub(crate) struct DesktopWebRtcHub {
    active: Mutex<Option<SessionHandle>>,
    start_lock: Mutex<()>,
}

impl DesktopWebRtcHub {
    pub(crate) fn new() -> Self {
        Self {
            active: Mutex::new(None),
            start_lock: Mutex::new(()),
        }
    }

    pub(crate) fn offer(
        &self,
        desktop: &Arc<DesktopProxy>,
        body: &str,
    ) -> Result<Value, WebRtcFailure> {
        let _serialize = self
            .start_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let offer = parse_offer_body(body)?;
        let prepared = PreparedSession::new(desktop.clone(), &offer)?;
        let answer = prepared.answer.clone();
        let session_id = prepared.id.clone();

        let previous = {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            active.take()
        };
        if let Some(previous) = previous {
            previous.shutdown_and_join();
        }

        let handle = prepared.spawn()?;
        {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *active = Some(handle);
        }

        Ok(json!({
            "type":"answer",
            "sdp":answer,
            "sessionId":session_id,
            "inputChannel":INPUT_CHANNEL_LABEL,
            "motionChannel":MOTION_CHANNEL_LABEL,
            "video":{
                "codec":"h264",
                "width":VIDEO_WIDTH,
                "height":VIDEO_HEIGHT,
                "fps":VIDEO_FPS,
                "clockRate":90_000,
            },
        }))
    }

    pub(crate) fn candidate(&self, body: &str) -> Result<Value, WebRtcFailure> {
        let value = parse_json_body(body, MAX_CANDIDATE_BYTES + 512)?;
        let session_id = required_session_id(&value)?;
        if value.get("candidate").is_none_or(Value::is_null) {
            return Ok(json!({"ok":true}));
        }
        let candidate_text = value["candidate"]
            .as_str()
            .ok_or_else(|| WebRtcFailure::bad_request("candidate must be a string or null"))?;
        if candidate_text.len() > MAX_CANDIDATE_BYTES {
            return Err(WebRtcFailure::bad_request("candidate is too large"));
        }
        if candidate_text.trim().is_empty() || candidate_is_mdns(candidate_text) {
            // Native clients can hide their LAN address behind an mDNS
            // candidate. The passive ICE-lite host does not need that signaled
            // name: it learns the return-routable peer address from the
            // client's authenticated binding checks instead.
            return Ok(json!({"ok":true}));
        }
        let candidate = Candidate::from_sdp_string(candidate_text)
            .map_err(|_| WebRtcFailure::bad_request("candidate is not a valid ICE candidate"))?;
        let sender = self.sender_for_session(session_id)?;
        sender
            .try_send(SessionWork::Command(SessionCommand::Candidate(candidate)))
            .map_err(|_| WebRtcFailure::conflict("WebRTC session input queue is full or closed"))?;
        Ok(json!({"ok":true}))
    }

    pub(crate) fn close(&self, body: &str) -> Result<Value, WebRtcFailure> {
        let value = parse_json_body(body, 4096)?;
        let session_id = required_session_id(&value)?.to_owned();
        let session = {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match active.as_ref() {
                Some(session) if session.id == session_id => active.take(),
                _ => None,
            }
        };
        let Some(session) = session else {
            return Err(WebRtcFailure::not_found("WebRTC session is not active"));
        };
        // An explicit viewer close is not a network interruption: do not keep
        // the agent paused for reconnect grace after the owner has gone away.
        session.shared.mark_close_requested();
        session.shutdown_and_join();
        Ok(json!({"ok":true}))
    }

    pub(crate) fn shutdown(&self) {
        let session = {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            active.take()
        };
        if let Some(session) = session {
            session.shutdown_and_join();
        }
    }

    fn sender_for_session(
        &self,
        session_id: &str,
    ) -> Result<mpsc::SyncSender<SessionWork>, WebRtcFailure> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(session) = active.as_ref() else {
            return Err(WebRtcFailure::not_found("WebRTC session is not active"));
        };
        if session.id != session_id {
            return Err(WebRtcFailure::not_found("WebRTC session is not active"));
        }
        if session.shared.phase() == PHASE_CLOSED {
            return Err(WebRtcFailure::conflict("WebRTC session is closed"));
        }
        Ok(session.commands.clone())
    }
}

impl Drop for DesktopWebRtcHub {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn parse_json_body(body: &str, max_bytes: usize) -> Result<Value, WebRtcFailure> {
    if body.len() > max_bytes {
        return Err(WebRtcFailure::bad_request("request body is too large"));
    }
    serde_json::from_str(body).map_err(|_| WebRtcFailure::bad_request("invalid_json"))
}

fn parse_offer_body(body: &str) -> Result<String, WebRtcFailure> {
    let value = parse_json_body(body, MAX_OFFER_BYTES)?;
    let object = value
        .as_object()
        .ok_or_else(|| WebRtcFailure::bad_request("offer must be an object"))?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "type" | "sdp"))
    {
        return Err(WebRtcFailure::bad_request(
            "offer accepts only type and sdp fields",
        ));
    }
    if value["type"].as_str() != Some("offer") {
        return Err(WebRtcFailure::bad_request("type must be offer"));
    }
    let sdp = value["sdp"]
        .as_str()
        .filter(|sdp| !sdp.trim().is_empty())
        .ok_or_else(|| WebRtcFailure::bad_request("sdp must be a non-empty string"))?;
    Ok(sdp.to_owned())
}

fn required_session_id(value: &Value) -> Result<&str, WebRtcFailure> {
    value["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 64)
        .ok_or_else(|| WebRtcFailure::bad_request("sessionId must be a non-empty string"))
}

struct SessionHandle {
    id: String,
    commands: mpsc::SyncSender<SessionWork>,
    stop: Arc<AtomicBool>,
    shared: Arc<SessionShared>,
    join: Option<JoinHandle<()>>,
}

impl SessionHandle {
    fn initiate_shutdown(&mut self) {
        // A saturated work queue must not silently skip the orderly close:
        // without it the peer never receives DTLS close_notify or an RTCP
        // BYE. Give the queue a brief bounded moment to drain — teardown
        // already joins the session thread, so a short wait here is not what
        // bounds shutdown latency — before falling back to the hard stop.
        for _ in 0..25 {
            if self
                .commands
                .try_send(SessionWork::Command(SessionCommand::Close))
                .is_ok()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.stop.store(true, Ordering::Release);
    }

    fn join_thread(&mut self) {
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }

    fn shutdown_and_join(mut self) {
        self.initiate_shutdown();
        self.join_thread();
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.initiate_shutdown();
        self.join_thread();
    }
}

struct SessionShared {
    phase: AtomicU8,
    transport_connected_once: AtomicBool,
    close_requested: AtomicBool,
    keyframe_epoch: AtomicU64,
    target_bitrate: AtomicU32,
    video_queue_depth: AtomicUsize,
    input_focus: Mutex<Option<Value>>,
    last_receiver_keyframe_request: Mutex<Option<Instant>>,
}

impl SessionShared {
    fn new() -> Self {
        Self {
            phase: AtomicU8::new(PHASE_CONNECTING),
            transport_connected_once: AtomicBool::new(false),
            close_requested: AtomicBool::new(false),
            keyframe_epoch: AtomicU64::new(1),
            target_bitrate: AtomicU32::new(DEFAULT_VIDEO_BITRATE),
            video_queue_depth: AtomicUsize::new(0),
            input_focus: Mutex::new(None),
            last_receiver_keyframe_request: Mutex::new(None),
        }
    }

    fn phase(&self) -> u8 {
        self.phase.load(Ordering::Acquire)
    }

    fn set_phase(&self, phase: u8) {
        self.phase.store(phase, Ordering::Release);
    }

    fn connected(&self) -> bool {
        self.phase() == PHASE_CONNECTED
    }

    fn mark_transport_connected(&self) {
        self.transport_connected_once.store(true, Ordering::Release);
    }

    fn transport_connected_once(&self) -> bool {
        self.transport_connected_once.load(Ordering::Acquire)
    }

    fn mark_close_requested(&self) {
        self.close_requested.store(true, Ordering::Release);
    }

    fn close_requested(&self) -> bool {
        self.close_requested.load(Ordering::Acquire)
    }

    fn request_keyframe(&self) {
        self.keyframe_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Receiver-driven keyframe requests share one minimum interval. If a
    /// correctness-driven keyframe is already pending, the epoch deduplicates
    /// anyway, so this only rate-limits independent bursts.
    fn request_keyframe_from_receiver(&self) {
        let mut last = self
            .last_receiver_keyframe_request
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let now = Instant::now();
        if last.is_some_and(|at| now.duration_since(at) < KEYFRAME_REQUEST_MIN_INTERVAL) {
            return;
        }
        *last = Some(now);
        drop(last);
        self.request_keyframe();
    }

    fn video_frame_dequeued(&self) {
        let mut depth = self.video_queue_depth.load(Ordering::Acquire);
        while depth != 0 {
            match self.video_queue_depth.compare_exchange_weak(
                depth,
                depth - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => depth = actual,
            }
        }
    }

    fn set_input_focus(&self, focus: Value) {
        *self
            .input_focus
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(focus);
    }

    fn clear_input_focus(&self) {
        *self
            .input_focus
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }

    fn input_focus(&self) -> Value {
        self.input_focus
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .unwrap_or_else(|| {
                json!({"sessionId":"","editable":false,"protected":false,"role":"","sequence":0})
            })
    }
}

enum SessionCommand {
    Candidate(Candidate),
    Close,
}

struct UdpPacket {
    local: SocketAddr,
    source: SocketAddr,
    received_at: Instant,
    data: Vec<u8>,
}

enum SessionWork {
    Command(SessionCommand),
    Udp(UdpPacket),
    Video(EncodedVideoFrame),
    InputError(String),
}

struct EncodedVideoFrame {
    data: Vec<u8>,
    timestamp_ms: u64,
}

struct DriveOutcome {
    events: Vec<Event>,
    timeout: Instant,
}

fn drive_rtc(rtc: &mut Rtc, sockets: &[UdpSocket]) -> Result<DriveOutcome, String> {
    let mut events = Vec::new();
    loop {
        match rtc.poll_output().map_err(|error| error.to_string())? {
            Output::Timeout(timeout) => {
                return Ok(DriveOutcome { events, timeout });
            }
            Output::Transmit(transmit) => send_transmit(sockets, transmit),
            Output::Event(event) => events.push(event),
        }
    }
}

/// Apply exactly one str0m mutation and immediately satisfy its required
/// drain-to-timeout invariant. The mutation result is returned together with
/// the events emitted by the drain.
fn mutate_and_drive<T>(
    rtc: &mut Rtc,
    sockets: &[UdpSocket],
    mutation: impl FnOnce(&mut Rtc) -> T,
) -> Result<(T, DriveOutcome), String> {
    let value = mutation(rtc);
    let driven = drive_rtc(rtc, sockets)?;
    Ok((value, driven))
}

fn send_transmit(sockets: &[UdpSocket], transmit: str0m::net::Transmit) {
    let Some(socket) = sockets.iter().find(|socket| {
        socket
            .local_addr()
            .is_ok_and(|address| address == transmit.source)
    }) else {
        debug!(
            source = %transmit.source,
            "No WebRTC UDP socket matched a transmit source"
        );
        return;
    };
    if let Err(error) = socket.send_to(&transmit.contents, transmit.destination) {
        debug!(error = %error, "WebRTC UDP transmit failed");
    }
}

type UdpSocket = std::net::UdpSocket;

struct PreparedSession {
    id: String,
    answer: String,
    rtc: Rtc,
    sockets: Vec<UdpSocket>,
    initial_events: Vec<Event>,
    initial_timeout: Instant,
    commands: mpsc::SyncSender<SessionWork>,
    receiver: mpsc::Receiver<SessionWork>,
    stop: Arc<AtomicBool>,
    shared: Arc<SessionShared>,
    desktop: Arc<DesktopProxy>,
}

impl PreparedSession {
    fn new(desktop: Arc<DesktopProxy>, offer_sdp: &str) -> Result<Self, WebRtcFailure> {
        desktop.ensure_ready().map_err(WebRtcFailure::internal)?;
        Self::new_after_ready(desktop, offer_sdp)
    }

    fn new_after_ready(desktop: Arc<DesktopProxy>, offer_sdp: &str) -> Result<Self, WebRtcFailure> {
        let sockets = bind_interface_sockets()?;
        if sockets.is_empty() {
            return Err(WebRtcFailure::internal(
                "no usable UDP interface is available for WebRTC",
            ));
        }
        Self::new_with_sockets(desktop, offer_sdp, sockets)
    }

    fn new_with_sockets(
        desktop: Arc<DesktopProxy>,
        offer_sdp: &str,
        sockets: Vec<UdpSocket>,
    ) -> Result<Self, WebRtcFailure> {
        for socket in &sockets {
            socket
                .set_read_timeout(Some(UDP_READ_TIMEOUT))
                .map_err(|error| WebRtcFailure::internal(error.to_string()))?;
        }
        let now = Instant::now();
        let mut config = RtcConfig::new()
            .set_ice_lite(true)
            .set_extension(PLAYOUT_DELAY_EXTENSION_ID, Extension::PlayoutDelay)
            .set_stats_interval(Some(Duration::from_secs(1)))
            .enable_bwe(Some(Bitrate::bps(u64::from(DEFAULT_VIDEO_BITRATE))));
        config.codec_config().clear();
        config.codec_config().add_h264(
            127.into(),
            Some(121.into()),
            true,
            // Constrained baseline level 3.2: 1280x800 needs more macroblocks
            // per frame than level 3.1 permits. WebRTC implementations offer
            // the 42e0 constrained-baseline form even when their OpenH264
            // encoder emits 42c0 in-band SPS bytes; matching the offered SDP
            // profile is what lets browsers accept the answer.
            0x42e020,
        );
        let mut rtc = config.build(now);
        if sockets.is_empty() {
            return Err(WebRtcFailure::internal(
                "no usable UDP interface is available for WebRTC",
            ));
        }

        let mut initial_events = Vec::new();
        for socket in &sockets {
            let local = socket
                .local_addr()
                .map_err(|error| WebRtcFailure::internal(error.to_string()))?;
            let candidate = Candidate::host(local, "udp")
                .map_err(|error| WebRtcFailure::internal(error.to_string()))?;
            let (_, driven) = mutate_and_drive(&mut rtc, &sockets, |rtc| {
                rtc.add_local_candidate(candidate.clone());
            })
            .map_err(WebRtcFailure::internal)?;
            initial_events.extend(driven.events);
        }

        let (_, driven) = mutate_and_drive(&mut rtc, &sockets, |rtc| {
            rtc.bwe()
                .set_desired_bitrate(Bitrate::bps(u64::from(MAX_VIDEO_BITRATE)));
        })
        .map_err(WebRtcFailure::internal)?;
        initial_events.extend(driven.events);

        let offer = SdpOffer::from_sdp_string(offer_sdp)
            .map_err(|_| WebRtcFailure::bad_request("sdp is not a valid WebRTC offer"))?;
        let (answer, driven) =
            mutate_and_drive(&mut rtc, &sockets, |rtc| rtc.sdp_api().accept_offer(offer))
                .map_err(WebRtcFailure::internal)?;
        initial_events.extend(driven.events);
        let initial_timeout = driven.timeout;
        let answer = answer
            .map_err(|_| WebRtcFailure::bad_request("sdp offer could not be accepted"))?
            .to_sdp_string();
        if !answer.contains("H264/90000") {
            return Err(WebRtcFailure::bad_request(
                "offer does not negotiate the required H.264 video codec",
            ));
        }
        if !sdp_answer_sends_video(&answer) {
            return Err(WebRtcFailure::bad_request(
                "offer must receive the desktop H.264 video stream",
            ));
        }

        let (commands, receiver) = mpsc::sync_channel(WORK_QUEUE_DEPTH);
        Ok(Self {
            id: random_session_id()?,
            answer,
            rtc,
            sockets,
            initial_events,
            initial_timeout,
            commands,
            receiver,
            stop: Arc::new(AtomicBool::new(false)),
            shared: Arc::new(SessionShared::new()),
            desktop,
        })
    }

    fn spawn(self) -> Result<SessionHandle, WebRtcFailure> {
        let id = self.id.clone();
        let commands = self.commands.clone();
        let stop = self.stop.clone();
        let shared = self.shared.clone();
        let join = std::thread::Builder::new()
            .name("desktop-webrtc".into())
            .spawn(move || run_session(self))
            .map_err(|error| {
                WebRtcFailure::internal(format!(
                    "could not start the WebRTC session thread: {error}"
                ))
            })?;
        Ok(SessionHandle {
            id,
            commands,
            stop,
            shared,
            join: Some(join),
        })
    }
}

fn sdp_answer_sends_video(sdp: &str) -> bool {
    // RFC 3264 makes sendrecv the default direction. Track session-level and
    // media-level attributes separately; a media-level attribute overrides
    // the session default for the first video m-section.
    let mut session_direction = "sendrecv";
    let mut in_first_media = false;
    let mut in_video = false;
    let mut video_direction = None::<&str>;
    let mut saw_video = false;
    for line in sdp.lines().map(str::trim) {
        if let Some(media) = line.strip_prefix("m=") {
            let media_kind = media.split_whitespace().next().unwrap_or_default();
            if saw_video {
                break;
            }
            in_first_media = true;
            in_video = media_kind == "video";
            saw_video = in_video;
            continue;
        }
        let direction = match line {
            "a=sendonly" => Some("sendonly"),
            "a=sendrecv" => Some("sendrecv"),
            "a=recvonly" => Some("recvonly"),
            "a=inactive" => Some("inactive"),
            _ => None,
        };
        if let Some(direction) = direction {
            if in_video {
                video_direction = Some(direction);
            } else if !in_first_media {
                session_direction = direction;
            }
        }
    }
    saw_video
        && matches!(
            video_direction.unwrap_or(session_direction),
            "sendonly" | "sendrecv"
        )
}

fn candidate_is_mdns(candidate: &str) -> bool {
    // candidate:<foundation> <component> <proto> <priority> <address> <port> ...
    candidate
        .trim()
        .strip_prefix("candidate:")
        .and_then(|rest| rest.split_whitespace().nth(4))
        .is_some_and(|address| address.to_ascii_lowercase().ends_with(".local"))
}

fn random_session_id() -> Result<String, WebRtcFailure> {
    let mut bytes = [0u8; 12];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| WebRtcFailure::internal("secure randomness is unavailable"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn bind_interface_sockets() -> Result<Vec<UdpSocket>, WebRtcFailure> {
    let mut interfaces = local_ip_address::list_afinet_netifas()
        .map_err(|error| WebRtcFailure::internal(error.to_string()))?;
    interfaces.sort_by(|(left_name, left_ip), (right_name, right_ip)| {
        interface_rank(left_name, *left_ip)
            .cmp(&interface_rank(right_name, *right_ip))
            .then_with(|| left_name.cmp(right_name))
    });
    let mut seen = HashSet::new();
    let mut sockets = Vec::new();
    for (_name, ip) in interfaces {
        if seen.contains(&ip) || !candidate_ip_allowed(ip) {
            continue;
        }
        seen.insert(ip);
        if sockets.len() >= MAX_INTERFACES {
            break;
        }
        let address = SocketAddr::new(ip, 0);
        let Ok(socket) = std::net::UdpSocket::bind(address) else {
            continue;
        };
        socket
            .set_read_timeout(Some(UDP_READ_TIMEOUT))
            .map_err(|error| WebRtcFailure::internal(error.to_string()))?;
        enlarge_udp_buffers(&socket);
        sockets.push(socket);
    }
    Ok(sockets)
}

/// Video keyframes arrive as large same-millisecond bursts. The default
/// ~200 KiB kernel buffers can drop part of a burst when the session thread
/// is scheduled away for a few milliseconds, which then costs a PLI and a
/// retransmitted keyframe — the most expensive loss pattern there is. Best
/// effort: keep the system default when the kernel refuses the increase.
fn enlarge_udp_buffers(socket: &UdpSocket) {
    use std::os::unix::io::AsRawFd;
    const TARGET: libc::c_int = 2 * 1024 * 1024;
    let fd = socket.as_raw_fd();
    for option in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                option,
                (&TARGET as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
}

fn interface_rank(name: &str, ip: IpAddr) -> (u8, u8, String) {
    let family = if ip.is_ipv6() { 1 } else { 0 };
    let rank = match ip {
        IpAddr::V4(address) if is_tailscale_ipv4(address) => 0,
        IpAddr::V4(address) if address.is_private() => 1,
        IpAddr::V4(_) => 2,
        IpAddr::V6(address) if is_tailscale_ipv6(address) => 3,
        IpAddr::V6(address) if is_unique_local_ipv6(address) => 4,
        IpAddr::V6(_) => 5,
    };
    (rank, family, name.to_ascii_lowercase())
}

fn is_tailscale_ipv4(address: std::net::Ipv4Addr) -> bool {
    let octets = address.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

fn is_tailscale_ipv6(address: std::net::Ipv6Addr) -> bool {
    let segments = address.segments();
    segments[0] == 0xfd7a && segments[1] == 0x115c && segments[2] == 0xa1e0
}

fn is_unique_local_ipv6(address: std::net::Ipv6Addr) -> bool {
    (address.segments()[0] & 0xfe00) == 0xfc00
}

fn candidate_ip_allowed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(address) => {
            !address.is_loopback()
                && !address.is_unspecified()
                && !address.is_link_local()
                && !address.is_multicast()
                && !address.is_broadcast()
                && !address.octets().starts_with(&[192, 0, 2])
                && !address.octets().starts_with(&[198, 51, 100])
                && !address.octets().starts_with(&[203, 0, 113])
        }
        IpAddr::V6(address) => {
            !address.is_loopback()
                && !address.is_unspecified()
                && !address.is_multicast()
                && (address.segments()[0] & 0xffc0) != 0xfe80
        }
    }
}

fn run_session(prepared: PreparedSession) {
    let PreparedSession {
        id,
        answer: _,
        mut rtc,
        sockets,
        initial_events,
        initial_timeout,
        commands,
        receiver,
        stop,
        shared,
        desktop,
    } = prepared;

    let (input_sender, input_worker, motion_in_flight) =
        match spawn_input_worker(desktop.clone(), stop.clone(), id.clone(), commands.clone()) {
            Ok(worker) => worker,
            Err(error) => {
                abort_session_start(&desktop, &shared, &id, &stop, error);
                return;
            }
        };
    let encoder_worker = match spawn_encoder_worker(
        desktop.clone(),
        commands.clone(),
        stop.clone(),
        shared.clone(),
    ) {
        Ok(worker) => worker,
        Err(error) => {
            abort_session_start(&desktop, &shared, &id, &stop, error);
            drop(input_sender);
            let _ = input_worker.join();
            return;
        }
    };
    let focus_worker = match spawn_input_focus_worker(desktop.clone(), stop.clone(), shared.clone())
    {
        Ok(worker) => Some(worker),
        Err(error) => {
            // Automatic keyboard presentation is helpful, but the manual
            // keyboard remains usable when this auxiliary observer cannot start.
            debug!(error = %error, "WebRTC input-focus observer unavailable");
            shared.clear_input_focus();
            None
        }
    };
    let readers = spawn_udp_readers(&sockets, commands.clone(), stop.clone());
    if readers.is_empty() {
        abort_session_start(
            &desktop,
            &shared,
            &id,
            &stop,
            "could not start any WebRTC UDP reader".into(),
        );
        drop(input_sender);
        let _ = encoder_worker.join();
        let _ = input_worker.join();
        if let Some(focus_worker) = focus_worker {
            let _ = focus_worker.join();
        }
        return;
    }
    if readers.len() < sockets.len() {
        debug!(
            readers = readers.len(),
            sockets = sockets.len(),
            "Some WebRTC UDP readers did not start"
        );
    }

    let mut timeout = initial_timeout;
    let mut media_mid = None;
    let mut channels = OwnerChannels::default();
    let mut close_requested = false;
    let mut last_state_payload = String::new();
    let mut next_state_check = Instant::now();
    let mut last_network_input = Instant::now();

    handle_events(
        &mut rtc,
        initial_events,
        &mut media_mid,
        &mut channels,
        &shared,
        &input_sender,
        &motion_in_flight,
    );

    while !close_requested && !stop.load(Ordering::Acquire) {
        if shared.phase() == PHASE_CLOSED {
            break;
        }
        let network_timeout = if shared.transport_connected_once() {
            CONNECTED_NETWORK_TIMEOUT
        } else {
            CONNECT_NETWORK_TIMEOUT
        };
        if last_network_input.elapsed() > network_timeout {
            debug!(
                connected = shared.transport_connected_once(),
                "WebRTC network input timed out"
            );
            let _ = mutate_and_drive(&mut rtc, &sockets, |rtc| rtc.close());
            break;
        }
        let now = Instant::now();
        if now >= next_state_check {
            next_state_check = now + CONTROL_STATE_INTERVAL;
            if let Some(channel_id) = channels.input {
                let payload = control_state_payload(&desktop, &shared);
                if payload != last_state_payload {
                    let payload_bytes = payload.clone().into_bytes();
                    let write_result = mutate_and_drive(&mut rtc, &sockets, |rtc| {
                        rtc.channel(channel_id)
                            .map(|mut channel| channel.write(false, &payload_bytes))
                    });
                    match write_result {
                        Ok((Some(Ok(true)), driven)) => {
                            last_state_payload = payload;
                            timeout = driven.timeout;
                            handle_events(
                                &mut rtc,
                                driven.events,
                                &mut media_mid,
                                &mut channels,
                                &shared,
                                &input_sender,
                                &motion_in_flight,
                            );
                        }
                        Ok((_, driven)) => {
                            timeout = driven.timeout;
                            handle_events(
                                &mut rtc,
                                driven.events,
                                &mut media_mid,
                                &mut channels,
                                &shared,
                                &input_sender,
                                &motion_in_flight,
                            );
                        }
                        Err(error) => {
                            debug!(error = %error, "WebRTC control-state write failed");
                            break;
                        }
                    }
                }
            }
        }

        if Instant::now() >= timeout {
            match mutate_and_drive(&mut rtc, &sockets, |rtc| {
                rtc.handle_input(Input::Timeout(Instant::now()))
            }) {
                Ok((result, driven)) => {
                    timeout = driven.timeout;
                    if let Err(error) = result {
                        debug!(error = %error, "WebRTC timeout input failed");
                        break;
                    }
                    handle_events(
                        &mut rtc,
                        driven.events,
                        &mut media_mid,
                        &mut channels,
                        &shared,
                        &input_sender,
                        &motion_in_flight,
                    );
                    continue;
                }
                Err(error) => {
                    debug!(error = %error, "WebRTC output drain failed");
                    break;
                }
            }
        }

        let now = Instant::now();
        let wait = timeout
            .saturating_duration_since(now)
            .min(next_state_check.saturating_duration_since(now))
            .min(Duration::from_millis(200));
        let work = match receiver.recv_timeout(wait) {
            Ok(work) => work,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // str0m timeouts are fed at the top of the loop when they are
                // actually due; feeding one early would distort its timers.
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        match work {
            SessionWork::Command(SessionCommand::Close) => {
                close_requested = true;
                if let Ok((_, driven)) = mutate_and_drive(&mut rtc, &sockets, |rtc| rtc.close()) {
                    handle_events(
                        &mut rtc,
                        driven.events,
                        &mut media_mid,
                        &mut channels,
                        &shared,
                        &input_sender,
                        &motion_in_flight,
                    );
                }
            }
            SessionWork::Command(SessionCommand::Candidate(candidate)) => {
                match mutate_and_drive(&mut rtc, &sockets, |rtc| {
                    rtc.add_remote_candidate(candidate)
                }) {
                    Ok((_, driven)) => {
                        timeout = driven.timeout;
                        handle_events(
                            &mut rtc,
                            driven.events,
                            &mut media_mid,
                            &mut channels,
                            &shared,
                            &input_sender,
                            &motion_in_flight,
                        );
                    }
                    Err(error) => {
                        debug!(error = %error, "WebRTC candidate processing failed");
                        break;
                    }
                }
            }
            SessionWork::Udp(packet) => {
                let Ok(received) =
                    Receive::new(Protocol::Udp, packet.source, packet.local, &packet.data)
                else {
                    continue;
                };
                match mutate_and_drive(&mut rtc, &sockets, |rtc| {
                    let input = Input::Receive(packet.received_at, received);
                    if rtc.accepts(&input) {
                        Some(rtc.handle_input(input))
                    } else {
                        None
                    }
                }) {
                    Ok((result, driven)) => {
                        timeout = driven.timeout;
                        if let Some(result) = result {
                            if let Err(error) = result {
                                debug!(error = %error, "WebRTC network input failed");
                                break;
                            }
                            // Liveness means the transport is useful now. The
                            // receive timestamp fed to str0m can be older after
                            // queueing and must not shorten the network grace.
                            last_network_input = Instant::now();
                        }
                        handle_events(
                            &mut rtc,
                            driven.events,
                            &mut media_mid,
                            &mut channels,
                            &shared,
                            &input_sender,
                            &motion_in_flight,
                        );
                    }
                    Err(error) => {
                        debug!(error = %error, "WebRTC output drain failed");
                        break;
                    }
                }
            }
            SessionWork::Video(frame) => {
                shared.video_frame_dequeued();
                if !shared.connected() {
                    shared.request_keyframe();
                    continue;
                }
                let Some(mid) = media_mid else {
                    shared.request_keyframe();
                    continue;
                };
                match mutate_and_drive(&mut rtc, &sockets, |rtc| {
                    write_video_frame(rtc, mid, &frame)
                }) {
                    Ok((result, driven)) => {
                        timeout = driven.timeout;
                        match result {
                            Ok(true) => {}
                            Ok(false) => {
                                shared.request_keyframe();
                            }
                            Err(error) => {
                                debug!(error = %error, "WebRTC video write failed");
                                shared.request_keyframe();
                            }
                        }
                        handle_events(
                            &mut rtc,
                            driven.events,
                            &mut media_mid,
                            &mut channels,
                            &shared,
                            &input_sender,
                            &motion_in_flight,
                        );
                    }
                    Err(error) => {
                        debug!(error = %error, "WebRTC output drain failed");
                        break;
                    }
                }
            }
            SessionWork::InputError(error) => {
                if !shared.connected() {
                    continue;
                }
                let Some(channel_id) = channels.input else {
                    continue;
                };
                let payload = json!({"type":"inputError","error":error})
                    .to_string()
                    .into_bytes();
                match mutate_and_drive(&mut rtc, &sockets, |rtc| {
                    rtc.channel(channel_id)
                        .map(|mut channel| channel.write(false, &payload))
                }) {
                    Ok((_, driven)) => {
                        timeout = driven.timeout;
                        handle_events(
                            &mut rtc,
                            driven.events,
                            &mut media_mid,
                            &mut channels,
                            &shared,
                            &input_sender,
                            &motion_in_flight,
                        );
                    }
                    Err(write_error) => {
                        debug!(error = %write_error, "WebRTC input-error write failed");
                        break;
                    }
                }
            }
        }
    }

    stop.store(true, Ordering::Release);
    drop(input_sender);
    for reader in readers {
        let _ = reader.join();
    }
    let _ = encoder_worker.join();
    // Finish the one in-flight input atomically, then stop. Queued input is
    // not executed after transport loss: the owner can no longer observe or
    // interrupt it. Joining before the XTest release also keeps a replacement
    // session from racing the old session's held-key cleanup.
    let _ = input_worker.join();
    desktop.release_transient_input();
    if let Some(focus_worker) = focus_worker {
        let _ = focus_worker.join();
    }
    shared.set_phase(PHASE_CLOSED);
    let control_release_delay = if shared.close_requested() {
        Duration::ZERO
    } else {
        OWNER_CONTROL_DISCONNECT_GRACE
    };
    release_owner_control_after_delay(&desktop, &id, control_release_delay);
    debug!("Desktop WebRTC session closed");
}

fn abort_session_start(
    desktop: &Arc<DesktopProxy>,
    shared: &Arc<SessionShared>,
    session_id: &str,
    stop: &AtomicBool,
    error: String,
) {
    debug!(error = %error, "WebRTC session worker startup failed");
    stop.store(true, Ordering::Release);
    desktop.release_transient_input();
    shared.set_phase(PHASE_CLOSED);
    release_owner_control_after_delay(desktop, session_id, Duration::ZERO);
}

fn release_owner_control_after_delay(
    desktop: &Arc<DesktopProxy>,
    session_id: &str,
    delay: Duration,
) {
    if delay.is_zero() {
        desktop.arbiter.give_back_for(session_id);
        return;
    }
    let desktop_for_thread = desktop.clone();
    let session_id_for_thread = session_id.to_owned();
    let spawned = std::thread::Builder::new()
        .name("desktop-webrtc-control-release".into())
        .spawn(move || {
            std::thread::sleep(delay);
            desktop_for_thread
                .arbiter
                .give_back_for(&session_id_for_thread);
        });
    if spawned.is_err() {
        // Control must never remain paused because a best-effort deferred
        // release could not be scheduled.
        desktop.arbiter.give_back_for(session_id);
    }
}

fn write_video_frame(
    rtc: &mut Rtc,
    mid: Mid,
    frame: &EncodedVideoFrame,
) -> Result<bool, str0m::RtcError> {
    let Some(writer) = rtc.writer(mid) else {
        return Ok(false);
    };
    let Some(pt) = writer
        .payload_params()
        .find(|params| params.spec().codec == Codec::H264)
        .map(|params| params.pt())
    else {
        return Ok(false);
    };
    // Playout delay zero tells libwebrtc receivers to render on decode rather
    // than targeting the adaptive jitter buffer depth. On a desktop-control
    // stream there is no interactivity budget for receiver smoothing; frames
    // are useful exactly once, when they arrive.
    writer
        .playout_delay(MediaTime::ZERO, MediaTime::ZERO)
        .write(
            pt,
            Instant::now(),
            str0m::media::MediaTime::from_millis(frame.timestamp_ms),
            frame.data.clone(),
        )
        .map(|()| true)
}

/// The owner-control data channels. `input` is ordered and reliable and
/// carries every stateful transition; `motion` is an optional lossy sideband
/// for hover pointer positions, which are stale by definition and never worth
/// a retransmission stall. Every positional input is coordinate-carrying and
/// self-describing, so a dropped or reordered hover cannot corrupt the click,
/// scroll, or key sequences on the reliable channel.
#[derive(Default)]
struct OwnerChannels {
    input: Option<ChannelId>,
    motion: Option<ChannelId>,
}

fn handle_events(
    rtc: &mut Rtc,
    events: Vec<Event>,
    media_mid: &mut Option<Mid>,
    channels: &mut OwnerChannels,
    shared: &SessionShared,
    input_sender: &mpsc::SyncSender<OwnerInputWork>,
    motion_in_flight: &Arc<AtomicUsize>,
) {
    for event in events {
        match event {
            Event::Connected => {
                shared.mark_transport_connected();
                shared.set_phase(PHASE_CONNECTED);
                shared.request_keyframe();
            }
            Event::IceConnectionStateChange(state) => {
                use str0m::IceConnectionState;
                match state {
                    IceConnectionState::Connected | IceConnectionState::Completed => {
                        // ICE can recover after a transient network migration
                        // without another DTLS/SCTP Connected event. Only the
                        // first full transport connection arms this shortcut,
                        // so initial ICE connectivity alone does not make the
                        // encoder write before DTLS is ready.
                        if shared.transport_connected_once()
                            && !matches!(shared.phase(), PHASE_CONNECTED | PHASE_CLOSED)
                        {
                            shared.set_phase(PHASE_CONNECTED);
                            shared.request_keyframe();
                        }
                    }
                    IceConnectionState::New
                    | IceConnectionState::Checking
                    | IceConnectionState::Disconnected => {
                        if shared.phase() == PHASE_CONNECTED {
                            shared.set_phase(PHASE_CONNECTING);
                            shared.request_keyframe();
                        }
                    }
                }
            }
            Event::MediaAdded(media) => {
                if media.kind == MediaKind::Video
                    && media.direction.is_sending()
                    && media_mid.is_none()
                {
                    *media_mid = Some(media.mid);
                }
            }
            Event::ChannelOpen(id, label) => {
                if label == INPUT_CHANNEL_LABEL {
                    let ordered_reliable = rtc.channel(id).is_some_and(|channel| {
                        channel
                            .config()
                            .is_some_and(owner_input_channel_config_is_safe)
                    });
                    if ordered_reliable {
                        channels.input = Some(id);
                    } else {
                        // Input state is ordered and must never silently drop
                        // a key/button transition. A lossy or unordered data
                        // channel can carry video-state traffic, but it is not
                        // a safe owner-control transport.
                        debug!("Ignoring unreliable or unordered WebRTC owner-input channel");
                    }
                } else if label == MOTION_CHANNEL_LABEL {
                    // Only hover pointer-moves are honored on this channel, so
                    // no reliability or ordering invariant is required of the
                    // transport itself.
                    channels.motion = Some(id);
                }
            }
            Event::ChannelClose(id) => {
                if channels.motion == Some(id) {
                    channels.motion = None;
                }
                if channels.input == Some(id) {
                    channels.input = None;
                    // Without the ordered input channel the owner can neither
                    // finish a drag/key sequence nor explicitly hand control
                    // back. Video may continue, but control must not remain
                    // paused behind a channel that can no longer release it.
                    // Close input state in the same ordered worker that
                    // executes drags and key sequences. Calling the release
                    // directly here could overtake an input that is queued
                    // but has not yet entered Core's control mutex.
                    if input_sender
                        .try_send(OwnerInputWork::TransportClosed)
                        .is_err()
                    {
                        shared.set_phase(PHASE_CLOSED);
                    }
                }
            }
            Event::ChannelData(data) => {
                if channels.motion == Some(data.id) && channels.input != Some(data.id) {
                    // The lossy sideband carries hover positions only. Buttons,
                    // scrolls, keys, and control transitions must stay on the
                    // reliable channel even if a client misroutes them.
                    if let Ok(OwnerChannelMessage::Input(input)) =
                        parse_owner_channel_message(&data.data, data.binary)
                        && input["action"].as_str() == Some("pointer-move")
                    {
                        // Motion is latest-wins: a saturated worker queue means
                        // the owner is already dragging or typing faster than
                        // the X11 worker can apply. Dropping this hover is the
                        // correct degradation, unlike reliable-channel input.
                        // The in-flight allowance additionally reserves most
                        // of the shared queue for reliable traffic, so a hover
                        // burst behind a stalled worker can never crowd clicks
                        // and keys out and close the session.
                        motion_in_flight.fetch_add(1, Ordering::AcqRel);
                        if motion_in_flight.load(Ordering::Acquire) > MOTION_QUEUE_ALLOWANCE
                            || input_sender
                                .try_send(OwnerInputWork::Motion(input))
                                .is_err()
                        {
                            motion_in_flight.fetch_sub(1, Ordering::AcqRel);
                        }
                    }
                    continue;
                }
                if channels.input != Some(data.id) {
                    continue;
                }
                let work = match parse_owner_channel_message(&data.data, data.binary) {
                    Ok(OwnerChannelMessage::Input(input)) => OwnerInputWork::Input(input),
                    Ok(OwnerChannelMessage::Paste(text)) => OwnerInputWork::Paste(text),
                    Ok(OwnerChannelMessage::Control(control)) => OwnerInputWork::Control(control),
                    Err(()) => {
                        debug!("Ignoring invalid WebRTC owner-input message");
                        continue;
                    }
                };
                // Owner input is ordered and stateful: a click depends on the
                // pointer position established before it. If the bounded queue
                // cannot keep up, close instead of silently losing one input in
                // the middle of that sequence or blocking reconnect/shutdown
                // behind a saturated X11 worker.
                if input_sender.try_send(work).is_err() {
                    debug!("Closing WebRTC session after owner-input queue saturation");
                    shared.set_phase(PHASE_CLOSED);
                }
            }
            Event::KeyframeRequest(KeyframeRequest { mid, .. }) => {
                if *media_mid == Some(mid) {
                    shared.request_keyframe_from_receiver();
                }
            }
            Event::EgressBitrateEstimate(kind) => {
                let estimate = match kind {
                    BweKind::Twcc { estimate, .. } => Some(estimate),
                    BweKind::Remb { estimate, .. } => Some(estimate),
                    _ => None,
                };
                if let Some(estimate) = estimate {
                    let bitrate = adaptive_bitrate_from_estimate(estimate.as_u64());
                    shared.target_bitrate.store(bitrate, Ordering::Release);
                }
            }
            Event::PeerStats(stats) => {
                debug!(
                    rtt_ms = stats.rtt.map(|rtt| rtt.as_millis() as u64),
                    egress_loss = stats.egress_loss_fraction,
                    ingress_loss = stats.ingress_loss_fraction,
                    bwe_tx = stats.bwe_tx.map(|bitrate| bitrate.as_u64()),
                    "WebRTC peer stats"
                );
            }
            Event::MediaEgressStats(stats) => {
                debug!(
                    rtt_ms = stats.rtt.map(|rtt| rtt.as_millis() as u64),
                    loss = stats.loss,
                    plis = stats.plis,
                    firs = stats.firs,
                    nacks = stats.nacks,
                    remote_jitter = stats.remote.as_ref().map(|remote| remote.jitter),
                    "WebRTC media egress stats"
                );
            }
            Event::Closed => {
                shared.set_phase(PHASE_CLOSED);
            }
            _ => {}
        }
    }
}

fn pipeline_log_is_due(frames_since: &mut u32) -> bool {
    *frames_since = frames_since.saturating_add(1);
    if *frames_since >= 60 {
        *frames_since = 0;
        return true;
    }
    false
}

fn owner_input_channel_config_is_safe(config: &ChannelConfig) -> bool {
    config.ordered && config.reliability == Reliability::Reliable
}

fn control_state_payload(desktop: &DesktopProxy, shared: &SessionShared) -> String {
    let (user_holds_control, owner, queue, needs_user) = desktop.arbiter.snapshot();
    let (holder, marble) = if user_holds_control {
        ("user", Value::Null)
    } else if let Some((marble, _task)) = owner {
        ("agent", json!(marble))
    } else {
        ("none", Value::Null)
    };
    json!({
        "type":"state",
        "video":{
            "codec":"h264",
            "width":VIDEO_WIDTH,
            "height":VIDEO_HEIGHT,
            "fps":VIDEO_FPS,
        },
        "control":{
            "holder":holder,
            "marble":marble,
            "queue":queue.len(),
            "needsUser":needs_user.is_some(),
        },
        "inputFocus":shared.input_focus(),
    })
    .to_string()
}

fn adaptive_bitrate_from_estimate(estimate: u64) -> u32 {
    // Leave headroom for RTP/DTLS overhead and jitter instead of chasing the
    // estimator's exact value. Quantizing avoids encoder reinitialization on
    // every noisy TWCC update.
    let with_headroom = estimate.saturating_mul(3) / 4;
    let quantized = with_headroom / 100_000 * 100_000;
    u32::try_from(quantized)
        .unwrap_or(MAX_VIDEO_BITRATE)
        .clamp(MIN_VIDEO_BITRATE, MAX_VIDEO_BITRATE)
}

fn next_encoder_bitrate(
    current: u32,
    target: u32,
    last_change: Instant,
    now: Instant,
) -> (u32, Instant) {
    if target == current {
        return (current, last_change);
    }
    let larger = current.max(target);
    let smaller = current.min(target);
    let material_change = larger.saturating_mul(100) >= smaller.saturating_mul(120);
    let fast_downward =
        target < current && target.saturating_mul(100) <= current.saturating_mul(70);
    if fast_downward
        || (material_change && now.duration_since(last_change) >= Duration::from_secs(2))
    {
        (target, now)
    } else {
        (current, last_change)
    }
}

/// RTP timestamps must remain monotonic for the lifetime of one WebRTC
/// transport. A managed-desktop replacement restarts its capture clock at
/// zero; mapping that new clock forward once preserves subsequent capture gaps
/// instead of compressing every replacement frame to the nominal frame time.
#[derive(Default)]
struct MediaTimestampTracker {
    offset: u64,
    last_captured: Option<u64>,
    last_media: Option<u64>,
}

impl MediaTimestampTracker {
    fn timestamp(&mut self, captured: u64) -> u64 {
        if let Some(previous) = self.last_captured
            && captured < previous
        {
            let minimum = self
                .last_media
                .map_or(0, |last| last.saturating_add(1_000 / u64::from(VIDEO_FPS)));
            self.offset = minimum.saturating_sub(captured);
        }
        self.last_captured = Some(captured);
        let mut timestamp = captured.saturating_add(self.offset);
        if let Some(last) = self.last_media
            && timestamp <= last
        {
            timestamp = last.saturating_add(1_000 / u64::from(VIDEO_FPS));
        }
        self.last_media = Some(timestamp);
        timestamp
    }
}

enum OwnerInputWork {
    Input(Value),
    /// A hover move that arrived on the lossy sideband. Unlike reliable input
    /// it may be reordered against the reliable channel, so it is dropped
    /// rather than executed whenever a pointer button is held: the client
    /// stops using the sideband the moment a button presses, which makes any
    /// sideband move that surfaces mid-drag a delayed pre-press hover.
    Motion(Value),
    Paste(String),
    Control(OwnerControl),
    TransportClosed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnerControl {
    Take,
    GiveBack,
}

enum OwnerChannelMessage {
    Input(Value),
    Paste(String),
    Control(OwnerControl),
}

fn parse_owner_channel_message(data: &[u8], binary: bool) -> Result<OwnerChannelMessage, ()> {
    if binary || data.len() > MAX_CHANNEL_MESSAGE_BYTES {
        return Err(());
    }
    let value: Value = serde_json::from_slice(data).map_err(|_| ())?;
    let object = value.as_object().ok_or(())?;
    match value["type"].as_str() {
        Some("input") => {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "type" | "input"))
            {
                return Err(());
            }
            // Semantic validation stays in the input worker so the owner gets
            // an ordered inputError instead of a silently dropped message.
            let input = value.get("input").cloned().ok_or(())?;
            Ok(OwnerChannelMessage::Input(input))
        }
        Some("paste") => {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "type" | "text"))
            {
                return Err(());
            }
            let text = value["text"].as_str().ok_or(())?;
            Ok(OwnerChannelMessage::Paste(text.to_owned()))
        }
        Some("control") => {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "type" | "action"))
            {
                return Err(());
            }
            match value["action"].as_str() {
                Some("take") => Ok(OwnerChannelMessage::Control(OwnerControl::Take)),
                Some("give_back") => Ok(OwnerChannelMessage::Control(OwnerControl::GiveBack)),
                _ => Err(()),
            }
        }
        _ => Err(()),
    }
}

/// The input worker's moving parts: the ordered work queue, its thread, and
/// the shared count of droppable sideband moves currently occupying the queue.
type OwnerInputWorkerParts = (
    mpsc::SyncSender<OwnerInputWork>,
    JoinHandle<()>,
    Arc<AtomicUsize>,
);

fn spawn_input_worker(
    desktop: Arc<DesktopProxy>,
    stop: Arc<AtomicBool>,
    control_owner: String,
    error_sender: mpsc::SyncSender<SessionWork>,
) -> Result<OwnerInputWorkerParts, String> {
    let (sender, receiver) = mpsc::sync_channel::<OwnerInputWork>(INPUT_QUEUE_DEPTH);
    let motion_in_flight = Arc::new(AtomicUsize::new(0));
    let worker_motion_in_flight = motion_in_flight.clone();
    let join = std::thread::Builder::new()
        .name("desktop-webrtc-input".into())
        .spawn(move || {
            // Every sideband move the producer enqueues increments the shared
            // allowance counter; popping one here releases that slot again.
            // Merged moves still pop once per enqueue, so the count balances.
            let release_motion_credit = |work: &OwnerInputWork| {
                if matches!(work, OwnerInputWork::Motion(_)) {
                    worker_motion_in_flight.fetch_sub(1, Ordering::AcqRel);
                }
            };
            let mut held_pointer_buttons = 0u8;
            while !stop.load(Ordering::Acquire) {
                let Ok(mut work) = receiver.recv() else {
                    break;
                };
                release_motion_credit(&work);
                loop {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    if owner_input_can_coalesce(&work, held_pointer_buttons) {
                        match receiver.try_recv() {
                            Ok(next)
                                if can_merge_owner_input(&work, &next, held_pointer_buttons) =>
                            {
                                release_motion_credit(&next);
                                work = merge_owner_inputs(work, next);
                                continue;
                            }
                            Ok(next) => {
                                release_motion_credit(&next);
                                execute_tracked_owner_input(
                                    &desktop,
                                    work,
                                    &control_owner,
                                    &error_sender,
                                    &mut held_pointer_buttons,
                                );
                                work = next;
                                continue;
                            }
                            Err(mpsc::TryRecvError::Empty) => {
                                execute_tracked_owner_input(
                                    &desktop,
                                    work,
                                    &control_owner,
                                    &error_sender,
                                    &mut held_pointer_buttons,
                                );
                                break;
                            }
                            Err(mpsc::TryRecvError::Disconnected) => {
                                execute_tracked_owner_input(
                                    &desktop,
                                    work,
                                    &control_owner,
                                    &error_sender,
                                    &mut held_pointer_buttons,
                                );
                                return;
                            }
                        }
                    }
                    execute_tracked_owner_input(
                        &desktop,
                        work,
                        &control_owner,
                        &error_sender,
                        &mut held_pointer_buttons,
                    );
                    break;
                }
            }
        })
        .map_err(|error| format!("could not start the WebRTC owner-input thread: {error}"))?;
    Ok((sender, join, motion_in_flight))
}

fn owner_input_can_coalesce(work: &OwnerInputWork, held_pointer_buttons: u8) -> bool {
    match work {
        OwnerInputWork::Input(input) | OwnerInputWork::Motion(input)
            if input["action"] == "pointer-move" =>
        {
            held_pointer_buttons == 0
        }
        OwnerInputWork::Input(input) if input["action"] == "scroll" => true,
        _ => false,
    }
}

fn can_merge_owner_input(
    current: &OwnerInputWork,
    next: &OwnerInputWork,
    held_pointer_buttons: u8,
) -> bool {
    match (current, next) {
        (OwnerInputWork::Input(current), OwnerInputWork::Input(next))
            if current["action"] == "pointer-move" && next["action"] == "pointer-move" =>
        {
            held_pointer_buttons == 0
        }
        (OwnerInputWork::Motion(current), OwnerInputWork::Motion(next))
            if current["action"] == "pointer-move" && next["action"] == "pointer-move" =>
        {
            held_pointer_buttons == 0
        }
        (OwnerInputWork::Input(current), OwnerInputWork::Input(next))
            if current["action"] == "scroll" && next["action"] == "scroll" =>
        {
            true
        }
        _ => false,
    }
}

fn merge_owner_inputs(current: OwnerInputWork, next: OwnerInputWork) -> OwnerInputWork {
    match (current, next) {
        (OwnerInputWork::Input(current), OwnerInputWork::Input(mut next)) => {
            if current["action"] == "scroll" && next["action"] == "scroll" {
                let delta_x = current["deltaX"].as_f64().unwrap_or(0.0)
                    + next["deltaX"].as_f64().unwrap_or(0.0);
                let delta_y = current["deltaY"].as_f64().unwrap_or(0.0)
                    + next["deltaY"].as_f64().unwrap_or(0.0);
                next["deltaX"] = json!(delta_x.clamp(-800.0, 800.0));
                next["deltaY"] = json!(delta_y.clamp(-800.0, 800.0));
            }
            OwnerInputWork::Input(next)
        }
        (_, next) => next,
    }
}

fn pointer_button_transition(work: &OwnerInputWork) -> Option<(u8, bool)> {
    let OwnerInputWork::Input(input) = work else {
        return None;
    };
    if input["action"] != "pointer-button" {
        return None;
    }
    let bit = match input["button"].as_str() {
        Some("left") => 1,
        Some("middle") => 2,
        Some("right") => 4,
        _ => return None,
    };
    input["pressed"].as_bool().map(|pressed| (bit, pressed))
}

/// The client stops using the lossy sideband the moment a button presses,
/// so a sideband move that surfaces while a button is held is necessarily a
/// delayed pre-press hover. Executing it would warp the in-progress drag
/// back to that stale position.
fn should_drop_stale_motion(work: &OwnerInputWork, held_pointer_buttons: u8) -> bool {
    matches!(work, OwnerInputWork::Motion(_)) && held_pointer_buttons != 0
}

fn execute_tracked_owner_input(
    desktop: &DesktopProxy,
    work: OwnerInputWork,
    control_owner: &str,
    error_sender: &mpsc::SyncSender<SessionWork>,
    held_pointer_buttons: &mut u8,
) {
    if should_drop_stale_motion(&work, *held_pointer_buttons) {
        return;
    }
    let transition = pointer_button_transition(&work);
    if execute_owner_input(desktop, work, control_owner, error_sender)
        && let Some(transition) = transition
    {
        apply_pointer_button_transition(held_pointer_buttons, transition);
    }
}

fn apply_pointer_button_transition(held: &mut u8, (bit, pressed): (u8, bool)) {
    if pressed {
        *held |= bit;
    } else {
        *held &= !bit;
    }
}

fn execute_owner_input(
    desktop: &DesktopProxy,
    work: OwnerInputWork,
    control_owner: &str,
    error_sender: &mpsc::SyncSender<SessionWork>,
) -> bool {
    let result = match work {
        OwnerInputWork::Input(input) | OwnerInputWork::Motion(input) => {
            desktop.owner_input(input, control_owner).map(drop)
        }
        OwnerInputWork::Paste(text) => desktop.owner_paste(&text, control_owner).map(drop),
        OwnerInputWork::Control(OwnerControl::Take) => {
            desktop.arbiter.take_control_for(control_owner);
            Ok(())
        }
        OwnerInputWork::Control(OwnerControl::GiveBack) => {
            desktop.release_transient_input();
            desktop.arbiter.give_back_for(control_owner);
            Ok(())
        }
        OwnerInputWork::TransportClosed => {
            desktop.release_transient_input();
            desktop.arbiter.give_back_for(control_owner);
            Ok(())
        }
    };
    if let Err(error) = result {
        debug!(error_len = error.len(), "WebRTC owner input failed");
        let _ = error_sender.try_send(SessionWork::InputError(bounded_input_error(&error)));
        return false;
    }
    true
}

fn bounded_input_error(error: &str) -> String {
    let mut bounded = String::new();
    for character in error.chars().filter(|character| !character.is_control()) {
        if bounded.len() + character.len_utf8() > 240 {
            break;
        }
        bounded.push(character);
    }
    bounded
}

fn spawn_input_focus_worker(
    desktop: Arc<DesktopProxy>,
    stop: Arc<AtomicBool>,
    shared: Arc<SessionShared>,
) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name("desktop-webrtc-input-focus".into())
        .spawn(move || {
            let mut consecutive_errors = 0u8;
            let mut focus_session_id = None::<String>;
            while !stop.load(Ordering::Acquire) {
                let mut focus = focus_session_id
                    .as_deref()
                    .and_then(|session_id| desktop.input_focus_for_session(session_id));
                if focus.is_none() {
                    focus_session_id = desktop.current_session_id_timed(Duration::from_millis(300));
                    focus = focus_session_id
                        .as_deref()
                        .and_then(|session_id| desktop.input_focus_for_session(session_id));
                }
                if let Some(focus) = focus {
                    consecutive_errors = 0;
                    shared.set_input_focus(focus);
                } else {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    if consecutive_errors >= 2 {
                        // A stale editable result would keep the owner's keyboard
                        // open after the desktop/session or accessibility bus
                        // disappeared. Unknown focus must fail closed.
                        shared.clear_input_focus();
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
        .map_err(|error| format!("could not start the WebRTC input-focus thread: {error}"))
}

fn spawn_encoder_worker(
    desktop: Arc<DesktopProxy>,
    sender: mpsc::SyncSender<SessionWork>,
    stop: Arc<AtomicBool>,
    shared: Arc<SessionShared>,
) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name("desktop-webrtc-encoder".into())
        .spawn(move || {
            let mut after = 0u64;
            let mut skip_content = None;
            let mut encoded_epoch = 0u64;
            let mut current_bitrate = DEFAULT_VIDEO_BITRATE;
            let mut last_bitrate_change = Instant::now()
                .checked_sub(Duration::from_secs(2))
                .unwrap_or_else(Instant::now);
            let mut media_timestamps = MediaTimestampTracker::default();
            let mut desktop_session = None::<String>;
            let mut frames_since_log = 0u32;
            while !stop.load(Ordering::Acquire) {
                if !shared.connected() {
                    after = 0;
                    skip_content = None;
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                let keyframe_epoch = shared.keyframe_epoch.load(Ordering::Acquire);
                let target_bitrate = shared.target_bitrate.load(Ordering::Acquire);
                let now = Instant::now();
                let (bitrate, changed_at) =
                    next_encoder_bitrate(current_bitrate, target_bitrate, last_bitrate_change, now);
                current_bitrate = bitrate;
                last_bitrate_change = changed_at;
                let force_keyframe = keyframe_epoch != encoded_epoch;
                if desktop_session.is_none() {
                    match desktop.current_session_id_timed(Duration::from_millis(500)) {
                        Some(session_id) => {
                            after = 0;
                            skip_content = None;
                            desktop_session = Some(session_id);
                        }
                        None => {
                            // Keep desktop recovery out of the input and media
                            // paths. ensure_background serializes concurrent
                            // recovery attempts inside DesktopProxy.
                            desktop.ensure_background();
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                    }
                }
                let Some(session_id) = desktop_session.clone() else {
                    continue;
                };
                if shared.video_queue_depth.load(Ordering::Acquire) >= 2 {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                // Capture sequence numbers advance even while pixels are
                // unchanged. A forced keyframe can therefore wait for the next
                // capture watermark; `forceKeyframe` is what bypasses damage
                // skipping and re-encodes the current screen.
                let response = desktop.request_timed(
                    "video-frame",
                    json!({
                        "sessionId":session_id,
                        "after":after,
                        "content":skip_content,
                        "bitrate":bitrate,
                        "forceKeyframe":force_keyframe,
                        "timeoutMs":200,
                    }),
                    Duration::from_millis(900),
                );
                let Ok(response) = response else {
                    // A session restart makes both the id and the sequence
                    // space stale. Rediscover them instead of waiting forever
                    // for a sequence number that will never be reached again.
                    // The request may have failed after Core encoded an access
                    // unit, so the next unit the client can actually receive
                    // must restart the reference chain.
                    shared.request_keyframe();
                    desktop_session = None;
                    after = 0;
                    skip_content = None;
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                if response["timeout"].as_bool() == Some(true) {
                    continue;
                }
                if response["skipped"].as_bool() == Some(true) {
                    // A skipped access unit never enters the encoder's
                    // reference chain, so no keyframe is needed to keep the
                    // decoder consistent. Keep the capture cursor unchanged
                    // and retry the same content after one frame interval;
                    // forcing a larger IDR here would worsen the congestion
                    // that made rate control skip the frame.
                    std::thread::sleep(Duration::from_millis(33));
                    continue;
                }
                if let Some(seq) = response["seq"].as_u64() {
                    after = seq;
                }
                if let Some(content) = response["content"].as_u64() {
                    skip_content = Some(content);
                }
                let Some(encoded) = response["h264"]
                    .as_str()
                    .filter(|encoded| !encoded.is_empty())
                else {
                    continue;
                };
                let Ok(data) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
                    continue;
                };
                let reported_keyframe = response["keyframe"].as_bool() == Some(true);
                let timestamp_ms =
                    media_timestamps.timestamp(response["capturedAtMs"].as_u64().unwrap_or(0));
                // Per-stage pipeline timing, sampled roughly once per two
                // seconds of video. convert/encode come from Core's encoder;
                // the capture watermark wait is approximated by the request
                // round trip for frames that were not already available.
                if pipeline_log_is_due(&mut frames_since_log) {
                    debug!(
                        convert_ms = response["convertMs"].as_u64(),
                        encode_ms = response["encodeMs"].as_u64(),
                        bitrate,
                        keyframe = reported_keyframe,
                        skipped = response["skipped"].as_bool() == Some(true),
                        queue_depth = shared.video_queue_depth.load(Ordering::Acquire),
                        "desktop video pipeline timing"
                    );
                }
                let frame = EncodedVideoFrame { data, timestamp_ms };
                if shared.video_queue_depth.load(Ordering::Acquire) >= 2 {
                    shared.request_keyframe();
                    continue;
                }
                // Reserve the queue slot before publishing the frame. The RTC
                // thread can otherwise dequeue and saturate the counter down
                // to zero before this increment, leaking a phantom queue slot.
                shared.video_queue_depth.fetch_add(1, Ordering::AcqRel);
                if sender.try_send(SessionWork::Video(frame)).is_ok() {
                    if !force_keyframe || reported_keyframe {
                        encoded_epoch = keyframe_epoch;
                    }
                } else {
                    shared.video_frame_dequeued();
                    // Dropping a P-frame before it ever reaches RTP is not
                    // packet loss the receiver can repair: it leaves the
                    // decoder without the frame's reference. The next frame
                    // that does get through must restart the chain.
                    shared.request_keyframe();
                }
            }
        })
        .map_err(|error| format!("could not start the WebRTC encoder thread: {error}"))
}

fn spawn_udp_readers(
    sockets: &[UdpSocket],
    sender: mpsc::SyncSender<SessionWork>,
    stop: Arc<AtomicBool>,
) -> Vec<JoinHandle<()>> {
    sockets
        .iter()
        .filter_map(|socket| {
            let socket = socket.try_clone().ok()?;
            let sender = sender.clone();
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("desktop-webrtc-udp".into())
                .spawn(move || {
                    let local = socket.local_addr().ok();
                    let mut buffer = [0u8; 2048];
                    while !stop.load(Ordering::Acquire) {
                        match socket.recv_from(&mut buffer) {
                            Ok((len, source)) => {
                                if let Some(local) = local {
                                    let packet = UdpPacket {
                                        local,
                                        source,
                                        received_at: Instant::now(),
                                        data: buffer[..len].to_vec(),
                                    };
                                    let _ = sender.try_send(SessionWork::Udp(packet));
                                }
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    ErrorKind::WouldBlock | ErrorKind::TimedOut
                                ) =>
                            {
                                // The read timeout is the reader's shutdown wakeup.
                                continue;
                            }
                            Err(_) if stop.load(Ordering::Acquire) => break,
                            Err(error) => {
                                debug!(error = %error, "WebRTC UDP receive failed");
                                std::thread::sleep(Duration::from_millis(10));
                            }
                        }
                    }
                })
                .ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use str0m::media::Direction;

    #[test]
    fn owner_input_channel_must_be_ordered_and_reliable() {
        let reliable = ChannelConfig {
            label: INPUT_CHANNEL_LABEL.into(),
            ..ChannelConfig::default()
        };
        assert!(owner_input_channel_config_is_safe(&reliable));
        let unordered = ChannelConfig {
            ordered: false,
            ..reliable.clone()
        };
        assert!(!owner_input_channel_config_is_safe(&unordered));
        let lossy = ChannelConfig {
            reliability: Reliability::MaxRetransmits { retransmits: 0 },
            ..reliable
        };
        assert!(!owner_input_channel_config_is_safe(&lossy));
    }

    #[test]
    fn owner_channel_messages_validate_shape_without_copying_payloads_into_errors() {
        let input =
            br#"{"type":"input","input":{"action":"pointer-double-click","x":0.5,"y":0.5}}"#;
        assert!(matches!(
            parse_owner_channel_message(input, false),
            Ok(OwnerChannelMessage::Input(_))
        ));
        let paste = "{\"type\":\"paste\",\"text\":\"paste 🌍\"}".as_bytes();
        assert!(matches!(
            parse_owner_channel_message(paste, false),
            Ok(OwnerChannelMessage::Paste(_))
        ));
        let crlf_paste = br#"{"type":"paste","text":"one\r\ntwo"}"#;
        assert!(matches!(
            parse_owner_channel_message(crlf_paste, false),
            Ok(OwnerChannelMessage::Paste(ref text)) if text == "one\r\ntwo"
        ));
        assert!(matches!(
            parse_owner_channel_message(br#"{"type":"control","action":"give_back"}"#, false),
            Ok(OwnerChannelMessage::Control(OwnerControl::GiveBack))
        ));
        for invalid in [
            &br#"{"type":"input","input":{"action":"text","text":"x"},"extra":true}"#[..],
            &br#"{"type":"input"}"#[..],
            &br#"{"type":"paste","text":3}"#[..],
            &br#"{"type":"control","action":"restart"}"#[..],
        ] {
            assert!(parse_owner_channel_message(invalid, false).is_err());
        }
        assert!(parse_owner_channel_message(input, true).is_err());
    }

    #[test]
    fn owner_channel_accepts_realistic_clipboard_pastes_within_the_transport_bound() {
        let realistic = json!({"type":"paste","text":"x".repeat(64 * 1024)}).to_string();
        assert!(realistic.len() <= MAX_CHANNEL_MESSAGE_BYTES);
        assert!(matches!(
            parse_owner_channel_message(realistic.as_bytes(), false),
            Ok(OwnerChannelMessage::Paste(ref text)) if text.len() == 64 * 1024
        ));
        let escaped = json!({"type":"paste","text":"🌍".repeat(16 * 1024)}).to_string();
        assert!(escaped.len() <= MAX_CHANNEL_MESSAGE_BYTES);
        assert!(matches!(
            parse_owner_channel_message(escaped.as_bytes(), false),
            Ok(OwnerChannelMessage::Paste(_))
        ));
        let transport_overflow =
            json!({"type":"paste","text":"x".repeat(MAX_CHANNEL_MESSAGE_BYTES)}).to_string();
        assert!(transport_overflow.len() > MAX_CHANNEL_MESSAGE_BYTES);
        assert!(parse_owner_channel_message(transport_overflow.as_bytes(), false).is_err());
    }

    #[test]
    fn control_state_payload_carries_focus_and_control_changes() {
        let desktop = DesktopProxy::new(std::path::PathBuf::from(
            "/tmp/glass-webrtc-state-test-desktop.sock",
        ));
        let shared = SessionShared::new();
        shared.set_input_focus(json!({
            "sessionId":"session-7",
            "editable":true,
            "protected":true,
            "role":"password text",
            "sequence":7,
        }));
        desktop.arbiter.take_control_for("rtc-test");
        let payload: Value = serde_json::from_str(&control_state_payload(&desktop, &shared))
            .expect("control state is JSON");
        assert_eq!(payload["control"]["holder"], "user");
        assert_eq!(payload["inputFocus"]["editable"], true);
        assert_eq!(payload["inputFocus"]["protected"], true);
        assert_eq!(payload["inputFocus"]["sequence"], 7);

        shared.clear_input_focus();
        assert!(desktop.arbiter.give_back_for("rtc-test"));
        let cleared: Value = serde_json::from_str(&control_state_payload(&desktop, &shared))
            .expect("cleared control state is JSON");
        assert_ne!(cleared["control"]["holder"], "user");
        assert_eq!(cleared["inputFocus"]["editable"], false);
        assert_eq!(cleared["inputFocus"]["sequence"], 0);
    }

    #[test]
    fn bitrate_adaptation_is_conservative_quantized_and_bounded() {
        assert_eq!(adaptive_bitrate_from_estimate(8_000_000), MAX_VIDEO_BITRATE);
        assert_eq!(adaptive_bitrate_from_estimate(2_000_000), 1_500_000);
        assert_eq!(adaptive_bitrate_from_estimate(100_000), MIN_VIDEO_BITRATE);
    }

    #[test]
    fn encoder_bitrate_changes_fast_downward_but_not_for_noise() {
        let start = Instant::now();
        assert_eq!(
            next_encoder_bitrate(
                1_500_000,
                900_000,
                start,
                start + Duration::from_millis(100)
            )
            .0,
            900_000
        );
        assert_eq!(
            next_encoder_bitrate(1_500_000, 1_400_000, start, start + Duration::from_secs(3)).0,
            1_500_000
        );
        assert_eq!(
            next_encoder_bitrate(1_500_000, 2_000_000, start, start + Duration::from_secs(3)).0,
            2_000_000
        );
    }

    #[test]
    fn media_timestamps_never_move_backwards_across_capture_restarts() {
        let mut tracker = MediaTimestampTracker::default();
        assert_eq!(tracker.timestamp(5_000), 5_000);
        assert_eq!(tracker.timestamp(5_033), 5_033);
        assert_eq!(tracker.timestamp(0), 5_066);
        assert_eq!(tracker.timestamp(100), 5_166);
        assert_eq!(tracker.timestamp(133), 5_199);
        assert_eq!(tracker.timestamp(5_200), 10_266);
    }

    #[test]
    fn media_timestamps_stay_monotonic_for_duplicate_capture_times() {
        let mut tracker = MediaTimestampTracker::default();
        assert_eq!(tracker.timestamp(100), 100);
        assert_eq!(tracker.timestamp(100), 133);
        assert_eq!(tracker.timestamp(101), 166);
    }

    #[test]
    fn interface_candidates_prefer_tailscale_and_exclude_non_routable_addresses() {
        let tailscale: IpAddr = "100.64.1.2".parse().unwrap();
        let private: IpAddr = "192.168.1.2".parse().unwrap();
        assert!(candidate_ip_allowed(tailscale));
        assert!(candidate_ip_allowed(private));
        assert!(!candidate_ip_allowed("127.0.0.1".parse().unwrap()));
        assert!(!candidate_ip_allowed("169.254.1.1".parse().unwrap()));
        assert!(!candidate_ip_allowed("fe80::1".parse().unwrap()));
        assert!(!candidate_ip_allowed("febf::1".parse().unwrap()));
        assert!(
            interface_rank("tailscale0", tailscale) < interface_rank("en0", private),
            "Tailscale should be attempted before LAN candidates"
        );
    }

    #[test]
    fn invalid_owner_input_produces_a_bounded_input_error() {
        let desktop = DesktopProxy::new(std::path::PathBuf::from(
            "/tmp/glass-webrtc-input-error-test.sock",
        ));
        let (sender, receiver) = mpsc::sync_channel(1);
        assert!(!execute_owner_input(
            &desktop,
            OwnerInputWork::Input(json!({"action":"text","text":"bad\u{7}"})),
            "webrtc-test-session",
            &sender,
        ));
        let work = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("input error work");
        assert!(matches!(
            work,
            SessionWork::InputError(ref error)
                if error.len() <= 240 && error.contains("control characters")
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn explicit_give_back_releases_held_input_before_agent_resume() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "glass-webrtc-giveback-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let desktop = Arc::new(DesktopProxy::new(socket));
        let actions = Arc::new(Mutex::new(Vec::new()));
        let release_while_controlled = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let arbiter = Arc::clone(&desktop.arbiter);
            let actions = Arc::clone(&actions);
            let release_while_controlled = Arc::clone(&release_while_controlled);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let mut line = String::new();
                            if BufReader::new(stream.try_clone().unwrap())
                                .read_line(&mut line)
                                .is_err()
                            {
                                continue;
                            }
                            let request: Value =
                                serde_json::from_str(&line).unwrap_or_else(|_| json!({}));
                            let action = request["action"].as_str().unwrap_or_default().to_owned();
                            actions
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .push(action.clone());
                            let response = match action.as_str() {
                                "status" => json!({"sessionId":"session-realtime"}),
                                "owner-input" => json!({}),
                                "release-input" => {
                                    release_while_controlled
                                        .store(arbiter.user_holds_control(), Ordering::Release);
                                    json!({})
                                }
                                _ => json!({"error":"unexpected action"}),
                            };
                            let _ = stream.write_all(format!("{response}\n").as_bytes());
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        let (error_sender, _errors) = mpsc::sync_channel(1);
        assert!(execute_owner_input(
            &desktop,
            OwnerInputWork::Input(json!({"action":"key","key":"Shift","pressed":true})),
            "rtc-test",
            &error_sender,
        ));
        assert!(execute_owner_input(
            &desktop,
            OwnerInputWork::Control(OwnerControl::GiveBack),
            "rtc-test",
            &error_sender,
        ));
        stop.store(true, Ordering::Release);
        server.join().expect("fake desktop server");

        assert!(!desktop.arbiter.user_holds_control());
        assert!(release_while_controlled.load(Ordering::Acquire));
        assert_eq!(
            *actions.lock().unwrap_or_else(|error| error.into_inner()),
            vec!["status", "owner-input", "release-input"]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pointer_moves_do_not_coalesce_while_a_button_is_held() {
        let movement = OwnerInputWork::Input(json!({"action":"pointer-move","x":0.5,"y":0.5}));
        assert!(owner_input_can_coalesce(&movement, 0));
        assert!(!owner_input_can_coalesce(&movement, 1));
        let press = OwnerInputWork::Input(
            json!({"action":"pointer-button","button":"left","pressed":true}),
        );
        let release = OwnerInputWork::Input(
            json!({"action":"pointer-button","button":"left","pressed":false}),
        );
        let right_release = OwnerInputWork::Input(
            json!({"action":"pointer-button","button":"right","pressed":false}),
        );
        assert_eq!(pointer_button_transition(&press), Some((1, true)));
        assert_eq!(pointer_button_transition(&release), Some((1, false)));
        assert_eq!(pointer_button_transition(&right_release), Some((4, false)));
        assert_eq!(pointer_button_transition(&movement), None);
        let mut held = 0;
        apply_pointer_button_transition(&mut held, (1, true));
        apply_pointer_button_transition(&mut held, (4, true));
        apply_pointer_button_transition(&mut held, (1, false));
        assert_eq!(held, 4);
        assert!(!owner_input_can_coalesce(&movement, held));
    }

    #[test]
    fn sideband_motion_merges_only_with_sideband_motion() {
        let reliable = OwnerInputWork::Input(json!({"action":"pointer-move","x":0.5,"y":0.5}));
        let motion_a = OwnerInputWork::Motion(json!({"action":"pointer-move","x":0.5,"y":0.5}));
        let motion_b = OwnerInputWork::Motion(json!({"action":"pointer-move","x":0.6,"y":0.6}));
        assert!(owner_input_can_coalesce(&motion_a, 0));
        assert!(!owner_input_can_coalesce(&motion_a, 1));
        assert!(can_merge_owner_input(&motion_a, &motion_b, 0));
        assert!(
            !can_merge_owner_input(&reliable, &motion_b, 0),
            "merging a reliable move with sideband motion would lose the provenance the mid-drag drop needs"
        );
        assert!(!can_merge_owner_input(&motion_a, &reliable, 0));
        assert!(!can_merge_owner_input(&motion_a, &motion_b, 1));
        let merged = merge_owner_inputs(motion_a, motion_b);
        assert!(
            matches!(merged, OwnerInputWork::Motion(ref input) if input["x"] == json!(0.6)),
            "the newer hover position replaces the older one whole"
        );
    }

    #[test]
    fn sideband_motion_drops_mid_drag_but_not_while_hovering() {
        let motion = OwnerInputWork::Motion(json!({"action":"pointer-move","x":0.5,"y":0.5}));
        assert!(!should_drop_stale_motion(&motion, 0));
        assert!(should_drop_stale_motion(&motion, 1));
        assert!(should_drop_stale_motion(&motion, 4));
        let reliable = OwnerInputWork::Input(json!({"action":"pointer-move","x":0.5,"y":0.5}));
        assert!(
            !should_drop_stale_motion(&reliable, 1),
            "reliable drag continuations must always execute"
        );
    }

    #[test]
    fn browser_shaped_trickle_candidates_parse_for_str0m() {
        assert!(
            Candidate::from_sdp_string(
                "candidate:842163049 1 udp 1677729535 100.64.1.2 52344 typ host generation 0 network-id 1"
            )
            .is_ok()
        );
        assert!(
            Candidate::from_sdp_string("842163049 1 udp 1677729535 100.64.1.2 52344 typ host")
                .is_err(),
            "str0m requires the browser/WebRTC candidate: prefix"
        );
    }

    #[test]
    fn mdns_candidates_are_ignored_instead_of_rejected() {
        assert!(candidate_is_mdns(
            "candidate:abcd 1 udp 2113937151 abc-def.local 52344 typ host generation 0"
        ));
        assert!(candidate_is_mdns(
            "candidate:abcd 1 udp 2113937151 ABC-DEF.LOCAL 52344 typ host"
        ));
        assert!(!candidate_is_mdns(
            "candidate:abcd 1 udp 2113937151 192.168.1.20 52344 typ host"
        ));
    }

    #[test]
    fn host_answer_negotiates_h264_and_embeds_host_candidates() {
        let now = Instant::now();
        let mut client = Rtc::builder().build(now);
        let mut api = client.sdp_api();
        api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        api.add_channel(INPUT_CHANNEL_LABEL.into());
        let (offer, _pending) = api.apply().expect("client offer");
        let sdp = offer.to_sdp_string();
        let desktop = Arc::new(crate::desktop::DesktopProxy::new(std::path::PathBuf::from(
            "/tmp/glass-webrtc-test-desktop.sock",
        )));
        let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("loopback UDP socket");
        let prepared =
            PreparedSession::new_with_sockets(desktop, &sdp, vec![socket]).expect("host answer");
        assert!(prepared.answer.contains("H264/90000"));
        assert!(prepared.answer.contains("a=sendonly"));
        assert!(prepared.answer.contains("candidate:"));
        assert!(prepared.answer.contains("42e020"));
    }

    #[test]
    fn sdp_video_direction_defaults_to_sendrecv_and_honors_overrides() {
        assert!(sdp_answer_sends_video(
            "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 127\r\n"
        ));
        assert!(sdp_answer_sends_video(
            "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 127\r\na=sendonly\r\n"
        ));
        assert!(!sdp_answer_sends_video(
            "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 127\r\na=recvonly\r\n"
        ));
        assert!(!sdp_answer_sends_video(
            "v=0\r\na=inactive\r\nm=video 9 UDP/TLS/RTP/SAVPF 127\r\n"
        ));
        assert!(sdp_answer_sends_video(
            "v=0\r\na=inactive\r\nm=video 9 UDP/TLS/RTP/SAVPF 127\r\na=sendrecv\r\n"
        ));
    }

    #[test]
    fn host_rejects_an_offer_that_cannot_receive_desktop_video() {
        let now = Instant::now();
        let mut client = Rtc::builder().build(now);
        let mut api = client.sdp_api();
        api.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
        api.add_channel(INPUT_CHANNEL_LABEL.into());
        let (offer, _pending) = api.apply().expect("client offer");
        let desktop = Arc::new(crate::desktop::DesktopProxy::new(std::path::PathBuf::from(
            "/tmp/glass-webrtc-sendonly-test-desktop.sock",
        )));
        let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("loopback UDP socket");
        let error = match PreparedSession::new_with_sockets(
            desktop,
            &offer.to_sdp_string(),
            vec![socket],
        ) {
            Ok(_) => panic!("a sendonly client offer cannot receive desktop video"),
            Err(error) => error,
        };
        assert_eq!(error.status, 400);
    }

    struct ClientProbe {
        timeout: Instant,
        connected: bool,
        input_channel: Option<ChannelId>,
        state_messages: usize,
        input_errors: usize,
        saw_user_holder: bool,
        saw_input_focus_state: bool,
        media_frames: usize,
        media_bytes: usize,
        keyframes: usize,
        playout_delay_zero_min: bool,
        playout_delay_zero_max: bool,
    }

    impl ClientProbe {
        fn new(timeout: Instant) -> Self {
            Self {
                timeout,
                connected: false,
                input_channel: None,
                state_messages: 0,
                input_errors: 0,
                saw_user_holder: false,
                saw_input_focus_state: false,
                media_frames: 0,
                media_bytes: 0,
                keyframes: 0,
                playout_delay_zero_min: false,
                playout_delay_zero_max: false,
            }
        }
    }

    fn client_events(events: Vec<Event>, probe: &mut ClientProbe) {
        for event in events {
            match event {
                Event::Connected => probe.connected = true,
                Event::ChannelOpen(id, label) if label == INPUT_CHANNEL_LABEL => {
                    probe.input_channel = Some(id);
                }
                Event::ChannelData(data) if !data.binary => {
                    if let Ok(value) = serde_json::from_slice::<Value>(&data.data) {
                        if value["type"] == "state" {
                            probe.state_messages += 1;
                            probe.saw_user_holder |= value["control"]["holder"] == "user";
                            probe.saw_input_focus_state |= value["inputFocus"]["editable"]
                                .is_boolean()
                                && value["inputFocus"]["protected"].is_boolean()
                                && value["inputFocus"]["sequence"].is_u64();
                        } else if value["type"] == "inputError" {
                            probe.input_errors += 1;
                        }
                    }
                }
                Event::MediaData(data) => {
                    probe.media_frames += 1;
                    probe.media_bytes = probe.media_bytes.max(data.data.len());
                    probe.playout_delay_zero_min |=
                        data.ext_vals.play_delay_min == Some(MediaTime::ZERO);
                    probe.playout_delay_zero_max |=
                        data.ext_vals.play_delay_max == Some(MediaTime::ZERO);
                    if data.is_keyframe() {
                        probe.keyframes += 1;
                    }
                }
                _ => {}
            }
        }
    }

    fn mutate_client<T>(
        client: &mut Rtc,
        sockets: &[UdpSocket],
        probe: &mut ClientProbe,
        mutation: impl FnOnce(&mut Rtc) -> T,
    ) -> T {
        let (value, driven) = mutate_and_drive(client, sockets, mutation).expect("client drive");
        probe.timeout = driven.timeout;
        client_events(driven.events, probe);
        value
    }

    fn sdp_without_signaled_candidates(sdp: &str) -> String {
        let mut filtered = String::with_capacity(sdp.len());
        for line in sdp.split_inclusive("\r\n") {
            if !line.starts_with("a=candidate") {
                filtered.push_str(line);
            }
        }
        filtered
    }

    /// The low-latency contract of the whole playout-delay work: when the
    /// client offers the extension, the host must negotiate it and stamp
    /// min=max=0 onto the media the client receives. This is what lets a
    /// libwebrtc receiver render frames immediately instead of buffering
    /// them in its adaptive jitter buffer.
    #[test]
    fn playout_delay_zero_is_negotiated_and_stamped_on_sent_media() {
        let desktop = Arc::new(crate::desktop::DesktopProxy::new(std::path::PathBuf::from(
            "/tmp/glass-webrtc-playout-delay-desktop.sock",
        )));
        let client_socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("client UDP socket");
        client_socket
            .set_read_timeout(Some(Duration::from_millis(5)))
            .expect("client socket timeout");
        let host_socket =
            std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("host UDP socket");
        let client_sockets = vec![client_socket.try_clone().expect("clone client socket")];

        let client_config =
            RtcConfig::new().set_extension(PLAYOUT_DELAY_EXTENSION_ID, Extension::PlayoutDelay);
        let mut client = client_config.build(Instant::now());
        let client_candidate = Candidate::host(
            client_socket.local_addr().expect("client socket address"),
            "udp",
        )
        .expect("client host candidate");
        let mut probe = ClientProbe::new(Instant::now());
        mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
            rtc.add_local_candidate(client_candidate);
        });
        let (offer, pending) = mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
            let mut api = rtc.sdp_api();
            api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
            api.add_channel(INPUT_CHANNEL_LABEL.into());
            api.apply().expect("client offer")
        });
        let offered = offer.to_sdp_string();
        assert!(
            offered.contains("playout-delay"),
            "the client must offer the playout-delay extension: {offered}"
        );

        let prepared =
            PreparedSession::new_with_sockets(desktop.clone(), &offered, vec![host_socket])
                .expect("host session");
        let answer_sdp = prepared.answer.clone();
        assert!(
            answer_sdp.contains("playout-delay"),
            "the host must accept the playout-delay extension: {answer_sdp}"
        );
        let host_commands = prepared.commands.clone();
        let host = prepared.spawn().expect("host session thread");
        let answer =
            str0m::change::SdpAnswer::from_sdp_string(&answer_sdp).expect("host answer parses");
        mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
            rtc.sdp_api()
                .accept_answer(pending, answer)
                .expect("client accepts host answer");
        });

        let mut frame_injected = false;
        let mut saw_zero_min = false;
        let mut saw_zero_max = false;
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut buffer = [0u8; 2048];
        while Instant::now() < deadline {
            if probe.connected && probe.state_messages > 0 && !frame_injected {
                let mut data = Vec::new();
                data.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x20, 0xda, 0x05]);
                data.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
                data.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xa0]);
                data.resize(3_600, 0x5a);
                host_commands
                    .try_send(SessionWork::Video(EncodedVideoFrame {
                        data,
                        timestamp_ms: 33,
                    }))
                    .expect("inject encoded frame");
                frame_injected = true;
            }
            match client_socket.recv_from(&mut buffer) {
                Ok((len, source)) => {
                    let local = client_socket.local_addr().expect("client socket address");
                    let received = Receive::new(Protocol::Udp, source, local, &buffer[..len])
                        .expect("client UDP receive");
                    mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
                        rtc.handle_input(Input::Receive(Instant::now(), received))
                            .expect("client network input");
                    });
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    if Instant::now() >= probe.timeout {
                        mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
                            rtc.handle_input(Input::Timeout(Instant::now()))
                                .expect("client timeout");
                        });
                    }
                }
                Err(error) => panic!("client UDP socket failed: {error}"),
            }
            saw_zero_min |= probe.playout_delay_zero_min;
            saw_zero_max |= probe.playout_delay_zero_max;
            if frame_injected && saw_zero_min && saw_zero_max {
                break;
            }
        }
        host.shutdown_and_join();
        assert!(probe.media_frames > 0, "client must receive host media");
        assert!(
            saw_zero_min && saw_zero_max,
            "host media must carry playout-delay min=max=0, got min={saw_zero_min} max={saw_zero_max}"
        );
    }

    #[test]
    fn loopback_webrtc_connects_when_client_candidates_are_not_signaled() {
        let desktop = Arc::new(crate::desktop::DesktopProxy::new(std::path::PathBuf::from(
            "/tmp/glass-webrtc-mdns-loopback-desktop.sock",
        )));
        let client_socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("client UDP socket");
        client_socket
            .set_read_timeout(Some(Duration::from_millis(5)))
            .expect("client socket timeout");
        let host_socket =
            std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("host UDP socket");
        let client_sockets = vec![client_socket.try_clone().expect("clone client socket")];
        let mut client = Rtc::builder().build(Instant::now());
        let client_candidate = Candidate::host(
            client_socket.local_addr().expect("client socket address"),
            "udp",
        )
        .expect("client host candidate");
        let mut probe = ClientProbe::new(Instant::now());
        mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
            rtc.add_local_candidate(client_candidate);
        });
        let (offer, pending) = mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
            let mut api = rtc.sdp_api();
            api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
            api.add_channel(INPUT_CHANNEL_LABEL.into());
            api.apply().expect("client offer")
        });
        let signaled_offer = offer.to_sdp_string();
        assert!(signaled_offer.contains("a=candidate"));
        let hidden_offer = sdp_without_signaled_candidates(&signaled_offer);
        assert!(!hidden_offer.contains("a=candidate"));

        let prepared = PreparedSession::new_with_sockets(desktop, &hidden_offer, vec![host_socket])
            .expect("host session");
        let answer_sdp = prepared.answer.clone();
        let host = prepared.spawn().expect("host session thread");
        let answer =
            str0m::change::SdpAnswer::from_sdp_string(&answer_sdp).expect("host answer parses");
        mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
            rtc.sdp_api()
                .accept_answer(pending, answer)
                .expect("client accepts host answer");
        });

        let deadline = Instant::now() + Duration::from_secs(6);
        let mut buffer = [0u8; 2048];
        while Instant::now() < deadline && !probe.connected {
            match client_socket.recv_from(&mut buffer) {
                Ok((len, source)) => {
                    let local = client_socket.local_addr().expect("client socket address");
                    let received = Receive::new(Protocol::Udp, source, local, &buffer[..len])
                        .expect("client UDP receive");
                    mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
                        rtc.handle_input(Input::Receive(Instant::now(), received))
                            .expect("client network input");
                    });
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    if Instant::now() >= probe.timeout {
                        mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
                            rtc.handle_input(Input::Timeout(Instant::now()))
                                .expect("client timeout");
                        });
                    }
                }
                Err(error) => panic!("client UDP socket failed: {error}"),
            }
        }
        host.shutdown_and_join();
        assert!(
            probe.connected,
            "ICE-lite must form a peer-reflexive remote candidate when privacy-hardened clients hide their host address behind mDNS"
        );
    }

    #[test]
    fn loopback_webrtc_connects_media_data_channel_and_owner_control() {
        let desktop = Arc::new(crate::desktop::DesktopProxy::new(std::path::PathBuf::from(
            "/tmp/glass-webrtc-loopback-desktop.sock",
        )));

        let client_socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("client UDP socket");
        client_socket
            .set_read_timeout(Some(Duration::from_millis(5)))
            .expect("client socket timeout");
        let host_socket =
            std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("host UDP socket");
        let client_sockets = vec![client_socket.try_clone().expect("clone client socket")];
        let mut client = Rtc::builder().build(Instant::now());
        let client_candidate = Candidate::host(
            client_socket.local_addr().expect("client socket address"),
            "udp",
        )
        .expect("client host candidate");
        let mut probe = ClientProbe::new(Instant::now());
        mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
            rtc.add_local_candidate(client_candidate);
        });
        let (offer, pending) = mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
            let mut api = rtc.sdp_api();
            api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
            api.add_channel(INPUT_CHANNEL_LABEL.into());
            api.apply().expect("client offer")
        });

        let prepared = PreparedSession::new_with_sockets(
            desktop.clone(),
            &offer.to_sdp_string(),
            vec![host_socket],
        )
        .expect("host session");
        let answer_sdp = prepared.answer.clone();
        assert!(
            !answer_sdp.contains("playout-delay"),
            "a client that does not offer playout-delay must not receive it back: {answer_sdp}"
        );
        let host_commands = prepared.commands.clone();
        let host = prepared.spawn().expect("host session thread");
        let answer =
            str0m::change::SdpAnswer::from_sdp_string(&answer_sdp).expect("host answer parses");
        mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
            rtc.sdp_api()
                .accept_answer(pending, answer)
                .expect("client accepts host answer");
        });

        let input_payload =
            br#"{"type":"input","input":{"action":"pointer-move","x":0.5,"y":0.5}}"#;
        let take_payload = br#"{"type":"control","action":"take"}"#;
        let give_back_payload = br#"{"type":"control","action":"give_back"}"#;
        let mut input_sent = false;
        let mut control_sent = false;
        let mut frame_injected = false;
        let mut give_back_sent = false;
        let mut completed = false;
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut buffer = [0u8; 2048];
        while Instant::now() < deadline {
            if probe.connected && probe.input_channel.is_some() && !input_sent {
                let channel_id = probe.input_channel.expect("input channel");
                input_sent = mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
                    rtc.channel(channel_id)
                        .expect("input data channel")
                        .write(false, input_payload)
                        .expect("write owner input")
                });
            }
            if probe.connected && probe.state_messages > 0 && !frame_injected {
                let mut data = Vec::new();
                data.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x20, 0xda, 0x05]);
                data.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
                data.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xa0]);
                data.resize(3_600, 0x5a);
                host_commands
                    .try_send(SessionWork::Video(EncodedVideoFrame {
                        data,
                        timestamp_ms: 33,
                    }))
                    .expect("inject encoded frame");
                frame_injected = true;
            }
            if probe.input_errors > 0 && !control_sent {
                let channel_id = probe.input_channel.expect("input channel");
                control_sent = mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
                    rtc.channel(channel_id)
                        .expect("input data channel")
                        .write(false, take_payload)
                        .expect("write take control")
                });
            }
            if control_sent
                && desktop.arbiter.user_holds_control()
                && probe.saw_user_holder
                && !give_back_sent
            {
                let channel_id = probe.input_channel.expect("input channel");
                give_back_sent = mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
                    rtc.channel(channel_id)
                        .expect("input data channel")
                        .write(false, give_back_payload)
                        .expect("write give-back control")
                });
            }
            if give_back_sent
                && !desktop.arbiter.user_holds_control()
                && probe.media_frames > 0
                && probe.keyframes > 0
                && probe.input_errors > 0
            {
                completed = true;
                break;
            }

            match client_socket.recv_from(&mut buffer) {
                Ok((len, source)) => {
                    let local = client_socket.local_addr().expect("client socket address");
                    let received = Receive::new(Protocol::Udp, source, local, &buffer[..len])
                        .expect("client UDP receive");
                    mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
                        rtc.handle_input(Input::Receive(Instant::now(), received))
                            .expect("client network input");
                    });
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    if Instant::now() >= probe.timeout {
                        mutate_client(&mut client, &client_sockets, &mut probe, |rtc| {
                            rtc.handle_input(Input::Timeout(Instant::now()))
                                .expect("client timeout");
                        });
                    }
                }
                Err(error) => panic!("client UDP socket failed: {error}"),
            }
        }

        host.shutdown_and_join();
        assert!(completed, "loopback WebRTC probe did not finish");
        assert!(input_sent);
        assert!(control_sent);
        assert!(give_back_sent);
        assert!(probe.state_messages > 0);
        assert!(probe.input_errors > 0);
        assert!(probe.saw_user_holder);
        assert!(probe.saw_input_focus_state);
        assert!(probe.media_frames > 0);
        assert!(
            probe.media_bytes > 3_000,
            "the client should reassemble one large fragmented access unit"
        );
        assert!(probe.keyframes > 0);
        assert!(!desktop.arbiter.user_holds_control());
    }
}
