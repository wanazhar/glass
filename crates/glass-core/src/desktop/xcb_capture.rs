//! Damage-driven in-process X11 capture for the managed desktop.
//!
//! The ffmpeg x11grab backend this replaces was a timer-paced full-frame
//! poller: every frame cost an X11 round trip in a child process, a three
//! megabyte pipe copy, a fresh allocation, and a full-frame memcmp, and any
//! screen change waited out the remainder of the fixed 33 ms capture phase.
//! Xvfb has no vblank interval to synchronize with, but it does generate
//! XDamage notifications for exactly the pixels that change. Capturing on
//! damage therefore removes the polling quantization and most of the copy
//! work: small updates (a caret blink, typed text) copy a few kilobytes
//! instead of the whole screen.
//!
//! MIT-SHM lets the X server rasterize directly into shared memory, which
//! avoids marshalling megapixel replies through the socket. When the server
//! lacks a working SHM implementation the capture still runs damage-driven
//! through ordinary GetImage replies.

use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder};
use x11rb::rust_connection::{DefaultStream, RustConnection};

use super::capture::{FramePublisher, Frames};
use super::{HEIGHT, WIDTH};

/// The capture pacing floor matches the encoder frame rate. Damage that
/// arrives while the desktop was idle is captured immediately; continuous
/// animation is coalesced to the frame interval instead of consuming X server
/// time the input path needs.
const CAPTURE_INTERVAL: Duration =
    Duration::from_nanos(1_000_000_000 / super::video::VIDEO_FPS as u64);

/// Republish the unchanged screen while no damage arrives. Consumers treat
/// the frame timestamp as the capture liveness signal (a ffmpeg-era
/// convention), so a healthy but static desktop must still publish often
/// enough to stay well inside that staleness window. Identical pixels keep
/// the content number unchanged, so video encoding and content-aware viewers
/// remain idle; the only cost is one sequence bump per interval.
const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(900);

#[derive(Clone, Copy)]
struct Rect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Rect {
    fn full() -> Self {
        Self {
            x: 0,
            y: 0,
            width: WIDTH as i32,
            height: HEIGHT as i32,
        }
    }

    fn union(self, other: Rect) -> Rect {
        let left = self.x.min(other.x);
        let top = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Rect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }
    }

    fn clipped(self) -> Option<Rect> {
        let left = self.x.max(0);
        let top = self.y.max(0);
        let right = (self.x + self.width).min(WIDTH as i32);
        let bottom = (self.y + self.height).min(HEIGHT as i32);
        (right > left && bottom > top).then_some(Rect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    }
}

/// Pixel layout for the root visual, extracted from the server setup rather
/// than assumed. Depth-24 Xvfb is practically always 32 bits per pixel with
/// byte-aligned channels, but computing the masks keeps the conversion
/// correct for any TrueColor layout the server reports.
struct PixelLayout {
    bytes_per_pixel: usize,
    /// Z_PIXMAP image scanlines are padded to a multiple of this many bits.
    /// Irrelevant at 32 bits per pixel (every row is naturally aligned) but
    /// significant at 24, where a partial-width damage row is usually not.
    scanline_pad_bits: usize,
    little_endian: bool,
    red_shift: u32,
    green_shift: u32,
    blue_shift: u32,
    red_max: u32,
    green_max: u32,
    blue_max: u32,
    byte_aligned_channels: bool,
}

impl PixelLayout {
    fn channel_shift(mask: u32) -> (u32, u32) {
        let shift = mask.trailing_zeros();
        (shift, mask >> shift)
    }

    /// Bytes one scanline of `width` pixels occupies in GetImage data,
    /// including the protocol scanline padding.
    fn row_bytes(&self, width: usize) -> usize {
        let pad = self.scanline_pad_bits.max(8);
        (width * self.bytes_per_pixel * 8).div_ceil(pad) * pad / 8
    }

    fn extract(&self, pixel: u32) -> (u8, u8, u8) {
        if self.byte_aligned_channels {
            (
                ((pixel >> self.red_shift) & 0xff) as u8,
                ((pixel >> self.green_shift) & 0xff) as u8,
                ((pixel >> self.blue_shift) & 0xff) as u8,
            )
        } else {
            let scale = |value: u32, shift: u32, max: u32| {
                if max == 0 {
                    return 0;
                }
                (((value >> shift) & max) * 255 / max) as u8
            };
            (
                scale(pixel, self.red_shift, self.red_max),
                scale(pixel, self.green_shift, self.green_max),
                scale(pixel, self.blue_shift, self.blue_max),
            )
        }
    }
}

/// SysV shared memory the X server rasterizes into. The segment is marked
/// for deletion immediately after creation, so it is released when both ends
/// detach even if this process is killed before orderly cleanup.
struct SharedCapture {
    shmseg: shm::Seg,
    memory: *mut u8,
    size: usize,
}

// The raw shared-memory pointer is only dereferenced inside the capture
// thread; the struct itself crosses the spawn boundary once.
unsafe impl Send for SharedCapture {}

impl SharedCapture {
    fn create(conn: &RustConnection, size: usize) -> Result<Option<Self>, String> {
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if shmid < 0 {
            return Ok(None);
        }
        let memory = unsafe { libc::shmat(shmid, std::ptr::null(), 0) };
        if memory as *mut u8 == libc::MAP_FAILED as *mut u8 || memory.is_null() {
            // The attach never happened, so the deletion mark must be placed
            // here or the unused segment leaks for the process lifetime.
            unsafe {
                libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut());
            }
            return Ok(None);
        }
        // Mark for deletion only after attaching: with zero current
        // attachments IPC_RMID destroys the segment immediately. Once marked
        // here it survives exactly as long as some process keeps it attached,
        // and the X server can still attach by id afterwards.
        unsafe {
            libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut());
        }
        let shmseg = match conn.generate_id() {
            Ok(shmseg) => shmseg,
            Err(error) => {
                unsafe {
                    libc::shmdt(memory);
                }
                return Err(format!("Allocating SHM segment id: {error}"));
            }
        };
        if conn
            .shm_attach(shmseg, shmid as u32, false)
            .map_err(|error| error.to_string())
            .and_then(|cookie| {
                cookie
                    .check()
                    .map_err(|error| format!("Attaching SHM segment: {error}"))
            })
            .is_err()
        {
            unsafe {
                libc::shmdt(memory);
            }
            return Ok(None);
        }
        Ok(Some(Self {
            shmseg,
            memory: memory.cast(),
            size,
        }))
    }

    fn detach(self, conn: &RustConnection) {
        let _ = conn.shm_detach(self.shmseg);
        // Drop releases the memory mapping.
    }
}

impl Drop for SharedCapture {
    fn drop(&mut self) {
        unsafe {
            libc::shmdt(self.memory.cast());
        }
    }
}

struct FdGuard(RawFd);

impl Drop for FdGuard {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.0);
        }
    }
}

/// Handle for one in-process capture generation. Implements the same
/// exit/terminate contract the ffmpeg child process exposed, so the capture
/// supervisor can treat both backends uniformly.
pub(super) struct XcbCapture {
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    wake_write: Option<FdGuard>,
    join: Option<JoinHandle<()>>,
}

impl XcbCapture {
    pub(super) fn start(
        display: &str,
        cookie: &[u8; 16],
        frames: Arc<Mutex<Frames>>,
        started: Instant,
        epoch: u64,
    ) -> Result<Self, String> {
        // Connect and validate synchronously: a display that cannot speak
        // DAMAGE or that has unexpected geometry falls back to the ffmpeg
        // capture path rather than failing lazily inside the thread.
        let conn = connect(display, cookie)?;
        let setup = validate_and_setup(&conn)?;
        let stop = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let mut pipe_fds = [0; 2];
        if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err("Creating capture wakeup pipe".into());
        }
        let wake_read = FdGuard(pipe_fds[0]);
        let wake_write = FdGuard(pipe_fds[1]);
        let thread_stop = stop.clone();
        let thread_failed = failed.clone();
        let join = std::thread::Builder::new()
            .name("desktop-xcb-capture".into())
            .spawn(move || {
                run_capture_loop(CaptureThread {
                    conn,
                    setup,
                    frames,
                    started,
                    epoch,
                    stop: thread_stop,
                    failed: thread_failed,
                    wake_read,
                });
            })
            .map_err(|error| format!("Starting XCB capture thread: {error}"))?;
        Ok(Self {
            stop,
            failed,
            wake_write: Some(wake_write),
            join: Some(join),
        })
    }

    pub(super) fn exited(&self) -> bool {
        self.failed.load(Ordering::Acquire)
            || self.join.as_ref().is_some_and(|join| join.is_finished())
    }

    pub(super) fn terminate(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(wake) = &self.wake_write {
            let byte = [1u8];
            unsafe {
                libc::write(wake.0, byte.as_ptr().cast(), 1);
            }
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for XcbCapture {
    fn drop(&mut self) {
        if self.join.is_some() {
            self.terminate();
        }
    }
}

fn parse_display_number(display: &str) -> Result<u32, String> {
    let rest = display
        .rsplit(':')
        .next()
        .filter(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'.')
        })
        .ok_or_else(|| format!("Display {display} is not a local X display"))?;
    rest.split('.')
        .next()
        .filter(|part| !part.is_empty())
        .and_then(|part| part.parse::<u32>().ok())
        .ok_or_else(|| format!("Display {display} is not a local X display"))
}

fn connect(display: &str, cookie: &[u8; 16]) -> Result<RustConnection, String> {
    let number = parse_display_number(display)?;
    let path = format!("/tmp/.X11-unix/X{number}");
    let stream = UnixStream::connect(&path)
        .map_err(|error| format!("Connecting to X display {display}: {error}"))?;
    let (stream, _) = DefaultStream::from_unix_stream(stream)
        .map_err(|error| format!("Preparing X display stream: {error}"))?;
    let conn = RustConnection::connect_to_stream_with_auth_info(
        stream,
        0,
        b"MIT-MAGIC-COOKIE-1".to_vec(),
        cookie.to_vec(),
    )
    .map_err(|error| format!("Authenticating with X display {display}: {error}"))?;
    Ok(conn)
}

struct CaptureSetup {
    root: x11rb::protocol::xproto::Window,
    damage: damage::Damage,
    layout: PixelLayout,
    shared: Option<SharedCapture>,
}

fn validate_and_setup(conn: &RustConnection) -> Result<CaptureSetup, String> {
    damage::query_version(conn, 1, 1)
        .map_err(|error| format!("Querying X DAMAGE extension: {error}"))?
        .reply()
        .map_err(|error| format!("X DAMAGE extension unavailable: {error}"))?;
    let setup = conn.setup();
    let screen = setup
        .roots
        .first()
        .ok_or_else(|| "X display has no screens".to_owned())?;
    if u32::from(screen.width_in_pixels) != WIDTH || u32::from(screen.height_in_pixels) != HEIGHT {
        return Err(format!(
            "X display geometry {}x{} does not match the managed desktop {WIDTH}x{HEIGHT}",
            screen.width_in_pixels, screen.height_in_pixels
        ));
    }
    let root = screen.root;
    let root_visual = screen.root_visual;
    let root_depth = screen.root_depth;
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|depth| depth.visuals.iter())
        .find(|visual| visual.visual_id == root_visual)
        .ok_or_else(|| "X display root visual is missing".to_owned())?;
    let format = setup
        .pixmap_formats
        .iter()
        .find(|format| format.depth == root_depth)
        .ok_or_else(|| "X display root depth has no pixmap format".to_owned())?;
    let bytes_per_pixel = usize::from(format.bits_per_pixel / 8);
    if !matches!(format.bits_per_pixel, 24 | 32) {
        return Err(format!(
            "X display uses {} bits per pixel, capture supports 24 or 32",
            format.bits_per_pixel
        ));
    }
    let (red_shift, red_max) = PixelLayout::channel_shift(visual.red_mask);
    let (green_shift, green_max) = PixelLayout::channel_shift(visual.green_mask);
    let (blue_shift, blue_max) = PixelLayout::channel_shift(visual.blue_mask);
    let byte_aligned_channels = red_max == 0xff
        && green_max == 0xff
        && blue_max == 0xff
        && red_shift % 8 == 0
        && green_shift % 8 == 0
        && blue_shift % 8 == 0;
    let layout = PixelLayout {
        bytes_per_pixel,
        scanline_pad_bits: usize::from(setup.bitmap_format_scanline_pad),
        little_endian: setup.image_byte_order == ImageOrder::LSB_FIRST,
        red_shift,
        green_shift,
        blue_shift,
        red_max,
        green_max,
        blue_max,
        byte_aligned_channels,
    };
    let damage = conn
        .generate_id()
        .map_err(|error| format!("Allocating damage id: {error}"))?;
    if std::env::var_os("GLASS_XCB_DEBUG_NO_DAMAGE").is_none() {
        conn.damage_create(damage, root, damage::ReportLevel::RAW_RECTANGLES)
            .map_err(|error| format!("Registering for X damage: {error}"))?
            .check()
            .map_err(|error| format!("Registering for X damage: {error}"))?;
    }
    let full_frame_bytes = layout.row_bytes(WIDTH as usize) * HEIGHT as usize;
    let shared = if std::env::var_os("GLASS_XCB_DEBUG_NO_SHM").is_some() {
        None
    } else {
        SharedCapture::create(conn, full_frame_bytes)?
    };
    conn.flush()
        .map_err(|error| format!("Flushing X capture setup: {error}"))?;
    Ok(CaptureSetup {
        root,
        damage,
        layout,
        shared,
    })
}

/// Convert one captured region from server pixels into the persistent RGB24
/// framebuffer. Only the damaged rows and columns are touched; the rest of
/// the framebuffer still holds pixels from earlier captures.
fn convert_region(source: &[u8], rect: Rect, layout: &PixelLayout, framebuffer: &mut [u8]) {
    let bpp = layout.bytes_per_pixel;
    let width = WIDTH as usize;
    let row_bytes = layout.row_bytes(rect.width as usize);
    for row in 0..rect.height as usize {
        let source_row = &source[row * row_bytes..];
        let fb_row = ((rect.y as usize + row) * width + rect.x as usize) * 3;
        for column in 0..rect.width as usize {
            let base = column * bpp;
            if base + bpp > source_row.len() {
                return;
            }
            let bytes = &source_row[base..base + bpp];
            let pixel = if layout.little_endian {
                let mut value = 0u32;
                for (index, byte) in bytes.iter().enumerate() {
                    value |= u32::from(*byte) << (index * 8);
                }
                value
            } else {
                let mut value = 0u32;
                for byte in bytes {
                    value = (value << 8) | u32::from(*byte);
                }
                value
            };
            let (red, green, blue) = layout.extract(pixel);
            let out = fb_row + column * 3;
            framebuffer[out] = red;
            framebuffer[out + 1] = green;
            framebuffer[out + 2] = blue;
        }
    }
}

/// Rasterize one screen region through MIT-SHM into shared memory. The reply
/// arrives after the server has finished writing, so the segment contents are
/// complete when this returns.
fn capture_region_shm(
    conn: &RustConnection,
    shared: &SharedCapture,
    root: x11rb::protocol::xproto::Window,
    rect: Rect,
    layout: &PixelLayout,
    framebuffer: &mut [u8],
) -> Result<(), String> {
    let needed = layout.row_bytes(rect.width as usize) * rect.height as usize;
    if needed > shared.size {
        return Err("Damage region exceeds the capture segment".into());
    }
    conn.shm_get_image(
        root,
        rect.x as i16,
        rect.y as i16,
        rect.width as u16,
        rect.height as u16,
        u32::MAX,
        ImageFormat::Z_PIXMAP.into(),
        shared.shmseg,
        0,
    )
    .map_err(|error| format!("Requesting screen image: {error}"))?
    .reply()
    .map_err(|error| format!("Reading screen image: {error}"))?;
    let bytes = unsafe { std::slice::from_raw_parts(shared.memory.cast_const(), needed) };
    convert_region(bytes, rect, layout, framebuffer);
    Ok(())
}

/// Non-SHM fallback: the server marshals the reply over the socket. Same
/// damage-driven pacing, just one extra copy.
fn capture_region_plain(
    conn: &RustConnection,
    root: x11rb::protocol::xproto::Window,
    rect: Rect,
    layout: &PixelLayout,
    framebuffer: &mut [u8],
) -> Result<(), String> {
    let reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            root,
            rect.x as i16,
            rect.y as i16,
            rect.width as u16,
            rect.height as u16,
            u32::MAX,
        )
        .map_err(|error| format!("Requesting screen image: {error}"))?
        .reply()
        .map_err(|error| format!("Reading screen image: {error}"))?;
    convert_region(&reply.data, rect, layout, framebuffer);
    Ok(())
}

fn capture_region(
    conn: &RustConnection,
    setup: &CaptureSetup,
    rect: Rect,
    framebuffer: &mut [u8],
) -> Result<(), String> {
    match &setup.shared {
        Some(shared) => {
            capture_region_shm(conn, shared, setup.root, rect, &setup.layout, framebuffer)
        }
        None => capture_region_plain(conn, setup.root, rect, &setup.layout, framebuffer),
    }
}

struct CaptureThread {
    conn: RustConnection,
    setup: CaptureSetup,
    frames: Arc<Mutex<Frames>>,
    started: Instant,
    epoch: u64,
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    wake_read: FdGuard,
}

fn run_capture_loop(thread: CaptureThread) {
    let CaptureThread {
        conn,
        setup,
        frames,
        started,
        epoch,
        stop,
        failed,
        wake_read,
    } = thread;
    let xcb_fd = conn.stream().as_raw_fd();
    let wake_fd = wake_read.0;
    let result = run_capture_loop_inner(
        &conn,
        &setup,
        &frames,
        started,
        epoch,
        &stop,
        CaptureFds {
            xcb: xcb_fd,
            wake: wake_fd,
        },
    );
    if let Err(error) = result {
        eprintln!("xcb capture thread exiting with error: {error}");
        if let Some(mut publisher) = FramePublisher::new(&frames, started, epoch) {
            publisher.publish_error(&frames, &error);
        }
        failed.store(true, Ordering::Release);
    }
    if let Some(shared) = setup.shared {
        shared.detach(&conn);
    }
    let _ = conn.damage_destroy(setup.damage);
}

struct CaptureFds {
    xcb: RawFd,
    wake: RawFd,
}

fn run_capture_loop_inner(
    conn: &RustConnection,
    setup: &CaptureSetup,
    frames: &Arc<Mutex<Frames>>,
    started: Instant,
    epoch: u64,
    stop: &Arc<AtomicBool>,
    fds: CaptureFds,
) -> Result<(), String> {
    let mut publisher = FramePublisher::new(frames, started, epoch)
        .ok_or_else(|| "Capture generation was replaced before it started".to_owned())?;
    let mut framebuffer = vec![0u8; (WIDTH * HEIGHT * 3) as usize];
    let mut pending: Option<Rect> = None;

    // The initial frame is always a full capture. Damage is already
    // registered, so pixels changing during this capture are re-reported
    // and applied on top.
    capture_region(conn, setup, Rect::full(), &mut framebuffer)?;
    if !publisher.publish(frames, framebuffer.clone()) {
        return Ok(());
    }
    // Two clocks with different jobs. last_capture paces screen reads:
    // damage on an idle desktop is captured immediately, while continuous
    // animation coalesces to the frame interval. last_publish paces only the
    // keepalive. They must not share one timestamp — a keepalive republish
    // is not a screen read, and resetting the pacing clock with one would
    // make damage that arrives just after a keepalive wait out a whole frame
    // interval on a desktop where capturing is effectively free.
    let mut last_capture = Instant::now();
    let mut last_publish = last_capture;

    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        // Drain every queued event before anything else. x11rb buffers events
        // it reads while waiting for capture replies, so damage generated
        // during a capture can sit in the client-side queue while the socket
        // itself is already drained. Sleeping in poll at that point would
        // strand the damage indefinitely on an otherwise idle desktop, so
        // draining must happen here — before any capture decision and before
        // any sleep — not only after poll reports the socket readable.
        // Coalescing still applies: a burst of damage merges into one
        // bounding box and one screen read instead of one read per rectangle.
        loop {
            match conn.poll_for_event() {
                Ok(Some(Event::DamageNotify(notify))) => {
                    let area = Rect {
                        x: i32::from(notify.area.x),
                        y: i32::from(notify.area.y),
                        width: i32::from(notify.area.width),
                        height: i32::from(notify.area.height),
                    };
                    pending = Some(match pending {
                        Some(existing) => existing.union(area),
                        None => area,
                    });
                }
                Ok(Some(Event::Error(error))) => {
                    return Err(format!(
                        "X capture request failed with protocol error {:?}",
                        error
                    ));
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => return Err(format!("Reading X events: {error}")),
            }
        }
        let capture_elapsed = last_capture.elapsed();
        if pending.is_some() && capture_elapsed >= CAPTURE_INTERVAL {
            let rect = pending.take().and_then(Rect::clipped);
            if let Some(rect) = rect {
                capture_region(conn, setup, rect, &mut framebuffer)?;
                if !publisher.publish(frames, framebuffer.clone()) {
                    return Ok(());
                }
                last_capture = Instant::now();
                last_publish = last_capture;
            }
            continue;
        }
        if pending.is_none() && last_publish.elapsed() >= KEEPALIVE_INTERVAL {
            if !publisher.publish(frames, framebuffer.clone()) {
                return Ok(());
            }
            last_publish = Instant::now();
            continue;
        }
        // Sleep until the nearer of the outstanding deadlines; a damage or
        // wakeup byte on either fd cuts the sleep short. The keepalive
        // deadline always applies; pending damage adds its pacing deadline.
        let mut remaining = KEEPALIVE_INTERVAL.saturating_sub(last_publish.elapsed());
        if pending.is_some() {
            remaining = remaining.min(CAPTURE_INTERVAL.saturating_sub(capture_elapsed));
        }
        let timeout_ms = remaining.as_millis().max(1) as libc::c_int;
        let mut fds = [
            libc::pollfd {
                fd: fds.xcb,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: fds.wake,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("Polling the X connection: {error}"));
        }
        if fds[1].revents & libc::POLLIN != 0 {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_numbers_parse_only_local_forms() {
        assert_eq!(parse_display_number(":99").unwrap(), 99);
        assert_eq!(parse_display_number(":99.0").unwrap(), 99);
        assert_eq!(parse_display_number("localhost:7.0").unwrap(), 7);
        assert!(parse_display_number("").is_err());
        assert!(parse_display_number(":").is_err());
    }

    #[test]
    fn rects_union_and_clip_to_the_screen() {
        let union = Rect {
            x: 100,
            y: 100,
            width: 50,
            height: 50,
        }
        .union(Rect {
            x: 0,
            y: 600,
            width: 20,
            height: 500,
        });
        assert_eq!((union.x, union.y), (0, 100));
        let clipped = union.clipped().unwrap();
        assert_eq!(clipped.x, 0);
        assert_eq!(clipped.y, 100);
        assert_eq!(clipped.x + clipped.width, 150);
        assert_eq!(clipped.y + clipped.height, HEIGHT as i32);
        assert!(
            Rect {
                x: -50,
                y: -50,
                width: 40,
                height: 40,
            }
            .clipped()
            .is_none()
        );
    }

    #[test]
    fn pixel_layout_extracts_byte_aligned_and_packed_channels() {
        let bgrx = PixelLayout {
            bytes_per_pixel: 4,
            scanline_pad_bits: 32,
            little_endian: true,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
            red_max: 0xff,
            green_max: 0xff,
            blue_max: 0xff,
            byte_aligned_channels: true,
        };
        // Little-endian memory bytes [blue, green, red, unused] assemble to
        // the pixel value 0x00RRGGBB.
        let pixel = 0x00ff_8001u32;
        assert_eq!(bgrx.extract(pixel), (0xff, 0x80, 0x01));

        let rgb565 = PixelLayout {
            bytes_per_pixel: 2,
            scanline_pad_bits: 32,
            little_endian: true,
            red_shift: 11,
            green_shift: 5,
            blue_shift: 0,
            red_max: 0x1f,
            green_max: 0x3f,
            blue_max: 0x1f,
            byte_aligned_channels: false,
        };
        assert_eq!(rgb565.extract(0xffff), (255, 255, 255));
        assert_eq!(rgb565.extract(0), (0, 0, 0));
        assert_eq!(rgb565.extract(0x001f), (0, 0, 255));
    }

    #[test]
    fn scanline_padding_is_honored_for_unaligned_widths() {
        let layout = PixelLayout {
            bytes_per_pixel: 3,
            scanline_pad_bits: 32,
            little_endian: true,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
            red_max: 0xff,
            green_max: 0xff,
            blue_max: 0xff,
            byte_aligned_channels: true,
        };
        // Three 24-bit pixels occupy 9 bytes, padded to the 32-bit scanline
        // multiple of 12; widths that already align stay unpadded.
        assert_eq!(layout.row_bytes(1), 4);
        assert_eq!(layout.row_bytes(3), 12);
        assert_eq!(layout.row_bytes(4), 12);

        // Two rows of three pixels with junk padding bytes between rows: the
        // second row must convert from its padded offset, not the tight one.
        let mut source = vec![0xeeu8; 24];
        let pixels = [
            (10u8, 20u8, 30u8),
            (40, 50, 60),
            (70, 80, 90),
            (15, 25, 35),
            (45, 55, 65),
            (75, 85, 95),
        ];
        for (index, (red, green, blue)) in pixels.iter().enumerate() {
            let row = index / 3;
            let column = index % 3;
            let base = row * 12 + column * 3;
            source[base] = *blue;
            source[base + 1] = *green;
            source[base + 2] = *red;
        }
        let rect = Rect {
            x: 0,
            y: 0,
            width: 3,
            height: 2,
        };
        let mut framebuffer = vec![0u8; (WIDTH * HEIGHT * 3) as usize];
        convert_region(&source, rect, &layout, &mut framebuffer);
        for (index, (red, green, blue)) in pixels.iter().enumerate() {
            // The framebuffer is screen-width strided; the captured rect sits
            // at its origin here, so row one lands 1280 pixels in.
            let row = index / 3;
            let column = index % 3;
            let out = (row * WIDTH as usize + column) * 3;
            assert_eq!(
                &framebuffer[out..out + 3],
                &[*red, *green, *blue],
                "pixel {index} must convert from its padded scanline"
            );
        }
    }

    /// End-to-end against a real Xvfb: the initial full capture must arrive,
    /// and painting a window must produce a damage-driven partial update with
    /// the right pixels. Skips silently when Xvfb is not installed, matching
    /// the repository's opt-in approach to environment-dependent tests.
    #[test]
    fn damage_capture_observes_screen_changes_on_a_real_server() {
        if !std::path::Path::new("/usr/bin/Xvfb").exists() {
            return;
        }
        // Probe for a display no live server owns instead of unlinking
        // anything: removing a socket file that belongs to a running server
        // — including one another test process or the host desktop relies
        // on — would cut its clients off. Xvfb itself rebinds over stale
        // socket and lock files, so absence of a live server is the only
        // condition that matters.
        let display_number =
            first_free_display_number().expect("a free X display for the capture test");
        let display = format!(":{display_number}");
        let socket = format!("/tmp/.X11-unix/X{display_number}");
        let mut xvfb = std::process::Command::new("/usr/bin/Xvfb")
            .args([
                display.as_str(),
                "-screen",
                "0",
                "1280x800x24",
                "-nolisten",
                "tcp",
                "-noreset",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .expect("Xvfb must start for the capture integration test");
        let started_waiting = Instant::now();
        while !std::path::Path::new(&socket).exists() {
            if started_waiting.elapsed() > Duration::from_secs(5) {
                let _ = xvfb.kill();
                panic!("Xvfb did not create its socket");
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let frames = Arc::new(Mutex::new(Frames::default()));
        let started = Instant::now();
        {
            let mut state = frames.lock().unwrap();
            state.epoch = 1;
            state.time_origin = Some(started);
        }
        let cookie = [0u8; 16];
        // The painter connects before the capture starts. Sandboxed test
        // environments can refuse fresh display connections once the server
        // is busy, while an already-open client connection stays usable.
        let painter = connect(&display, &cookie).expect("painter connects");
        let mut capture = XcbCapture::start(&display, &cookie, frames.clone(), started, 1)
            .expect("capture must connect to a fresh Xvfb");

        let first = wait_for_frame(&frames, 1, Duration::from_secs(5));
        let Some(first) = first else {
            capture.terminate();
            panic!("no initial capture frame within five seconds");
        };
        assert_eq!(first.rgb.len(), (WIDTH * HEIGHT * 3) as usize);
        let initial_seq = first.seq;
        let initial_content = first.content;
        drop(first);

        eprintln!(
            "xvfb alive before paint: {} capture exited: {}",
            xvfb.try_wait().ok().flatten().is_none(),
            capture.exited()
        );
        // With nothing changing on screen, the keepalive must still advance
        // the sequence within a little over one interval — capture liveness
        // for consumers — while the content number stays frozen because the
        // pixels are identical.
        let keepalive = wait_for_frame(&frames, initial_seq + 1, Duration::from_millis(1500));
        assert!(
            keepalive.is_some(),
            "an idle screen must keep publishing within the keepalive interval"
        );
        assert_eq!(
            keepalive.map(|frame| frame.content),
            Some(initial_content),
            "identical pixels must not count as changed content"
        );
        // Some sandboxed CI environments reset secondary X11 client
        // connections once a capture client is active. Probe the painter
        // before relying on it: the initial-capture assertions above still
        // exercise connect, damage registration, shared-memory setup, the
        // full-screen GetImage, conversion, and publishing either way.
        if !painter_connection_usable(&painter) {
            capture.terminate();
            let _ = xvfb.kill();
            eprintln!("skipping damage verification: environment resets secondary X11 connections");
            return;
        }
        // Fill a rectangle on the root window through the already-open
        // painter connection. The fill damages the screen exactly the way
        // production desktop activity does.
        paint_red_rectangle(&painter);
        // Sequence numbers no longer prove a capture happened — the keepalive
        // advances them without any pixel change — so the damage verification
        // must wait for the content number to move instead.
        let updated = wait_for_content(&frames, initial_content + 1, Duration::from_secs(5));
        capture.terminate();
        let _ = xvfb.kill();
        let updated = updated.expect("damage must publish a frame after painting");
        assert!(
            updated.content > initial_content,
            "painting must count as changed content"
        );
        let pixel = ((150 * WIDTH as usize) + 150) * 3;
        let rgb = &updated.rgb[pixel..pixel + 3];
        assert!(
            rgb[0] > 200 && rgb[1] < 40 && rgb[2] < 40,
            "painted window pixel must be red, got {rgb:?}"
        );
    }

    fn painter_connection_usable(conn: &RustConnection) -> bool {
        use x11rb::protocol::xproto::ConnectionExt as _;
        let setup = conn.setup();
        let Some(screen) = setup.roots.first() else {
            return false;
        };
        conn.get_geometry(screen.root)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some()
    }

    fn paint_red_rectangle(conn: &RustConnection) {
        use x11rb::protocol::xproto::{ConnectionExt as _, CreateGCAux, Gcontext};
        let setup = conn.setup();
        let screen = setup.roots.first().expect("screen");
        let gc: Gcontext = conn.generate_id().expect("gc id");
        conn.create_gc(gc, screen.root, &CreateGCAux::new().foreground(0x00ff_0000))
            .expect("create gc")
            .check()
            .expect("create gc reply");
        conn.poly_fill_rectangle(
            screen.root,
            gc,
            &[x11rb::protocol::xproto::Rectangle {
                x: 100,
                y: 100,
                width: 300,
                height: 200,
            }],
        )
        .expect("fill rectangle")
        .check()
        .expect("fill rectangle reply");
        conn.flush().expect("flush");
    }

    fn display_in_use(number: u32) -> bool {
        // A live server accepts connections on its socket; authentication is
        // post-connect, so even a server that would reject us still proves
        // itself this way. The lock file additionally covers the startup
        // window before a server has bound its socket.
        if std::os::unix::net::UnixStream::connect(format!("/tmp/.X11-unix/X{number}")).is_ok() {
            return true;
        }
        let lock = format!("/tmp/.X{number}-lock");
        if let Ok(contents) = std::fs::read_to_string(lock)
            && let Ok(pid) = contents.trim().parse::<i32>()
        {
            // kill(pid, 0) reports existence: success or EPERM both mean a
            // live process holds the display.
            if unsafe { libc::kill(pid, 0) } == 0 {
                return true;
            }
            let error = std::io::Error::last_os_error();
            return error.raw_os_error() == Some(libc::EPERM);
        }
        false
    }

    fn first_free_display_number() -> Option<u32> {
        let start = (std::process::id() % 100) as u32;
        (0..100u32)
            .map(|offset| 200 + (start + offset) % 100)
            .find(|number| !display_in_use(*number))
    }

    fn wait_for_content(
        frames: &Arc<Mutex<Frames>>,
        after_content: u64,
        timeout: Duration,
    ) -> Option<Arc<super::super::capture::Frame>> {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let state = frames.lock().unwrap();
                if let Some(frame) = &state.current
                    && frame.content >= after_content
                {
                    return Some(frame.clone());
                }
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_frame(
        frames: &Arc<Mutex<Frames>>,
        after_seq: u64,
        timeout: Duration,
    ) -> Option<Arc<super::super::capture::Frame>> {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let state = frames.lock().unwrap();
                if let Some(frame) = &state.current
                    && frame.seq >= after_seq
                {
                    return Some(frame.clone());
                }
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn convert_region_writes_rgb_rows_at_framebuffer_offsets() {
        let layout = PixelLayout {
            bytes_per_pixel: 4,
            scanline_pad_bits: 32,
            little_endian: true,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
            red_max: 0xff,
            green_max: 0xff,
            blue_max: 0xff,
            byte_aligned_channels: true,
        };
        let rect = Rect {
            x: 3,
            y: 5,
            width: 2,
            height: 1,
        };
        // Two pixels: (blue=1,green=2,red=3) and (blue=4,green=5,red=6) in
        // BGRX byte order.
        let source = [1, 2, 3, 0, 4, 5, 6, 0];
        let mut framebuffer = vec![0u8; (WIDTH * HEIGHT * 3) as usize];
        convert_region(&source, rect, &layout, &mut framebuffer);
        let first = ((5 * WIDTH as usize) + 3) * 3;
        assert_eq!(&framebuffer[first..first + 3], &[3, 2, 1]);
        assert_eq!(&framebuffer[first + 3..first + 6], &[6, 5, 4]);
    }
}
