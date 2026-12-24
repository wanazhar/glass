//! Self-hosted HTTP surface for the Glass marble product.
//!
//! Bound to loopback by default; a Tailscale address needs an explicit host and
//! an access token. The surface is intentionally small: state, a turn intake,
//! cancellation, approvals, and one server-sent event stream.

use base64::Engine as _;

use crate::Approval;
use crate::cli::{CliCreateRequest, CliError, CliManager};
use crate::control::{ControlProfile, QueuedTurn};
use crate::conversation::{ApprovalInbox, SteerRequest};
use crate::crates::CrateMap;
use crate::desktop::DesktopProxy;
use crate::desktop_webrtc::DesktopWebRtcHub;
use crate::events::{EventBus, TurnEvent};
use crate::memory::{self, MemoryCommand};
use crate::notify::{self, ApnsSettings, Notification};
use crate::prism::{DispatchRefusal, PrismMarble, PrismPool};
use crate::state::{PendingApproval, ProductState, TaskRecord};
use crate::store::StateStore;
use crate::terminal::{
    TerminalClientMessage, TerminalError, TerminalManager, TerminalSpawn, TerminalStreamEvent,
    TerminalSubscription, WebSocketCodec, WebSocketMessageAssembler, parse_terminal_client_message,
    websocket_accept_key, websocket_close_payload, websocket_frame_bytes, write_websocket_frame,
};
use crate::voice;
use crate::worker::{CancelRegistry, SteerSink, TurnCommand, TurnRequest, TurnSender, now_millis};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{BufRead, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::time::{Duration, Instant};

mod accounts;
mod councils;
mod tasks;

pub const STATIC_HTML: &str = include_str!("static/index.html");
const STATIC_CSS: &str = include_str!("static/app.css");
const STATIC_JS: &str = include_str!("static/app.js");
const STATIC_LOGIC: &str = include_str!("static/logic.js");
/// Largest accepted JSON request body.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// Largest accepted attachment upload body (16 MiB raw file base64-encoded + JSON).
pub const MAX_ATTACHMENT_BODY_BYTES: usize = 24 * 1024 * 1024;
/// Largest accepted request head.
const MAX_HEAD_BYTES: usize = 16 * 1024;
const SESSION_COOKIE: &str = "marble_token";
/// How long a turn request waits for the worker before it is answered as queued.
const ADMISSION_WAIT: Duration = Duration::from_secs(2);
const STREAM_KEEPALIVE: Duration = Duration::from_secs(15);
/// Socket threads one instance runs at once. Beyond this a connection is told
/// the host is busy instead of growing an unbounded thread per client.
const MAX_CONNECTIONS: usize = 64;
/// Requests one keep-alive connection may serve before it is closed.
const MAX_REQUESTS_PER_CONNECTION: usize = 32;
/// Failed logins from one address inside the window before it is throttled.
const LOGIN_FAILURE_LIMIT: u32 = 5;
const LOGIN_WINDOW: Duration = Duration::from_secs(300);
const LOGIN_BLOCK: Duration = Duration::from_secs(60);

/// One HTTP response returned by the router.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: String,
    pub raw_body: Option<Vec<u8>>,
    pub headers: Vec<(String, String)>,
    pub desktop_stream: Option<Arc<DesktopProxy>>,
}

impl PartialEq for Response {
    fn eq(&self, other: &Self) -> bool {
        self.status == other.status
            && self.body == other.body
            && self.raw_body == other.raw_body
            && self.headers == other.headers
    }
}

impl Eq for Response {}

fn confidential_response(mut response: Response) -> Response {
    response.headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("cache-control") && !name.eq_ignore_ascii_case("referrer-policy")
    });
    response
        .headers
        .push(("Cache-Control".into(), "no-store".into()));
    response
        .headers
        .push(("Referrer-Policy".into(), "no-referrer".into()));
    response
}

impl Response {
    pub fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            body: value.to_string(),
            raw_body: None,
            desktop_stream: None,
            headers: vec![(
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            )],
        }
    }

    pub fn html(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            body: body.into(),
            raw_body: None,
            desktop_stream: None,
            headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
        }
    }

    pub fn bytes(status: u16, content_type: &str, bytes: Vec<u8>) -> Self {
        Self {
            status,
            body: String::new(),
            raw_body: Some(bytes),
            desktop_stream: None,
            headers: vec![
                ("Content-Type".into(), content_type.into()),
                ("Cache-Control".into(), "private, max-age=3600".into()),
            ],
        }
    }

    pub fn error(status: u16, code: &str) -> Self {
        Self::json(status, json!({"error": code}))
    }

    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn desktop_stream(desktop: Arc<DesktopProxy>) -> Self {
        Self {
            status: 200,
            body: String::new(),
            raw_body: None,
            headers: vec![
                (
                    "Content-Type".into(),
                    "multipart/x-mixed-replace; boundary=glassframe".into(),
                ),
                ("Cache-Control".into(), "no-store".into()),
            ],
            desktop_stream: Some(desktop),
        }
    }

    /// A validated cache hit: no body, and the tag the client already has.
    pub fn not_modified(etag: &str) -> Self {
        Self {
            status: 304,
            body: String::new(),
            raw_body: None,
            desktop_stream: None,
            headers: vec![
                ("ETag".into(), etag.to_string()),
                ("Cache-Control".into(), "no-cache".into()),
            ],
        }
    }

    pub fn into_parts(self) -> (u16, String) {
        (self.status, self.body)
    }

    pub fn reason(&self) -> &'static str {
        match self.status {
            101 => "Switching Protocols",
            200 => "OK",
            201 => "Created",
            202 => "Accepted",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            304 => "Not Modified",
            409 => "Conflict",
            413 => "Payload Too Large",
            421 => "Misdirected Request",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            _ => "OK",
        }
    }
}

fn is_loopback_peer(peer: &str) -> bool {
    match peer.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(address)) => address.is_loopback(),
        Ok(std::net::IpAddr::V6(address)) => {
            address.is_loopback()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| mapped.is_loopback())
        }
        Err(_) => false,
    }
}

/// Parsed request line plus headers, without a body.
#[derive(Debug, Clone)]
pub struct RequestHead {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
}

impl RequestHead {
    pub fn new(method: &str, target: &str) -> Self {
        Self {
            method: method.to_string(),
            target: target.to_string(),
            headers: Vec::new(),
        }
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Request path without the query string.
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or(&self.target)
    }

    /// Minimal query parameter extraction (`+` and percent escapes decoded).
    pub fn query_param(&self, name: &str) -> Option<String> {
        let query = self.target.split_once('?')?.1;
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if key == name {
                return Some(decode_query(value));
            }
        }
        None
    }

    fn cookie(&self, name: &str) -> Option<&str> {
        self.header("cookie")?
            .split(';')
            .filter_map(|pair| pair.trim().split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.trim())
    }
}

/// Environment variable holding extra comma- or whitespace-separated public
/// host authorities that may serve this instance.
pub const ALLOWED_HOSTS_ENV: &str = "GLASS_MARBLE_ALLOWED_HOSTS";

/// Validate operator-supplied `--allowed-host` entries before startup. Error
/// text deliberately does not echo the entry: authority configuration is not a
/// secret, but a mistaken `user:password@host` value must never reach a log.
pub fn validate_allowed_host_entries(entries: &[String]) -> Result<(), String> {
    for (index, entry) in entries.iter().enumerate() {
        if parse_trusted_host(entry).is_none() {
            return Err(format!(
                "invalid allowed-host entry {}: use host, host:port, [ipv6], or [ipv6]:port",
                index + 1
            ));
        }
    }
    Ok(())
}

/// One normalized host identity. IP literals are compared in canonical form;
/// DNS names are case-insensitive exact matches.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HostKey {
    Name(String),
    Ip(IpAddr),
}

impl HostKey {
    fn is_loopback(&self) -> bool {
        match self {
            Self::Name(name) => name == "localhost",
            Self::Ip(IpAddr::V4(address)) => address.is_loopback(),
            Self::Ip(IpAddr::V6(address)) => {
                address.is_loopback()
                    || address
                        .to_ipv4_mapped()
                        .is_some_and(|mapped| mapped.is_loopback())
            }
        }
    }
}

/// An explicitly trusted public identity. A missing port means the listening
/// port and the default ingress ports are accepted for that exact host; an
/// explicit port is exact.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TrustedHost {
    host: HostKey,
    port: Option<u16>,
}

/// Parse one authority without userinfo, path, query, fragment, whitespace, or
/// a bare IPv6 literal. DNS names are normalized to lowercase and one root
/// trailing dot is ignored.
fn parse_host_authority(value: &str) -> Option<(HostKey, Option<u16>)> {
    let value = value.trim();
    if value.is_empty()
        || value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return None;
    }
    if let Some(rest) = value.strip_prefix('[') {
        let close = rest.find(']')?;
        let ip = rest[..close].parse::<IpAddr>().ok()?;
        let port = parse_authority_port(&rest[close + 1..])?;
        return Some((HostKey::Ip(ip), port));
    }
    if value.contains('[') || value.contains(']') || value.matches(':').count() > 1 {
        return None;
    }
    let (host, port) = match value.split_once(':') {
        Some((host, port)) => {
            if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            (host, Some(port.parse::<u16>().ok()?))
        }
        None => (value, None),
    };
    if host.is_empty()
        || host
            .chars()
            .any(|character| matches!(character, '/' | '\\' | '@' | '?' | '#'))
    {
        return None;
    }
    if host == "*" {
        return None;
    }
    let key = if let Ok(ip) = host.parse::<IpAddr>() {
        HostKey::Ip(ip)
    } else {
        // A root trailing dot belongs to the DNS-name form, not to an IP
        // literal: numeric spellings must not become alternate loopback
        // identities merely because a resolver may treat them as shorthand.
        let host = host.strip_suffix('.').unwrap_or(host);
        if !valid_dns_name(host) {
            return None;
        }
        HostKey::Name(host.to_ascii_lowercase())
    };
    Some((key, port))
}

/// Conservative DNS-name syntax for Host and Origin authorities. International
/// names are accepted in their ASCII punycode form, which is the form browsers
/// serialize into these headers.
fn valid_dns_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 253 || !name.is_ascii() {
        return false;
    }
    name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
    })
}

fn parse_authority_port(value: &str) -> Option<Option<u16>> {
    if value.is_empty() {
        return Some(None);
    }
    let port = value.strip_prefix(':')?;
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().map(Some)
}

/// Parse one operator-configured public host. `http://` and `https://` are
/// accepted for convenience, but paths and credentials are not.
fn parse_trusted_host(value: &str) -> Option<TrustedHost> {
    let mut authority = value.trim();
    if let Some((scheme, rest)) = authority.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        authority = rest;
    }
    if authority.is_empty()
        || authority
            .chars()
            .any(|character| matches!(character, '/' | '\\' | '@' | '?' | '#'))
    {
        return None;
    }
    let (host, port) = parse_host_authority(authority)?;
    Some(TrustedHost { host, port })
}

/// The authorities this listener deliberately serves. Loopback identities are
/// implicit and port-strict; public names and addresses must be discovered or
/// configured explicitly so a rebinding domain cannot simply choose them.
#[derive(Debug, Clone)]
struct HostAllowlist {
    listener_ip: IpAddr,
    listener_port: u16,
    trusted: Vec<TrustedHost>,
}

impl HostAllowlist {
    fn for_listener(address: SocketAddr) -> Self {
        let mut allowlist = Self {
            listener_ip: address.ip(),
            listener_port: address.port(),
            trusted: Vec::new(),
        };
        if let Ok(configured) = std::env::var(ALLOWED_HOSTS_ENV) {
            for entry in configured
                .split(|character: char| character == ',' || character.is_whitespace())
                .filter(|entry| !entry.is_empty())
            {
                match parse_trusted_host(entry) {
                    Some(host) => allowlist.add_trusted(host),
                    None => {
                        tracing::warn!("ignoring an invalid entry in GLASS_MARBLE_ALLOWED_HOSTS")
                    }
                }
            }
        }
        for host in tailscale_trusted_hosts() {
            allowlist.add_trusted(host.clone());
        }
        allowlist
    }

    fn add_trusted(&mut self, host: TrustedHost) {
        if !self.trusted.contains(&host) {
            self.trusted.push(host);
        }
    }

    fn extend_configured(&mut self, entries: &[String]) {
        for entry in entries {
            if let Some(host) = parse_trusted_host(entry) {
                self.add_trusted(host);
            }
        }
    }

    /// The single syntactically valid Host authority on a request.
    fn request_host(&self, head: &RequestHead) -> Option<(HostKey, Option<u16>)> {
        let mut values = head
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("host"));
        let (_, authority) = values.next()?;
        if values.next().is_some() {
            return None;
        }
        parse_host_authority(authority)
    }

    /// HTTP/1.1 requires exactly one Host field, and it must name an authority
    /// this listener intentionally serves.
    fn request_host_allowed(&self, head: &RequestHead) -> bool {
        let Some((host, port)) = self.request_host(head) else {
            return false;
        };
        self.host_allowed(&host, port)
    }

    fn host_allowed(&self, host: &HostKey, port: Option<u16>) -> bool {
        if host.is_loopback() {
            return self.strict_listener_port(port);
        }
        if !self.listener_ip.is_unspecified()
            && matches!(host, HostKey::Ip(ip) if *ip == self.listener_ip)
            && self.strict_listener_port(port)
        {
            return true;
        }
        self.trusted
            .iter()
            .any(|trusted| trusted.host == *host && self.trusted_host_port_matches(trusted, port))
    }

    fn strict_listener_port(&self, port: Option<u16>) -> bool {
        match port {
            Some(port) => port == self.listener_port,
            // A missing port means the scheme default. This port serves plain
            // HTTP and HTTPS together, so either default is meaningful only
            // when the listener itself is on a default port.
            None => self.listener_port == 80 || self.listener_port == 443,
        }
    }

    fn trusted_host_port_matches(&self, trusted: &TrustedHost, port: Option<u16>) -> bool {
        match trusted.port {
            Some(expected) => match port {
                Some(actual) => actual == expected,
                None => expected == 80 || expected == 443,
            },
            None => {
                port.is_none() || port == Some(self.listener_port) || matches!(port, Some(80 | 443))
            }
        }
    }

    fn origin_allowed(&self, origin: &str, tls: bool) -> bool {
        let Some((secure, host, port)) = parse_origin(origin) else {
            return false;
        };
        let trusted_public = self.trusted.iter().any(|trusted| {
            trusted.host == host && self.trusted_origin_port_matches(trusted, port, secure)
        });
        if !self.origin_host_allowed(&host, port, trusted_public) {
            return false;
        }
        // Reverse-proxy ingress normally terminates TLS in front of the
        // loopback listener, so a trusted public identity on a loopback server
        // cannot infer the browser scheme from this hop. Loopback and every
        // directly bound identity are stricter: there the scheme is part of
        // the origin and must match this transport exactly.
        let possibly_proxied =
            trusted_public && self.listener_ip.is_loopback() && !host.is_loopback();
        possibly_proxied || secure == tls
    }

    fn origin_host_allowed(&self, host: &HostKey, port: u16, trusted_public: bool) -> bool {
        if host.is_loopback() {
            return port == self.listener_port;
        }
        if !self.listener_ip.is_unspecified()
            && matches!(host, HostKey::Ip(ip) if *ip == self.listener_ip)
            && port == self.listener_port
        {
            return true;
        }
        trusted_public
    }

    fn trusted_origin_port_matches(&self, trusted: &TrustedHost, port: u16, secure: bool) -> bool {
        match trusted.port {
            Some(expected) => port == expected,
            None => port == self.listener_port || port == if secure { 443 } else { 80 },
        }
    }
}

/// Parse the exact serialized origin browsers send: scheme, authority, and no
/// path. Default ports are made explicit here.
fn parse_origin(origin: &str) -> Option<(bool, HostKey, u16)> {
    if origin.is_empty()
        || origin
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return None;
    }
    let (scheme, authority) = origin.split_once("://")?;
    let secure = if scheme.eq_ignore_ascii_case("http") {
        false
    } else if scheme.eq_ignore_ascii_case("https") {
        true
    } else {
        return None;
    };
    if authority.is_empty()
        || authority.contains('/')
        || authority
            .chars()
            .any(|character| matches!(character, '\\' | '@' | '?' | '#'))
    {
        return None;
    }
    let (host, explicit_port) = parse_host_authority(authority)?;
    let port = explicit_port.unwrap_or(if secure { 443 } else { 80 });
    Some((secure, host, port))
}

fn tailscale_trusted_hosts() -> &'static [TrustedHost] {
    static HOSTS: OnceLock<Vec<TrustedHost>> = OnceLock::new();
    HOSTS.get_or_init(|| {
        let mut hosts = Vec::new();
        if let Some(name) = crate::tls::tailscale_dns_name()
            && let Some(host) = parse_trusted_host(&name)
        {
            hosts.push(host);
        }
        if let Some(ip) = crate::tls::tailscale_ipv4()
            && let Some(host) = parse_trusted_host(&ip)
        {
            hosts.push(host);
        }
        hosts
    })
}

fn exactly_one_header<'a>(head: &'a RequestHead, name: &str) -> Result<Option<&'a str>, ()> {
    let mut values = head
        .headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name));
    let Some((_, value)) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    Ok(Some(value))
}

fn is_mutating_method(method: &str) -> bool {
    !matches!(method, "GET" | "HEAD" | "OPTIONS")
}

/// Percent-decoding for a path segment: no `+` handling, which is a query-only
/// form convention. Approval request ids carry `:` and clients send it escaped.
fn decode_path_segment(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16)
        {
            decoded.push(byte);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn decode_query(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => decoded.push(b' '),
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or_default();
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        decoded.push(byte);
                        index += 2;
                    }
                    Err(_) => decoded.push(b'%'),
                }
            }
            byte => decoded.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&decoded).to_string()
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let mut difference = left.len() ^ right.len();
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        difference |= usize::from(a ^ b);
    }
    difference == 0
}

/// Who may call the product API.
#[derive(Debug, Clone, Default)]
pub struct AccessPolicy {
    token: Option<String>,
}

impl AccessPolicy {
    /// `None` allows loopback-only deployments without a token.
    pub fn new(token: Option<String>) -> Self {
        Self {
            token: token.filter(|token| !token.is_empty()),
        }
    }

    pub fn requires_token(&self) -> bool {
        self.token.is_some()
    }

    /// The configured token, for the tls-proof HMAC; never logged or served raw.
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    fn matches(&self, candidate: &str) -> bool {
        self.token
            .as_deref()
            .map(|token| constant_time_eq(token, candidate))
            .unwrap_or(false)
    }

    /// Whether the request carries the configured token through a non-cookie
    /// credential channel. Cookie authentication is ambient browser authority;
    /// bearer and explicit-header credentials are not.
    fn non_cookie_token_authorized(&self, head: &RequestHead) -> bool {
        let Some(token) = self.token.as_deref() else {
            return false;
        };
        if head
            .header("authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(|candidate| constant_time_eq(token, candidate.trim()))
            .unwrap_or(false)
        {
            return true;
        }
        head.header("x-marble-token")
            .map(|candidate| constant_time_eq(token, candidate.trim()))
            .unwrap_or(false)
    }

    /// Cookie first so server-sent events work without custom headers, then the
    /// bearer and explicit header forms for scripts.
    pub fn authorize(&self, head: &RequestHead) -> bool {
        let Some(token) = self.token.as_deref() else {
            return true;
        };
        if head
            .cookie(SESSION_COOKIE)
            .map(|candidate| constant_time_eq(token, candidate))
            .unwrap_or(false)
        {
            return true;
        }
        self.non_cookie_token_authorized(head)
    }

    /// Validate a token submitted to the login route.
    pub fn accepts_token(&self, candidate: &str) -> bool {
        self.matches(candidate)
    }
}

/// Which credential channel a request carried. The log records the channel,
/// never the credential.
fn auth_kind(head: &RequestHead) -> &'static str {
    if head.header("authorization").is_some() {
        "bearer"
    } else if head.header("x-marble-token").is_some() {
        "x-marble-token"
    } else if head.cookie(SESSION_COOKIE).is_some() {
        "cookie"
    } else {
        "none"
    }
}

/// One request/response line for the service log. The path is logged without
/// its query string because query parameters may carry sensitive values, and
/// the user agent is the only header value that may appear here.
struct RequestLog<'a> {
    peer: &'a str,
    method: &'a str,
    path: &'a str,
    status: u16,
    auth: &'a str,
    tls: bool,
    authorized: bool,
    head_bytes: usize,
    content_length: usize,
    user_agent: &'a str,
    elapsed: Duration,
}

fn request_log_path(path: &str) -> &str {
    if path.starts_with("/api/trigger-events/") {
        "/api/trigger-events/<redacted>"
    } else if path.starts_with("/api/pages/shared/") {
        "/api/pages/shared/<redacted>"
    } else {
        path
    }
}

impl RequestLog<'_> {
    fn line(&self) -> String {
        let agent: String = self.user_agent.chars().take(60).collect();
        format!(
            "request peer={} method={} path={} status={} auth={} tls={} authorized={} \
             head={}B body={}B ua=\"{}\" ms={}",
            self.peer,
            printable(self.method),
            printable(self.path),
            self.status,
            self.auth,
            if self.tls { "yes" } else { "no" },
            if self.authorized { "yes" } else { "no" },
            self.head_bytes,
            self.content_length,
            agent,
            self.elapsed.as_millis()
        )
    }
}

/// Construction inputs for a served marble product.
pub struct MarbleServerParts {
    pub listener: TcpListener,
    pub state: Arc<Mutex<ProductState>>,
    pub store: Option<Arc<StateStore>>,
    pub approvals: ApprovalInbox,
    pub events: EventBus,
    /// Two-lane turn queue: typed messages first, then routine firings.
    pub turn_tx: TurnSender,
    /// Corrections for a turn that is already running.
    pub steer_tx: mpsc::Sender<SteerRequest>,
    pub policy: AccessPolicy,
    /// Turns the worker is running, so one stop can cancel them all.
    pub cancels: CancelRegistry,
}

/// Login attempts per caller, so a token cannot be guessed at wire speed.
#[derive(Debug, Default)]
pub struct LoginThrottle {
    attempts: Mutex<HashMap<String, Attempt>>,
}

#[derive(Debug, Clone, Copy)]
struct Attempt {
    failures: u32,
    window_start: u64,
    blocked_until: u64,
}

impl LoginThrottle {
    /// Seconds the caller must wait, when it is currently throttled.
    fn blocked(&self, peer: &str, now: u64) -> Option<u64> {
        let attempts = self
            .attempts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let attempt = attempts.get(peer)?;
        (attempt.blocked_until > now).then(|| (attempt.blocked_until - now).div_ceil(1000))
    }

    fn record_failure(&self, peer: &str, now: u64) {
        let mut attempts = self
            .attempts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if attempts.len() > 1_024 {
            attempts.clear();
        }
        let attempt = attempts.entry(peer.to_string()).or_insert(Attempt {
            failures: 0,
            window_start: now,
            blocked_until: 0,
        });
        if now.saturating_sub(attempt.window_start) > LOGIN_WINDOW.as_millis() as u64 {
            attempt.failures = 0;
            attempt.window_start = now;
        }
        attempt.failures = attempt.failures.saturating_add(1);
        if attempt.failures >= LOGIN_FAILURE_LIMIT {
            attempt.failures = 0;
            attempt.window_start = now;
            attempt.blocked_until = now + LOGIN_BLOCK.as_millis() as u64;
            tracing::warn!(peer, "too many failed logins; throttling this caller");
        }
    }

    fn record_success(&self, peer: &str) {
        self.attempts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(peer);
    }
}

struct ActiveMediaUpload {
    active: Arc<AtomicUsize>,
}

impl Drop for ActiveMediaUpload {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

struct ChannelSendPermit<'a> {
    sends: &'a Mutex<BTreeSet<String>>,
    id: String,
}

impl Drop for ChannelSendPermit<'_> {
    fn drop(&mut self) {
        self.sends
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.id);
    }
}

struct OwnerCorrectionCapture {
    fact: crate::memory::MemoryFact,
    document: Value,
    conversation_id: String,
    created: bool,
}

/// Local server owning product state, events, and explicit host decisions.
pub struct MarbleServer {
    client_send_lock: Mutex<()>,
    channel_sends: Mutex<BTreeSet<String>>,
    media_uploads_active: Arc<AtomicUsize>,
    listener: TcpListener,
    host_allowlist: HostAllowlist,
    state: Arc<Mutex<ProductState>>,
    state_cache: Arc<RwLock<(u64, Arc<ProductState>)>>,
    store: Option<Arc<StateStore>>,
    approvals: ApprovalInbox,
    events: EventBus,
    turn_tx: TurnSender,
    /// Corrections routed to the engine lane that owns each conversation.
    steer: SteerSink,
    policy: AccessPolicy,
    cancels: CancelRegistry,
    stopped_resume: Mutex<()>,
    login: LoginThrottle,
    /// The Prism roster and its engines, when the host serves one.
    prism: Option<Arc<PrismPool>>,
    browser: Option<Arc<crate::browser::BrowserPool>>,
    desktop: Option<Arc<DesktopProxy>>,
    desktop_webrtc: DesktopWebRtcHub,
    desktop_control_published: Mutex<Option<Value>>,
    terminals: TerminalManager,
    cli: CliManager,
    /// The workspace crate map, when the host was started inside one.
    crates: Option<CrateMap>,
    /// The Core binary, for requests that need no open conversation.
    core_binary: Option<std::path::PathBuf>,
    /// The TLS identity, when the operator serves https on the same port.
    tls: Option<Arc<crate::tls::TlsIdentity>>,
}

/// Which conversation one owner-typed message belongs to, for the correction
/// and affect passes that both key off it. Mirrors the admission routing:
/// Everyone posts live in the shared conversation, explicit ids win, then the
/// thread, then the addressed marble's own conversation.
fn resolve_owner_conversation(
    server: &MarbleServer,
    path: &str,
    parsed: &Value,
    explicit_marble: Option<&str>,
) -> String {
    if path == "/api/everyone" {
        return crate::everyone::EVERYONE_CONVERSATION.to_string();
    }
    if let Some(conversation) = parsed
        .get("conversationId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        return conversation.to_string();
    }
    let state = server.lock_state();
    if let Some(thread) = parsed
        .get("thread_id")
        .or_else(|| parsed.get("threadId"))
        .and_then(Value::as_str)
        .and_then(|id| state.threads.iter().find(|thread| thread.id == id))
    {
        return thread.conversation_id.clone();
    }
    explicit_marble
        .and_then(|marble| {
            state
                .prism
                .get(marble)
                .map(|marble| marble.conversation_id.clone())
        })
        .filter(|id| !id.is_empty())
        .unwrap_or_default()
}

fn split_bytes<'a>(input: &'a [u8], needle: &[u8]) -> Vec<&'a [u8]> {
    let mut parts = Vec::new();
    let mut start = 0;
    while start + needle.len() <= input.len() {
        let Some(offset) = input[start..]
            .windows(needle.len())
            .position(|window| window == needle)
        else {
            break;
        };
        let end = start + offset;
        parts.push(&input[start..end]);
        start = end + needle.len();
    }
    parts.push(&input[start..]);
    parts
}

fn multipart_field<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    for part in headers.split(';').skip(1) {
        let Some((key, value)) = part.trim().split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case(name) {
            return Some(value.trim().trim_matches('"'));
        }
    }
    None
}

fn parse_multipart_skill_file(
    head: &RequestHead,
    raw: &[u8],
) -> Result<(String, Vec<u8>, bool), Response> {
    let content_type = head.header("content-type").unwrap_or_default();
    let Some(boundary) = content_type.split(';').skip(1).find_map(|part| {
        part.trim()
            .strip_prefix("boundary=")
            .map(|boundary| boundary.trim_matches('"').to_string())
    }) else {
        return Err(Response::error(400, "invalid_multipart"));
    };
    if boundary.is_empty() || boundary.len() > 128 {
        return Err(Response::error(400, "invalid_multipart"));
    }
    let delimiter = format!("--{boundary}").into_bytes();
    let mut path: Option<String> = None;
    let mut filename: Option<String> = None;
    let mut bytes: Option<Vec<u8>> = None;
    let mut executable = false;
    for part in split_bytes(raw, &delimiter) {
        let part = if part.starts_with(b"\r\n") {
            &part[2..]
        } else {
            part
        };
        if part.starts_with(b"--") || part.len() < 8 {
            continue;
        }
        let Some(header_end) = part.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8_lossy(&part[..header_end]).to_string();
        let mut content = &part[header_end + 4..];
        if content.ends_with(b"\r\n") {
            content = &content[..content.len() - 2];
        }
        let disposition = headers
            .lines()
            .find(|line| {
                line.to_ascii_lowercase()
                    .starts_with("content-disposition:")
            })
            .unwrap_or_default();
        let name = multipart_field(disposition, "name")
            .unwrap_or_default()
            .to_string();
        let file_name = multipart_field(disposition, "filename").map(str::to_owned);
        if name == "path" {
            path = Some(String::from_utf8_lossy(content).trim().to_string());
        } else if name == "executable" {
            executable = matches!(
                String::from_utf8_lossy(content)
                    .trim()
                    .to_ascii_lowercase()
                    .as_str(),
                "1" | "true" | "yes" | "on"
            );
        } else if file_name.is_some() || name == "file" || name == "content" {
            filename = file_name.or(filename);
            bytes = Some(content.to_vec());
        }
    }
    let path = path.or(filename).unwrap_or_default();
    let Some(bytes) = bytes else {
        return Err(Response::error(400, "missing_multipart_file"));
    };
    Ok((path, bytes, executable))
}

fn parse_agent_card(parsed: &Value) -> Result<Option<crate::prism::AgentCard>, Response> {
    let Some(value) = parsed.get("card") else {
        return Ok(None);
    };
    let invalid = |message: String| {
        Response::json(400, json!({"error": "invalid_marble", "message": message}))
    };
    let mut card: crate::prism::AgentCard =
        serde_json::from_value(value.clone()).map_err(|error| invalid(error.to_string()))?;
    crate::prism::retire_core_desktop_tools(&mut card);
    card.validate().map_err(invalid)?;
    Ok(Some(card))
}

fn terminal_error_response(error: TerminalError) -> Response {
    let status = match error.code() {
        "terminal_not_found" => 404,
        "invalid_terminal_command"
        | "invalid_terminal_size"
        | "invalid_terminal_kind"
        | "invalid_terminal_selector"
        | "invalid_workspace"
        | "invalid_activity_pin"
        | "invalid_cli_session"
        | "terminal_input_too_large" => 400,
        "terminal_not_running" | "terminal_running" | "cli_session_conflict" => 409,
        "terminal_capacity_reached" | "terminal_subscriber_capacity" => 429,
        _ => 500,
    };
    Response::json(
        status,
        json!({"error":error.code(),"message":error.message()}),
    )
}

fn cli_error_response(error: CliError) -> Response {
    let status = match error.code() {
        "cli_not_found" => 404,
        "invalid_cli"
        | "invalid_cli_prompt"
        | "invalid_cli_input"
        | "invalid_cli_field"
        | "invalid_cli_model"
        | "invalid_cli_profile"
        | "invalid_workspace" => 400,
        "cli_not_running"
        | "cli_not_ready"
        | "cli_resume_unsupported"
        | "cli_resume_unavailable"
        | "cli_profile_unavailable"
        | "cli_profile_busy"
        | "cli_unavailable"
        | "cli_input_uncertain" => 409,
        "cli_capacity_reached" | "cli_quota_exceeded" => 429,
        "herdr_unavailable" => 503,
        "herdr_timeout" => 504,
        "herdr_command_failed" | "cli_terminal_start_failed" | "cli_terminal_input_failed" => 502,
        _ => 500,
    };
    Response::json(
        status,
        json!({"error":error.code(),"message":error.message()}),
    )
}

fn json_string_field(value: &Value, key: &str) -> Result<Option<String>, Response> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        _ => Err(Response::json(
            400,
            json!({"error":"invalid_cli_request","message":format!("{key} must be a string")}),
        )),
    }
}

fn parse_cli_create_request(body: &str) -> Result<CliCreateRequest, Response> {
    let value: Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => return Err(Response::error(400, "invalid_json")),
    };
    if !value.is_object() {
        return Err(Response::json(
            400,
            json!({"error":"invalid_cli_request","message":"request body must be an object"}),
        ));
    }
    let cli = json_string_field(&value, "cli")?.unwrap_or_default();
    let workspace = json_string_field(&value, "workspace")?.unwrap_or_default();
    let prompt = json_string_field(&value, "prompt")?.unwrap_or_default();
    if cli.is_empty() || workspace.is_empty() || prompt.is_empty() {
        return Err(Response::json(
            400,
            json!({"error":"invalid_cli_request","message":"cli, workspace, and prompt are required"}),
        ));
    }
    Ok(CliCreateRequest {
        marble_id: json_string_field(&value, "marbleId")?.unwrap_or_else(|| "marble".into()),
        conversation_id: json_string_field(&value, "conversationId")?,
        task_id: json_string_field(&value, "taskId")?,
        cli,
        model: json_string_field(&value, "model")?,
        profile: json_string_field(&value, "profile")?,
        workspace: std::path::PathBuf::from(workspace),
        prompt,
    })
}

fn valid_device_time_zone(zone: &str) -> bool {
    zone.len() <= 64
        && zone.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'+'))
        })
        && std::fs::File::open(std::path::Path::new("/usr/share/zoneinfo").join(zone)).is_ok_and(
            |mut file| {
                let mut signature = [0; 4];
                file.read_exact(&mut signature).is_ok() && &signature == b"TZif"
            },
        )
}

fn normalized_pending_approvals(
    snapshot: &ProductState,
    pending: &[PendingApproval],
) -> Vec<PendingApproval> {
    pending
        .iter()
        .cloned()
        .map(|mut approval| {
            if glass_redaction::is_sensitive_input_tool(&approval.tool) {
                approval.arguments =
                    glass_redaction::redact_tool_arguments(&approval.tool, &approval.arguments);
            }
            let Some(conversation) = approval
                .engine_conversation_id
                .clone()
                .or_else(|| approval.conversation_id.clone())
            else {
                return approval;
            };
            if conversation.trim().is_empty() {
                return approval;
            }
            let task = approval.task_id.clone().unwrap_or_default();
            let surface = snapshot.action_surface(&conversation, &task);
            approval.conversation_id = Some(surface.conversation_id.clone());
            approval.thread_id = surface
                .thread_id
                .clone()
                .or_else(|| approval.thread_id.clone());
            approval.agent_id = surface
                .agent_id
                .clone()
                .or_else(|| approval.agent_id.clone());
            approval.agent_name = surface
                .agent_name
                .clone()
                .or_else(|| approval.agent_name.clone());
            approval.engine_conversation_id = surface
                .engine_conversation_id
                .clone()
                .or_else(|| approval.engine_conversation_id.clone());
            approval
        })
        .collect()
}

fn annotate_memory_item(snapshot: &ProductState, item: &mut Value, task_id: &str) {
    let conversation = item["conversationId"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            (!task_id.is_empty()).then(|| {
                snapshot
                    .tasks
                    .iter()
                    .find(|task| task.id == task_id)
                    .map(|task| task.conversation_id.clone())
                    .unwrap_or_default()
            })
        })
        .unwrap_or_default();
    if conversation.is_empty() {
        return;
    }
    let surface = snapshot.action_surface(&conversation, task_id);
    surface.annotate(item);
}

fn normalized_memory_document(snapshot: &ProductState) -> Value {
    let mut document = snapshot.memory.document();
    if let Some(items) = document
        .get_mut("suggestions")
        .and_then(Value::as_array_mut)
    {
        for item in items {
            annotate_memory_item(snapshot, item, "");
        }
    }
    for key in ["pruningProposals", "consentRequests"] {
        if let Some(items) = document.get_mut(key).and_then(Value::as_array_mut) {
            for item in items {
                let task_id = item["taskId"].as_str().unwrap_or_default().to_owned();
                annotate_memory_item(snapshot, item, &task_id);
            }
        }
    }
    document
}

/// Forget the memory correction mirrors linked to one canonical learning
/// rule. Undoing the canonical rule must reverse the whole correction — a
/// mirror left behind would keep steering the very next turn after the owner
/// just ended the rule.
fn forget_linked_corrections(state: &mut ProductState, rule_id: &str) -> usize {
    let linked = state
        .memory
        .facts
        .iter()
        .filter(|fact| {
            fact.metadata.get("canonicalRuleId").and_then(Value::as_str) == Some(rule_id)
        })
        .map(|fact| fact.id.clone())
        .collect::<Vec<_>>();
    let mut forgotten = 0usize;
    for id in linked {
        if state.memory.forget(&id) {
            forgotten += 1;
        }
    }
    forgotten
}

/// Clonable admission context for provider webhooks. The HTTP handler never
/// waits for engine acceptance or executes the model; it only writes the
/// durable row and performs the bounded in-memory worker queue handoff.
#[derive(Clone)]
pub(crate) struct AsyncChannelAdmission {
    state: Arc<Mutex<ProductState>>,
    state_cache: Arc<RwLock<(u64, Arc<ProductState>)>>,
    store: Option<Arc<StateStore>>,
    events: EventBus,
    turn_tx: TurnSender,
}

/// Connector and credential metadata needed for Slack channel validation. The
/// full product document can be large, and provider validation must happen
/// outside its lock.
fn slack_channel_validation_state(state: &ProductState) -> ProductState {
    ProductState {
        connectors: state.connectors.clone(),
        credentials: state.credentials.clone(),
        ..ProductState::default()
    }
}

impl AsyncChannelAdmission {
    pub(crate) fn new(
        state: Arc<Mutex<ProductState>>,
        state_cache: Arc<RwLock<(u64, Arc<ProductState>)>>,
        store: Option<Arc<StateStore>>,
        events: EventBus,
        turn_tx: TurnSender,
    ) -> Self {
        Self {
            state,
            state_cache,
            store,
            events,
            turn_tx,
        }
    }

    pub(crate) fn lock_state(&self) -> std::sync::MutexGuard<'_, ProductState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn store(&self) -> Option<&StateStore> {
        self.store.as_deref()
    }

    pub(crate) fn events(&self) -> &EventBus {
        &self.events
    }

    pub(crate) fn save_state(&self) {
        let snapshot = Arc::new(self.lock_state().clone());
        *self
            .state_cache
            .write()
            .unwrap_or_else(|error| error.into_inner()) =
            (snapshot.revision, Arc::clone(&snapshot));
        crate::store::persist_optional(self.store.as_deref(), &snapshot);
    }

    fn publish_task_event(&self, task_id: &str, kind: &str) {
        let payload = {
            let state = self.lock_state();
            state
                .tasks
                .iter()
                .find(|task| task.id == task_id)
                .map(|task| state.task_document(task))
        };
        if let Some(task) = payload {
            self.events
                .publish("", task_id, kind, json!({"task": task}));
        }
    }

    fn release_failed_admission(&self, queued_id: &str, channel_id: &str, event_key: &str) {
        {
            let mut state = self.lock_state();
            state
                .tasks
                .retain(|task| task.id != queued_id || crate::state::settled(&task.status));
            if let Some(channel) = state
                .channels
                .iter_mut()
                .find(|channel| channel.id == channel_id)
            {
                crate::slack::forget_processed_event(
                    &mut channel.inbound.processed_events,
                    event_key,
                );
                channel.last_error = "the turn worker is unavailable".into();
                channel.updated_at = now_millis();
            }
            state.bump();
        }
        self.save_state();
    }

    /// Queue one channel turn durably, then hand it to the worker without
    /// waiting for engine admission. The worker remains the only place model
    /// execution happens; a paused host uses the same durable control queue as chat.
    pub(crate) fn admit(
        &self,
        channel: &crate::channels::Channel,
        conversation_id: Option<String>,
        prompt: String,
        event_key: &str,
    ) -> Result<Value, String> {
        let mut request = TurnRequest::new(conversation_id, prompt);
        request.request_id = format!("channel-event-{}", crate::next_request_id());
        request.cancel = Arc::new(AtomicBool::new(false));
        request.marble_id = Some(channel.marble_id.clone());
        let queued_id = request.host_task_id();
        let task_conversation = request.conversation_id.clone().unwrap_or_default();
        let request_id = request.request_id.clone();

        let mut state = self.lock_state();
        if !crate::channels::valid_marble_id(&state, &channel.marble_id) {
            return Err("the channel's Marble no longer exists".into());
        }
        let live = state
            .channels
            .iter()
            .any(|stored| stored.id == channel.id && stored.enabled && stored.inbound.enabled);
        if !live {
            return Err("the channel inbound endpoint is disabled".into());
        }
        if state.control.paused {
            let result = if channel.marble_id == "marble" {
                state
                    .control
                    .enqueue(request.conversation_id.clone(), request.text.clone())
            } else {
                state.control.enqueue_marble(
                    channel.marble_id.clone(),
                    request.conversation_id.clone(),
                    request.text.clone(),
                )
            };
            return match result {
                Ok(entry) => {
                    let position = state.control.queue.len();
                    state.bump();
                    drop(state);
                    self.save_state();
                    self.events.publish(
                        "",
                        "",
                        "queued",
                        json!({"queueId":entry.id,"position":position}),
                    );
                    Ok(json!({"queued":true,"queueId":entry.id,"position":position,"paused":true}))
                }
                Err(reason) => Err(reason),
            };
        }
        state.upsert_task(TaskRecord {
            marble_id: if channel.marble_id == "marble" {
                String::new()
            } else {
                channel.marble_id.clone()
            },
            id: queued_id.clone(),
            conversation_id: task_conversation.clone(),
            status: "queued".into(),
            owner: "agent".into(),
            prompt: request.text.clone(),
            at: now_millis(),
            routine_id: String::new(),
        });
        state.bump();
        drop(state);
        self.save_state();
        self.publish_task_event(&queued_id, "task.created");

        let (accepted, _ignored) = mpsc::channel();
        match self.turn_tx.send(TurnCommand { request, accepted }) {
            Ok(position) => {
                self.events.publish(
                    &task_conversation,
                    &queued_id,
                    "queued",
                    json!({"taskId":queued_id,"requestId":request_id,"position":position}),
                );
                Ok(json!({"queued":true,"taskId":queued_id,"requestId":request_id}))
            }
            Err(_) => {
                self.release_failed_admission(&queued_id, &channel.id, event_key);
                Err("the turn worker is unavailable".into())
            }
        }
    }
}

impl MarbleServer {
    pub fn new(parts: MarbleServerParts) -> Self {
        let host_allowlist = HostAllowlist::for_listener(
            parts
                .listener
                .local_addr()
                .expect("glass-marble listener bound to a local address"),
        );
        let (initial_revision, initial_snapshot) = {
            let mut state = parts.state.lock().unwrap_or_else(|e| e.into_inner());
            state.ensure_entry_ids();
            crate::turn::separate_stored_reasoning(&mut state);
            state.prune_threads();
            state.ensure_memory_human_actions();
            if state.expire_human_action_rows() {
                state.bump();
            }
            parts.events.attach_replies(&mut state);
            for (task, thread) in &state.task_threads {
                parts
                    .events
                    .bind_thread(task, thread, state.thread_chat(thread).as_deref());
            }
            (state.revision, Arc::new(state.clone()))
        };
        let terminals = TerminalManager::new(
            parts.events.clone(),
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        );
        let cli = CliManager::new(
            parts.events.clone(),
            terminals.clone(),
            Arc::clone(&parts.state),
            parts.store.clone(),
        );
        Self {
            client_send_lock: Mutex::new(()),
            channel_sends: Mutex::new(BTreeSet::new()),
            media_uploads_active: Arc::new(AtomicUsize::new(0)),
            listener: parts.listener,
            host_allowlist,
            state: parts.state,
            state_cache: Arc::new(RwLock::new((initial_revision, initial_snapshot))),
            store: parts.store,
            approvals: parts.approvals,
            events: parts.events.clone(),
            turn_tx: parts.turn_tx,
            steer: SteerSink::single(parts.steer_tx),
            policy: parts.policy,
            cancels: parts.cancels,
            stopped_resume: Mutex::new(()),
            login: LoginThrottle::default(),
            prism: None,
            browser: None,
            desktop: None,
            desktop_webrtc: DesktopWebRtcHub::new(),
            desktop_control_published: Mutex::new(None),
            terminals,
            cli,
            crates: None,
            core_binary: None,
            tls: None,
        }
    }

    /// Trust additional public ingress identities. Entries are validated by the
    /// CLI before startup; invalid entries are ignored rather than widening the
    /// allowlist.
    pub fn with_allowed_hosts(mut self, entries: Vec<String>) -> Self {
        self.host_allowlist.extend_configured(&entries);
        self
    }

    /// Serve https on the same port next to plain http.
    pub fn with_tls(mut self, tls: Arc<crate::tls::TlsIdentity>) -> Self {
        crate::human::set_secure_transport(true);
        for host in &tls.ingress_hosts {
            // Certificate IP SANs are stored as literals rather than authority
            // strings, so IPv6 values do not carry the brackets the operator
            // configuration format requires.
            let trusted = host
                .parse::<IpAddr>()
                .ok()
                .map(|ip| TrustedHost {
                    host: HostKey::Ip(ip),
                    port: None,
                })
                .or_else(|| parse_trusted_host(host));
            if let Some(host) = trusted {
                self.host_allowlist.add_trusted(host);
            }
        }
        self.tls = Some(tls);
        self
    }

    /// Attach the Prism pool. Sessions that never swarm keep the roster read-only.
    pub fn with_prism(mut self, prism: Arc<PrismPool>) -> Self {
        self.prism = Some(prism);
        self
    }

    pub fn with_browser_pool(mut self, browser: Option<Arc<crate::browser::BrowserPool>>) -> Self {
        self.browser = browser;
        self
    }

    pub fn with_desktop(mut self, desktop: Option<Arc<DesktopProxy>>) -> Self {
        self.desktop = desktop;
        self
    }

    /// Use the host-wide terminal registry shared by CLI sessions and websocket clients.
    pub fn with_terminal_manager(mut self, terminals: TerminalManager) -> Self {
        self.terminals = terminals;
        self
    }

    /// Use the host-wide durable CLI registry shared by HTTP and Marble-owned tools.
    pub fn with_cli_manager(mut self, cli: CliManager) -> Self {
        self.cli = cli;
        self
    }

    /// Reattach durable CLI sessions to their Herdr panes after a host restart.
    pub fn recover_cli_sessions(&self) {
        self.cli.recover_active_sessions();
    }

    /// Attach the workspace crate map served at `/api/crates`.
    pub fn with_crates(mut self, crates: CrateMap) -> Self {
        self.crates = Some(crates);
        self
    }

    /// Ask Core itself for models and provider status.
    pub fn with_core_binary(mut self, binary: std::path::PathBuf) -> Self {
        self.core_binary = Some(binary);
        self
    }

    fn core_call(&self, method: &str, params: Value) -> Option<Value> {
        let binary = self.core_binary.as_ref()?;
        let storage =
            std::env::temp_dir().join(format!("glass-marble-core-ops-{}", std::process::id()));
        let cwd = std::env::current_dir().ok()?;
        match crate::core_ops::call(binary, &cwd, &storage, method, params) {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(%error, method, "Core request failed");
                None
            }
        }
    }

    /// Like [`Self::core_call`], inside a throwaway Core session.
    fn core_session_call(&self, method: &str) -> Option<Value> {
        let binary = self.core_binary.as_ref()?;
        let storage =
            std::env::temp_dir().join(format!("glass-marble-core-ops-{}", std::process::id()));
        let cwd = std::env::current_dir().ok()?;
        match crate::core_ops::call_in_session(binary, &cwd, &storage, method, json!({})) {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(%error, method, "Core session request failed");
                None
            }
        }
    }

    fn activity_live_document(&self) -> Value {
        let desktop_available = self
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.api_status()["available"].as_bool().unwrap_or(false));
        self.terminals
            .activity_live(desktop_available, crate::desktop_webrtc::capability())
    }

    fn spawn_terminal_response(&self, body: &str) -> Response {
        let value: Value = if body.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(body) {
                Ok(value) => value,
                Err(_) => return Response::error(400, "invalid_json"),
            }
        };
        if !value.is_object() {
            return Response::error(400, "invalid_json");
        }
        let invalid_workspace = || {
            Response::json(
                400,
                json!({"error":"invalid_workspace","message":"workspace is empty, too long, or contains control characters"}),
            )
        };
        let mut workspace = self.terminals.workspace().to_path_buf();
        if let Some(raw) = value["workspace"].as_str().filter(|raw| !raw.is_empty()) {
            if raw.len() > 4096 || raw.chars().any(char::is_control) {
                return invalid_workspace();
            }
            let path = std::path::PathBuf::from(raw);
            workspace = if path.is_absolute() {
                path
            } else {
                workspace.join(path)
            };
        }
        let dimension = |key: &str, default: u16| -> Result<u16, Response> {
            match value.get(key) {
                None | Some(Value::Null) => Ok(default),
                Some(value) => value
                    .as_u64()
                    .and_then(|number| u16::try_from(number).ok())
                    .ok_or_else(|| Response::error(400, "invalid_terminal_size")),
            }
        };
        let cols = match dimension("cols", 120) {
            Ok(cols) => cols,
            Err(response) => return response,
        };
        let rows = match dimension("rows", 32) {
            Ok(rows) => rows,
            Err(response) => return response,
        };
        let marble_id = value["marbleId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        if marble_id
            .as_deref()
            .is_some_and(|id| id.len() > 128 || id.chars().any(char::is_control))
        {
            return Response::error(400, "invalid_marble");
        }
        let mut spawn = TerminalSpawn::shell(workspace, marble_id).size(cols, rows);
        if let Some(title) = value["title"].as_str().filter(|title| !title.is_empty()) {
            spawn = spawn.titled(title);
        }
        match self.terminals.spawn(spawn) {
            Ok(terminal) => Response::json(201, json!({"ok":true,"terminal":terminal})),
            Err(error) => terminal_error_response(error),
        }
    }

    /// Route corrections through the engine lanes instead of one channel.
    pub fn with_steer_sink(mut self, steer: SteerSink) -> Self {
        self.steer = steer;
        self
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("glass-marble listener bound to an ephemeral local address")
    }

    pub fn state(&self) -> ProductState {
        self.lock_state().clone()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ProductState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Publish one contract task row after a durable mutation.
    pub(crate) fn publish_task_event(&self, task_id: &str, kind: &str) {
        let payload = {
            let state = self.lock_state();
            state
                .tasks
                .iter()
                .find(|task| task.id == task_id)
                .map(|task| (task.conversation_id.clone(), state.task_document(task)))
        };
        if let Some((conversation_id, task)) = payload {
            self.events
                .publish(&conversation_id, task_id, kind, json!({"task": task}));
        }
    }

    /// Publish one contract worker row after a durable mutation.
    pub(crate) fn publish_worker_event(&self, worker_id: &str) {
        let worker = self
            .lock_state()
            .worker_documents()
            .into_iter()
            .find(|worker| worker["id"].as_str() == Some(worker_id));
        if let Some(worker) = worker {
            self.events
                .publish("", "", "worker.updated", json!({"worker": worker}));
        }
    }

    fn cached_state(&self) -> Arc<ProductState> {
        // Read APIs owe the caller a document that is both non-blocking and
        // truthful. The revision counter cannot witness every mutation —
        // transcript pushes, in-place settlement of a pending entry, and
        // wholesale document replacement all leave it unchanged — so whenever
        // the document lock is free the snapshot is rebuilt unconditionally.
        // Only a contended lock, held by turn-time writes, falls back to the
        // last snapshot; that staleness is bounded by the write itself rather
        // than by whether every mutation remembered to bump the revision.
        let guard = match self.state.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(error)) => Some(error.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        };
        if let Some(guard) = guard {
            let snapshot = Arc::new(guard.clone());
            let revision = guard.revision;
            drop(guard);
            *self
                .state_cache
                .write()
                .unwrap_or_else(|error| error.into_inner()) = (revision, Arc::clone(&snapshot));
            return snapshot;
        }
        self.state_cache
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .1
            .clone()
    }

    fn refresh_state_cache(&self) {
        let guard = match self.state.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        let revision = guard.revision;
        let current = self
            .state_cache
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .0;
        if current != revision {
            let snapshot = Arc::new(guard.clone());
            drop(guard);
            *self
                .state_cache
                .write()
                .unwrap_or_else(|error| error.into_inner()) = (revision, snapshot);
        }
    }

    /// Route one request without transport, used by tests. Treat the harness
    /// as a same-origin browser on loopback: production always supplies the
    /// socket peer and transport security, while several loopback-only
    /// callbacks need a realistic caller even in direct tests.
    pub fn handle(&self, method: &str, target: &str, body: &str) -> (u16, String) {
        let host = self.local_addr().to_string();
        let head = RequestHead::new(method, target)
            .with_header("host", &host)
            .with_header("sec-fetch-site", "same-origin");
        self.handle_request_from(&head, body, "127.0.0.1")
            .into_parts()
    }

    pub fn handle_request(&self, head: &RequestHead, body: &str) -> Response {
        self.handle_request_from(head, body, "")
    }

    /// Route one request together with the caller that sent it, so login
    /// failures can be throttled per address.
    pub fn handle_request_from(&self, head: &RequestHead, body: &str, peer: &str) -> Response {
        self.handle_request_from_bytes(head, body, None, peer, false)
    }

    /// Browser mutations may not rely on ambient cookie or token-less loopback
    /// authority across origins. A valid non-cookie token remains usable by
    /// scripts without browser origin metadata.
    fn browser_mutation_allowed(&self, head: &RequestHead, tls: bool) -> bool {
        match exactly_one_header(head, "origin") {
            Err(()) => return false,
            Ok(Some(origin)) => return self.host_allowlist.origin_allowed(origin, tls),
            Ok(None) => {}
        }
        if self.policy.non_cookie_token_authorized(head) {
            return true;
        }
        matches!(
            exactly_one_header(head, "sec-fetch-site"),
            Ok(Some(value)) if value.eq_ignore_ascii_case("same-origin")
        )
    }

    fn secure_session_cookie(&self, head: &RequestHead, peer: &str, tls: bool) -> bool {
        if tls {
            return true;
        }
        if !self.host_allowlist.listener_ip.is_loopback() || !is_loopback_peer(peer) {
            return false;
        }
        let Ok(Some(origin)) = exactly_one_header(head, "origin") else {
            return false;
        };
        let Some((true, host, port)) = parse_origin(origin) else {
            return false;
        };
        !host.is_loopback()
            && self.host_allowlist.origin_allowed(origin, false)
            && self
                .host_allowlist
                .request_host(head)
                .is_some_and(|(request_host, request_port)| {
                    request_host == host && request_port.unwrap_or(443) == port
                })
    }

    fn handle_request_from_bytes(
        &self,
        head: &RequestHead,
        body: &str,
        raw_body: Option<&[u8]>,
        peer: &str,
        transport_tls: bool,
    ) -> Response {
        let response = self.route_request_from_bytes(head, body, raw_body, peer, transport_tls);
        if self.policy.authorize(head)
            || (head.method == "POST" && matches!(head.path(), "/api/login" | "/api/logout"))
            || head.path().starts_with("/api/pages/shared/")
        {
            confidential_response(response)
        } else {
            response
        }
    }

    fn route_request_from_bytes(
        &self,
        head: &RequestHead,
        body: &str,
        raw_body: Option<&[u8]>,
        peer: &str,
        transport_tls: bool,
    ) -> Response {
        // The transport validates Host before routing. Direct callers normally
        // omit transport metadata, but when they do supply a Host authority it
        // must obey the same boundary rather than becoming a routing bypass.
        if head
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("host"))
            && !self.host_allowlist.request_host_allowed(head)
        {
            return Response::error(421, "invalid_host");
        }
        if !self.policy.requires_token() && !peer.is_empty() && !is_loopback_peer(peer) {
            return Response::error(403, "loopback_only");
        }
        let path = head.path();
        if head.method == "GET" && (path == "/" || path == "/index.html") {
            return Response::html(STATIC_HTML)
                .with_header("Cache-Control", "no-cache")
                .with_header("X-Content-Type-Options", "nosniff")
                .with_header("Referrer-Policy", "no-referrer")
                .with_header(
                    "Content-Security-Policy",
                    "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; \
                     script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'",
                );
        }
        if head.method == "GET" {
            let asset = match path {
                "/app.css" => Some((STATIC_CSS, "text/css; charset=utf-8")),
                "/app.js" => Some((STATIC_JS, "text/javascript; charset=utf-8")),
                "/logic.js" => Some((STATIC_LOGIC, "text/javascript; charset=utf-8")),
                _ => None,
            };
            if let Some((body, content_type)) = asset {
                return Response {
                    status: 200,
                    body: body.into(),
                    raw_body: None,
                    headers: vec![("Content-Type".into(), content_type.into())],
                    desktop_stream: None,
                }
                .with_header("Cache-Control", "no-cache")
                .with_header("X-Content-Type-Options", "nosniff");
            }
        }
        if head.method == "GET" && path == "/healthz" {
            // Liveness means the pieces Marble depends on are actually working:
            // an engine that answers, a document that is being written, and a
            // backup that is not months stale. Reporting `ok` unconditionally is
            // worse than reporting nothing, because it hides the one failure a
            // person would want to be told about.
            let snapshot = self.cached_state();
            let (revision, control, presence, recovered) = (
                snapshot.revision,
                snapshot.control.clone(),
                snapshot.presence.document(&snapshot),
                snapshot.presence.recovered_tasks,
            );
            let mut runtime = presence.get("runtime").cloned().unwrap_or(Value::Null);
            let runtime_ok = runtime.get("health").and_then(Value::as_str) == Some("ok");
            let authenticated = self.policy.authorize(head);
            let persist_error = crate::store::last_persist_error();
            let healthy = runtime_ok && persist_error.is_none();
            if !authenticated && let Some(runtime) = runtime.as_object_mut() {
                runtime.remove("lastError");
            }
            // Storage health is probed where it is reported: a cached answer
            // can neither show a write failure promptly nor ever witness the
            // recovery that makes the host healthy again. These are plain
            // filesystem metadata reads on the local data directory — they share
            // no lock with turn work, so they cannot stall behind a turn.
            let storage = match self.store.as_deref() {
                Some(store) => {
                    let mut backup = store.backup_status();
                    if !authenticated {
                        backup["newest"] = Value::Null;
                    }
                    json!({
                        "path": authenticated.then(|| store.data_dir()).flatten().map(|dir| dir.display().to_string()),
                        "document": store.document_exists(),
                        "backup": backup,
                        "quarantined": store.quarantined_count(),
                    })
                }
                None => Value::Null,
            };
            return Response::json(
                if healthy { 200 } else { 503 },
                json!({
                    "ok": healthy,
                    "version": env!("CARGO_PKG_VERSION"),
                    "build": crate::build_info::document(),
                    "pid": std::process::id(),
                    "revision": revision,
                    "sequence": self.events.sequence(),
                    "authRequired": self.policy.requires_token(),
                    "profile": control.profile,
                    "paused": control.paused,
                    "queued": control.queue.len(),
                    "waiting": self.turn_tx.waiting(),
                    "running": self.cancels.running().len(),
                    "status": presence["status"],
                    "uptimeSeconds": presence["uptimeSeconds"],
                    "routines": presence["routines"],
                    "memories": presence["memories"],
                    "recoveredTasks": recovered,
                    "runtime": runtime,
                    "storage": storage,
                    "lastPersistError": persist_error.map(|error| if authenticated { error } else { "State persistence failed".into() }),
                }),
            );
        }
        if head.method == "POST" && path == "/api/login" {
            if !self.browser_mutation_allowed(head, transport_tls) {
                return Response::error(403, "cross_origin_request");
            }
            return self.login(
                body,
                peer,
                self.secure_session_cookie(head, peer, transport_tls),
            );
        }
        if head.method == "POST" && path == "/api/logout" {
            if !self.browser_mutation_allowed(head, transport_tls) {
                return Response::error(403, "cross_origin_request");
            }
            return Response::json(200, json!({"ok": true})).with_header(
                "Set-Cookie",
                session_cookie("", 0, self.secure_session_cookie(head, peer, transport_tls)),
            );
        }
        if head.method == "GET"
            && matches!(
                path,
                "/api/oauth/callback"
                    | "/api/oauth/callback/github"
                    | "/api/oauth/callback/google-drive"
                    | "/api/oauth/callback/gmail"
                    | "/api/oauth/callback/google-calendar"
            )
        {
            if !is_loopback_peer(peer) {
                return Response::json(
                    403,
                    json!({
                        "error":"loopback_only",
                        "message":"OAuth callbacks are accepted only from the host browser's loopback address",
                    }),
                );
            }
            return self.oauth_callback(head);
        }
        if head.method == "POST"
            && let Some(token) = path.strip_prefix("/api/trigger-events/")
        {
            // This endpoint is intentionally outside cookie/token auth: it is
            // the URL external webhook providers call. The trigger's opaque
            // path token and vault-backed shared secret are its credentials,
            // and the route still enforces the 64 KiB event cap itself.
            return self.receive_trigger_event(&decode_path_segment(token), head, body, raw_body);
        }
        if head.method == "POST"
            && let Some(id) = path.strip_prefix("/api/channel-events/")
        {
            // Slack posts are external and carry no Marble cookie. The handler
            // authenticates the exact raw body with the channel's vault-backed
            // provider credentials before admitting anything.
            return self.receive_channel_event(&decode_path_segment(id), head, body, raw_body);
        }
        if head.method == "GET"
            && let Some(token) = path.strip_prefix("/api/pages/shared/")
        {
            // Shared Pages are public-link documents. The opaque token is the
            // capability, and the response is a scrubbed page rather than a
            // slice of private product state.
            return self.shared_page(&decode_path_segment(token));
        }
        if !self.policy.authorize(head) {
            return Response::error(401, "unauthorized");
        }
        if is_mutating_method(&head.method) && !self.browser_mutation_allowed(head, transport_tls) {
            return Response::error(403, "cross_origin_request");
        }
        if head.method == "GET" && path == "/api/desktop/status" {
            let Some(desktop) = &self.desktop else {
                return Response::json(
                    200,
                    json!({
                        "available":false,
                        "reason":"No desktop on this host",
                        "holder":null,
                        "queue":[],
                    }),
                );
            };
            desktop.ensure_background();
            let mut status = desktop.api_status();
            if !status.is_object() {
                status = json!({"available":false,"reason":"Desktop status unavailable"});
            }
            let control = self.desktop_control_data(desktop);
            let available = status["available"].as_bool().unwrap_or(false);
            let reason = status
                .get("reason")
                .filter(|reason| !reason.is_null())
                .cloned()
                .or_else(|| {
                    status
                        .get("error")
                        .filter(|error| !error.is_null())
                        .cloned()
                })
                .or_else(|| (!available).then(|| json!("Desktop session is unavailable")));
            if let Some(object) = status.as_object_mut() {
                object.insert("available".into(), json!(available));
                if let Some(reason) = reason {
                    object.insert("reason".into(), reason);
                }
                object.insert("webrtc".into(), crate::desktop_webrtc::capability());
                object.insert("holder".into(), control["holder"].clone());
                object.insert("queue".into(), control["queue"].clone());
                if let Some(needs_user) = control.get("needsUser") {
                    object.insert("needsUser".into(), needs_user.clone());
                }
            }
            return Response::json(200, status);
        }
        if head.method == "POST" && path == "/api/desktop/control" {
            let Some(desktop) = &self.desktop else {
                return Response::json(
                    200,
                    json!({
                        "available":false,
                        "reason":"No desktop on this host",
                        "holder":{"kind":null},
                        "queue":[],
                    }),
                );
            };
            let action = match serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|value| value["action"].as_str().map(str::to_owned))
                .as_deref()
            {
                Some("take") => {
                    let status = match desktop.request("status", json!({})) {
                        Ok(status) => status,
                        Err(error) => return Response::json(502, json!({"error":error})),
                    };
                    if status["available"].as_bool() != Some(true) {
                        return Response::json(
                            503,
                            json!({"error":status["reason"].as_str().unwrap_or("desktop session is unavailable")}),
                        );
                    }
                    if let Some(session_id) = status["sessionId"]
                        .as_str()
                        .filter(|session_id| !session_id.is_empty())
                    {
                        desktop.note_realtime_input_session(session_id);
                    }
                    desktop.arbiter.take_control();
                    "take"
                }
                Some("give_back") => {
                    desktop.arbiter.give_back();
                    "give_back"
                }
                _ => return Response::error(400, "invalid_desktop_control_action"),
            };
            let control = self.publish_desktop_control_if_changed(desktop);
            return Response::json(200, json!({"ok":true,"action":action,"control":control}));
        }
        if head.method == "POST"
            && matches!(
                path,
                "/api/desktop/webrtc/offer"
                    | "/api/desktop/webrtc/candidate"
                    | "/api/desktop/webrtc/close"
            )
        {
            let Some(desktop) = &self.desktop else {
                return Response::json(
                    404,
                    json!({"available":false,"reason":"No desktop on this host"}),
                );
            };
            let result = match path {
                "/api/desktop/webrtc/offer" => self.desktop_webrtc.offer(desktop, body),
                "/api/desktop/webrtc/candidate" => self.desktop_webrtc.candidate(body),
                _ => self.desktop_webrtc.close(body),
            };
            return match result {
                Ok(value) => Response::json(200, value),
                Err(error) => Response::json(error.status, error.response()),
            };
        }
        if head.method == "GET" && matches!(path, "/api/desktop/frame" | "/api/desktop/stream") {
            let Some(desktop) = &self.desktop else {
                return Response::json(
                    404,
                    json!({"available":false,"reason":"No desktop on this host"}),
                );
            };
            if path == "/api/desktop/frame" {
                return match desktop.latest_frame_jpeg() {
                    Ok(jpeg) => Response::bytes(200, "image/jpeg", jpeg),
                    Err(error) => Response::json(503, json!({"error":error})),
                };
            }
            if !desktop.claim_stream() {
                return Response::error(409, "desktop_stream_in_use");
            }
            return Response::desktop_stream(Arc::clone(desktop));
        }
        if head.method == "POST" && path == "/api/desktop/input" {
            let Some(desktop) = &self.desktop else {
                return Response::json(
                    404,
                    json!({"available":false,"reason":"No desktop on this host"}),
                );
            };
            if !desktop.arbiter.user_holds_control() {
                return Response::error(409, "user_does_not_hold_desktop_control");
            }
            let value: Value = match serde_json::from_str(body) {
                Ok(value) => value,
                Err(_) => return Response::error(400, "invalid_json"),
            };
            if let Err(reason) = validate_desktop_input(&value) {
                return Response::json(
                    400,
                    json!({"error":"invalid_desktop_input","message":reason}),
                );
            }
            if desktop.cached_realtime_input_session().is_none() {
                let status = match desktop.request("status", json!({})) {
                    Ok(status) => status,
                    Err(error) => return Response::json(502, json!({"error":error})),
                };
                if status["available"].as_bool() != Some(true) {
                    return Response::json(
                        503,
                        json!({"error":status["reason"].as_str().unwrap_or("desktop session is unavailable")}),
                    );
                }
                let Some(session_id) = status["sessionId"].as_str().filter(|id| !id.is_empty())
                else {
                    return Response::json(
                        503,
                        json!({"error":status["reason"].as_str().unwrap_or("desktop session is unavailable")}),
                    );
                };
                desktop.note_realtime_input_session(session_id);
            }
            let result = desktop.owner_input_with_focus_verification(value);
            return match result {
                Ok(result) => Response::json(200, result),
                Err(error) if error == crate::desktop::OWNER_CONTROL_HANDED_BACK => {
                    Response::error(409, "user_does_not_hold_desktop_control")
                }
                Err(error) if error == "desktop session is unavailable" => {
                    Response::json(503, json!({"error":error}))
                }
                Err(error) => Response::json(502, json!({"error":error})),
            };
        }
        if path == "/api/cli/quota" {
            if head.method != "GET" {
                return Response::error(405, "method_not_allowed");
            }
            return Response::json(200, json!({"cli":crate::cli::probe_all_cli_quota()}));
        }
        if path == "/api/cli/sessions" {
            if head.method == "GET" {
                let active = matches!(
                    head.query_param("active").as_deref(),
                    Some("1" | "true" | "yes")
                );
                let sessions = self
                    .cli
                    .list(active, head.query_param("marbleId").as_deref());
                return Response::json(200, json!({"sessions":sessions}));
            }
            if head.method == "POST" {
                let request = match parse_cli_create_request(body) {
                    Ok(request) => request,
                    Err(response) => return response,
                };
                return match self.cli.create(request) {
                    Ok(session) => Response::json(202, json!({"ok":true,"session":session})),
                    Err(error) => cli_error_response(error),
                };
            }
            return Response::error(405, "method_not_allowed");
        }
        if let Some(rest) = path.strip_prefix("/api/cli/sessions/") {
            let mut parts = rest.split('/');
            let id = decode_path_segment(parts.next().unwrap_or_default());
            let action = parts.next();
            if parts.next().is_some() || id.is_empty() {
                return Response::error(404, "not_found");
            }
            match (head.method.as_str(), action) {
                ("GET", None) => {
                    return match self.cli.get(&id) {
                        Some(session) => Response::json(200, json!({"session":session})),
                        None => Response::error(404, "cli_not_found"),
                    };
                }
                ("GET", Some("read")) => {
                    let cursor = match head.query_param("cursor") {
                        Some(value) => match value.parse::<u64>() {
                            Ok(cursor) => Some(cursor),
                            Err(_) => {
                                return Response::json(
                                    400,
                                    json!({"error":"invalid_cli_request","message":"cursor must be an unsigned integer"}),
                                );
                            }
                        },
                        None => None,
                    };
                    let limit = match head.query_param("limit") {
                        Some(value) => match value.parse::<usize>() {
                            Ok(limit) => limit,
                            Err(_) => {
                                return Response::json(
                                    400,
                                    json!({"error":"invalid_cli_request","message":"limit must be an unsigned integer"}),
                                );
                            }
                        },
                        None => 200,
                    };
                    return match self.cli.read(&id, cursor, limit) {
                        Ok((session, output)) => Response::json(
                            200,
                            json!({"ok":true,"session":session,"output":output}),
                        ),
                        Err(error) => cli_error_response(error),
                    };
                }
                ("POST", Some("send")) => {
                    let value: Value = match serde_json::from_str(body) {
                        Ok(value) => value,
                        Err(_) => return Response::error(400, "invalid_json"),
                    };
                    let Some(text) = value.get("text").and_then(Value::as_str) else {
                        return Response::json(
                            400,
                            json!({"error":"invalid_cli_request","message":"text is required"}),
                        );
                    };
                    return match self.cli.send(&id, text) {
                        Ok(session) => Response::json(200, json!({"ok":true,"session":session})),
                        Err(error) => cli_error_response(error),
                    };
                }
                ("POST", Some("stop")) => {
                    let value: Value = if body.trim().is_empty() {
                        json!({})
                    } else {
                        match serde_json::from_str(body) {
                            Ok(value) => value,
                            Err(_) => return Response::error(400, "invalid_json"),
                        }
                    };
                    let reason = match json_string_field(&value, "reason") {
                        Ok(reason) => reason,
                        Err(response) => return response,
                    };
                    return match self.cli.stop(&id, reason.as_deref()) {
                        Ok(session) => Response::json(200, json!({"ok":true,"session":session})),
                        Err(error) => cli_error_response(error),
                    };
                }
                ("POST", Some("resume")) => {
                    return match self.cli.resume(&id) {
                        Ok(session) => Response::json(200, json!({"ok":true,"session":session})),
                        Err(error) => cli_error_response(error),
                    };
                }
                _ => return Response::error(404, "not_found"),
            }
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/terminals/")
            && let Some((id, action)) = rest.rsplit_once('/')
            && matches!(action, "stop" | "dismiss")
        {
            if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
                return Response::error(400, "invalid_terminal_selector");
            }
            let result = if action == "stop" {
                self.terminals.stop(id)
            } else {
                self.terminals.dismiss(id)
            };
            return match result {
                Ok(terminal) => Response::json(200, json!({"ok":true,"terminal":terminal})),
                Err(error) => terminal_error_response(error),
            };
        }
        if head.method == "GET" && path == "/api/terminals" {
            let mut terminals = self.terminals.list();
            if matches!(
                head.query_param("active").as_deref(),
                Some("1" | "true" | "yes")
            ) {
                terminals.retain(|terminal| terminal.running);
            }
            return Response::json(200, json!({"terminals": terminals}));
        }
        if head.method == "POST" && path == "/api/terminals" {
            return self.spawn_terminal_response(body);
        }
        if head.method == "GET" && path == "/api/activity/live" {
            return Response::json(200, json!({"live": self.activity_live_document()}));
        }
        if head.method == "POST" && path == "/api/activity/live/pin" {
            let value: Value = match serde_json::from_str(body) {
                Ok(value) => value,
                Err(_) => return Response::error(400, "invalid_json"),
            };
            let Some(kind) = value["kind"].as_str() else {
                return Response::error(400, "invalid_activity_pin");
            };
            return match self.terminals.pin(kind, value["terminalId"].as_str()) {
                Ok(()) => {
                    Response::json(200, json!({"ok":true,"live":self.activity_live_document()}))
                }
                Err(error) => terminal_error_response(error),
            };
        }
        if head.method == "POST" && path == "/api/activity/live/unpin" {
            self.terminals.unpin();
            return Response::json(200, json!({"ok":true,"live":self.activity_live_document()}));
        }
        let device_time_zone = head
            .header("x-marble-time-zone")
            .filter(|zone| valid_device_time_zone(zone));
        if head.method == "GET" && path == "/api/link-preview" {
            return self.link_preview_response(head);
        }
        if head.method == "GET" && path == "/api/state" {
            let lean = head.query_param("lean").as_deref() == Some("1")
                || head.query_param("transcript").as_deref() == Some("0");
            return self.state_response(head, lean);
        }
        if path == "/api/threads" {
            return self.threads_route(head, body);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/threads/")
            && let Some((id, action)) = rest.split_once('/')
        {
            return self.update_everyone_thread(&decode_path_segment(id), action, body);
        }
        if head.method == "GET"
            && let Some(id) = path.strip_prefix("/api/threads/")
        {
            let state = self.lock_state();
            return match state
                .threads
                .iter()
                .find(|t| t.id == decode_path_segment(id))
            {
                Some(thread) => match history_page(state.thread_entry_refs(thread), head, None) {
                    Ok(page) => Response::json(
                        200,
                        json!({"thread":thread,"entries":page.entries,"hasMore":page.has_more,"nextBefore":page.next_before}),
                    ),
                    Err(response) => response,
                },
                None => Response::error(404, "unknown_thread"),
            };
        }
        if head.method == "GET" && path == "/api/search" {
            let query = head.query_param("q").unwrap_or_default();
            let thread = head.query_param("thread_id");
            let limit = head
                .query_param("limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(30);
            return Response::json(
                200,
                json!({"hits":self.cached_state().search_messages(&query, thread.as_deref(), limit)}),
            );
        }
        if head.method == "GET" && path == "/api/transcript/search" {
            return self.search_transcript(head);
        }
        if head.method == "GET" && path == "/api/transcript" {
            return self.transcript_response(head);
        }
        if head.method == "GET" && path == "/api/activity" {
            return self.activity_response(head);
        }
        if head.method == "POST" && path == "/api/attachments" {
            return self.upload_attachment(body);
        }
        if let Some(rest) = path.strip_prefix("/api/attachments/") {
            if head.method == "GET"
                && let Some((scope, id)) = rest.split_once('/')
            {
                return self.get_attachment(&decode_path_segment(scope), &decode_path_segment(id));
            }
            if head.method == "DELETE"
                && let Some((scope, id)) = rest.split_once('/')
            {
                return self
                    .delete_attachment(&decode_path_segment(scope), &decode_path_segment(id));
            }
            if head.method == "POST"
                && let Some(trimmed) = rest.strip_suffix("/delete")
                && let Some((scope, id)) = trimmed.split_once('/')
            {
                return self
                    .delete_attachment(&decode_path_segment(scope), &decode_path_segment(id));
            }
        }
        if head.method == "GET" && path == "/api/models" {
            return self.models_response();
        }
        if let Some(response) = self.accounts_route(head, path, body) {
            return response;
        }
        if head.method == "GET" && path == "/api/credentials" {
            return self.credentials_response();
        }
        if head.method == "POST" && path == "/api/credentials" {
            return self.add_credential(body);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/credentials/")
            && let Some((id, action)) = rest.split_once('/')
        {
            let id = decode_path_segment(id);
            match action {
                "update" => return self.update_credential(&id, body),
                "delete" => return self.delete_credential(&id),
                "rotate" => return self.rotate_credential(&id, body),
                _ => {}
            }
        }
        if head.method == "POST" && path == "/api/media/uploads" {
            return self.start_media_upload(body);
        }
        if head.method == "GET" && path == "/api/pages" {
            return self.pages_response(head);
        }
        if head.method == "POST" && path == "/api/pages" {
            return self.create_page(body);
        }
        if let Some(rest) = path.strip_prefix("/api/pages/") {
            let mut parts = rest.split('/');
            let id = decode_path_segment(parts.next().unwrap_or_default());
            let action = parts.next();
            if parts.next().is_none() && !id.is_empty() {
                match (head.method.as_str(), action) {
                    ("GET", None) => return self.page_response(&id),
                    ("POST", Some("update")) => return self.update_page(&id, body),
                    ("POST", Some("delete")) => return self.delete_page(&id),
                    _ => {}
                }
            }
        }
        if head.method == "GET" && path == "/api/channels" {
            return self.channels_response();
        }
        if head.method == "POST" && path == "/api/channels" {
            return self.create_channel(body);
        }
        if path == "/api/channels/drafts" {
            if head.method == "GET" {
                return self.channel_drafts_response(head);
            }
            if head.method == "POST" {
                return self.create_channel_draft(body);
            }
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/channels/drafts/")
            && let Some((id, action)) = rest.split_once('/')
        {
            let id = decode_path_segment(id);
            match action {
                "approve" => return self.approve_channel_draft(&id),
                "edit" => return self.edit_channel_draft(&id, body),
                "discard" => return self.discard_channel_draft(&id),
                _ => {}
            }
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/channels/")
            && let Some((id, action)) = rest.split_once('/')
        {
            let id = decode_path_segment(id);
            match action {
                "update" => return self.update_channel(&id, body),
                "delete" => return self.delete_channel(&id),
                "test" => return self.test_channel(&id),
                _ => {}
            }
        }
        if head.method == "GET" && path == "/api/connectors" {
            return self.connectors_response(head);
        }
        if head.method == "POST" && path == "/api/connectors" {
            return self.add_connector(body);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/connectors/")
        {
            let parts: Vec<&str> = rest.split('/').collect();
            match parts.as_slice() {
                [id, "update"] => return self.update_connector(&decode_path_segment(id), body),
                [id, "delete"] => return self.delete_connector(&decode_path_segment(id)),
                [id, "test"] => return self.test_connector(&decode_path_segment(id)),
                [id, "grants"] => return self.add_connector_grant(&decode_path_segment(id), body),
                [id, "grants", grant, "revoke"] => {
                    return self.revoke_connector_grant(
                        &decode_path_segment(id),
                        &decode_path_segment(grant),
                    );
                }
                _ => {}
            }
        }
        if head.method == "GET" && path == "/api/usage" {
            return self.usage_response(None);
        }
        if head.method == "GET"
            && let Some(id) = path.strip_prefix("/api/usage/marbles/")
        {
            return self.usage_response(Some(&decode_path_segment(id)));
        }
        if head.method == "GET" && path == "/api/auth/status" {
            return self.auth_status_response();
        }
        if head.method == "GET" && path == "/api/commands" {
            return self.commands_response();
        }
        if head.method == "GET" && path == "/api/human-input" {
            return Response::json(200, json!({"requests": crate::human::pending()}))
                .with_header("Cache-Control", "no-store");
        }
        if head.method == "POST" && path == "/api/human-input" {
            return Self::answer_human_input(body).with_header("Cache-Control", "no-store");
        }
        if head.method == "POST" && path == "/api/commands/execute" {
            return self.execute_command(body);
        }
        if head.method == "GET"
            && let Some(rest) = path.strip_prefix("/api/conversations/")
            && let Some(id) = rest.strip_suffix("/stats")
        {
            return self.conversation_stats(&decode_path_segment(id));
        }
        if head.method == "POST" && path == "/api/conversations" {
            return self.create_conversation(body);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/conversations/")
        {
            if let Some(id) = rest.strip_suffix("/rename") {
                return self.rename_conversation(&decode_path_segment(id), body);
            }
            if let Some(id) = rest.strip_suffix("/delete") {
                return self.delete_conversation(&decode_path_segment(id));
            }
            if let Some((id, action @ ("archive" | "unarchive"))) = rest.split_once('/') {
                return self.archive_conversation(&decode_path_segment(id), action == "archive");
            }
            if let Some(id) = rest.strip_suffix("/restore") {
                return self.restore_deleted_chat(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/compact") {
                return self.compact_conversation(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/fork") {
                return self.fork_conversation(&decode_path_segment(id), body);
            }
            if let Some(id) = rest.strip_suffix("/rewind") {
                return self.rewind_conversation(&decode_path_segment(id), body);
            }
        }
        if head.method == "GET" && path == "/api/events" {
            return Response::error(400, "stream_requires_socket");
        }
        if head.method == "POST" && path == "/api/model" {
            return self.set_model(body);
        }
        if head.method == "POST" && path == "/api/turns" {
            return self.client_send(path, body, device_time_zone);
        }
        if head.method == "POST" && path == "/api/turns/follow-up" {
            return self.client_send("/api/turns/follow-up", body, device_time_zone);
        }
        if head.method == "POST" && path == "/api/turns/steer" {
            return self.steer_turn(body);
        }
        if head.method == "POST" && path == "/api/turns/retry" {
            return self.retry_turn(body, device_time_zone);
        }
        if head.method == "GET" && path == "/api/control" {
            return Response::json(200, self.control_document());
        }
        if head.method == "GET" && path == "/api/settings" {
            return Response::json(200, self.settings_document());
        }
        if head.method == "GET" && path == "/api/host/context" {
            return Response::json(200, self.host_context_document());
        }
        if head.method == "POST" && path == "/api/settings" {
            return self.set_settings(body);
        }
        if head.method == "POST" && path == "/api/control/profile" {
            return self.set_profile(body);
        }
        if head.method == "POST" && path == "/api/control/cli-tools" {
            return self.set_cli_tools(body);
        }
        if head.method == "POST" && path == "/api/control/pause" {
            return self.set_paused(true);
        }
        if head.method == "POST" && path == "/api/control/resume" {
            return self.set_paused(false);
        }
        if head.method == "POST" && path == "/api/control/stop" {
            return self.stop_all();
        }
        if head.method == "POST" && path == "/api/control/grants" {
            return self.add_grant(body);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/control/grants/")
            && let Some(grant_id) = rest.strip_suffix("/revoke")
        {
            return self.revoke_grant(&decode_path_segment(grant_id));
        }
        if head.method == "GET" && path == "/api/export" {
            return self.export_response(head);
        }
        if head.method == "GET" && path == "/api/presence" {
            return self.presence_response();
        }
        if head.method == "GET" && path == "/api/tools" {
            return self.tools_response();
        }
        if head.method == "GET" && path == "/api/crates" {
            return self.crates_response();
        }
        if head.method == "GET" && path == "/api/prism" {
            return self.prism_response();
        }
        if head.method == "POST" && path == "/api/prism/marbles" {
            return self.add_marble(body);
        }
        if head.method == "POST" && path == "/api/everyone" {
            return self.client_send(path, body, device_time_zone);
        }
        if head.method == "POST" && path == "/api/everyone/clear" {
            return self.clear_everyone();
        }
        if head.method == "GET" && path == "/api/everyone" {
            return self.everyone_timeline(head);
        }
        if head.method == "POST" && path == "/api/prism/dispatch" {
            return self.client_send(path, body, device_time_zone);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/prism/marbles/")
        {
            if let Some(id) = rest.strip_suffix("/update") {
                return self.update_marble(&decode_path_segment(id), body);
            }
            if let Some(id) = rest.strip_suffix("/model") {
                return self.set_marble_model(&decode_path_segment(id), body);
            }
            if let Some(id) = rest.strip_suffix("/remove") {
                return self.remove_marble(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/tips/clear") {
                return self.clear_tool_tips(&decode_path_segment(id));
            }
        }
        if head.method == "GET" && path == "/api/learning/outcomes" {
            return self.learning_outcomes_response(head);
        }
        if head.method == "GET" && path == "/api/learning/digest" {
            return self.learning_digest_response();
        }
        if head.method == "GET" && path == "/api/learning/rules" {
            return self.learning_rules_response(head);
        }
        if head.method == "POST" && path == "/api/learning/dream/run" {
            return self.run_dream_now();
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/learning/rules/")
        {
            if let Some(id) = rest.strip_suffix("/status") {
                return self.update_learning_rule_status(&decode_path_segment(id), body);
            }
            if let Some(id) = rest.strip_suffix("/undo") {
                return self.undo_learning_rule(&decode_path_segment(id));
            }
        }
        if head.method == "GET" && path == "/api/memory" {
            return self.memory_response();
        }
        if head.method == "GET" && path == "/api/memory/search" {
            return self.search_memory(head);
        }
        if head.method == "POST" && path == "/api/memory" {
            return self.remember_route(body);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/memory/")
        {
            if let Some(id) = rest.strip_suffix("/forget") {
                return self.forget_memory(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/undo") {
                return self.undo_memory_correction(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/update") {
                return self.update_memory(&decode_path_segment(id), body);
            }
            if let Some(id) = rest.strip_suffix("/accept") {
                return self.accept_suggestion(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/dismiss") {
                return self.dismiss_suggestion(&decode_path_segment(id));
            }
        }
        if let Some(rest) = path.strip_prefix("/api/knowledge/") {
            let mut parts = rest.splitn(3, '/');
            if let (Some(id), Some(first), remainder) = (parts.next(), parts.next(), parts.next()) {
                if first == "files" && remainder.is_none() {
                    if head.method == "POST" {
                        return self.upload_skill_file(
                            &decode_path_segment(id),
                            head,
                            body,
                            raw_body.unwrap_or(body.as_bytes()),
                        );
                    }
                } else if first == "files"
                    && let Some(file_path) = remainder
                {
                    let file_path = decode_path_segment(file_path);
                    if head.method == "GET" {
                        return self.skill_file_response(&decode_path_segment(id), &file_path);
                    }
                    if head.method == "DELETE" {
                        return self.delete_skill_file(&decode_path_segment(id), &file_path);
                    }
                }
            }
        }
        if head.method == "POST"
            && let Some((id, action)) = path
                .strip_prefix("/api/knowledge/")
                .and_then(|path| path.split_once('/'))
        {
            return self.update_knowledge(&decode_path_segment(id), action, body);
        }
        if head.method == "GET" && path == "/api/routines" {
            return self.routines_response();
        }
        if head.method == "POST" && path == "/api/routines" {
            return self.add_routine(body);
        }
        if head.method == "GET" && path == "/api/triggers" {
            return self.triggers_response(head);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/triggers/")
        {
            if let Some(id) = rest.strip_suffix("/update") {
                return self.update_trigger(&decode_path_segment(id), body);
            }
            if let Some(id) = rest.strip_suffix("/delete") {
                return self.delete_trigger(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/rotate-secret") {
                return self.rotate_trigger_secret(&decode_path_segment(id));
            }
        }
        if head.method == "POST" && path == "/api/routines/offset" {
            return self.set_routine_offset(body);
        }
        if head.method == "POST" && path == "/api/routines/quiet" {
            return self.set_routine_quiet(body);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/routines/")
        {
            if let Some(id) = rest.strip_suffix("/triggers") {
                return self.add_trigger(&decode_path_segment(id), body);
            }
            if let Some(id) = rest.strip_suffix("/run") {
                return self.run_routine(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/update") {
                return self.update_routine(&decode_path_segment(id), body);
            }
            if let Some(id) = rest.strip_suffix("/delete") {
                return self.remove_routine(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/enable") {
                return self.set_routine_enabled(&decode_path_segment(id), true);
            }
            if let Some(id) = rest.strip_suffix("/disable") {
                return self.set_routine_enabled(&decode_path_segment(id), false);
            }
            if let Some(id) = rest.strip_suffix("/remove") {
                return self.remove_routine(&decode_path_segment(id));
            }
            if let Some(id) = rest.strip_suffix("/catch-up") {
                return self.set_routine_catch_up(&decode_path_segment(id), body);
            }
        }
        if head.method == "GET" && path == "/api/notifications" {
            return self.notifications_response();
        }
        if head.method == "POST" && path == "/api/notifications" {
            return self.save_notifications(body);
        }
        if head.method == "POST" && path == "/api/notifications/test" {
            return self.test_notification();
        }
        if head.method == "POST" && path == "/api/diagnostics/ios" {
            return self.upload_ios_diagnostics(body);
        }
        if head.method == "GET" && path == "/api/devices" {
            return self.devices_response();
        }
        if head.method == "POST" && path == "/api/devices" {
            return self.register_device(body);
        }
        if head.method == "POST"
            && let Some(token) = path
                .strip_prefix("/api/devices/")
                .and_then(|rest| rest.strip_suffix("/remove"))
        {
            return self.remove_device(&decode_path_segment(token));
        }
        if head.method == "GET" && path == "/api/voice" {
            return self.voice_response();
        }
        if head.method == "POST" && path == "/api/voice" {
            return self.save_voice(body);
        }
        if head.method == "POST" && path == "/api/voice/speak" {
            return self.speak(body);
        }
        if path == "/api/councils" || path.starts_with("/api/councils/") {
            return self.councils_route(head, path, body);
        }
        if path == "/api/tasks"
            || path == "/api/workers"
            || path.starts_with("/api/tasks/")
            || path.starts_with("/api/workers/")
        {
            return self.tasks_route(head, path, body);
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/tasks/")
            && let Some(task_id) = rest.strip_suffix("/cancel")
        {
            return self.cancel_task(&decode_path_segment(task_id));
        }
        if head.method == "POST"
            && let Some(rest) = path.strip_prefix("/api/approvals/")
            && let Some((request_id, action)) = rest.rsplit_once('/')
        {
            return self.decide_approval(&decode_path_segment(request_id), action, body);
        }
        Response::error(404, "not_found")
    }

    /// `POST /api/model` — choose the model new conversations use. The worker
    /// applies it before the next conversation is created; Core keeps a live
    /// session on the model it started with.
    fn set_model(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let model = parsed
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if model.chars().count() > 200 || model.chars().any(char::is_control) {
            return Response::json(
                400,
                json!({
                    "error": "invalid_model",
                    "message": "a model name is at most 200 printable characters",
                }),
            );
        }
        {
            let mut guard = self.lock_state();
            guard.model = model.clone();
            guard.bump();
        }
        self.save_state();
        self.events
            .publish("", "", "control", json!({"model": model}));
        Response::json(
            200,
            json!({
                "ok": true,
                "model": model,
                "engineDefault": model.is_empty(),
                "appliesTo": "new conversations",
            }),
        )
    }

    /// `GET /api/tools` — everything this marble can reach for.
    ///
    /// Two owners, one document. Core executes its own coding tools inside the
    /// session; Marble executes the `glass.*` integrations and classifies each
    /// one through the control layer. A surface that shows what an assistant can
    /// do has to show both, and say which one asked permission first.
    fn tools_response(&self) -> Response {
        let (profile, observed) = {
            let guard = self.cached_state();
            (guard.control.profile, guard.engine_tools.clone())
        };
        let governed = crate::tools::document();
        let governed_count = governed.as_array().map(Vec::len).unwrap_or_default();
        Response::json(
            200,
            json!({
                "protocol": "mixed",
                "profile": profile.as_str(),
                "core": {
                    "owner": "core",
                    "nativeTools": true,
                    "observed": observed,
                    "note": "Core runs these inside the session; Marble shows them but does not approve them.",
                },
                "governed": governed,
                "counts": {
                    "governed": governed_count,
                    "observed": observed.len(),
                },
            }),
        )
    }

    /// `GET /api/crates` — the workspace's crates and how this host reaches them.
    fn crates_response(&self) -> Response {
        match &self.crates {
            Some(crates) => Response::json(200, crates.document()),
            // A host started outside a Rust workspace has no map to serve, and
            // saying so beats pretending every workspace has one.
            None => Response::json(
                503,
                json!({
                    "error": "crate_map_unavailable",
                    "message": "this host was not started with a workspace crate map",
                }),
            ),
        }
    }

    /// `GET /api/prism` — the marble roster and what it has done.
    fn prism_response(&self) -> Response {
        let (mut document, tips) = {
            let state = self.cached_state();
            (state.prism_document(), json!(state.tool_tips))
        };
        if let Value::Object(map) = &mut document {
            map.insert("engine".into(), json!(self.prism.is_some()));
            map.insert("toolTips".into(), tips);
        }
        Response::json(200, document)
    }

    /// `POST /api/prism/marbles/{id}/tips/clear` — forget one Marble's tool tips.
    fn clear_tool_tips(&self, id: &str) -> Response {
        let cleared = {
            let mut guard = self.lock_state();
            let cleared = guard.tool_tips.remove(id).is_some();
            let scope = format!("marble:{id}");
            let mut retired = false;
            for rule in &mut guard.learning.rules {
                if rule.kind == "toolTip"
                    && rule.scope == scope
                    && matches!(rule.status.as_str(), "proposed" | "active")
                    && rule.source != "ownerStated"
                {
                    rule.status = "retired".into();
                    retired = true;
                }
            }
            if cleared || retired {
                guard.bump();
            }
            cleared || retired
        };
        if cleared {
            self.save_state();
            self.events
                .publish("", "", "prism", json!({"toolTipsCleared": id}));
            self.events
                .publish("", "", "learning", json!({"toolTipsCleared": id}));
        }
        Response::json(200, json!({"ok": true}))
    }

    /// `GET /api/learning/outcomes?limit=50` — newest bounded task outcomes.
    /// Outcomes contain derived counts and statuses only, never prompt text or
    /// approval payloads.
    fn learning_outcomes_response(&self, head: &RequestHead) -> Response {
        let limit = head
            .query_param("limit")
            .and_then(|raw| raw.parse::<usize>().ok())
            .unwrap_or(50)
            .clamp(1, crate::learning::LEARNING_OUTCOME_LIMIT);
        let guard = self.cached_state();
        let outcomes = guard
            .learning
            .outcomes
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect::<Vec<_>>();
        Response::json(200, json!({"outcomes": outcomes}))
    }

    /// `GET /api/learning/digest` — the batched owner review surface for
    /// proposed rules and skill drafts. Reading the digest never activates,
    /// retires, or otherwise mutates a rule. The proposal batch is always
    /// generated fresh from durable state; when the nightly consolidation has
    /// written its morning narrative, that is the text the owner reads.
    fn learning_digest_response(&self) -> Response {
        let guard = self.cached_state();
        let mut digest = guard.learning.review_digest(now_millis());
        if let Some(nightly) = &guard.learning.digest
            && !nightly.text.is_empty()
        {
            digest.text = nightly.text.clone();
        }
        Response::json(200, json!({"digest": digest}))
    }

    /// `GET /api/learning/rules?status=active&scope=team` — bounded owner review
    /// of durable learned rules. Rules are prompt policy only, never grants.
    fn learning_rules_response(&self, head: &RequestHead) -> Response {
        let status = head.query_param("status");
        if let Some(status) = status.as_deref()
            && !crate::learning::valid_status(status)
        {
            return Response::error(400, "invalid_rule_status");
        }
        let scope = head.query_param("scope");
        if let Some(scope) = scope.as_deref()
            && !crate::learning::valid_scope(scope)
        {
            return Response::error(400, "invalid_rule_scope");
        }
        let guard = self.cached_state();
        let mut rules = guard
            .learning
            .rules
            .iter()
            .filter(|rule| status.as_deref().is_none_or(|status| rule.status == status))
            .filter(|rule| scope.as_deref().is_none_or(|scope| rule.scope == scope))
            .cloned()
            .collect::<Vec<_>>();
        rules.sort_by(|left, right| {
            right
                .last_confirmed_at
                .cmp(&left.last_confirmed_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Response::json(200, json!({"rules": rules}))
    }

    /// `POST /api/learning/rules/{id}/status` — owner approval, retirement, or
    /// rejection of one learned rule.
    fn update_learning_rule_status(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let status = parsed["status"].as_str().unwrap_or_default();
        if !matches!(status, "active" | "retired" | "rejected") {
            return Response::error(400, "invalid_rule_status");
        }
        let updated = {
            let mut guard = self.lock_state();
            if status == "active"
                && guard
                    .learning
                    .rules
                    .iter()
                    .find(|rule| rule.id == id)
                    .and_then(|rule| crate::learning::control_guard_violation(&rule.text))
                    .is_some()
            {
                return Response::error(422, "rule_never_changes_control_state");
            }
            let Some(rule) = guard.learning.set_status(id, status) else {
                return Response::error(404, "unknown_rule");
            };
            // A correction lives in memory as the fast mirror and in the
            // learning store as the canonical rule; ending the canonical rule
            // ends the mirror with it, or the correction would keep applying
            // to the very next turn after the owner just retired it.
            if matches!(status, "retired" | "rejected") {
                forget_linked_corrections(&mut guard, id);
            }
            guard.bump();
            rule
        };
        self.save_state();
        let value = serde_json::to_value(&updated).unwrap_or(Value::Null);
        self.events.publish("", "", "learning.rule", value.clone());
        Response::json(200, value)
    }

    /// `POST /api/learning/dream/run` — admit one consolidation pass now. The
    /// run goes through the same routine admission as the scheduled firing:
    /// the pause queue, the task lifecycle, and the deterministic worker path
    /// all apply exactly as they do at night.
    fn run_dream_now(&self) -> Response {
        let ensured = {
            let mut guard = self.lock_state();
            let changed = crate::dream::ensure_dream_routine(&mut guard);
            if changed {
                guard.bump();
            }
            changed
        };
        if ensured {
            self.save_state();
        }
        self.run_routine(crate::dream::DREAM_ROUTINE_ID)
    }

    /// `POST /api/learning/rules/{id}/undo` — reverse the application of one
    /// learned rule. Because rules only influence prompts and never mutate
    /// permissions, retiring the rule is the complete reversal.
    fn undo_learning_rule(&self, id: &str) -> Response {
        let updated = {
            let mut guard = self.lock_state();
            let Some(rule) = guard.learning.undo(id) else {
                return Response::error(404, "unknown_rule");
            };
            forget_linked_corrections(&mut guard, id);
            guard.bump();
            rule
        };
        self.save_state();
        let value = serde_json::to_value(&updated).unwrap_or(Value::Null);
        self.events.publish("", "", "learning.rule", value.clone());
        Response::json(200, value)
    }

    /// `POST /api/prism/marbles` — add one named marble to the roster.
    fn add_marble(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let field = |key: &str| {
            parsed
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let hue = parsed.get("hue").and_then(Value::as_u64).unwrap_or(0) as u16;
        let marble = {
            let mut guard = self.lock_state();
            let source = if let Some(id) = parsed.get("duplicateId").and_then(Value::as_str) {
                let source = if id == "marble" {
                    guard.prism.default_marble()
                } else if let Some(agent) = guard.prism.get(id) {
                    agent.clone()
                } else {
                    return Response::error(404, "unknown_marble");
                };
                Some(source)
            } else {
                None
            };
            let card = match parse_agent_card(&parsed) {
                Ok(card) => card,
                Err(response) => return response,
            };
            let (role, glyph, hue, workspace, persona, mut card) = match source {
                Some(source) => (
                    source.role,
                    source.glyph,
                    source.hue,
                    String::new(),
                    source.persona,
                    source.card.unwrap_or_default(),
                ),
                None => (
                    field("role"),
                    field("glyph"),
                    hue,
                    field("workspace"),
                    field("persona"),
                    card.unwrap_or_default(),
                ),
            };
            card.in_everyone = false;
            let added =
                match guard
                    .prism
                    .add(&field("name"), &role, &glyph, hue, &workspace, &persona)
                {
                    Ok(marble) => marble.clone(),
                    Err(message) => {
                        return Response::json(
                            400,
                            json!({"error": "invalid_marble", "message": message}),
                        );
                    }
                };
            let added = guard.prism.find_mut(&added.id).expect("just added");
            added.card = Some(card);
            let added = added.clone();
            guard.bump();
            added
        };
        self.save_state();
        self.events
            .publish("", "", "prism", json!({"marble": marble.id, "added": true}));
        let roster = { self.lock_state().prism_document() };
        Response::json(202, json!({"ok": true, "marble": marble, "prism": roster}))
    }

    fn marble_exists(state: &ProductState, marble_id: &str) -> bool {
        marble_id == "marble" || state.prism.get(marble_id).is_some()
    }

    fn open_vault(&self) -> Result<crate::vault::Vault, String> {
        let store = self
            .store
            .as_deref()
            .ok_or_else(|| "credential storage is unavailable".to_string())?;
        let data_dir = store
            .data_dir()
            .ok_or_else(|| "credential storage is unavailable".to_string())?;
        crate::vault::Vault::open(&data_dir.join("vault"))
    }

    fn refresh_connector_config_for_state(
        &self,
        state: &ProductState,
        marble_id: &str,
    ) -> Result<(), String> {
        let Some(store) = self.store.as_deref() else {
            return Err("connector storage is unavailable".into());
        };
        crate::connectors::refresh_connector_config(store, state, marble_id)?;
        Ok(())
    }

    fn refresh_connectors_for(&self, marble_id: &str) -> Result<(), String> {
        let state = self.cached_state();
        self.refresh_connector_config_for_state(&state, marble_id)
    }

    fn restart_connector_marble(&self, marble_id: &str) {
        {
            let mut guard = self.lock_state();
            guard.prism.restart_conversation(marble_id);
            guard.restart_marble_sessions(marble_id);
            guard.bump();
        }
        if let Some(pool) = &self.prism {
            pool.shutdown_marble(marble_id);
        }
    }

    fn refresh_connector_grant_config(&self, grant: &crate::control::ControlGrant) {
        if grant.scope_kind != crate::control::GrantScopeKind::Connector {
            return;
        }
        let Some((connector_id, _)) = grant.scope_value.split_once(':') else {
            return;
        };
        let marble = {
            let guard = self.lock_state();
            guard
                .connectors
                .iter()
                .find(|connector| connector.id == connector_id)
                .map(|connector| connector.marble_id.clone())
        };
        if let Some(marble) = marble {
            let _ = self.refresh_connectors_for(&marble);
        }
    }

    fn credentials_response(&self) -> Response {
        let state = self.cached_state();
        Response::json(200, json!({"credentials": state.credentials}))
            .with_header("Cache-Control", "no-store")
    }

    fn add_credential(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let label = parsed["label"].as_str().unwrap_or_default().trim();
        let kind = parsed["kind"].as_str().unwrap_or_default().trim();
        let secret = parsed["secret"].as_str().unwrap_or_default();
        if !matches!(kind, "token" | "oauth" | "password" | "triggerSecret") {
            return Response::json(400, json!({"error":"invalid_credential_kind"}));
        }
        if secret.is_empty() || secret.len() > crate::connectors::MAX_CREDENTIAL_BYTES {
            return Response::json(400, json!({"error":"invalid_credential_secret"}));
        }
        let owner = parsed["ownerMarbleId"]
            .as_str()
            .map(str::trim)
            .filter(|owner| !owner.is_empty())
            .map(str::to_owned);
        let connector = parsed["connectorId"]
            .as_str()
            .map(str::trim)
            .filter(|connector| !connector.is_empty())
            .map(str::to_owned);
        let origins = match crate::connectors::normalize_credential_origins(parsed.get("origins")) {
            Ok(origins) => origins,
            Err(error) => {
                return Response::json(
                    400,
                    json!({"error":"invalid_credential_origins","message":error}),
                );
            }
        };
        let metadata = {
            let guard = self.lock_state();
            if let Some(owner) = owner.as_deref()
                && !Self::marble_exists(&guard, owner)
            {
                return Response::error(404, "unknown_marble");
            }
            if let Some(connector_id) = connector.as_deref()
                && !guard.connectors.iter().any(|item| item.id == connector_id)
            {
                return Response::error(404, "unknown_connector");
            }
            match crate::connectors::new_credential(
                label,
                kind,
                owner,
                connector,
                parsed["expiresAt"].as_u64(),
                origins,
            ) {
                Ok(metadata) => metadata,
                Err(error) => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_credential","message":error}),
                    );
                }
            }
        };
        let vault = match self.open_vault() {
            Ok(vault) => vault,
            Err(error) => {
                return Response::json(503, json!({"error":"vault_unavailable","message":error}));
            }
        };
        if let Err(error) = vault.put(&metadata.id, secret.as_bytes()) {
            return Response::json(500, json!({"error":"vault_write_failed","message":error}));
        }
        let snapshot = {
            let mut guard = self.lock_state();
            guard.credentials.push(metadata.clone());
            guard.bump();
            guard.clone()
        };
        let _ = snapshot;
        self.save_state();
        self.events.publish(
            "",
            "",
            "credential.created",
            json!({"credential": metadata}),
        );
        Response::json(200, json!({"ok":true,"credential":metadata}))
            .with_header("Cache-Control", "no-store")
    }

    fn update_credential(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let new_secret = parsed.get("secret").and_then(Value::as_str);
        if let Some(secret) = new_secret
            && (secret.is_empty() || secret.len() > crate::connectors::MAX_CREDENTIAL_BYTES)
        {
            return Response::json(400, json!({"error":"invalid_credential_secret"}));
        }
        if !self
            .lock_state()
            .credentials
            .iter()
            .any(|credential| credential.id == id)
        {
            return Response::error(404, "unknown_credential");
        }
        let updated_label = if let Some(label) = parsed["label"].as_str() {
            let label = label.trim();
            if label.is_empty() || label.chars().count() > 160 {
                return Response::json(400, json!({"error":"invalid_credential_label"}));
            }
            Some(label.to_string())
        } else {
            None
        };
        let updated_origins = if parsed.get("origins").is_some() {
            match crate::connectors::normalize_credential_origins(parsed.get("origins")) {
                Ok(origins) => Some(origins),
                Err(error) => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_credential_origins","message":error}),
                    );
                }
            }
        } else {
            None
        };
        if let Some(secret) = new_secret {
            let vault = match self.open_vault() {
                Ok(vault) => vault,
                Err(error) => {
                    return Response::json(
                        503,
                        json!({"error":"vault_unavailable","message":error}),
                    );
                }
            };
            if let Err(error) = vault.put(id, secret.as_bytes()) {
                return Response::json(500, json!({"error":"vault_write_failed","message":error}));
            }
        }
        let outcome = {
            let mut guard = self.lock_state();
            let Some(credential) = guard
                .credentials
                .iter_mut()
                .find(|credential| credential.id == id)
            else {
                return Response::error(404, "unknown_credential");
            };
            if let Some(label) = updated_label {
                credential.label = label;
            }
            if let Some(expires) = parsed.get("expiresAt") {
                credential.expires_at = if expires.is_null() {
                    None
                } else {
                    expires.as_u64()
                };
            }
            if let Some(origins) = updated_origins {
                credential.origins = origins;
            }
            credential.updated_at = crate::worker::now_millis();
            let cloned = credential.clone();
            guard.bump();
            cloned
        };
        self.save_state();
        self.events
            .publish("", "", "credential.updated", json!({"credential": outcome}));
        Response::json(200, json!({"ok":true,"credential":outcome}))
            .with_header("Cache-Control", "no-store")
    }

    fn delete_credential(&self, id: &str) -> Response {
        let state = self.lock_state();
        let connector_uses = state.connectors.iter().any(|connector| {
            crate::connectors::credential_references(connector)
                .iter()
                .any(|used| used == id)
        });
        let trigger_uses = state.routines.triggers.iter().any(|trigger| {
            crate::connectors::credential_id_from_ref(&trigger.secret_ref) == Some(id)
                || trigger.config["credentialRef"]
                    .as_str()
                    .and_then(crate::connectors::credential_id_from_ref)
                    == Some(id)
        });
        drop(state);
        if connector_uses || trigger_uses {
            return Response::json(409, json!({"error":"credential_in_use","credentialId":id}));
        }
        let removed = {
            let mut guard = self.lock_state();
            let before = guard.credentials.len();
            guard.credentials.retain(|credential| credential.id != id);
            let removed = before != guard.credentials.len();
            if removed {
                guard.bump();
            }
            removed
        };
        if !removed {
            return Response::error(404, "unknown_credential");
        }
        if let Ok(vault) = self.open_vault() {
            let _ = vault.delete(id);
        }
        self.save_state();
        self.events
            .publish("", "", "credential.deleted", json!({"credentialId": id}));
        Response::json(200, json!({"ok":true,"deleted":true}))
    }

    fn rotate_credential(&self, id: &str, body: &str) -> Response {
        let parsed: Value = serde_json::from_str(body).unwrap_or_else(|_| json!({}));
        if !self
            .lock_state()
            .credentials
            .iter()
            .any(|credential| credential.id == id)
        {
            return Response::error(404, "unknown_credential");
        }
        let vault = match self.open_vault() {
            Ok(vault) => vault,
            Err(error) => {
                return Response::json(503, json!({"error":"vault_unavailable","message":error}));
            }
        };
        let secret = match parsed["secret"].as_str() {
            Some(secret)
                if !secret.is_empty()
                    && secret.len() <= crate::connectors::MAX_CREDENTIAL_BYTES =>
            {
                secret.as_bytes().to_vec()
            }
            Some(_) => return Response::json(400, json!({"error":"invalid_credential_secret"})),
            None => match vault.get(id) {
                Ok(secret) => secret,
                Err(_) => return Response::error(404, "unknown_credential"),
            },
        };
        if let Err(error) = vault.put(id, &secret) {
            return Response::json(500, json!({"error":"vault_write_failed","message":error}));
        }
        let outcome = {
            let mut guard = self.lock_state();
            let Some(credential) = guard
                .credentials
                .iter_mut()
                .find(|credential| credential.id == id)
            else {
                return Response::error(404, "unknown_credential");
            };
            credential.updated_at = crate::worker::now_millis();
            let cloned = credential.clone();
            guard.bump();
            cloned
        };
        self.save_state();
        self.events
            .publish("", "", "credential.rotated", json!({"credential": outcome}));
        Response::json(200, json!({"ok":true,"credential":outcome}))
    }

    fn connectors_response(&self, head: &RequestHead) -> Response {
        let marble = head.query_param("marbleId");
        let state = self.cached_state();
        let connectors: Vec<&crate::connectors::Connector> = state
            .connectors
            .iter()
            .filter(|connector| marble.as_deref().is_none_or(|id| connector.marble_id == id))
            .collect();
        Response::json(200, json!({"connectors": connectors}))
            .with_header("Cache-Control", "no-store")
    }

    fn connector_input_credential_ids(
        credential_ref: Option<&str>,
        transport: &crate::connectors::ConnectorTransport,
    ) -> Result<Vec<String>, Response> {
        let mut ids = Vec::new();
        if let Some(reference) = credential_ref {
            if crate::connectors::credential_id_from_ref(reference).is_none() {
                return Err(Response::json(
                    400,
                    json!({"error":"invalid_credential_ref"}),
                ));
            }
            crate::connectors::scan_credential_references(reference, &mut ids);
        }
        for value in transport.env.values().chain(transport.headers.values()) {
            crate::connectors::scan_credential_references(value, &mut ids);
        }
        Ok(ids)
    }

    /// Validate every vault reference a connector can cause the trusted bridge
    /// to resolve, including references embedded inside env/header values.
    /// Ownership is part of the security boundary: one Marble cannot mint a
    /// broker ticket for another Marble's credential merely by naming its id.
    fn validate_connector_credentials(
        state: &ProductState,
        marble_id: &str,
        connector_id: &str,
        credential_ref: Option<&str>,
        transport: &crate::connectors::ConnectorTransport,
    ) -> Result<Vec<String>, Response> {
        let ids = Self::connector_input_credential_ids(credential_ref, transport)?;
        let now = crate::worker::now_millis();
        for id in &ids {
            let Some(credential) = state
                .credentials
                .iter()
                .find(|credential| credential.id == *id)
            else {
                return Err(Response::error(404, "unknown_credential"));
            };
            if credential.expires_at.is_some_and(|expires| expires <= now) {
                return Err(Response::json(
                    409,
                    json!({"error":"expired_credential","credentialId":id}),
                ));
            }
            if credential
                .owner_marble_id
                .as_deref()
                .is_some_and(|owner| owner != marble_id)
            {
                return Err(Response::json(
                    409,
                    json!({"error":"credential_owner_mismatch","credentialId":id}),
                ));
            }
            if credential
                .connector_id
                .as_deref()
                .is_some_and(|connector| connector != connector_id)
            {
                return Err(Response::json(
                    409,
                    json!({"error":"credential_in_use","credentialId":id}),
                ));
            }
        }
        Ok(ids)
    }

    fn link_connector_credentials(
        state: &mut ProductState,
        marble_id: &str,
        connector_id: &str,
        credential_ids: &[String],
    ) {
        for id in credential_ids {
            if let Some(credential) = state
                .credentials
                .iter_mut()
                .find(|credential| credential.id == *id)
            {
                if credential.owner_marble_id.is_none() {
                    credential.owner_marble_id = Some(marble_id.to_string());
                }
                if credential.connector_id.is_none() {
                    credential.connector_id = Some(connector_id.to_string());
                }
                credential.updated_at = crate::worker::now_millis();
            }
        }
    }

    fn default_connector_transport(kind: &str) -> Option<crate::connectors::ConnectorTransport> {
        if crate::oauth::OAuthProvider::for_connector_kind(kind).is_some() {
            return Some(crate::oauth::default_transport());
        }
        None
    }

    fn parse_connector_input(
        &self,
        parsed: &Value,
    ) -> Result<crate::connectors::ConnectorInputParts, Response> {
        let synthetic = json!({
            "kind": parsed["kind"],
            "name": parsed["name"],
            "transport": parsed["transport"],
            "url": parsed["url"],
        });
        if parsed.get("transport").is_none_or(Value::is_null) {
            let kind = parsed["kind"].as_str().unwrap_or_default();
            let Some(transport) = Self::default_connector_transport(kind) else {
                return Err(Response::json(
                    400,
                    json!({"error":"transport_required","message":"custom MCP connectors require a transport object"}),
                ));
            };
            let name = parsed["name"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_string();
            if name.is_empty() {
                return Err(Response::json(400, json!({"error":"invalid_connector"})));
            }
            let url = parsed["url"].as_str().map(str::to_owned);
            let credential = parsed["credentialRef"].as_str().map(str::to_owned);
            return Ok((kind.into(), name, transport, url, credential));
        }
        let (kind, name, transport, url) = crate::connectors::validate_connector_shape(&synthetic)
            .map_err(|message| {
                Response::json(400, json!({"error":"invalid_connector","message":message}))
            })?;
        let credential = parsed["credentialRef"].as_str().map(str::to_owned);
        Ok((kind, name, transport, url, credential))
    }

    fn valid_connector_scopes(parsed: &Value) -> Result<Vec<String>, Response> {
        let mut scopes = Vec::new();
        if let Some(values) = parsed.get("scopes") {
            let Some(values) = values.as_array() else {
                return Err(Response::json(
                    400,
                    json!({"error":"invalid_connector_scopes"}),
                ));
            };
            for value in values {
                let Some(scope) = value.as_str() else {
                    return Err(Response::json(
                        400,
                        json!({"error":"invalid_connector_scopes"}),
                    ));
                };
                let scope = scope.trim();
                let valid = !scope.is_empty()
                    && scope.chars().count() <= 256
                    && scope.chars().all(|character| !character.is_control());
                if !valid || scopes.len() >= 32 || scopes.iter().any(|existing| existing == scope) {
                    return Err(Response::json(
                        400,
                        json!({"error":"invalid_connector_scopes"}),
                    ));
                }
                scopes.push(scope.to_string());
            }
        }
        Ok(scopes)
    }

    fn add_connector(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let marble_id = parsed["marbleId"].as_str().unwrap_or("marble").to_string();
        let (kind, name, transport, url, credential_ref) = match self.parse_connector_input(&parsed)
        {
            Ok(parts) => parts,
            Err(response) => return response,
        };
        let scopes = match Self::valid_connector_scopes(&parsed) {
            Ok(scopes) => scopes,
            Err(response) => return response,
        };
        let mut connector = crate::connectors::new_connector(
            &marble_id,
            &kind,
            &name,
            transport,
            url,
            credential_ref,
        );
        connector.scopes = scopes;
        {
            let mut guard = self.lock_state();
            if !Self::marble_exists(&guard, &marble_id) {
                return Response::error(404, "unknown_marble");
            }
            if guard.connectors.len() >= crate::connectors::MAX_CONNECTORS {
                return Response::json(400, json!({"error":"connector_limit"}));
            }
            let before = guard.clone();
            let credential_ids = match Self::validate_connector_credentials(
                &guard,
                &marble_id,
                &connector.id,
                connector.credential_ref.as_deref(),
                &connector.transport,
            ) {
                Ok(ids) => ids,
                Err(response) => return response,
            };
            Self::link_connector_credentials(
                &mut guard,
                &marble_id,
                &connector.id,
                &credential_ids,
            );
            guard.connectors.push(connector.clone());
            guard.bump();
            let prospective = guard.clone();
            if let Err(error) = self.refresh_connector_config_for_state(&prospective, &marble_id) {
                *guard = before;
                return Response::json(
                    503,
                    json!({"error":"connector_config_failed","message":error}),
                );
            }
        }
        self.restart_connector_marble(&marble_id);
        self.save_state();
        self.events
            .publish("", "", "connector.created", json!({"connector": connector}));
        Response::json(202, json!({"ok":true,"connector":connector}))
            .with_header("Cache-Control", "no-store")
    }

    fn connector_by_id(&self, id: &str) -> Option<crate::connectors::Connector> {
        self.cached_state()
            .connectors
            .iter()
            .find(|connector| connector.id == id)
            .cloned()
    }

    fn update_connector(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let (marble_id, outcome) = {
            let mut guard = self.lock_state();
            let Some(index) = guard
                .connectors
                .iter()
                .position(|connector| connector.id == id)
            else {
                return Response::error(404, "unknown_connector");
            };
            let before = guard.clone();
            let mut connector = guard.connectors[index].clone();
            let marble_id = connector.marble_id.clone();
            if let Some(name) = parsed["name"].as_str() {
                if name.trim().is_empty() || name.chars().count() > 160 {
                    return Response::json(400, json!({"error":"invalid_connector_name"}));
                }
                connector.name = name.trim().into();
            }
            if let Some(enabled) = parsed["enabled"].as_bool() {
                connector.enabled = enabled;
            }
            if let Some(scopes_value) = parsed.get("scopes") {
                let scopes_input = json!({"scopes": scopes_value});
                match Self::valid_connector_scopes(&scopes_input) {
                    Ok(scopes) => connector.scopes = scopes,
                    Err(response) => return response,
                }
            }
            if let Some(value) = parsed.get("credentialRef") {
                connector.credential_ref = if value.is_null() {
                    None
                } else if let Some(reference) = value.as_str() {
                    Some(reference.to_string())
                } else {
                    return Response::json(400, json!({"error":"invalid_credential_ref"}));
                };
            }

            let transport_value = if parsed
                .get("transport")
                .is_some_and(|value| !value.is_null())
            {
                parsed["transport"].clone()
            } else {
                match serde_json::to_value(&connector.transport) {
                    Ok(value) => value,
                    Err(_) => {
                        return Response::json(
                            500,
                            json!({"error":"connector_transport_encode_failed"}),
                        );
                    }
                }
            };
            let url_value = if let Some(value) = parsed.get("url") {
                value.clone()
            } else {
                connector.url.as_deref().into()
            };
            let synthetic = json!({
                "kind": connector.kind,
                "name": connector.name,
                "transport": transport_value,
                "url": url_value,
            });
            let (_, _, transport, url) =
                match crate::connectors::validate_connector_shape(&synthetic) {
                    Ok(parts) => parts,
                    Err(message) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_connector","message":message}),
                        );
                    }
                };
            connector.transport = transport;
            connector.url = url;

            let credential_ids = match Self::validate_connector_credentials(
                &guard,
                &marble_id,
                &connector.id,
                connector.credential_ref.as_deref(),
                &connector.transport,
            ) {
                Ok(ids) => ids,
                Err(response) => return response,
            };
            for credential in guard.credentials.iter_mut().filter(|credential| {
                credential.connector_id.as_deref() == Some(connector.id.as_str())
            }) {
                if !credential_ids.iter().any(|id| id == &credential.id) {
                    credential.connector_id = None;
                    credential.updated_at = crate::worker::now_millis();
                }
            }
            Self::link_connector_credentials(
                &mut guard,
                &marble_id,
                &connector.id,
                &credential_ids,
            );
            connector.auth.status = crate::connectors::initial_auth_status(&connector);
            connector.auth.message.clear();
            connector.updated_at = crate::worker::now_millis();
            guard.connectors[index] = connector.clone();
            guard.bump();
            let prospective = guard.clone();
            if let Err(error) = self.refresh_connector_config_for_state(&prospective, &marble_id) {
                *guard = before;
                return Response::json(
                    503,
                    json!({"error":"connector_config_failed","message":error}),
                );
            }
            (marble_id, connector)
        };
        self.restart_connector_marble(&marble_id);
        self.save_state();
        self.events
            .publish("", "", "connector.updated", json!({"connector": outcome}));
        Response::json(200, json!({"ok":true,"connector":outcome}))
    }

    /// `POST /api/media/uploads` — owner-initiated Drive upload. The request
    /// carries only metadata; bytes stream from validated local storage on a
    /// background thread so one large upload does not hold the HTTP connection.
    fn start_media_upload(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        if !parsed.is_object() {
            return Response::json(
                400,
                json!({"error":"invalid_upload","message":"upload body must be an object"}),
            );
        }
        let Some(store) = self.store.clone() else {
            return Response::json(503, json!({"error":"storage_unavailable"}));
        };
        let connector_id = parsed["connector"].as_str().unwrap_or_default().trim();
        if connector_id.is_empty() {
            return Response::json(
                400,
                json!({"error":"invalid_upload","message":"connector is required"}),
            );
        }
        let workspace = self.terminals.workspace().to_path_buf();
        let prepared = {
            let state = self.lock_state();
            let Some(connector) = state
                .connectors
                .iter()
                .find(|connector| connector.id == connector_id)
            else {
                return Response::error(404, "unknown_connector");
            };
            let marble_id = connector.marble_id.clone();
            crate::media::prepare_drive_upload(
                &state, &store, &workspace, None, &marble_id, &parsed,
            )
        };
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                return Response::json(400, json!({"error":"invalid_upload","message":error}));
            }
        };

        loop {
            let active = self.media_uploads_active.load(Ordering::SeqCst);
            if active >= crate::media::owner_upload_limit() {
                return Response::json(429, json!({"error":"too_many_uploads"}));
            }
            if self
                .media_uploads_active
                .compare_exchange_weak(active, active + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                break;
            }
        }
        let guard = ActiveMediaUpload {
            active: self.media_uploads_active.clone(),
        };
        let upload_id = format!("upload-{}", crate::next_request_id());
        let upload = json!({
            "id": upload_id,
            "connectorId": prepared.connector.id.clone(),
            "name": prepared.name.clone(),
            "receivedBytes": 0,
            "totalBytes": prepared.size_bytes,
            "status": "queued",
        });
        let events = self.events.clone();
        let thread_upload_id = upload_id.clone();
        std::thread::spawn(move || {
            let _guard = guard;
            let _ = crate::media::run_drive_upload(
                &store,
                prepared,
                &events,
                "",
                &thread_upload_id,
                &thread_upload_id,
            );
        });
        Response::json(202, json!({"ok":true,"upload":upload}))
    }

    /// `GET /api/pages` — owner-visible summaries with optional marble and
    /// conversation filters. Blocks stay out of list rows so one dashboard does
    /// not make every page-list response large.
    fn pages_response(&self, head: &RequestHead) -> Response {
        let marble = head.query_param("marbleId");
        let conversation = head.query_param("conversationId");
        let state = self.lock_state();
        let pages: Vec<Value> = state
            .pages
            .iter()
            .filter(|page| {
                marble
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .is_none_or(|id| page.marble_id == id)
                    && conversation
                        .as_deref()
                        .filter(|id| !id.is_empty())
                        .is_none_or(|id| page.conversation_id == id)
            })
            .map(crate::pages::Page::summary)
            .collect();
        Response::json(200, json!({"pages":pages}))
    }

    fn page_response(&self, id: &str) -> Response {
        let state = self.lock_state();
        state
            .pages
            .iter()
            .find(|page| page.id == id)
            .map(|page| Response::json(200, json!({"page":page.document()})))
            .unwrap_or_else(|| Response::error(404, "unknown_page"))
    }

    /// `GET /api/pages/shared/{shareToken}` without cookie auth. The token is
    /// a capability for exactly one visibility=shared page; private pages and
    /// revoked tokens are indistinguishable from unknown pages.
    fn shared_page(&self, token: &str) -> Response {
        if token.is_empty() || token.len() > 256 {
            return Response::error(404, "unknown_page");
        }
        let state = self.lock_state();
        state
            .pages
            .iter()
            .find(|page| {
                page.visibility == crate::pages::PAGE_VISIBILITY_SHARED
                    && page
                        .share_token
                        .as_deref()
                        .is_some_and(|expected| crate::pages::share_token_matches(expected, token))
            })
            .map(|page| {
                Response::json(200, json!({"page":page.public_document()}))
                    .with_header("Cache-Control", "no-store")
            })
            .unwrap_or_else(|| Response::error(404, "unknown_page"))
    }

    fn invalid_page(message: impl Into<String>) -> Response {
        Response::json(
            400,
            json!({"error":"invalid_page","message":message.into()}),
        )
    }

    /// `POST /api/pages` — owner-created page. Marble-created pages normally
    /// arrive through `glass.page.create`; both paths share one durable shape.
    fn create_page(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(object) = parsed.as_object() else {
            return Self::invalid_page("page body must be an object");
        };
        let marble_id = match object.get("marbleId") {
            None | Some(Value::Null) => "marble".to_string(),
            Some(Value::String(id)) if !id.trim().is_empty() => id.trim().to_string(),
            Some(_) => return Self::invalid_page("marbleId must be a non-empty string"),
        };
        let Some(title) = object.get("title").and_then(Value::as_str) else {
            return Self::invalid_page("title is required");
        };
        let Some(kind) = object.get("kind").and_then(Value::as_str) else {
            return Self::invalid_page("kind is required");
        };
        let blocks = match crate::pages::parse_blocks(object.get("blocks")) {
            Ok(blocks) => blocks,
            Err(message) => return Self::invalid_page(message),
        };
        let visibility = match object.get("visibility") {
            None | Some(Value::Null) => None,
            Some(Value::String(visibility)) => Some(visibility.as_str()),
            Some(_) => return Self::invalid_page("visibility must be private or shared"),
        };
        let requested_conversation = match object.get("conversationId") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) => {
                let id = id.trim();
                if id.chars().count() > 200 || id.chars().any(|character| character.is_control()) {
                    return Self::invalid_page("conversationId is invalid");
                }
                (!id.is_empty()).then(|| id.to_string())
            }
            Some(_) => return Self::invalid_page("conversationId must be a string"),
        };
        let page = {
            let mut state = self.lock_state();
            if state.pages.len() >= crate::pages::MAX_PAGES {
                return Response::json(409, json!({"error":"page_limit"}));
            }
            if !crate::channels::valid_marble_id(&state, &marble_id) {
                return Response::error(404, "unknown_marble");
            }
            let conversation_id = requested_conversation.unwrap_or_else(|| {
                state
                    .prism
                    .get(&marble_id)
                    .map(|marble| marble.conversation_id.clone())
                    .filter(|id| !id.is_empty())
                    .or_else(|| {
                        state
                            .conversations
                            .iter()
                            .find(|conversation| !conversation.archived)
                            .map(|conversation| conversation.id.clone())
                    })
                    .unwrap_or_default()
            });
            let page = match crate::pages::build_page(
                &marble_id,
                &conversation_id,
                title,
                kind,
                blocks,
                visibility,
            ) {
                Ok(page) => page,
                Err(message) => return Self::invalid_page(message),
            };
            state.pages.push(page.clone());
            state.bump();
            page
        };
        self.save_state();
        self.events
            .publish("", "", "page.created", json!({"page":page.document()}));
        Response::json(202, json!({"ok":true,"page":page.document()}))
    }

    /// `POST /api/pages/{id}/update` — revision-checked owner update. A stale
    /// revision is a conflict rather than a silent last-write-wins overwrite.
    fn update_page(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(object) = parsed.as_object() else {
            return Self::invalid_page("page body must be an object");
        };
        let Some(revision) = object.get("revision").and_then(Value::as_u64) else {
            return Self::invalid_page("revision is required");
        };
        let title = match object.get("title") {
            None | Some(Value::Null) => None,
            Some(Value::String(title)) => Some(title.as_str()),
            Some(_) => return Self::invalid_page("title must be a string"),
        };
        let blocks = match object.get("blocks") {
            None => None,
            Some(value) => match crate::pages::parse_blocks(Some(value)) {
                Ok(blocks) => Some(blocks),
                Err(message) => return Self::invalid_page(message),
            },
        };
        let visibility = match object.get("visibility") {
            None | Some(Value::Null) => None,
            Some(Value::String(visibility)) => Some(visibility.as_str()),
            Some(_) => return Self::invalid_page("visibility must be private or shared"),
        };
        let (page, changed) = {
            let mut state = self.lock_state();
            let Some(index) = state.pages.iter().position(|page| page.id == id) else {
                return Response::error(404, "unknown_page");
            };
            if state.pages[index].revision != revision {
                return Response::json(
                    409,
                    json!({
                        "error":"page_revision_conflict",
                        "message":"the page changed; fetch it again and retry with the current revision",
                        "page":state.pages[index].summary()
                    }),
                );
            }
            let changed = match crate::pages::apply_update(
                &mut state.pages[index],
                title,
                blocks,
                visibility,
            ) {
                Ok(changed) => changed,
                Err(message) => return Self::invalid_page(message),
            };
            if changed {
                state.bump();
            }
            (state.pages[index].clone(), changed)
        };
        if changed {
            self.save_state();
            self.events
                .publish("", "", "page.updated", json!({"page":page.document()}));
        }
        Response::json(
            200,
            json!({"ok":true,"changed":changed,"page":page.document()}),
        )
    }

    fn delete_page(&self, id: &str) -> Response {
        let page = {
            let mut state = self.lock_state();
            let Some(index) = state.pages.iter().position(|page| page.id == id) else {
                return Response::error(404, "unknown_page");
            };
            let page = state.pages.remove(index);
            state.bump();
            page
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            "page.deleted",
            json!({"pageId":page.id,"marbleId":page.marble_id}),
        );
        Response::json(200, json!({"ok":true,"deleted":true}))
    }

    fn channel_bool_field(
        object: &serde_json::Map<String, Value>,
        key: &str,
        default: bool,
    ) -> Result<bool, String> {
        match object.get(key) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => Err(format!("{key} must be a boolean")),
        }
    }

    /// Validate Slack runtime credentials and resolve the inbound filter for
    /// owner configuration. `#name` resolution is a bounded owner-initiated
    /// Slack lookup; inbound request handling uses only the cached id.
    fn validate_slack_channel_runtime(
        &self,
        state: &ProductState,
        channel: &crate::channels::Channel,
    ) -> Result<Option<String>, String> {
        if channel.kind != crate::slack::CHANNEL_KIND_SLACK {
            return Ok(None);
        }
        let store = self
            .store
            .as_deref()
            .ok_or_else(|| "credential storage is unavailable".to_string())?;
        let connector = crate::channels::channel_connector(state, channel)?
            .ok_or_else(|| "the channel has no Slack connector".to_string())?;
        let credentials = crate::slack::slack_credentials(store, state, connector)?;
        if channel.inbound.enabled && credentials.signing_secret.is_none() {
            return Err("Slack inbound requires a signing secret in the channel credential".into());
        }
        crate::slack::resolve_slack_channel_filter(
            store,
            state,
            channel,
            &channel.inbound.address_or_channel,
        )
    }

    fn channels_response(&self) -> Response {
        let state = self.lock_state();
        let channels: Vec<Value> = state
            .channels
            .iter()
            .map(crate::channels::Channel::document)
            .collect();
        Response::json(200, json!({"channels":channels}))
    }

    /// `POST /api/channels` — create one durable email or Slack channel.
    /// Email inbound remains disabled; Slack inbound is backed by signature
    /// verification rather than the opaque path alone.
    fn create_channel(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(object) = parsed.as_object() else {
            return Response::error(400, "invalid_channel");
        };
        let kind = match object.get("kind") {
            Some(Value::String(kind)) => kind.trim().to_ascii_lowercase(),
            _ => return Response::json(400, json!({"error":"invalid_channel_kind"})),
        };
        if !matches!(
            kind.as_str(),
            crate::channels::CHANNEL_KIND_EMAIL | crate::slack::CHANNEL_KIND_SLACK
        ) {
            return Response::json(
                400,
                json!({"error":"unsupported_channel_kind","message":"supported channel kinds are email and slack"}),
            );
        }
        let marble_id = match object.get("marbleId") {
            None | Some(Value::Null) => "marble".to_string(),
            Some(Value::String(id)) if !id.trim().is_empty() => id.trim().to_string(),
            _ => return Response::json(400, json!({"error":"invalid_channel_marble"})),
        };
        let enabled = match object.get("enabled") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(enabled)) => *enabled,
            Some(_) => return Response::json(400, json!({"error":"invalid_channel_enabled"})),
        };
        let name = match object.get("name").and_then(Value::as_str) {
            Some(name) => match crate::channels::validate_channel_name(name) {
                Ok(name) => name,
                Err(message) => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_channel_name","message":message}),
                    );
                }
            },
            None => return Response::json(400, json!({"error":"invalid_channel_name"})),
        };
        let connector_id = match object.get("connectorId") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.trim().is_empty() => Some(id.trim().to_string()),
            Some(Value::String(_)) => None,
            Some(_) => return Response::json(400, json!({"error":"invalid_channel_connector"})),
        };
        if object
            .get("inbound")
            .is_some_and(|value| !value.is_object() && !value.is_null())
        {
            return Response::json(400, json!({"error":"invalid_channel_inbound"}));
        }
        if object
            .get("outbound")
            .is_some_and(|value| !value.is_object() && !value.is_null())
        {
            return Response::json(400, json!({"error":"invalid_channel_outbound"}));
        }
        let empty_object = serde_json::Map::new();
        let inbound_map = object
            .get("inbound")
            .and_then(Value::as_object)
            .unwrap_or(&empty_object);
        let outbound_map = object
            .get("outbound")
            .and_then(Value::as_object)
            .unwrap_or(&empty_object);
        let inbound_enabled = match Self::channel_bool_field(inbound_map, "enabled", false) {
            Ok(enabled) => enabled,
            Err(message) => {
                return Response::json(
                    400,
                    json!({"error":"invalid_channel_inbound","message":message}),
                );
            }
        };
        let inbound_address = match inbound_map.get("addressOrChannel") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(address)) => {
                let validated = if kind == crate::slack::CHANNEL_KIND_SLACK {
                    crate::slack::validate_optional_slack_target(address)
                } else {
                    crate::email::validate_email_inbound_filter(address)
                };
                match validated {
                    Ok(address) => address,
                    Err(message) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_channel_inbound_address","message":message}),
                        );
                    }
                }
            }
            Some(_) => {
                return Response::json(400, json!({"error":"invalid_channel_inbound_address"}));
            }
        };
        let outbound_target = match outbound_map.get("defaultTarget") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(target)) => {
                match crate::channels::validate_optional_target_for_channel(&kind, target) {
                    Ok(target) => target,
                    Err(message) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_channel_target","message":message}),
                        );
                    }
                }
            }
            Some(_) => return Response::json(400, json!({"error":"invalid_channel_target"})),
        };
        let send_as_user = match Self::channel_bool_field(outbound_map, "sendAsUser", false) {
            Ok(value) => value,
            Err(message) => {
                return Response::json(
                    400,
                    json!({"error":"invalid_channel_outbound","message":message}),
                );
            }
        };
        if send_as_user && kind == crate::slack::CHANNEL_KIND_SLACK {
            return Response::json(
                400,
                json!({"error":"invalid_channel_outbound","message":"Slack channels send with the configured bot token, not as the owner user"}),
            );
        }
        let (mut channel, validation_state) = {
            let guard = self.lock_state();
            if guard.channels.len() >= crate::channels::MAX_CHANNELS {
                return Response::json(409, json!({"error":"channel_limit"}));
            }
            if !crate::channels::valid_marble_id(&guard, &marble_id) {
                return Response::error(404, "unknown_marble");
            }
            if let Some(connector_id) = connector_id.as_deref()
                && let Err(message) = crate::channels::validate_channel_connector(
                    &guard,
                    &marble_id,
                    connector_id,
                    &kind,
                )
            {
                return Response::json(
                    400,
                    json!({"error":"invalid_channel_connector","message":message}),
                );
            }
            let now = now_millis();
            let id = format!("channel-{}", crate::next_request_id());
            let is_slack = kind == crate::slack::CHANNEL_KIND_SLACK;
            let channel = crate::channels::Channel {
                id: id.clone(),
                marble_id,
                kind,
                name,
                enabled,
                connector_id,
                inbound: crate::channels::ChannelInbound {
                    enabled: inbound_enabled,
                    address_or_channel: inbound_address,
                    webhook_path: is_slack.then(|| format!("/api/channel-events/{id}")),
                    resolved_channel_id: None,
                    processed_events: Vec::new(),
                    email_initialized: false,
                    next_email_poll_at: 0,
                },
                outbound: crate::channels::ChannelOutbound {
                    default_target: outbound_target,
                    send_as_user,
                },
                created_at: now,
                updated_at: now,
                last_error: String::new(),
            };
            let validation_state = if is_slack {
                slack_channel_validation_state(&guard)
            } else {
                ProductState::default()
            };
            (channel, validation_state)
        };
        // Slack `#name` resolution and credential inspection may perform
        // bounded provider/vault I/O. Run them after dropping the product-state
        // lock, then repeat the cheap shape validation before insertion.
        if channel.kind == crate::slack::CHANNEL_KIND_SLACK {
            match self.validate_slack_channel_runtime(&validation_state, &channel) {
                Ok(resolved) => channel.inbound.resolved_channel_id = resolved,
                Err(message) => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_channel_connector","message":glass_redaction::redact_text(&message)}),
                    );
                }
            }
        }
        let channel = {
            let mut guard = self.lock_state();
            if guard.channels.len() >= crate::channels::MAX_CHANNELS {
                return Response::json(409, json!({"error":"channel_limit"}));
            }
            if !crate::channels::valid_marble_id(&guard, &channel.marble_id) {
                return Response::error(404, "unknown_marble");
            }
            if let Some(connector_id) = channel.connector_id.as_deref()
                && let Err(message) = crate::channels::validate_channel_connector(
                    &guard,
                    &channel.marble_id,
                    connector_id,
                    &channel.kind,
                )
            {
                return Response::json(
                    400,
                    json!({"error":"invalid_channel_connector","message":message}),
                );
            }
            guard.channels.push(channel.clone());
            guard.bump();
            channel
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            "channel.created",
            json!({"channel":channel.document()}),
        );
        Response::json(202, json!({"ok":true,"channel":channel.document()}))
    }

    /// `POST /api/channels/{id}/update` — patch channel routing metadata.
    fn update_channel(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(object) = parsed.as_object() else {
            return Response::error(400, "invalid_channel");
        };
        let (mut channel, validation_state, original_channel) = {
            let guard = self.lock_state();
            let Some(index) = guard.channels.iter().position(|channel| channel.id == id) else {
                return Response::error(404, "unknown_channel");
            };
            let original_channel = guard.channels[index].clone();
            let mut channel = original_channel.clone();
            if let Some(value) = object.get("name") {
                match value.as_str().map(crate::channels::validate_channel_name) {
                    Some(Ok(name)) => channel.name = name,
                    Some(Err(message)) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_channel_name","message":message}),
                        );
                    }
                    None => return Response::json(400, json!({"error":"invalid_channel_name"})),
                }
            }
            if let Some(value) = object.get("enabled") {
                let Some(enabled) = value.as_bool() else {
                    return Response::json(400, json!({"error":"invalid_channel_enabled"}));
                };
                channel.enabled = enabled;
            }
            if let Some(value) = object.get("marbleId") {
                let Some(marble_id) = value.as_str().map(str::trim).filter(|id| !id.is_empty())
                else {
                    return Response::json(400, json!({"error":"invalid_channel_marble"}));
                };
                if !crate::channels::valid_marble_id(&guard, marble_id) {
                    return Response::json(404, json!({"error":"unknown_marble"}));
                }
                channel.marble_id = marble_id.to_string();
            }
            if let Some(value) = object.get("connectorId") {
                if value.is_null() {
                    channel.connector_id = None;
                } else if let Some(connector_id) = value.as_str().map(str::trim) {
                    if connector_id.is_empty() {
                        channel.connector_id = None;
                    } else {
                        if let Err(message) = crate::channels::validate_channel_connector(
                            &guard,
                            &channel.marble_id,
                            connector_id,
                            &channel.kind,
                        ) {
                            return Response::json(
                                400,
                                json!({"error":"invalid_channel_connector","message":message}),
                            );
                        }
                        channel.connector_id = Some(connector_id.to_string());
                    }
                } else {
                    return Response::json(400, json!({"error":"invalid_channel_connector"}));
                }
            }
            if let Some(inbound) = object.get("inbound") {
                let Some(inbound) = inbound.as_object() else {
                    return Response::json(400, json!({"error":"invalid_channel_inbound"}));
                };
                match Self::channel_bool_field(inbound, "enabled", channel.inbound.enabled) {
                    Ok(false) => channel.inbound.enabled = false,
                    Ok(true) => channel.inbound.enabled = true,
                    Err(message) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_channel_inbound","message":message}),
                        );
                    }
                }
                if let Some(address) = inbound.get("addressOrChannel") {
                    let Some(address) = address.as_str() else {
                        return Response::json(
                            400,
                            json!({"error":"invalid_channel_inbound_address"}),
                        );
                    };
                    let validated = if channel.kind == crate::slack::CHANNEL_KIND_SLACK {
                        crate::slack::validate_optional_slack_target(address)
                    } else {
                        crate::email::validate_email_inbound_filter(address)
                    };
                    match validated {
                        Ok(address) => channel.inbound.address_or_channel = address,
                        Err(message) => {
                            return Response::json(
                                400,
                                json!({"error":"invalid_channel_inbound_address","message":message}),
                            );
                        }
                    }
                }
            }
            if let Some(outbound) = object.get("outbound") {
                let Some(outbound) = outbound.as_object() else {
                    return Response::json(400, json!({"error":"invalid_channel_outbound"}));
                };
                if let Some(target) = outbound.get("defaultTarget") {
                    let Some(target) = target.as_str() else {
                        return Response::json(400, json!({"error":"invalid_channel_target"}));
                    };
                    match crate::channels::validate_optional_target_for_channel(
                        &channel.kind,
                        target,
                    ) {
                        Ok(target) => channel.outbound.default_target = target,
                        Err(message) => {
                            return Response::json(
                                400,
                                json!({"error":"invalid_channel_target","message":message}),
                            );
                        }
                    }
                }
                match Self::channel_bool_field(
                    outbound,
                    "sendAsUser",
                    channel.outbound.send_as_user,
                ) {
                    Ok(value) => channel.outbound.send_as_user = value,
                    Err(message) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_channel_outbound","message":message}),
                        );
                    }
                }
            }
            if channel.kind == crate::slack::CHANNEL_KIND_SLACK && channel.outbound.send_as_user {
                return Response::json(
                    400,
                    json!({"error":"invalid_channel_outbound","message":"Slack channels send with the configured bot token, not as the owner user"}),
                );
            }
            if let Some(connector_id) = channel.connector_id.as_deref()
                && let Err(message) = crate::channels::validate_channel_connector(
                    &guard,
                    &channel.marble_id,
                    connector_id,
                    &channel.kind,
                )
            {
                return Response::json(
                    400,
                    json!({"error":"invalid_channel_connector","message":message}),
                );
            }
            channel.updated_at = now_millis();
            if channel.kind == crate::slack::CHANNEL_KIND_SLACK {
                channel.inbound.webhook_path = Some(format!("/api/channel-events/{}", channel.id));
            } else {
                channel.inbound.webhook_path = None;
                channel.inbound.resolved_channel_id = None;
                let routing_changed = original_channel.connector_id != channel.connector_id
                    || original_channel.marble_id != channel.marble_id
                    || original_channel.inbound.address_or_channel
                        != channel.inbound.address_or_channel;
                let reenabled = (!original_channel.enabled && channel.enabled)
                    || (!original_channel.inbound.enabled && channel.inbound.enabled);
                if routing_changed || reenabled {
                    channel.inbound.email_initialized = false;
                    channel.inbound.next_email_poll_at = 0;
                    channel.inbound.processed_events.clear();
                }
            }
            let validation_state = if channel.kind == crate::slack::CHANNEL_KIND_SLACK {
                slack_channel_validation_state(&guard)
            } else {
                ProductState::default()
            };
            (channel, validation_state, original_channel)
        };
        // Provider/vault validation may perform bounded Slack API I/O. It runs
        // outside the product-state lock; the final write below verifies that
        // the channel did not change concurrently before replacing it.
        if channel.kind == crate::slack::CHANNEL_KIND_SLACK {
            match self.validate_slack_channel_runtime(&validation_state, &channel) {
                Ok(resolved) => channel.inbound.resolved_channel_id = resolved,
                Err(message) => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_channel_connector","message":glass_redaction::redact_text(&message)}),
                    );
                }
            }
        }
        let outcome = {
            let mut guard = self.lock_state();
            let Some(index) = guard.channels.iter().position(|channel| channel.id == id) else {
                return Response::error(404, "unknown_channel");
            };
            if guard.channels[index] != original_channel {
                return Response::json(409, json!({"error":"channel_update_conflict"}));
            }
            if !crate::channels::valid_marble_id(&guard, &channel.marble_id) {
                return Response::json(404, json!({"error":"unknown_marble"}));
            }
            if let Some(connector_id) = channel.connector_id.as_deref()
                && let Err(message) = crate::channels::validate_channel_connector(
                    &guard,
                    &channel.marble_id,
                    connector_id,
                    &channel.kind,
                )
            {
                return Response::json(
                    400,
                    json!({"error":"invalid_channel_connector","message":message}),
                );
            }
            let marble_changed = guard.channels[index].marble_id != channel.marble_id;
            guard.channels[index] = channel.clone();
            if marble_changed {
                for draft in guard
                    .channel_drafts
                    .iter_mut()
                    .filter(|draft| draft.channel_id == id)
                {
                    draft.marble_id = channel.marble_id.clone();
                    draft.updated_at = channel.updated_at;
                }
            }
            guard.bump();
            channel
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            "channel.updated",
            json!({"channel":outcome.document()}),
        );
        Response::json(200, json!({"ok":true,"channel":outcome.document()}))
    }

    /// `POST /api/channels/{id}/delete` — remove the channel but keep settled
    /// drafts as history. Unsent drafts are discarded and their inline cards close.
    fn delete_channel(&self, id: &str) -> Response {
        let removed = {
            let mut guard = self.lock_state();
            let Some(index) = guard.channels.iter().position(|channel| channel.id == id) else {
                return Response::error(404, "unknown_channel");
            };
            let channel = guard.channels.remove(index);
            let now = now_millis();
            let draft_ids: Vec<String> = guard
                .channel_drafts
                .iter_mut()
                .filter(|draft| draft.channel_id == id)
                .map(|draft| {
                    if draft.status == "draft" {
                        draft.status = "discarded".into();
                        draft.updated_at = now;
                    }
                    draft.id.clone()
                })
                .collect();
            for draft_id in draft_ids {
                crate::channels::resolve_pending_confirmations(&mut guard, &draft_id, "cancelled");
            }
            guard.bump();
            channel
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            "channel.deleted",
            json!({"channelId":removed.id,"deleted":true}),
        );
        Response::json(200, json!({"ok":true,"deleted":true}))
    }

    /// `POST /api/channels/{id}/test` — verify vault-backed provider
    /// connectivity without sending a message.
    fn test_channel(&self, id: &str) -> Response {
        let Some(channel) = self
            .lock_state()
            .channels
            .iter()
            .find(|channel| channel.id == id)
            .cloned()
        else {
            return Response::error(404, "unknown_channel");
        };
        let Some(store) = self.store.as_deref() else {
            return Response::json(503, json!({"error":"connector_storage_unavailable"}));
        };
        let state = self.lock_state().clone();
        let result = crate::channels::test_channel(store, &state, &channel);
        let error = result["error"].as_str().unwrap_or_default().to_string();
        {
            let mut guard = self.lock_state();
            if let Some(stored) = guard.channels.iter_mut().find(|stored| stored.id == id) {
                stored.last_error = error.clone();
                stored.updated_at = now_millis();
                guard.bump();
            }
        }
        self.save_state();
        self.events.publish(
            "",
            "",
            "channel.tested",
            json!({"channelId":id,"ok":result["ok"].as_bool().unwrap_or(false)}),
        );
        Response::json(200, result)
    }

    fn channel_drafts_response(&self, head: &RequestHead) -> Response {
        let state = self.lock_state();
        let channel_id = head.query_param("channelId");
        let status = head.query_param("status");
        let mut drafts: Vec<&crate::channels::ChannelDraft> = state
            .channel_drafts
            .iter()
            .filter(|draft| {
                channel_id
                    .as_deref()
                    .is_none_or(|id| draft.channel_id == id)
                    && status
                        .as_deref()
                        .is_none_or(|wanted| draft.status == wanted)
            })
            .collect();
        drafts.sort_by_key(|draft| std::cmp::Reverse(draft.updated_at));
        let drafts: Vec<Value> = drafts
            .into_iter()
            .map(crate::channels::draft_document)
            .collect();
        Response::json(200, json!({"drafts":drafts}))
    }

    /// `POST /api/channels/drafts` — owner-created draft. Creating a draft never
    /// sends it, regardless of who created it.
    fn create_channel_draft(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(object) = parsed.as_object() else {
            return Response::error(400, "invalid_draft");
        };
        let Some(channel_id) = object
            .get("channelId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return Response::json(400, json!({"error":"invalid_channel_id"}));
        };
        let target_input = match object.get("target") {
            None | Some(Value::Null) => None,
            Some(Value::String(target)) => Some(target.as_str()),
            Some(_) => return Response::json(400, json!({"error":"invalid_draft_target"})),
        };
        let subject_input = match object.get("subject") {
            None | Some(Value::Null) => None,
            Some(Value::String(subject)) => Some(subject.as_str()),
            Some(_) => return Response::json(400, json!({"error":"invalid_draft_subject"})),
        };
        let body_input = match object.get("body") {
            Some(Value::String(body)) => body.as_str(),
            _ => return Response::json(400, json!({"error":"invalid_draft_body"})),
        };
        let outcome = {
            let mut guard = self.lock_state();
            let Some(channel) = guard
                .channels
                .iter()
                .find(|channel| channel.id == channel_id)
                .cloned()
            else {
                return Response::error(404, "unknown_channel");
            };
            let draft = match crate::channels::build_draft(
                &guard,
                &channel,
                "owner",
                target_input,
                subject_input,
                body_input,
            ) {
                Ok(draft) => draft,
                Err(message) => {
                    return Response::json(400, json!({"error":"invalid_draft","message":message}));
                }
            };
            guard.channel_drafts.push(draft.clone());
            crate::channels::prune_channel_drafts(&mut guard);
            guard.bump();
            draft
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            "channel.draft.created",
            json!({"draft":crate::channels::draft_document(&outcome)}),
        );
        Response::json(
            202,
            json!({"ok":true,"draft":crate::channels::draft_document(&outcome)}),
        )
    }

    /// `POST /api/channels/drafts/{id}/edit` — edit only an unsent draft. Any
    /// pending confirmation for the prior exact content is cancelled.
    fn edit_channel_draft(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(object) = parsed.as_object() else {
            return Response::error(400, "invalid_draft");
        };
        let outcome = {
            let mut guard = self.lock_state();
            let Some(index) = guard.channel_drafts.iter().position(|draft| draft.id == id) else {
                return Response::error(404, "unknown_draft");
            };
            let mut draft = guard.channel_drafts[index].clone();
            if !draft.editable() {
                return Response::json(
                    409,
                    json!({"error":"draft_not_editable","draft":crate::channels::draft_document(&draft)}),
                );
            }
            let original = draft.clone();
            let channel_kind = guard
                .channels
                .iter()
                .find(|channel| channel.id == draft.channel_id)
                .map(|channel| channel.kind.clone())
                .unwrap_or_else(|| crate::channels::CHANNEL_KIND_EMAIL.to_string());
            if let Some(value) = object.get("target") {
                let Some(target) = value.as_str() else {
                    return Response::json(400, json!({"error":"invalid_draft_target"}));
                };
                match crate::channels::validate_target_for_channel(&channel_kind, target) {
                    Ok(target) => draft.target = target,
                    Err(message) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_draft_target","message":message}),
                        );
                    }
                }
            }
            if let Some(value) = object.get("subject") {
                if value.is_null() {
                    draft.subject = None;
                } else if let Some(subject) = value.as_str() {
                    if channel_kind == crate::slack::CHANNEL_KIND_SLACK
                        && !subject.trim().is_empty()
                    {
                        return Response::json(
                            400,
                            json!({"error":"invalid_draft_subject","message":"Slack drafts do not use an email subject"}),
                        );
                    }
                    match crate::channels::validate_email_subject(Some(subject)) {
                        Ok(subject) => draft.subject = subject,
                        Err(message) => {
                            return Response::json(
                                400,
                                json!({"error":"invalid_draft_subject","message":message}),
                            );
                        }
                    }
                } else {
                    return Response::json(400, json!({"error":"invalid_draft_subject"}));
                }
            }
            if let Some(value) = object.get("body") {
                let Some(body) = value.as_str() else {
                    return Response::json(400, json!({"error":"invalid_draft_body"}));
                };
                match crate::channels::validate_draft_body(body) {
                    Ok(body) => draft.body = body,
                    Err(message) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_draft_body","message":message}),
                        );
                    }
                }
            }
            if draft != original {
                draft.status = "draft".into();
                draft.error.clear();
                draft.sent_at = 0;
                draft.updated_at = now_millis();
                guard.channel_drafts[index] = draft.clone();
                crate::channels::resolve_pending_confirmations(&mut guard, id, "cancelled");
                guard.bump();
            }
            draft
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            "channel.draft.updated",
            json!({"draft":crate::channels::draft_document(&outcome)}),
        );
        Response::json(
            200,
            json!({"ok":true,"draft":crate::channels::draft_document(&outcome)}),
        )
    }

    /// `POST /api/channels/drafts/{id}/discard` — close an unsent or failed
    /// draft without sending it.
    fn discard_channel_draft(&self, id: &str) -> Response {
        let outcome = {
            let mut guard = self.lock_state();
            let Some(index) = guard.channel_drafts.iter().position(|draft| draft.id == id) else {
                return Response::error(404, "unknown_draft");
            };
            let mut draft = guard.channel_drafts[index].clone();
            if draft.status == "approved" {
                return Response::json(
                    409,
                    json!({"error":"draft_send_in_progress","draft":crate::channels::draft_document(&draft)}),
                );
            }
            if draft.status == "sent" {
                return Response::json(
                    409,
                    json!({"error":"draft_already_sent","draft":crate::channels::draft_document(&draft)}),
                );
            }
            if draft.status != "discarded" {
                draft.status = "discarded".into();
                draft.updated_at = now_millis();
                guard.channel_drafts[index] = draft.clone();
                crate::channels::resolve_pending_confirmations(&mut guard, id, "denied");
                guard.bump();
            }
            draft
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            "channel.draft.discarded",
            json!({"draft":crate::channels::draft_document(&outcome)}),
        );
        Response::json(
            200,
            json!({"ok":true,"draft":crate::channels::draft_document(&outcome)}),
        )
    }

    /// `POST /api/channels/drafts/{id}/approve` — the owner authorization for
    /// this exact durable target/subject/body, then the provider send itself.
    fn approve_channel_draft(&self, id: &str) -> Response {
        let Some(store) = self.store.as_deref() else {
            return Response::json(503, json!({"error":"connector_storage_unavailable"}));
        };
        let (channel, approved_draft, _permit) = {
            let mut sends = self
                .channel_sends
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let mut guard = self.lock_state();
            let Some(index) = guard.channel_drafts.iter().position(|draft| draft.id == id) else {
                return Response::error(404, "unknown_draft");
            };
            let existing = guard.channel_drafts[index].clone();
            if existing.status == "sent" {
                return Response::json(
                    200,
                    json!({"ok":true,"draft":crate::channels::draft_document(&existing)}),
                );
            }
            if existing.status != "approved" && !existing.approvable() {
                return Response::json(
                    409,
                    json!({"error":"draft_not_approvable","draft":crate::channels::draft_document(&existing)}),
                );
            }
            let Some(channel) = guard
                .channels
                .iter()
                .find(|channel| channel.id == existing.channel_id)
                .cloned()
            else {
                return Response::error(404, "unknown_channel");
            };
            if !channel.enabled {
                return Response::json(
                    409,
                    json!({"error":"channel_disabled","draft":crate::channels::draft_document(&existing)}),
                );
            }
            if existing.status != "approved"
                && existing.created_by == "agent"
                && !crate::channels::has_pending_exact_confirmation(&guard, &existing)
            {
                return Response::json(
                    409,
                    json!({
                        "error":"confirmation_required",
                        "message":"this agent draft needs a pending confirmation for its exact current content; ask glass.channel.send for a fresh confirmation",
                        "draft":crate::channels::draft_document(&existing),
                    }),
                );
            }
            if !sends.insert(id.to_string()) {
                return Response::json(
                    409,
                    json!({"error":"draft_send_in_progress","draft":crate::channels::draft_document(&existing)}),
                );
            }
            let permit = ChannelSendPermit {
                sends: &self.channel_sends,
                id: id.to_string(),
            };
            let draft = if existing.status == "approved" {
                existing
            } else {
                let mut draft = existing;
                draft.status = "approved".into();
                draft.error.clear();
                draft.updated_at = now_millis();
                guard.channel_drafts[index] = draft.clone();
                crate::channels::resolve_pending_confirmations_for_approval(&mut guard, &draft);
                guard.bump();
                draft
            };
            (channel, draft, permit)
        };
        self.save_state();
        let state = self.lock_state().clone();
        let send_result =
            crate::channels::send_channel_draft(store, &state, &channel, &approved_draft).map_err(
                |error| {
                    let safe = glass_redaction::redact_text(&error);
                    safe.chars().take(500).collect::<String>()
                },
            );
        let final_draft = {
            let mut guard = self.lock_state();
            let Some(index) = guard.channel_drafts.iter().position(|draft| draft.id == id) else {
                return Response::error(404, "unknown_draft");
            };
            let draft = &mut guard.channel_drafts[index];
            match send_result {
                Ok(()) => {
                    draft.status = "sent".into();
                    draft.sent_at = now_millis();
                    draft.error.clear();
                }
                Err(error) => {
                    draft.status = "failed".into();
                    draft.error = error;
                }
            }
            draft.updated_at = now_millis();
            let draft = draft.clone();
            if let Some(channel_index) = guard
                .channels
                .iter()
                .position(|channel| channel.id == draft.channel_id)
            {
                guard.channels[channel_index].last_error = draft.error.clone();
                guard.channels[channel_index].updated_at = draft.updated_at;
            }
            guard.bump();
            draft
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            if final_draft.status == "sent" {
                "channel.draft.sent"
            } else {
                "channel.draft.failed"
            },
            json!({"draft":crate::channels::draft_document(&final_draft)}),
        );
        Response::json(
            200,
            json!({"ok":final_draft.status == "sent","draft":crate::channels::draft_document(&final_draft)}),
        )
    }

    fn delete_connector(&self, id: &str) -> Response {
        let marble_id = {
            let mut guard = self.lock_state();
            let Some(index) = guard
                .connectors
                .iter()
                .position(|connector| connector.id == id)
            else {
                return Response::error(404, "unknown_connector");
            };
            let oauth_credential_id = crate::oauth::oauth_credential_id(id);
            let trigger_uses = guard.routines.triggers.iter().any(|trigger| {
                trigger.config["connectorId"].as_str() == Some(id)
                    || trigger.config["credentialRef"]
                        .as_str()
                        .and_then(crate::connectors::credential_id_from_ref)
                        == Some(oauth_credential_id.as_str())
            });
            let channel_uses = guard
                .channels
                .iter()
                .any(|channel| channel.connector_id.as_deref() == Some(id));
            if trigger_uses || channel_uses {
                return Response::json(409, json!({"error":"connector_in_use","connectorId":id}));
            }
            let before = guard.clone();
            let connector = guard.connectors.remove(index);
            for credential in guard.credentials.iter_mut().filter(|credential| {
                credential.connector_id.as_deref() == Some(connector.id.as_str())
            }) {
                credential.connector_id = None;
                credential.updated_at = crate::worker::now_millis();
            }
            guard.bump();
            let prospective = guard.clone();
            if let Err(error) =
                self.refresh_connector_config_for_state(&prospective, &connector.marble_id)
            {
                *guard = before;
                return Response::json(
                    503,
                    json!({"error":"connector_config_failed","message":error}),
                );
            }
            connector.marble_id
        };
        if let Some(store) = self.store.as_deref() {
            crate::oauth::clear_connection_secret(store, id);
        }
        self.restart_connector_marble(&marble_id);
        self.save_state();
        self.events
            .publish("", "", "connector.deleted", json!({"connectorId": id}));
        Response::json(200, json!({"ok":true,"deleted":true}))
    }

    fn test_connector(&self, id: &str) -> Response {
        let Some(connector) = self.connector_by_id(id) else {
            return Response::error(404, "unknown_connector");
        };
        let Some(store) = self.store.as_deref() else {
            return Response::json(503, json!({"error":"connector_storage_unavailable"}));
        };
        if let Err(error) = self.refresh_connectors_for(&connector.marble_id) {
            return Response::json(
                503,
                json!({"error":"connector_config_failed","message":error}),
            );
        }
        let result = if crate::oauth::OAuthProvider::for_connector_kind(&connector.kind).is_some() {
            crate::oauth::test_connection(store, &connector)
        } else {
            crate::connectors::list_bridge_tools(store, &connector.marble_id, &connector)
        };
        let snapshot = {
            let mut guard = self.lock_state();
            if let Some(stored) = guard.connectors.iter_mut().find(|stored| stored.id == id) {
                stored.last_sync_at = Some(crate::worker::now_millis());
                stored.updated_at = crate::worker::now_millis();
                match &result {
                    Ok(tools) => {
                        stored.tools = tools.clone();
                        stored.auth.status = "connected".into();
                        stored.auth.message.clear();
                        stored.last_error.clear();
                    }
                    Err(error) => {
                        let safe = glass_redaction::redact_text(error)
                            .chars()
                            .take(500)
                            .collect::<String>();
                        stored.auth.status = "error".into();
                        stored.auth.message = safe.clone();
                        stored.last_error = safe;
                    }
                }
                guard.bump();
            }
            guard.clone()
        };
        let _ = snapshot;
        self.save_state();
        match result {
            Ok(tools) => {
                let connector = self.connector_by_id(id).unwrap_or(connector);
                self.events
                    .publish("", "", "connector.tested", json!({"connector": connector}));
                Response::json(200, json!({"ok":true,"auth":connector.auth,"tools":tools}))
            }
            Err(error) => Response::json(
                502,
                json!({"ok":false,"error":glass_redaction::redact_text(&error)}),
            ),
        }
    }

    fn add_connector_grant(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let scope = parsed["scope"].as_str().unwrap_or_default();
        if !crate::connectors::validate_scope(scope) {
            return Response::json(400, json!({"error":"invalid_connector_scope"}));
        }
        let outcome = {
            let mut guard = self.lock_state();
            let Some(index) = guard
                .connectors
                .iter()
                .position(|connector| connector.id == id)
            else {
                return Response::error(404, "unknown_connector");
            };
            let before = guard.clone();
            let scope_value = format!("{id}:{scope}");
            let control = match guard.control.grant_scoped(
                crate::tools::CONNECTOR_CALL,
                crate::control::GrantScopeKind::Connector,
                &scope_value,
            ) {
                Ok(grant) => grant,
                Err(error) => {
                    return Response::json(400, json!({"error":"invalid_grant","message":error}));
                }
            };
            crate::connectors::sync_control_grant(&mut guard, &control);
            guard.bump();
            let prospective = guard.clone();
            let marble_id = prospective.connectors[index].marble_id.clone();
            if let Err(error) = self.refresh_connector_config_for_state(&prospective, &marble_id) {
                *guard = before;
                return Response::json(
                    503,
                    json!({"error":"connector_config_failed","message":error}),
                );
            }
            guard.connectors[index].clone()
        };
        let marble_id = outcome.marble_id.clone();
        self.restart_connector_marble(&marble_id);
        self.save_state();
        self.events.publish(
            "",
            "",
            "connector.granted",
            json!({"connector": outcome,"scope":scope}),
        );
        Response::json(200, json!({"ok":true,"connector":outcome}))
    }

    fn revoke_connector_grant(&self, id: &str, grant_id: &str) -> Response {
        let outcome = {
            let mut guard = self.lock_state();
            let Some(index) = guard
                .connectors
                .iter()
                .position(|connector| connector.id == id)
            else {
                return Response::error(404, "unknown_connector");
            };
            let Some(grant_index) = guard.connectors[index]
                .grants
                .iter()
                .position(|grant| grant.id == grant_id)
            else {
                return Response::error(404, "unknown_connector_grant");
            };
            let before = guard.clone();
            let removed = guard.connectors[index].grants.remove(grant_index);
            let scope_value = format!("{id}:{}", removed.scope);
            guard.control.grants.retain(|grant| {
                !(grant.tool == crate::tools::CONNECTOR_CALL
                    && grant.scope_kind == crate::control::GrantScopeKind::Connector
                    && grant.scope_value == scope_value)
            });
            guard.connectors[index].updated_at = crate::worker::now_millis();
            guard.bump();
            let prospective = guard.clone();
            let marble_id = prospective.connectors[index].marble_id.clone();
            if let Err(error) = self.refresh_connector_config_for_state(&prospective, &marble_id) {
                *guard = before;
                return Response::json(
                    503,
                    json!({"error":"connector_config_failed","message":error}),
                );
            }
            guard.connectors[index].clone()
        };
        let marble_id = outcome.marble_id.clone();
        self.restart_connector_marble(&marble_id);
        self.save_state();
        self.events.publish(
            "",
            "",
            "connector.grantRevoked",
            json!({"connector": outcome,"grantId":grant_id}),
        );
        Response::json(200, json!({"ok":true,"connector":outcome}))
    }

    /// `POST /api/prism/marbles/{id}/model` — choose one Marble's model.
    ///
    /// The card owns the preference. Existing engine sessions are invalidated
    /// and stopped so the next turn cannot accidentally continue on the old
    /// model while the document already claims the new one.
    fn set_marble_model(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let model = parsed
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if model.chars().count() > 200 || model.chars().any(char::is_control) {
            return Response::json(
                400,
                json!({
                    "error": "invalid_model",
                    "message": "a model name is at most 200 printable characters",
                }),
            );
        }
        let outcome = {
            let mut guard = self.lock_state();
            let exists = id == "marble" || guard.prism.get(id).is_some();
            if !exists {
                return Response::error(404, "unknown_marble");
            }
            let card = if id == "marble" {
                guard
                    .prism
                    .default_card
                    .get_or_insert_with(Default::default)
            } else {
                guard
                    .prism
                    .find_mut(id)
                    .expect("existence checked")
                    .card
                    .get_or_insert_with(Default::default)
            };
            let changed = card.model.trim() != model;
            card.model = model.clone();
            let restarted = if changed {
                guard.prism.restart_conversation(id);
                guard.restart_marble_sessions(id)
            } else {
                0
            };
            if changed {
                guard.bump();
            }
            let host = guard.model.trim().to_string();
            let effective = if model.is_empty() {
                host
            } else {
                model.clone()
            };
            (changed, restarted, effective)
        };
        let (changed, restarted, effective) = outcome;
        if changed {
            if let Some(pool) = &self.prism {
                pool.shutdown_marble(id);
            }
            self.save_state();
            self.events.publish(
                "",
                "",
                "control",
                json!({"marbleModel": {"marbleId": id, "model": model, "effectiveModel": effective, "restartedConversations": restarted}}),
            );
        }
        Response::json(
            200,
            json!({
                "ok": true,
                "marbleId": id,
                "model": model,
                "effectiveModel": effective,
                "restartRequired": changed,
            }),
        )
    }

    /// `POST /api/prism/marbles/{id}/update` — rename, re-role, or move a marble.
    fn update_marble(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let text = |key: &str| parsed.get(key).and_then(Value::as_str);
        let hue = parsed
            .get("hue")
            .and_then(Value::as_u64)
            .map(|hue| hue as u16);
        let card = match parse_agent_card(&parsed) {
            Ok(card) => card,
            Err(response) => return response,
        };
        // A persona (or a rename) only reaches the model when the next
        // conversation starts, so an identity change drops the marble's engine
        // and its conversation id. The transcript rows stay — the old chat is
        // still readable.
        let outcome = {
            let mut guard = self.lock_state();
            match guard.prism.update(
                id,
                text("name"),
                text("role"),
                text("glyph"),
                hue,
                text("workspace"),
                text("persona"),
            ) {
                Ok(identity_changed) => {
                    if let Some(card) = card {
                        if id == "marble" {
                            guard.prism.default_card = Some(card);
                        } else if let Some(agent) = guard.prism.find_mut(id) {
                            agent.card = Some(card);
                        }
                    }
                    if identity_changed {
                        guard.prism.restart_conversation(id);
                    }
                    guard.bump();
                    let agent = if id == "marble" {
                        Some(guard.prism.default_marble())
                    } else {
                        guard.prism.get(id).cloned()
                    };
                    Ok((agent, identity_changed))
                }
                Err(message) => Err(message),
            }
        };
        match outcome {
            Ok((marble, identity_changed)) => {
                if identity_changed && let Some(pool) = &self.prism {
                    pool.shutdown_marble(id);
                }
                self.save_state();
                let roster = { self.lock_state().prism_document() };
                Response::json(200, json!({"ok": true, "marble": marble, "prism": roster}))
            }
            Err(message) => Response::json(
                if message == "unknown marble" {
                    404
                } else {
                    400
                },
                json!({ "error": "invalid_marble", "message": message }),
            ),
        }
    }

    /// `POST /api/prism/marbles/{id}/remove` — take a marble off the roster.
    ///
    /// Remove its registered chat and recovered history targeting it.
    fn remove_marble(&self, id: &str) -> Response {
        if let Err(message) = self.lock_state().prism.check_removal(id) {
            return Response::json(404, json!({"error": "unknown_marble", "message": message}));
        }
        if let Some(pool) = &self.prism {
            pool.shutdown_marble(id);
        }
        let removed = {
            let mut guard = self.lock_state();
            let owner_routines = guard
                .routines
                .routines
                .iter()
                .filter(|routine| routine.marble_id == id)
                .map(|routine| routine.id.clone())
                .collect::<Vec<_>>();
            let removed_triggers = guard
                .routines
                .triggers
                .iter()
                .filter(|trigger| {
                    trigger.kind == crate::triggers::TriggerType::Webhook
                        && owner_routines.contains(&trigger.routine_id)
                })
                .cloned()
                .collect::<Vec<_>>();
            let removed_routines = guard.routines.remove_owner(id);
            for trigger in &removed_triggers {
                guard.credentials.retain(|credential| {
                    credential.secret_ref != trigger.secret_ref
                        || credential.kind != "triggerSecret"
                });
            }
            if !removed_routines.is_empty() {
                guard.control.queue.retain(|entry| {
                    entry
                        .routine_id
                        .as_ref()
                        .is_none_or(|routine| !removed_routines.contains(routine))
                });
            }
            let mut remaining_channels = Vec::new();
            let mut removed_channel_ids = Vec::new();
            for channel in guard.channels.drain(..) {
                if channel.marble_id == id {
                    removed_channel_ids.push(channel.id.clone());
                } else {
                    remaining_channels.push(channel);
                }
            }
            guard.channels = remaining_channels;
            if !removed_channel_ids.is_empty() {
                let now = now_millis();
                let draft_ids: Vec<String> = guard
                    .channel_drafts
                    .iter_mut()
                    .filter(|draft| removed_channel_ids.contains(&draft.channel_id))
                    .map(|draft| {
                        if draft.status == "draft" {
                            draft.status = "discarded".into();
                            draft.updated_at = now;
                        }
                        draft.id.clone()
                    })
                    .collect();
                for draft_id in draft_ids {
                    crate::channels::resolve_pending_confirmations(
                        &mut guard,
                        &draft_id,
                        "cancelled",
                    );
                }
            }
            let routine_tasks = guard
                .tasks
                .iter()
                .filter(|task| removed_routines.contains(&task.routine_id))
                .map(|task| (task.id.clone(), task.status.clone()))
                .collect::<Vec<_>>();
            match guard.prism.remove(id) {
                Ok(conversation) => {
                    for group in guard
                        .threads
                        .iter_mut()
                        .filter_map(|thread| thread.group.as_mut())
                    {
                        group.members.retain(|member| member != id);
                        group
                            .suggestions
                            .retain(|suggestion| suggestion.agent_id != id);
                    }
                    let conversations: std::collections::HashSet<String> = guard
                        .tasks
                        .iter()
                        .filter(|task| task.marble_id == id)
                        .map(|task| task.conversation_id.clone())
                        .chain(std::iter::once(conversation.clone()))
                        .filter(|id| !id.is_empty() && !crate::everyone::is_group_session(id))
                        .collect();
                    let mut deleted = Vec::new();
                    // Its chat, tasks, and the Everyone lines quoting them go
                    // with the marble — "Remove Ada and her chat" means gone,
                    // not just off the roster. A conversation that refuses
                    // (a turn still running) is left readable rather than
                    // torn down mid-turn.
                    for candidate in conversations {
                        if self
                            .delete_conversation_record(&mut guard, &candidate)
                            .is_ok()
                        {
                            deleted.push(candidate);
                        } else {
                            tracing::info!(
                                marble = %id,
                                conversation = %candidate,
                                "removed a marble whose chat could not be deleted; chat kept"
                            );
                        }
                    }
                    guard.bump();
                    Ok((
                        conversation,
                        deleted,
                        removed_routines,
                        routine_tasks,
                        removed_triggers,
                    ))
                }
                Err(message) => Err(message),
            }
        };
        match removed {
            Ok((conversation, deleted, removed_routines, routine_tasks, removed_triggers)) => {
                for trigger in &removed_triggers {
                    self.delete_trigger_secret(trigger);
                }
                for routine in &removed_routines {
                    self.events.publish(
                        "",
                        "",
                        "routine.deleted",
                        json!({"id":routine,"deleted":true,"marbleId":id}),
                    );
                }
                for (task, status) in routine_tasks {
                    if status == "queued" {
                        self.turn_tx.remove_queued(&task);
                    }
                    if status == "running" {
                        self.cancels.request(&task);
                    }
                }
                if let Some(store) = &self.store {
                    let live = crate::live::LiveStore::for_store(store);
                    for conversation in deleted {
                        let removed = live.remove_conversation(&conversation);
                        if removed > 0 {
                            tracing::info!(removed, conversation = %conversation, "cleared live journal for a removed marble");
                        }
                    }
                }
                self.save_state();
                self.events.publish(
                    "",
                    "",
                    "prism",
                    json!({"marble": id, "removed": true, "conversationId": conversation}),
                );
                Response::json(200, json!({"ok": true, "removed": id}))
            }
            Err(message) => {
                Response::json(404, json!({"error": "unknown_marble", "message": message}))
            }
        }
    }

    /// `POST /api/everyone/clear` — empty the shared timeline. The plane
    /// itself stays; only what was said in it goes.
    fn clear_everyone(&self) -> Response {
        let removed = {
            let mut guard = self.lock_state();
            let records: Vec<_> = guard
                .conversations
                .iter()
                .filter(|record| {
                    crate::everyone::is_session(&record.id)
                        && !crate::everyone::is_group_session(&record.id)
                })
                .map(|record| record.id.clone())
                .collect();
            if records
                .iter()
                .any(|id| guard.check_conversation_deletion(id).is_err())
                || guard.transcript.iter().any(|entry| {
                    entry.conversation_id == crate::everyone::EVERYONE_CONVERSATION
                        && entry.kind == "pending"
                })
            {
                return Response::error(409, "conversation_busy");
            }
            let removed = guard
                .transcript
                .iter()
                .filter(|entry| entry.conversation_id == crate::everyone::EVERYONE_CONVERSATION)
                .count();
            let mut cleared = guard.clone();
            cleared.thread_events = Default::default();
            if self.store.is_some() {
                cleared
                    .pending_everyone_cleanup
                    .extend(records.iter().cloned());
            }
            for id in &records {
                if cleared.delete_conversation(id).is_err() {
                    return Response::error(409, "conversation_busy");
                }
            }
            cleared.clear_everyone();
            cleared.bump();
            if let Some(store) = &self.store
                && let Err(error) = store.save(&cleared)
            {
                tracing::warn!(%error, "could not persist Clear Everyone");
                return Response::error(503, "state_save_failed");
            }
            cleared.thread_events = guard.thread_events.clone();
            if let Some(events) = &cleared.thread_events.0 {
                for task in guard.task_threads.keys() {
                    if !cleared.task_threads.contains_key(task) {
                        events.unbind_thread(task);
                    }
                }
                events.publish_replies(&cleared);
            }
            *guard = cleared;
            if let Some(store) = &self.store {
                store.retry_everyone_cleanup(&mut guard);
            }
            removed
        };
        self.events.publish(
            crate::everyone::EVERYONE_CONVERSATION,
            "",
            "everyone",
            json!({"cleared": removed}),
        );
        Response::json(200, json!({"ok": true, "cleared": removed}))
    }

    /// `GET /api/everyone?after=` — the shared timeline, newest entries after a
    /// timestamp so a surface can poll without re-reading the whole plane.
    fn everyone_timeline(&self, head: &RequestHead) -> Response {
        let after: u64 = head
            .query_param("after")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let main = head.query_param("main").as_deref() == Some("1");
        let guard = self.cached_state();
        let entries = guard
            .transcript
            .iter()
            .filter(|entry| {
                entry.conversation_id == crate::everyone::EVERYONE_CONVERSATION
                    && entry.at > after
                    && (!main || entry.thread_id.is_none())
            })
            .collect();
        let page = match history_page(entries, head, None) {
            Ok(page) => page,
            Err(response) => return response,
        };
        Response::json(
            200,
            json!({"ok": true, "entries": page.entries, "hasMore":page.has_more,"nextBefore":page.next_before}),
        )
    }

    /// Score one owner-typed message in parallel with the turn it starts.
    /// Every client send path funnels through here, so the pass covers typed
    /// messages, follow-ups, swarm dispatches, Everyone posts, and steers —
    /// all of which are the owner's own typing. Inbound channel messages from
    /// other people never reach these routes, so they are never scored.
    /// Returns whether the reading shows high frustration aimed at the
    /// assistant, which relaxes correction capture for the same message.
    fn score_owner_affect(
        &self,
        path: &str,
        parsed: &Value,
        client: Option<&crate::state::ClientMessage>,
    ) -> bool {
        let Some(text) = parsed
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            return false;
        };
        let marbles = parsed
            .get("marbles")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let explicit_marble = parsed
            .get("marbleId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| marbles.first().cloned());
        let conversation_id =
            resolve_owner_conversation(self, path, parsed, explicit_marble.as_deref());
        let entry_id = client
            .map(|client| client.entry_id.clone())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(crate::next_request_id);
        let now = now_millis();
        let data_dir = self
            .store
            .as_ref()
            .and_then(|store| store.data_dir().map(std::path::Path::to_path_buf));
        let reading = {
            let mut state = self.lock_state();
            let reading = crate::affect::score_owner_message(
                &mut state,
                data_dir.as_deref(),
                &entry_id,
                text,
                &conversation_id,
                now,
            );
            if reading.is_some() {
                state.bump();
            }
            reading
        };
        reading.is_some_and(|reading| {
            reading.frustration >= crate::affect::FRUSTRATION_HIGH
                && reading.target == crate::affect::AffectTarget::Assistant
        })
    }

    fn capture_owner_correction(
        &self,
        path: &str,
        parsed: &Value,
        client: Option<&crate::state::ClientMessage>,
        frustrated: bool,
    ) -> Option<OwnerCorrectionCapture> {
        let text = parsed.get("text").and_then(Value::as_str)?.trim();
        // Frustration at the assistant relaxes detection: the affect reading
        // is itself the behavioural evidence strict detection asks for, so the
        // correction the owner is plainly stating does not fall on the floor.
        let correction = crate::memory::detect_correction(text).or_else(|| {
            if frustrated {
                crate::memory::detect_correction_frustrated(text)
            } else {
                None
            }
        })?;
        let thread_id = parsed
            .get("thread_id")
            .or_else(|| parsed.get("threadId"))
            .and_then(Value::as_str);
        let marbles = parsed
            .get("marbles")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let explicit_marble = parsed
            .get("marbleId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| marbles.first().cloned());
        let team_scope = {
            let state = self.lock_state();
            let thread =
                thread_id.and_then(|id| state.threads.iter().find(|thread| thread.id == id));
            path == "/api/everyone"
                || marbles.len() > 1
                || thread.is_some_and(|thread| thread.group.is_some())
        };
        let conversation_id =
            resolve_owner_conversation(self, path, parsed, explicit_marble.as_deref());
        let owner = if team_scope {
            String::new()
        } else {
            self.memory_owner(&conversation_id, explicit_marble.as_deref())
        };
        let quote = glass_redaction::redact_text(&correction.quote)
            .chars()
            .take(200)
            .collect::<String>();
        let rule = glass_redaction::redact_text(&correction.rule)
            .chars()
            .take(crate::memory::MAX_FACT_CHARS)
            .collect::<String>();
        if rule.trim().is_empty() {
            return None;
        }
        let scope = if team_scope {
            "team".to_string()
        } else {
            format!("marble:{owner}")
        };
        let entry_id = client
            .map(|client| client.entry_id.clone())
            .unwrap_or_default();
        let metadata = json!({
            "source":"ownerStated",
            "status":"active",
            "confidence":"high",
            "scope":scope,
            "provenance":[{
                "conversationId":conversation_id,
                "entryId":entry_id,
                "quote":quote,
                "at":now_millis(),
            }],
        });
        let (fact, created) = {
            let mut state = self.lock_state();
            let candidate = rule
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            let already_active = state.memory.facts.iter().any(|fact| {
                fact.owner == owner
                    && fact
                        .text
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_ascii_lowercase()
                        == candidate
            });
            let fact = state
                .memory
                .remember_with_metadata(
                    &rule,
                    "behaviorRule",
                    &conversation_id,
                    true,
                    &owner,
                    Some(metadata),
                )
                .ok()?;
            state.bump();
            (fact, !already_active)
        };
        self.save_state();
        let document = json!({
            "memoryId":fact.id,
            "text":fact.text,
            "kind":fact.kind,
            "owner":fact.owner,
            "scope":if team_scope { json!("team") } else { json!(format!("marble:{owner}")) },
            "source":"ownerStated",
            "status":"active",
            "quote":quote,
            "conversationId":conversation_id,
            "undoRoute":format!("/api/memory/{}/undo", fact.id),
        });
        Some(OwnerCorrectionCapture {
            fact,
            document,
            conversation_id,
            created,
        })
    }

    fn settle_owner_correction_capture(
        &self,
        capture: Option<OwnerCorrectionCapture>,
        response: &mut Response,
    ) {
        let Some(capture) = capture else {
            return;
        };
        if response.status < 400 {
            if let Ok(Value::Object(mut document)) = serde_json::from_str::<Value>(&response.body) {
                document.insert("correction".into(), capture.document.clone());
                response.body = Value::Object(document).to_string();
            }
            self.events.publish(
                &capture.conversation_id,
                "",
                "memory.correction",
                json!({"correction":capture.document}),
            );
            return;
        }
        if capture.created {
            let removed = {
                let mut state = self.lock_state();
                let removed = state.memory.delete(&capture.fact.id);
                if removed {
                    state.bump();
                }
                removed
            };
            if removed {
                self.save_state();
            }
        }
    }

    fn client_send(&self, path: &str, body: &str, device_time_zone: Option<&str>) -> Response {
        if let Some(desktop) = &self.desktop {
            desktop.ensure_background();
        }
        let send = |client| match path {
            "/api/everyone" => self.post_everyone(body, client, device_time_zone),
            "/api/prism/dispatch" => self.dispatch_swarm(body, client, device_time_zone),
            "/api/turns/follow-up" => {
                self.handle_turn_with_options(body, client, device_time_zone, true)
            }
            _ => self.handle_turn_with_options(body, client, device_time_zone, false),
        };
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let send_corrected = |client: Option<crate::state::ClientMessage>| {
            let frustrated = self.score_owner_affect(path, &parsed, client.as_ref());
            let capture = self.capture_owner_correction(path, &parsed, client.as_ref(), frustrated);
            let mut response = send(client);
            self.settle_owner_correction_capture(capture, &mut response);
            response
        };
        let Some(value) = parsed
            .get("client_message_id")
            .or_else(|| parsed.get("clientMessageId"))
        else {
            return send_corrected(None);
        };
        let Some(id) = value.as_str().filter(|id| {
            !id.is_empty() && id.len() <= 128 && id.bytes().all(|byte| (32..=126).contains(&byte))
        }) else {
            return Response::error(400, "invalid_client_message_id");
        };
        if parsed
            .get("client_message_id")
            .zip(parsed.get("clientMessageId"))
            .is_some_and(|(a, b)| a != b)
        {
            return Response::error(400, "invalid_client_message_id");
        }
        let text = parsed
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let has_attachments = parsed
            .get("attachmentIds")
            .or_else(|| parsed.get("attachment_ids"))
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        if text.is_empty() && !has_attachments {
            return Response::error(400, "empty_message");
        }
        if text.len() > 64 * 1024 {
            return Response::error(413, "message_too_large");
        }
        let _serial = self
            .client_send_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let scope = {
            let state = self.lock_state();
            if path == "/api/everyone" {
                "everyone".to_string()
            } else if let Some(thread) = parsed
                .get("thread_id")
                .or_else(|| parsed.get("threadId"))
                .and_then(Value::as_str)
                .and_then(|id| {
                    state
                        .threads
                        .iter()
                        .find(|thread| thread.id == id && thread.group.is_some())
                })
            {
                thread.id.clone()
            } else if let Some(cv) = parsed
                .get("conversationId")
                .and_then(Value::as_str)
                .filter(|cv| !cv.is_empty())
            {
                cv.to_string()
            } else if let Some(thread) = parsed
                .get("thread_id")
                .or_else(|| parsed.get("threadId"))
                .and_then(Value::as_str)
                .and_then(|id| state.threads.iter().find(|thread| thread.id == id))
            {
                thread.conversation_id.clone()
            } else {
                let marble = parsed.get("marbleId").and_then(Value::as_str).or_else(|| {
                    parsed
                        .get("marbles")
                        .and_then(Value::as_array)
                        .and_then(|ids| ids.first())
                        .and_then(Value::as_str)
                });
                match marble {
                    Some(id) => state
                        .prism
                        .get(id)
                        .map(|marble| marble.conversation_id.clone())
                        .filter(|cv| !cv.is_empty())
                        .unwrap_or_else(|| format!("marble:{id}")),
                    None => "new:marble".into(),
                }
            }
        };
        // A send to a marble with no chat yet is scoped to the marble, and its
        // first turn gives the marble a chat; a retry arriving after that must
        // still find the first send, so marble sends also match by marble.
        let marble_scope = (path != "/api/everyone")
            .then(|| {
                parsed.get("marbleId").and_then(Value::as_str).or_else(|| {
                    parsed
                        .get("marbles")
                        .and_then(Value::as_array)
                        .and_then(|ids| ids.first())
                        .and_then(Value::as_str)
                })
            })
            .flatten()
            .map(|id| format!("marble:{id}"));
        let mut scopes = vec![scope.clone()];
        scopes.extend(marble_scope.filter(|marble| marble != &scope));
        // A client retry of a send that is still being accepted waits for
        // that first send's answer instead of failing.
        let retry_deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let state = self.lock_state();
            let Some(previous) = state.client_sends.iter().find(|send| {
                send.message.id == id && scopes.iter().any(|s| send.scopes.contains(s))
            }) else {
                break;
            };
            if let Some(response) = &previous.response {
                return Response::json(previous.status, response.clone());
            }
            if std::time::Instant::now() >= retry_deadline {
                return Response::error(409, "client_message_pending");
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(100));
        }
        let client = crate::state::ClientMessage {
            id: id.into(),
            entry_id: format!("entry-{}", crate::next_request_id()),
        };
        let snapshot = {
            let mut state = self.lock_state();
            state.client_sends.push(crate::state::ClientSend {
                message: client.clone(),
                scopes: scopes.clone(),
                status: 202,
                response: None,
            });
            state.bump();
            state.clone()
        };
        if let Some(store) = &self.store
            && store.save(&snapshot).is_err()
        {
            let mut state = self.lock_state();
            state
                .client_sends
                .retain(|send| send.message.entry_id != client.entry_id);
            state.bump();
            return Response::error(503, "state_save_failed");
        }
        let mut response = send_corrected(Some(client.clone()));
        if response.status >= 400 {
            self.lock_state()
                .client_sends
                .retain(|send| send.message.entry_id != client.entry_id);
            self.save_state();
            return response;
        }
        let mut document: Value =
            serde_json::from_str(&response.body).unwrap_or_else(|_| json!({}));
        document["client_message_id"] = json!(id);
        document["entry_id"] = json!(client.entry_id);
        let held_round = path == "/api/everyone"
            && self.prism.is_some()
            && document["queued"] == true
            && parsed
                .get("thread_id")
                .or_else(|| parsed.get("threadId"))
                .is_some_and(Value::is_string);
        let entry = {
            let mut state = self.lock_state();
            if !held_round
                && !state
                    .transcript
                    .iter()
                    .any(|entry| entry.id == client.entry_id)
            {
                state.push_transcript(crate::state::TranscriptEntry {
                    id: client.entry_id.clone(),
                    client_message_id: Some(id.into()),
                    conversation_id: document["conversationId"]
                        .as_str()
                        .filter(|cv| !cv.is_empty())
                        .unwrap_or(
                            if scope.starts_with("new:") || scope.starts_with("marble:") {
                                ""
                            } else {
                                &scope
                            },
                        )
                        .into(),
                    kind: "user".into(),
                    text: parsed["text"].as_str().unwrap_or_default().trim().into(),
                    task_id: document["taskId"].as_str().unwrap_or_default().into(),
                    thread_id: parsed
                        .get("thread_id")
                        .or_else(|| parsed.get("threadId"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    at: now_millis(),
                    ..Default::default()
                });
            }
            let entry = state
                .transcript
                .iter()
                .find(|entry| entry.id == client.entry_id)
                .cloned();
            if let Some(entry) = &entry {
                if !entry.conversation_id.is_empty() {
                    document["conversationId"] = json!(entry.conversation_id);
                }
                if !entry.task_id.is_empty()
                    && document["taskId"].as_str().is_none_or(str::is_empty)
                {
                    document["taskId"] = json!(entry.task_id);
                }
            }
            let receipt = state
                .client_sends
                .iter_mut()
                .find(|send| send.message.entry_id == client.entry_id)
                .unwrap();
            receipt.status = response.status;
            receipt.response = Some(document.clone());
            state.bump();
            let snapshot = state.clone();
            drop(state);
            if let Some(store) = &self.store
                && store.save(&snapshot).is_err()
            {
                return Response::error(503, "state_save_failed");
            }
            entry
        };
        response.body = document.to_string();
        if path == "/api/everyone"
            && !held_round
            && let Some(entry) = entry
        {
            self.events.publish(
                "everyone",
                &entry.task_id,
                "entry",
                serde_json::to_value(&entry).unwrap(),
            );
        }
        response
    }

    /// `POST /api/everyone` — one line to the shared plane, starting a round.
    fn post_everyone(
        &self,
        body: &str,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
    ) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let attachments = match self.resolve_turn_attachments(&parsed) {
            Ok(records) => records,
            Err(response) => return response,
        };
        let text = parsed
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if text.is_empty() && attachments.is_empty() {
            return Response::error(400, "empty_message");
        }
        if text.len() > 64 * 1024 {
            return Response::error(413, "message_too_large");
        }
        let thread =
            match self.requested_thread(&parsed, Some(crate::everyone::EVERYONE_CONVERSATION)) {
                Ok(id) => id,
                Err(response) => return response,
            };
        if Self::council_trigger(&text)
            && let Some(pool) = self.prism.as_ref()
        {
            // A council command is still an owner message in the visible
            // thread. Record it before convening so the inline council card
            // never makes the person's request disappear from history.
            let council_thread = {
                let mut guard = self.lock_state();
                let council_thread = thread
                    .clone()
                    .unwrap_or_else(|| guard.start_everyone_thread(&format!("Council: {text}")).id);
                crate::everyone::mirror(
                    &mut guard,
                    crate::everyone::USER_SPEAKER,
                    "You",
                    "user",
                    text.clone(),
                    "",
                    None,
                );
                let entry = guard
                    .transcript
                    .last_mut()
                    .expect("the user entry was just mirrored");
                entry.thread_id = Some(council_thread.clone());
                entry.attachments = attachments.clone();
                if let Some(client) = &client {
                    entry.id = client.entry_id.clone();
                    entry.client_message_id = Some(client.id.clone());
                }
                guard.refresh_thread(&council_thread);
                guard.bump();
                council_thread
            };
            self.save_state();
            self.events.publish(
                crate::everyone::EVERYONE_CONVERSATION,
                "",
                "everyone",
                json!({"kind": "user", "thread_id":council_thread}),
            );
            return match pool.convene_council(
                Some(council_thread.as_str()),
                None,
                &text,
                Vec::new(),
                crate::council::CouncilBudget::default(),
            ) {
                Ok(council) => Response::json(
                    202,
                    json!({
                        "ok":true,
                        "accepted":true,
                        "council":council.document(),
                        "conversationId":crate::everyone::EVERYONE_CONVERSATION,
                    }),
                ),
                Err(message) => {
                    Response::json(400, json!({"error":"invalid_council","message":message}))
                }
            };
        }
        if let Some((pool, round_thread)) = self.prism.as_ref().zip(thread.as_ref()) {
            return match pool.start_everyone_round(
                round_thread.clone(),
                text,
                client,
                device_time_zone.map(str::to_owned),
                attachments,
                Self::round_message_is_independent(&parsed),
            ) {
                Ok(round) => {
                    let mut response = json!({
                            "ok":true,"accepted":true,"answering":round.answering,"busy":[],
                            "conversationId":crate::everyone::EVERYONE_CONVERSATION,
                    });
                    if round.steered {
                        response["steered"] = json!(true);
                        response["steeredTurns"] = json!(round.steered_turns);
                    }
                    if round.queued {
                        response["queued"] = json!(true);
                        response["queuedBehind"] = json!("round");
                    }
                    if let Some(crate::prism::HeldRound { id, position }) = round.held {
                        self.events.publish(
                            "",
                            "",
                            "queued",
                            json!({"queueId":id,"position":position}),
                        );
                        response["queued"] = json!(true);
                        response["queueId"] = json!(id);
                        response["position"] = json!(position);
                        response["paused"] = json!(true);
                    } else {
                        self.events.publish(
                            crate::everyone::EVERYONE_CONVERSATION,
                            "",
                            "everyone",
                            json!({"kind":"user","thread_id":thread}),
                        );
                    }
                    Response::json(202, response)
                }
                Err((status, error)) => Response::error(status, error),
            };
        }
        let (entry_id, ids) = {
            let mut guard = self.lock_state();
            if thread
                .as_ref()
                .is_some_and(|id| !guard.threads.iter().any(|t| &t.id == id))
            {
                return Response::error(404, "unknown_thread");
            }
            if thread.as_ref().is_some_and(|id| {
                guard
                    .threads
                    .iter()
                    .any(|thread| &thread.id == id && thread.archived)
            }) {
                return Response::error(409, "thread_archived");
            }
            let route = crate::everyone::plan(&guard, &text);
            let routing = route.note(&guard);
            crate::everyone::mirror(
                &mut guard,
                crate::everyone::USER_SPEAKER,
                "You",
                "user",
                text.clone(),
                "",
                None,
            );
            let entry = guard
                .transcript
                .last_mut()
                .expect("the user entry was just mirrored");
            entry.thread_id = thread.clone();
            entry.routing = Some(routing);
            entry.attachments = attachments.clone();
            if let Some(client) = &client {
                entry.id = client.entry_id.clone();
                entry.client_message_id = Some(client.id.clone());
            }
            let entry_id = entry.id.clone();
            if let Some(id) = &thread {
                guard.refresh_thread(id);
            }
            guard.bump();
            (entry_id, route.ids)
        };
        self.save_state();
        self.events.publish(
            crate::everyone::EVERYONE_CONVERSATION,
            "",
            "everyone",
            json!({"kind": "user", "thread_id":thread}),
        );
        self.dispatch_everyone(
            &text,
            ids,
            thread.as_deref(),
            &entry_id,
            device_time_zone,
            &attachments,
        )
    }

    /// Reserve replies before dispatch; busy named engines drain their queue.
    fn dispatch_everyone(
        &self,
        text: &str,
        ids: Vec<String>,
        thread: Option<&str>,
        entry_id: &str,
        device_time_zone: Option<&str>,
        attachments: &[crate::attachments::AttachmentRecord],
    ) -> Response {
        if ids.is_empty() {
            let mut guard = self.lock_state();
            crate::everyone::mirror(
                &mut guard,
                "",
                "",
                "system",
                "There are no Marbles to answer yet.",
                "",
                None,
            );
            guard.bump();
            drop(guard);
            self.save_state();
            return Response::json(200, json!({"ok": true, "answering": [], "busy": []}));
        }
        let mut prepared = Vec::new();
        let mut busy = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let small_talk = crate::normalize::is_small_talk(text);
        for id in &ids {
            if !seen.insert(id.clone()) {
                continue;
            }
            let conversation = crate::everyone::session_id(id, thread);
            let follow_up = {
                let mut state = self.lock_state();
                if let Some(task) = state.tasks.iter().rev().find(|task| {
                    task.status == "running"
                        && !task.id.starts_with("queued-")
                        && task.conversation_id == conversation
                        && crate::normalize::is_small_talk(&task.prompt) == small_talk
                }) {
                    let task_id = task.id.clone();
                    let lane = state.conversation_mut(&conversation).lane;
                    Some((task_id, lane))
                } else {
                    None
                }
            };
            if let Some((task_id, lane)) = follow_up {
                let request = SteerRequest {
                    conversation_id: conversation.clone(),
                    task_id,
                    text: text.to_string(),
                    pebble: None,
                    delivery: None,
                };
                let steered = if id == crate::everyone::DEFAULT_SPEAKER {
                    self.steer.send(lane, request)
                } else {
                    self.prism
                        .as_ref()
                        .is_some_and(|pool| pool.steer(id, request))
                };
                let name = {
                    let state = self.lock_state();
                    state
                        .prism
                        .get(id)
                        .map(|marble| marble.name.clone())
                        .unwrap_or_else(|| state.prism.default_marble().name)
                };
                if steered {
                    prepared.push((id.clone(), name, String::new(), None));
                } else {
                    busy.push(name);
                }
                continue;
            }
            if id == crate::everyone::DEFAULT_SPEAKER {
                let mut request = TurnRequest::new(Some(conversation.clone()), text.to_string());
                request.thread_id = thread.map(str::to_string);
                request.device_time_zone = device_time_zone.map(str::to_owned);
                request.attachments = attachments.to_vec();
                let key = request.host_task_id();
                let mut state = self.lock_state();
                crate::everyone::ensure_session(&mut state, &conversation);
                crate::everyone::reserve(&mut state, entry_id, &key, id, "Marble", thread);
                prepared.push((id.clone(), "Marble".to_string(), key, Some(request)));
            } else {
                let mut state = self.lock_state();
                let Some(marble) = state.prism.get(id).cloned() else {
                    continue;
                };
                crate::everyone::ensure_session(&mut state, &conversation);
                let queued =
                    state
                        .control
                        .enqueue_marble(id.clone(), Some(conversation), text.to_string());
                let key = match queued {
                    Ok(entry) => {
                        let queued = state
                            .control
                            .queue
                            .iter_mut()
                            .find(|e| e.id == entry.id)
                            .unwrap();
                        queued.thread_id = thread.map(str::to_string);
                        queued.device_time_zone = device_time_zone.map(str::to_owned);
                        queued.attachments = attachments.to_vec();
                        entry.id
                    }
                    Err(error) => {
                        tracing::warn!(%error, marble = %id, "Everyone queue is full");
                        format!("failed-{}", crate::next_request_id())
                    }
                };
                crate::everyone::reserve(&mut state, entry_id, &key, id, &marble.name, thread);
                prepared.push((id.clone(), marble.name, key, None));
            }
        }
        self.lock_state().bump();
        self.save_state();
        let mut answering = Vec::new();
        for (id, name, key, request) in prepared {
            if key.is_empty() {
                answering.push(name);
                continue;
            }
            if id == crate::everyone::DEFAULT_SPEAKER {
                let response = self.submit_request(request.unwrap());
                if response.status < 400 {
                    answering.push("Marble".to_string());
                } else {
                    busy.push("Marble".to_string());
                    self.fail_everyone_dispatch(&id, &key, text, "default admission failed");
                }
                continue;
            }
            if self.prism.is_none() || key.starts_with("failed-") {
                self.fail_everyone_dispatch(&id, &key, text, "named admission unavailable");
                busy.push(name);
                continue;
            }
            answering.push(name);
        }
        if let Some(pool) = &self.prism {
            pool.resume_held();
        }
        self.events.publish(
            crate::everyone::EVERYONE_CONVERSATION,
            "",
            "everyone",
            json!({"kind": "dispatch", "answering": answering}),
        );
        Response::json(
            202,
            json!({"ok": true, "answering": answering, "busy": busy}),
        )
    }

    fn fail_everyone_dispatch(&self, speaker: &str, source: &str, prompt: &str, error: &str) {
        let mut state = self.lock_state();
        if !state.everyone_pending.contains_key(source) {
            return;
        }
        state.control.queue.retain(|entry| entry.id != source);
        let thread = state
            .transcript
            .iter()
            .find(|e| e.kind == "pending" && e.task_id == source)
            .and_then(|e| e.thread_id.clone());
        let conversation_id = crate::everyone::session_id(speaker, thread.as_deref());
        crate::everyone::ensure_session(&mut state, &conversation_id);
        state.bind_thread(source, thread.as_deref());
        state
            .conversation_mut(&conversation_id)
            .task_ids
            .push(source.into());
        state.upsert_task(crate::TaskRecord {
            id: source.into(),
            conversation_id: conversation_id.clone(),
            marble_id: if speaker == "marble" {
                String::new()
            } else {
                speaker.into()
            },
            owner: if speaker == "marble" {
                "agent"
            } else {
                "prism"
            }
            .into(),
            status: "failed".into(),
            prompt: prompt.into(),
            at: crate::worker::now_millis(),
            ..Default::default()
        });
        crate::everyone::claim(&mut state, source, source);
        state.record_failure(&conversation_id, source, error);
        crate::everyone::mirror_settlement(&mut state, source, "", "failed", &[]);
        state.bump();
        drop(state);
        self.save_state();
        self.publish_task_event(source, "task.created");
        self.publish_task_event(source, "task.settled");
    }

    /// `POST /api/prism/dispatch` — hand one prompt to several marbles at once.
    fn dispatch_swarm(
        &self,
        body: &str,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
    ) -> Response {
        let Some(pool) = self.prism.as_ref() else {
            return Response::json(
                503,
                json!({
                    "error": "prism_unavailable",
                    "message": "this host did not start a Prism pool",
                }),
            );
        };
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let text = parsed
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let ids: Option<Vec<String>> =
            parsed
                .get("marbles")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                });
        let thread = match self.requested_thread(&parsed, None) {
            Ok(id) => id,
            Err(response) => return response,
        };
        match pool.dispatch_client_in_thread(
            &text,
            ids.as_deref(),
            thread.as_deref(),
            client,
            device_time_zone,
        ) {
            Ok(dispatch) => {
                let mut document = dispatch.document();
                if let Value::Object(map) = &mut document {
                    map.insert("ok".into(), json!(true));
                    map.insert("prism".into(), self.lock_state().prism_document());
                }
                Response::json(202, document)
            }
            Err(refusal) => Response::json(
                refusal.status,
                json!({"error": refusal.code, "message": refusal.message}),
            ),
        }
    }

    fn login(&self, body: &str, peer: &str, secure_cookie: bool) -> Response {
        if !self.policy.requires_token() {
            return Response::json(200, json!({"ok": true, "required": false}));
        }
        if let Some(remaining) = self.login.blocked(peer, now_millis()) {
            return Response::json(
                429,
                json!({
                    "error": "too_many_attempts",
                    "message": "too many failed logins; wait before trying again",
                    "retryAfter": remaining,
                }),
            )
            .with_header("Retry-After", remaining.to_string());
        }
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(token) = parsed.get("token").and_then(Value::as_str) else {
            return Response::error(400, "invalid_token");
        };
        if !self.policy.accepts_token(token) {
            self.login.record_failure(peer, now_millis());
            return Response::error(401, "unauthorized");
        }
        self.login.record_success(peer);
        Response::json(200, json!({"ok": true, "required": true}))
            .with_header("Set-Cookie", session_cookie(token, 2592000, secure_cookie))
    }

    /// Product document. `lean` keeps the structure but omits the transcript, so
    /// a polling client can refresh control, presence, and counts without
    /// re-reading months of history over the tailnet.
    fn state_response(&self, head: &RequestHead, lean: bool) -> Response {
        // A revision is the document's identity: nothing in it changes without a
        // bump, so an unchanged poll can be answered without encoding a copy.
        // Pending approvals arrive from the runtime rather than the document, so
        // their count is part of the identity too.
        let cached = self.cached_state();
        let revision = cached.revision;
        let pending_approvals = self.approvals.pending();
        let approvals = pending_approvals.len();
        let mut approval_hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut approval_fingerprints: Vec<String> = pending_approvals
            .iter()
            .map(|approval| {
                format!(
                    "{}|{}|{}|{}|{}|{}|{}",
                    approval.request_id,
                    approval.conversation_id.as_deref().unwrap_or_default(),
                    approval.task_id.as_deref().unwrap_or_default(),
                    approval.thread_id.as_deref().unwrap_or_default(),
                    approval.agent_id.as_deref().unwrap_or_default(),
                    approval.agent_name.as_deref().unwrap_or_default(),
                    approval
                        .engine_conversation_id
                        .as_deref()
                        .unwrap_or_default(),
                )
            })
            .collect();
        approval_fingerprints.sort();
        for fingerprint in &approval_fingerprints {
            for byte in fingerprint.as_bytes() {
                approval_hash ^= u64::from(*byte);
                approval_hash = approval_hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        let etag = format!(
            "\"{revision}-{approvals}-{approval_hash:08x}{}\"",
            if lean { "-lean" } else { "" }
        );
        if etag_matches(head, &etag) {
            return Response::not_modified(&etag);
        }
        let owned_snapshot;
        let snapshot = if lean {
            let mut snapshot = cached.as_ref().clone();
            snapshot.transcript.clear();
            owned_snapshot = snapshot;
            &owned_snapshot
        } else {
            cached.as_ref()
        };
        let transcript_count = cached.transcript.len();
        let mut value = snapshot.encode();
        if let Value::Object(ref mut map) = value {
            map.insert(
                "approvals".into(),
                json!(normalized_pending_approvals(snapshot, &pending_approvals)),
            );
            map.insert(
                "deletedChats".into(),
                json!(
                    snapshot
                        .deleted_chats
                        .iter()
                        .map(|item| json!({
                            "id": item.id, "title": item.title, "deletedAt": item.deleted_at,
                        }))
                        .collect::<Vec<_>>()
                ),
            );
            if let Some(Value::Array(conversations)) = map.get_mut("conversations") {
                conversations.retain(|chat| chat["id"] != crate::threads::GROUP_CONVERSATION);
                for chat in conversations {
                    if chat["id"] == crate::everyone::EVERYONE_CONVERSATION {
                        chat["groupId"] = json!("everyone");
                        chat["groupName"] = json!("Everyone");
                    }
                }
            }
            if let Some(Value::Array(threads)) = map.get_mut("threads") {
                for thread in threads {
                    if thread["conversationId"] == crate::everyone::EVERYONE_CONVERSATION
                        || thread["conversation_id"] == crate::everyone::EVERYONE_CONVERSATION
                        || thread["group"].is_object()
                    {
                        thread["groupId"] = thread["id"].clone();
                        thread["groupName"] = thread["title"]
                            .as_str()
                            .filter(|title| !title.trim().is_empty())
                            .map(|title| json!(title))
                            .unwrap_or_else(|| json!("Everyone"));
                    }
                }
            }
            map.insert("transcriptCount".into(), json!(transcript_count));
            if lean {
                map.insert("transcript".into(), Value::Array(Vec::new()));
                map.insert("transcriptOmitted".into(), json!(true));
            }
            // Derived documents: the raw counters are not the whole story.
            map.insert("presence".into(), snapshot.presence.document(snapshot));
            map.insert("prism".into(), snapshot.prism_document());
            map.insert("memory".into(), normalized_memory_document(snapshot));
            map.insert("routines".into(), snapshot.routines.document());
            map.insert("notifications".into(), snapshot.notifications.document());
            map.insert("voice".into(), snapshot.voice.document());
            map.insert("retention".into(), snapshot.retention.document());
            map.insert(
                "devices".into(),
                Value::Array(
                    snapshot
                        .devices
                        .iter()
                        .map(|device| {
                            json!({
                                "tokenPrefix": device.token.chars().take(8).collect::<String>(),
                                "platform": device.platform,
                                "topic": device.topic,
                                "lastSeenAt": device.last_seen_at,
                            })
                        })
                        .collect(),
                ),
            );
        }
        // The state document is a surface like any other: whatever write-time
        // scrubbing missed — an old document, a value a connector description
        // smuggled in — cannot cross here. String values are scrubbed deep in
        // the document; structure and keys stay byte-exact so clients keep
        // the registrations and settings they legitimately read.
        let value = glass_redaction::redact_strings(&value);
        Response::json(200, value)
            .with_header("ETag", etag)
            .with_header("Cache-Control", "no-cache")
    }

    /// `GET /api/export` — a portable copy of the durable document. With
    /// `conversationId`, only that conversation's record, tasks, and history.
    fn export_response(&self, head: &RequestHead) -> Response {
        let conversation_id = head.query_param("conversationId").unwrap_or_default();
        if !conversation_id.is_empty() && !valid_conversation_id(&conversation_id) {
            return Response::error(400, "invalid_conversation_id");
        }
        let guard = self.cached_state();
        if conversation_id.is_empty() {
            return Response::json(
                200,
                json!({
                    "format": "glass-marble/v1",
                    "exportedAt": now_millis(),
                    "revision": guard.revision,
                    "state": &*guard,
                }),
            )
            .with_header(
                "Content-Disposition",
                "attachment; filename=\"marble-export.json\"",
            );
        }
        let Some(conversation) = guard
            .conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id)
        else {
            return Response::json(404, json!({"error": "unknown_conversation"}));
        };
        let tasks: Vec<&crate::state::TaskRecord> = guard
            .tasks
            .iter()
            .filter(|task| task.conversation_id == conversation_id)
            .collect();
        let transcript: Vec<&crate::state::TranscriptEntry> = guard
            .transcript
            .iter()
            .filter(|entry| entry.conversation_id == conversation_id)
            .collect();
        Response::json(
            200,
            json!({
                "format": "glass-marble-conversation/v1",
                "exportedAt": now_millis(),
                "revision": guard.revision,
                "conversation": conversation,
                "tasks": tasks,
                "transcript": transcript,
            }),
        )
        .with_header(
            "Content-Disposition",
            "attachment; filename=\"marble-conversation.json\"",
        )
    }

    /// `GET /api/transcript/search?q=…` — newest matches across all history.
    fn search_transcript(&self, head: &RequestHead) -> Response {
        let query = head.query_param("q").unwrap_or_default();
        if query.trim().is_empty() {
            return Response::json(200, json!({"query": query, "hits": []}));
        }
        let limit = head
            .query_param("limit")
            .and_then(|raw| raw.parse::<usize>().ok())
            .unwrap_or(30);
        let guard = self.cached_state();
        let hits: Vec<Value> = guard
            .search_transcript(&query, limit)
            .into_iter()
            .map(|entry| {
                let title = guard
                    .conversations
                    .iter()
                    .find(|conversation| conversation.id == entry.conversation_id)
                    .map(|conversation| conversation.title.clone())
                    .unwrap_or_default();
                let preview: String = entry.text.chars().take(280).collect();
                json!({
                    "conversationId": entry.conversation_id,
                    "title": title,
                    "kind": entry.kind,
                    "text": preview,
                    "at": entry.at,
                    "taskId": entry.task_id,
                })
            })
            .collect();
        Response::json(200, json!({"query": query, "hits": hits}))
    }

    fn attachment_store(&self) -> Option<crate::attachments::AttachmentStore> {
        self.attachment_store_for(None)
    }

    fn attachment_store_for(
        &self,
        scope_id: Option<&str>,
    ) -> Option<crate::attachments::AttachmentStore> {
        let data_dir = self
            .store
            .as_ref()
            .and_then(|store| store.data_dir().map(std::path::Path::to_path_buf))
            .unwrap_or_else(|| std::env::temp_dir().join("glass-marble-attachments"));
        let workspace = scope_id
            .and_then(|scope| {
                self.store
                    .as_ref()
                    .and_then(|store| store.conversation_root(scope))
                    .map(|root| root.join("workspace"))
            })
            .or_else(|| std::env::current_dir().ok());
        Some(crate::attachments::AttachmentStore::new(
            data_dir, workspace,
        ))
    }

    fn activity_response(&self, head: &RequestHead) -> Response {
        let filter = crate::activity::ActivityFilter::parse(head.query_param("filter").as_deref());
        let state = self.cached_state();
        let mut snapshot = crate::activity::build_snapshot(state.as_ref(), filter);
        snapshot.pending_approvals =
            normalized_pending_approvals(state.as_ref(), &self.approvals.pending());
        Response::json(200, json!(snapshot))
    }

    fn upload_attachment(&self, body: &str) -> Response {
        use base64::Engine;
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let scope_id = parsed
            .get("scopeId")
            .or_else(|| parsed.get("conversationId"))
            .or_else(|| parsed.get("threadId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("draft");
        let name = parsed
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("attachment");
        let declared_media = parsed.get("mediaType").and_then(Value::as_str);
        let data_b64 = match parsed.get("dataBase64").and_then(Value::as_str) {
            Some(raw) if !raw.trim().is_empty() => raw.trim(),
            _ => return Response::error(400, "missing_attachment_data"),
        };
        let bytes = match base64::engine::general_purpose::STANDARD.decode(data_b64) {
            Ok(bytes) => bytes,
            Err(_) => return Response::error(400, "invalid_base64"),
        };
        let Some(store) = self.attachment_store_for(Some(scope_id)) else {
            return Response::error(503, "attachment_storage_unavailable");
        };
        let record = match store.save(scope_id, name, declared_media, &bytes, now_millis()) {
            Ok(record) => record,
            Err(error) => {
                return Response::json(
                    error.status,
                    json!({"error": error.code, "message": error.message}),
                );
            }
        };
        {
            let mut state = self.lock_state();
            state.attachments.push(record.clone());
            state.bump();
        }
        self.save_state();
        Response::json(
            201,
            json!({
                "ok": true,
                "attachment": record,
                "url": format!("/api/attachments/{}/{}", record.scope_id, record.id),
            }),
        )
    }

    fn link_preview_response(&self, head: &RequestHead) -> Response {
        let Some(url) = head.query_param("url").filter(|url| url.len() <= 4096) else {
            return Response::error(400, "invalid_preview_url");
        };
        if let Some(cached) = crate::link_preview::cached(&url) {
            return Response::json(200, cached);
        }
        let preview = match crate::link_preview::fetch(&url) {
            Ok(preview) => preview,
            Err(reason) => {
                return Response::json(
                    400,
                    json!({"error":"invalid_preview_url","message":reason}),
                );
            }
        };
        let image_attachment_id = preview.image_url.as_deref().and_then(|image_url| {
            let (media_type, bytes) = crate::link_preview::fetch_image(image_url).ok()?;
            let name = url::Url::parse(image_url)
                .ok()
                .and_then(|url| url.path_segments()?.next_back().map(str::to_owned))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "preview-image".into());
            let store = self.attachment_store_for(Some(crate::link_preview::ATTACHMENT_SCOPE))?;
            let record = store
                .save(
                    crate::link_preview::ATTACHMENT_SCOPE,
                    &name,
                    Some(&media_type),
                    &bytes,
                    now_millis(),
                )
                .ok()?;
            let id = record.id.clone();
            let mut state = self.lock_state();
            state.attachments.push(record);
            state.bump();
            drop(state);
            self.save_state();
            Some(id)
        });
        let mut value = json!({"url": url});
        if let Some(title) = preview.title {
            value["title"] = json!(title);
        }
        if let Some(site_name) = preview.site_name {
            value["siteName"] = json!(site_name);
        }
        if let Some(id) = image_attachment_id {
            value["imageAttachmentId"] = json!(id);
        }
        crate::link_preview::cache(url, value.clone());
        Response::json(200, value)
    }

    fn get_attachment(&self, scope: &str, id: &str) -> Response {
        let record = {
            let state = self.cached_state();
            state
                .attachments
                .iter()
                .find(|a| a.scope_id == scope && a.id == id)
                .cloned()
        };
        let Some(record) = record else {
            return Response::error(404, "unknown_attachment");
        };
        let Some(store) = self.attachment_store() else {
            return Response::error(503, "attachment_storage_unavailable");
        };
        match store.read_bytes(&record.scope_id, &record.id) {
            Ok(bytes) => {
                let mut response = Response::bytes(200, &record.media_type, bytes);
                response
                    .headers
                    .push(("X-Content-Type-Options".into(), "nosniff".into()));
                if !record.is_image {
                    let safe_name = record.name.replace(['"', '\\', '\r', '\n'], "_");
                    response.headers.push((
                        "Content-Disposition".into(),
                        format!("attachment; filename=\"{safe_name}\""),
                    ));
                    response.headers.push((
                        "Content-Security-Policy".into(),
                        "default-src 'none'; sandbox".into(),
                    ));
                }
                response
            }
            Err(_) => Response::error(404, "attachment_missing"),
        }
    }

    fn delete_attachment(&self, scope: &str, id: &str) -> Response {
        let (removed, workspace_scopes) = {
            let mut state = self.lock_state();
            let before = state.attachments.len();
            let found = state
                .attachments
                .iter()
                .find(|a| a.scope_id == scope && a.id == id)
                .cloned();
            state
                .attachments
                .retain(|a| !(a.scope_id == scope && a.id == id));
            if state.attachments.len() != before {
                state.bump();
            }
            let mut scopes: Vec<String> = state
                .conversations
                .iter()
                .map(|c| {
                    crate::everyone::group_session_thread(&c.id)
                        .unwrap_or(c.id.as_str())
                        .to_string()
                })
                .collect();
            scopes.sort();
            scopes.dedup();
            (found, scopes)
        };
        let Some(record) = removed else {
            return Response::error(404, "unknown_attachment");
        };
        if let Some(store) = self.attachment_store_for(Some(&record.scope_id)) {
            store.delete_one(&record);
        }
        for ws_scope in workspace_scopes {
            if ws_scope == record.scope_id {
                continue;
            }
            if let Some(store) = self.attachment_store_for(Some(&ws_scope)) {
                store.delete_workspace_copy(&record);
            }
        }
        self.save_state();
        Response::json(200, json!({"ok": true, "deleted": id}))
    }

    fn conversation_stats(&self, id: &str) -> Response {
        // Core reports the session's model and window; token counts come from
        // the `usage` events Core sent for this chat's turns.
        let session = self.core_session_call("session/validate");
        let state = self.cached_state();
        let Some(conv) = state.conversations.iter().find(|c| c.id == id) else {
            return Response::error(404, "unknown_conversation");
        };
        let messages = state
            .transcript
            .iter()
            .filter(|e| e.conversation_id == id)
            .count();
        let tool_calls = state
            .transcript
            .iter()
            .filter(|e| e.conversation_id == id && e.kind == "tool")
            .count();
        let attachments = state
            .attachments
            .iter()
            .filter(|a| a.scope_id == id)
            .count();
        let (mut input_tokens, mut output_tokens, mut cache_read_tokens) = (0u64, 0u64, 0u64);
        let mut turns = 0usize;
        for task in state.tasks.iter().filter(|t| t.conversation_id == id) {
            turns += 1;
            if let Some(usage) = state.task_usage.get(&task.id) {
                input_tokens += usage.input_tokens;
                output_tokens += usage.output_tokens;
                cache_read_tokens += usage.cache_read_tokens;
            }
        }
        Response::json(
            200,
            json!({
                "conversationId": conv.id,
                "marbleId": conv.marble_id.as_deref().unwrap_or("marble"),
                "model": session
                    .as_ref()
                    .and_then(|session| session["model"].as_str())
                    .unwrap_or(state.model.as_str()),
                "contextWindow": session.as_ref().map(|session| session["contextWindow"].clone()),
                "imageInput": session.as_ref().map(|session| session["imageInput"].clone()),
                "turns": turns,
                "messages": messages,
                "toolCalls": tool_calls,
                "attachments": attachments,
                "inputTokens": input_tokens,
                "outputTokens": output_tokens,
                "cacheReadTokens": cache_read_tokens,
            }),
        )
    }

    fn compact_conversation(&self, id: &str) -> Response {
        let core = {
            let mut state = self.lock_state();
            let Some(record) = state.conversations.iter().find(|c| c.id == id).cloned() else {
                return Response::error(404, "unknown_conversation");
            };
            let messages = state
                .transcript
                .iter()
                .filter(|e| {
                    e.conversation_id == id && matches!(e.kind.as_str(), "user" | "assistant")
                })
                .count();
            if messages < 2 {
                return Response::json(200, json!({"ok": true, "compacted": 0, "queued": false}));
            }
            if record.engine_conversation_id.is_empty() && record.engine_fork.is_none() {
                return Response::json(200, json!({"ok": true, "compacted": 0, "queued": false}));
            }
            // Core runs its tiered compaction (trim, summary, eviction) on this
            // same conversation before the next turn, keeping state notes and
            // the todo. It is backend-only: no transcript row and no event.
            state.conversation_mut(id).compact_next = true;
            state.bump();
            messages
        };
        self.save_state();
        Response::json(200, json!({"ok": true, "compacted": core, "queued": true}))
    }

    fn fork_conversation(&self, id: &str, body: &str) -> Response {
        let parsed: Value = if body.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).unwrap_or(Value::Null)
        };
        let up_to_entry = parsed.get("entryId").and_then(Value::as_str);
        let new_id = format!("chat-{}", crate::next_request_id());
        let created = {
            let mut state = self.lock_state();
            let Some(source) = state.conversations.iter().find(|c| c.id == id).cloned() else {
                return Response::error(404, "unknown_conversation");
            };
            let copied_sources: Vec<crate::state::TranscriptEntry> = state
                .transcript
                .iter()
                .filter(|e| e.conversation_id == id)
                .cloned()
                .collect();
            let mut hidden_facts = source.hidden_facts.clone();
            if let Some(target) = up_to_entry {
                let branch_from = copied_sources
                    .iter()
                    .position(|entry| entry.id == target)
                    .and_then(|pos| {
                        let kept_task = &copied_sources[pos].task_id;
                        copied_sources[pos + 1..]
                            .iter()
                            .find(|entry| !entry.task_id.is_empty() && entry.task_id != *kept_task)
                            .map(|entry| entry.at)
                    });
                if let Some(branch_from) = branch_from {
                    let added = state
                        .memory
                        .facts
                        .iter()
                        .filter(|fact| fact.conversation_id == id && fact.created_at >= branch_from)
                        .filter(|fact| !hidden_facts.contains(&fact.id))
                        .map(|fact| fact.id.clone())
                        .collect::<Vec<_>>();
                    hidden_facts.extend(added);
                }
            }
            let mut copied: Vec<crate::state::TranscriptEntry> = Vec::new();
            let mut renamed = std::collections::HashMap::new();
            for entry in state.transcript.iter().filter(|e| e.conversation_id == id) {
                let mut cloned = entry.clone();
                cloned.conversation_id = new_id.clone();
                cloned.id = format!("fork-{}", crate::next_request_id());
                renamed.insert(entry.id.clone(), cloned.id.clone());
                copied.push(cloned);
                if up_to_entry.is_some_and(|target| entry.id == target) {
                    break;
                }
            }
            let now = now_millis();
            let record = state.conversation_mut(&new_id);
            record.title = if source.title.is_empty() {
                "Forked chat".into()
            } else {
                format!("{} (fork)", source.title)
            };
            record.marble_id = source.marble_id.clone();
            record.updated_at = now;
            record.lane = crate::state::ConversationRecord::UNASSIGNED_LANE;
            record.needs_engine_session = true;
            record.compaction_summary = source.compaction_summary.clone();
            record.rewinds = source
                .rewinds
                .iter()
                .filter_map(|r| {
                    Some(crate::state::Rewind {
                        to: renamed.get(&r.to)?.clone(),
                        marker: renamed.get(&r.marker)?.clone(),
                    })
                })
                .collect();
            record.hidden_facts = hidden_facts;
            // A chat with its own Core store forks inside a copy of that store,
            // so Core still owns the forked context.
            let store_ready = !source.private_storage
                || self
                    .store
                    .as_ref()
                    .and_then(|store| {
                        Some((
                            store.conversation_root(id)?,
                            store.conversation_root(&new_id)?,
                        ))
                    })
                    .filter(|(from, _)| from.is_dir())
                    .is_some_and(|(from, to)| {
                        copy_dir(&from, &to).is_ok() && {
                            let memory = crate::conversation::chat_memory_file;
                            if let Some((old, new)) = memory(&from, &self.chat_workspace(id, &from))
                                .zip(memory(&to, &to.join("workspace")))
                                .filter(|(old, _)| old.is_file())
                            {
                                let _ = new.parent().map(std::fs::create_dir_all);
                                let _ = std::fs::copy(old, new);
                            }
                            true
                        }
                    });
            if !source.engine_conversation_id.is_empty() && store_ready {
                let as_of = up_to_entry.and_then(|target| {
                    let entries: Vec<&crate::state::TranscriptEntry> =
                        copied_sources.iter().collect();
                    let pos = entries.iter().position(|e| e.id == target)?;
                    let kept = entries[pos].task_id.clone();
                    let later = entries[pos + 1..]
                        .iter()
                        .map(|e| e.task_id.clone())
                        .find(|task| !task.is_empty() && *task != kept)?;
                    source.checkpoint_at(&later)
                });
                if up_to_entry.is_none() || as_of.is_some() {
                    // A rewind not yet applied to Core is where the chat's
                    // context really is, so the fork starts there too.
                    let pending = source.engine_fork.clone().filter(|_| up_to_entry.is_none());
                    record.engine_fork = Some(pending.or_else(|| as_of.clone()).unwrap_or(
                        crate::state::EngineFork {
                            conversation: source.engine_conversation_id.clone(),
                            as_of: None,
                        },
                    ));
                    record.needs_engine_session = false;
                    if source.private_storage {
                        record.private_storage = true;
                        if let Some(as_of) = &as_of
                            && let Some(root) = self
                                .store
                                .as_ref()
                                .and_then(|s| s.conversation_root(&new_id))
                        {
                            crate::conversation::restore_memory_at(
                                &root,
                                &root,
                                &root.join("workspace"),
                                &as_of.memory_key(),
                            );
                        }
                    } else {
                        record.lane = source.lane;
                    }
                }
            }
            let summary_opt = if source.compaction_summary.trim().is_empty() {
                None
            } else {
                Some(source.compaction_summary.as_str())
            };
            if record.engine_fork.is_none() {
                record.seed_context = crate::state::format_seed_context(
                    &crate::state::in_context(&copied, &record.rewinds),
                    summary_opt,
                );
            }
            let snapshot = record.clone();
            for entry in copied {
                state.push_transcript(entry);
            }
            state.bump();
            snapshot
        };
        self.save_state();
        self.events.publish(
            &new_id,
            "",
            "conversation",
            json!({"forkedFrom": id, "created": new_id}),
        );
        Response::json(201, json!({"ok": true, "conversation": created}))
    }

    /// The workspace a private chat's Core works in; group chats share one.
    fn chat_workspace(&self, id: &str, root: &std::path::Path) -> std::path::PathBuf {
        crate::everyone::group_session_thread(id)
            .and_then(|thread| self.store.as_ref()?.conversation_root(thread))
            .unwrap_or_else(|| root.to_path_buf())
            .join("workspace")
    }

    fn rewind_conversation(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(entry_id) = parsed.get("entryId").and_then(Value::as_str) else {
            return Response::error(400, "missing_entry_id");
        };
        let (rewound, forked) = {
            let mut state = self.lock_state();
            let Some(record) = state.conversations.iter().find(|c| c.id == id).cloned() else {
                return Response::error(404, "unknown_conversation");
            };
            let entries: Vec<crate::state::TranscriptEntry> = state
                .transcript
                .iter()
                .filter(|e| e.conversation_id == id)
                .cloned()
                .collect();
            let Some(pos) = entries.iter().position(|e| e.id == entry_id) else {
                return Response::error(404, "unknown_entry");
            };
            let kept_task = entries[pos].task_id.clone();
            let later_entry = entries[pos + 1..]
                .iter()
                .find(|entry| !entry.task_id.is_empty() && entry.task_id != kept_task);
            let later_task = later_entry.map(|entry| entry.task_id.clone());
            let undone_from = later_entry.map(|entry| entry.at);
            let rewound = entries[pos + 1..]
                .iter()
                .filter(|e| matches!(e.kind.as_str(), "user" | "assistant"))
                .count();
            let checkpoint = later_task
                .as_ref()
                .and_then(|task| record.checkpoint_at(task));
            let forked = checkpoint.is_some();
            if record.private_storage
                && let Some(checkpoint) = &checkpoint
                && let Some(root) = self.store.as_ref().and_then(|s| s.conversation_root(id))
            {
                crate::conversation::restore_memory_at(
                    &root,
                    &root,
                    &self.chat_workspace(id, &root),
                    &checkpoint.memory_key(),
                );
            }
            let context = crate::state::in_context(&entries[..=pos], &record.rewinds);
            let marker = format!("rewind-{}", crate::next_request_id());
            let record = state.conversation_mut(id);
            for later in &entries[pos + 1..] {
                if later.task_id != kept_task {
                    record.remove_checkpoint(&later.task_id);
                }
            }
            record.rewinds.push(crate::state::Rewind {
                to: entry_id.to_string(),
                marker: marker.clone(),
            });
            if let Some(checkpoint) = checkpoint {
                // Core's rewind is context-only: the engine forks at the
                // checkpoint before the next turn, and the chat keeps every row.
                record.engine_fork = Some(checkpoint);
            } else {
                record.engine_conversation_id.clear();
                record.needs_engine_session = true;
                record.seed_context = crate::state::format_seed_context(&context, None);
            }
            state.push_transcript(crate::state::TranscriptEntry {
                id: marker,
                conversation_id: id.to_string(),
                kind: "system".into(),
                text: "Rewound to an earlier message. The messages after it stay here for reference, but they are no longer in context.".into(),
                at: now_millis(),
                ..Default::default()
            });
            if let Some(undone_from) = undone_from {
                state
                    .memory
                    .facts
                    .retain(|fact| fact.conversation_id != id || fact.created_at < undone_from);
            }
            state.bump();
            (rewound, forked)
        };
        self.save_state();
        self.events.publish(
            id,
            "",
            "conversation",
            json!({"rewound": rewound, "entryId": entry_id, "core": forked}),
        );
        Response::json(
            200,
            json!({"ok": true, "removed": 0, "rewound": rewound, "entryId": entry_id, "core": forked}),
        )
    }

    fn models_response(&self) -> Response {
        let core = self.core_call("models/list", json!({}));
        let state = self.cached_state();
        let active = if !state.model.trim().is_empty() {
            state.model.trim().to_string()
        } else {
            std::env::var("MARBLE_OPENAI_COMPAT_MODEL")
                .or_else(|_| std::env::var("GLASS_MODEL"))
                .unwrap_or_default()
        };
        let active = if active.is_empty() {
            core.as_ref()
                .and_then(|core| core["currentModel"].as_str())
                .unwrap_or_default()
                .trim()
                .to_string()
        } else {
            active
        };
        let mut models = Vec::new();
        if !active.is_empty() {
            models.push(json!({"id": active, "active": true, "imageInput": true}));
        }
        for marble in &state.prism.marbles {
            if let Some(card) = &marble.card
                && !card.model.trim().is_empty()
                && !models.iter().any(|m| m["id"] == card.model.trim())
            {
                models.push(json!({
                    "id": card.model.trim(),
                    "active": false,
                    "imageInput": card.image_input.unwrap_or(true),
                }));
            }
        }
        if let Some(listed) = core.as_ref().and_then(|core| core["models"].as_array()) {
            for model in listed {
                let id = model["id"]
                    .as_str()
                    .or_else(|| model.as_str())
                    .unwrap_or_default();
                if !id.is_empty() && !models.iter().any(|m| m["id"] == id) {
                    models.push(json!({
                        "id": id,
                        "active": false,
                        "imageInput": model["imageInput"].as_bool().unwrap_or(true),
                    }));
                }
            }
        }
        let mut marbles = Vec::new();
        let default_card = state.prism.default_card.clone();
        let default_model = default_card
            .as_ref()
            .map(|card| card.model.trim().to_string())
            .unwrap_or_default();
        marbles.push(json!({
            "id": "marble",
            "model": default_model,
            "effectiveModel": if default_model.is_empty() { active.clone() } else { default_model.clone() },
            "inherits": default_model.is_empty(),
        }));
        for marble in &state.prism.marbles {
            let selected = marble
                .card
                .as_ref()
                .map(|card| card.model.trim().to_string())
                .unwrap_or_default();
            marbles.push(json!({
                "id": marble.id,
                "model": selected,
                "effectiveModel": if selected.is_empty() { active.clone() } else { selected.clone() },
                "inherits": selected.is_empty(),
            }));
        }
        Response::json(
            200,
            json!({"activeModel": active, "models": models, "core": core.is_some(), "marbles": marbles}),
        )
    }

    fn usage_response(&self, marble_id: Option<&str>) -> Response {
        let (state, valid) = {
            let state = self.lock_state();
            let valid = marble_id.is_none_or(|id| {
                crate::usage::canonical_marble_id(id) == "marble" || state.prism.get(id).is_some()
            });
            (state.clone(), valid)
        };
        if !valid {
            return Response::error(404, "unknown_marble");
        }
        let auth = self.core_call("auth/status", json!({}));
        Response::json(
            200,
            crate::usage::usage_envelope(&state, auth.as_ref(), marble_id, now_millis()),
        )
    }

    fn auth_status_response(&self) -> Response {
        if let Some(status) = self.core_call("auth/status", json!({})) {
            let ready = status["credentialReady"].as_bool().unwrap_or(false);
            let session = self.core_session_call("session/validate");
            return Response::json(
                200,
                json!({"ready": ready, "core": status, "session": session}),
            );
        }
        let openai_compat = std::env::var("MARBLE_OPENAI_COMPAT_API_KEY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        let anthropic = std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        let openai = std::env::var("OPENAI_API_KEY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        let ready = openai_compat || anthropic || openai;
        Response::json(
            200,
            json!({
                "ready": ready,
                "providers": {
                    "openaiCompatible": openai_compat,
                    "anthropic": anthropic,
                    "openai": openai,
                }
            }),
        )
    }

    fn commands_response(&self) -> Response {
        let core: Vec<Value> = self
            .core_call("commands/list", json!({}))
            .and_then(|catalogue| catalogue["commands"].as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|command| command["runtimeMode"] == "runtime")
            .map(|command| {
                json!({
                    "name": command["name"],
                    "description": command["description"],
                    "source": "core",
                })
            })
            .collect();
        Response::json(
            200,
            json!({
                "core": core,
                "commands": [
                    {"name": "fork", "description": "Fork this conversation into a new chat"},
                    {"name": "rewind", "description": "Rewind conversation context to an earlier message"},
                    {"name": "stats", "description": "Show token and tool usage for this conversation"},
                    {"name": "clear", "description": "Clear the Everyone timeline"},
                    {"name": "models", "description": "List configured models"},
                ]
            }),
        )
    }

    fn answer_human_input(body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let ticket = parsed["ticket"].as_str().unwrap_or_default();
        if parsed["cancel"].as_bool() != Some(true)
            && let Some(answers) = parsed["answers"].as_array()
        {
            let answers: Option<Vec<Vec<String>>> = answers
                .iter()
                .map(|chosen| {
                    chosen
                        .as_array()?
                        .iter()
                        .map(|a| a.as_str().map(str::to_owned))
                        .collect()
                })
                .collect();
            let Some(answers) = answers else {
                return Response::error(400, "invalid_answer");
            };
            return match crate::human::answer_questions(ticket, answers) {
                Ok(()) => Response::json(200, json!({"ok": true})),
                Err("unknown_request") => Response::error(404, "unknown_request"),
                Err(error) => Response::error(400, error),
            };
        }
        if parsed.get("allow").is_some_and(|allow| allow.is_boolean()) {
            let allow =
                parsed["allow"].as_bool() == Some(true) && parsed["cancel"].as_bool() != Some(true);
            let remember = allow && parsed["remember"].as_bool() == Some(true);
            return match crate::human::answer_approval(ticket, allow, remember) {
                Ok(()) => Response::json(200, json!({"ok": true})),
                Err("unknown_request") => Response::error(404, "unknown_request"),
                Err(error) => Response::error(400, error),
            };
        }
        let secret = if parsed["cancel"].as_bool() == Some(true) {
            None
        } else {
            match parsed["secret"].as_str() {
                Some(secret) => Some(secret.to_owned()),
                None => return Response::error(400, "secret_or_cancel_required"),
            }
        };
        match crate::human::answer(ticket, secret) {
            Ok(()) => Response::json(200, json!({"ok": true})),
            Err("unknown_request") => Response::error(404, "unknown_request"),
            Err(error) => Response::error(400, error),
        }
    }

    fn execute_command(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let name = parsed
            .get("name")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_start_matches('/'))
            .unwrap_or_default();
        let conversation_id = parsed
            .get("conversationId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match name {
            "compact" => self.compact_conversation(conversation_id),
            "fork" => self.fork_conversation(conversation_id, body),
            "rewind" => self.rewind_conversation(conversation_id, body),
            "stats" => with_text(self.conversation_stats(conversation_id), stats_text),
            "clear" => self.clear_everyone(),
            "models" => with_text(self.models_response(), models_text),
            _ => match self.core_call(
                "commands/execute",
                json!({"name": name, "arguments": parsed["arguments"].as_str().unwrap_or("")}),
            ) {
                Some(result) => Response::json(200, json!({"core": true, "result": result})),
                None => Response::json(404, json!({"error": "unknown_command", "name": name})),
            },
        }
    }

    fn create_conversation(&self, body: &str) -> Response {
        let parsed: Value = if body.trim().is_empty() {
            Value::Null
        } else {
            match serde_json::from_str(body) {
                Ok(value) => value,
                Err(_) => return Response::error(400, "invalid_json"),
            }
        };
        let agent = parsed["marbleId"].as_str().filter(|id| *id != "marble");
        let id = format!("chat-{}", crate::next_request_id());
        let conversation = {
            let mut state = self.lock_state();
            if agent.is_some_and(|id| state.prism.get(id).is_none()) {
                return Response::error(404, "unknown_marble");
            }
            let record = state.conversation_mut(&id);
            record.marble_id = agent.map(str::to_owned);
            record.updated_at = now_millis();
            record.lane = crate::state::ConversationRecord::UNASSIGNED_LANE;
            record.needs_engine_session = true;
            let conversation = record.clone();
            state.bump();
            conversation
        };
        self.save_state();
        self.events
            .publish(&id, "", "conversation", json!({"created": id}));
        Response::json(201, json!({"conversation": conversation}))
    }

    fn rename_conversation(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let title = parsed
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if title.trim().is_empty() {
            return Response::error(400, "invalid_title");
        }
        let renamed = {
            let mut guard = self.lock_state();
            let renamed = guard.rename_conversation(id, title);
            if renamed {
                guard.bump();
            }
            renamed
        };
        if renamed {
            self.save_state();
            self.events
                .publish("", "", "conversation", json!({"renamed": id}));
        }
        Response::json(
            if renamed { 200 } else { 404 },
            json!({"ok": renamed, "conversations": self.lock_state().conversations}),
        )
    }

    fn archive_conversation(&self, id: &str, archived: bool) -> Response {
        if crate::everyone::is_thread_scoped_session(id)
            || id == crate::threads::GROUP_CONVERSATION
            || id == crate::everyone::EVERYONE_CONVERSATION
        {
            return Response::error(409, "thread_owned_conversation");
        }
        {
            let mut state = self.lock_state();
            let Some(record) = state.conversations.iter_mut().find(|chat| chat.id == id) else {
                return Response::error(404, "unknown_conversation");
            };
            record.archived = archived;
            state.bump();
        }
        if archived {
            self.release_browser_chat(id);
        }
        self.save_state();
        self.events
            .publish(id, "", "conversation", json!({"archived": archived}));
        Response::json(200, json!({"ok":true,"archived":archived}))
    }

    fn release_browser_chat(&self, id: &str) {
        let workspace_id = crate::everyone::group_session_thread(id).unwrap_or(id);
        let Some(workspace) = self
            .store
            .as_ref()
            .and_then(|store| store.conversation_root(workspace_id))
            .map(|root| root.join("workspace"))
        else {
            return;
        };
        if let Some(prism) = &self.prism {
            prism.release_browser_workspace(&workspace);
        }
    }

    fn delete_conversation(&self, id: &str) -> Response {
        if id == crate::everyone::EVERYONE_CONVERSATION {
            return Response::error(409, "default_everyone_protected");
        }
        if crate::everyone::is_thread_scoped_session(id) || id == crate::threads::GROUP_CONVERSATION
        {
            return Response::error(409, "thread_owned_conversation");
        }
        let outcome = {
            let mut guard = self.lock_state();
            guard.check_conversation_deletion(id).and_then(|()| {
                let mut updated = guard.clone();
                updated.thread_events = Default::default();
                updated.retain_deleted_chat(id, &[id.into()], None);
                updated.delete_conversation(id)?;
                updated.attachments.retain(|att| att.scope_id != id);
                updated
                    .control
                    .ledger
                    .retain(|entry| entry.conversation_id != id);
                updated
                    .memory
                    .facts
                    .retain(|item| item.conversation_id != id);
                updated
                    .memory
                    .suggestions
                    .retain(|item| item.conversation_id != id);
                updated
                    .memory
                    .skills
                    .retain(|item| item.conversation_id != id);
                updated.bump();
                if let Some(store) = &self.store {
                    store
                        .save(&updated)
                        .map_err(|error| format!("could not save removed conversation: {error}"))?;
                }
                self.release_browser_chat(id);
                self.commit_removed_chat(&mut guard, updated);
                Ok(())
            })
        };
        match outcome {
            Ok(()) => {
                if let Some(att_store) = self.attachment_store_for(Some(id)) {
                    att_store.delete_scope(id);
                }
                // Its live journal goes too — a deleted chat must not replay
                // a recovered turn into the transcript on the next boot.
                if let Some(store) = &self.store {
                    let removed = crate::live::LiveStore::for_store(store).remove_conversation(id);
                    if removed > 0 {
                        tracing::info!(removed, conversation = %id, "cleared live journal for a deleted conversation");
                    }
                }
                self.events
                    .publish("", "", "conversation", json!({"deleted": id}));
                Response::json(
                    200,
                    json!({"ok": true, "conversations": self.lock_state().conversations}),
                )
            }
            Err(reason) if reason == "unknown conversation" => {
                Response::json(404, json!({"error": "unknown_conversation", "id": id}))
            }
            Err(reason) if reason.starts_with("could not save removed conversation") => {
                Response::json(
                    503,
                    json!({"error":"conversation_delete_failed", "message":reason}),
                )
            }
            Err(reason) => Response::json(
                409,
                json!({"error": "conversation_busy", "message": reason}),
            ),
        }
    }

    fn restore_deleted_chat(&self, id: &str) -> Response {
        let mut state = self.lock_state();
        let mut restored = state.clone();
        restored.thread_events = Default::default();
        if !restored.restore_deleted_chat(id, now_millis()) {
            return Response::error(404, "unknown_deleted_chat");
        }
        restored.bump();
        if let Some(store) = &self.store
            && store.save(&restored).is_err()
        {
            return Response::error(503, "state_save_failed");
        }
        let queued = Self::take_held_host_turns(&mut restored, Some(id));
        self.commit_removed_chat(&mut state, restored);
        drop(state);
        self.events
            .publish(id, "", "conversation", json!({"restored": id}));
        self.dispatch_held_host_turns(queued);
        if let Some(pool) = &self.prism {
            pool.resume_held_everyone(id);
            pool.resume_held_private(id);
        }
        Response::json(200, json!({"ok": true}))
    }

    fn delete_conversation_record(&self, state: &mut ProductState, id: &str) -> Result<(), String> {
        state.check_conversation_deletion(id)?;
        self.remove_conversation_files(state, id)?;
        state.delete_conversation(id)
    }

    fn remove_conversation_files(&self, state: &ProductState, id: &str) -> Result<(), String> {
        self.release_browser_chat(id);
        if let Some(root) = self
            .store
            .as_ref()
            .filter(|_| {
                state
                    .conversations
                    .iter()
                    .any(|record| record.id == id && record.private_storage)
            })
            .and_then(|store| store.conversation_root(id))
        {
            crate::store::remove_conversation_root(&root)
                .map_err(|error| format!("could not remove conversation files: {error}"))?;
        }
        Ok(())
    }

    /// `GET /api/transcript?conversationId=…&after=…` — bounded history for one
    /// conversation. `after` is inclusive so entries that share a millisecond
    /// are never lost; clients deduplicate by content.
    fn threads_route(&self, head: &RequestHead, body: &str) -> Response {
        if head.method == "GET" {
            let conversation = head.query_param("conversation_id").unwrap_or_default();
            let state = self.cached_state();
            let mut threads: Vec<_> = state
                .threads
                .iter()
                .filter(|t| t.conversation_id == conversation)
                .collect();
            threads.sort_by_key(|t| std::cmp::Reverse(t.last_activity_at));
            return Response::json(200, json!({"threads":threads}));
        }
        if head.method != "POST" {
            return Response::error(405, "method_not_allowed");
        }
        let Ok(value) = serde_json::from_str::<Value>(body) else {
            return Response::error(400, "invalid_json");
        };
        if value["conversation_id"] == crate::threads::GROUP_CONVERSATION {
            let mut group: crate::threads::GroupThread =
                match serde_json::from_value(value["group"].clone()) {
                    Ok(group) => group,
                    Err(_) => return Response::error(400, "invalid_group"),
                };
            let title = value["title"].as_str().unwrap_or_default().trim();
            if title.is_empty() {
                return Response::error(400, "missing_title");
            }
            let preset = match value["preset"].as_str() {
                Some("refactor") => &["engineer", "reviewer"][..],
                Some("research") => &["researcher", "reviewer"][..],
                Some("launch") => &["designer", "engineer", "reviewer"][..],
                None => &[][..],
                Some(_) => return Response::error(400, "unknown_crew_preset"),
            };
            group
                .members
                .extend(preset.iter().map(|id| (*id).to_owned()));
            group.closed = false;
            group.suggestions.clear();
            let mut state = self.lock_state();
            group.members = match state.group_members(group.members) {
                Ok(members) => members,
                Err(error) => return Response::error(400, error),
            };
            let thread = state.start_group_thread(title, group);
            state.bump();
            drop(state);
            self.save_state();
            return Response::json(201, json!({"thread":thread}));
        }
        if value["conversation_id"] == crate::everyone::EVERYONE_CONVERSATION
            && value["parent_entry_id"].is_null()
        {
            let thread = {
                let mut state = self.lock_state();
                let thread =
                    state.start_everyone_thread(value["title"].as_str().unwrap_or_default());
                state.bump();
                thread
            };
            self.save_state();
            return Response::json(201, json!({"thread":thread}));
        }
        let (Some(conversation), Some(parent)) = (
            value["conversation_id"].as_str(),
            value["parent_entry_id"].as_str(),
        ) else {
            return Response::error(400, "missing_parent");
        };
        let thread = {
            let mut state = self.lock_state();
            let thread = state.create_thread(conversation, parent);
            if thread.is_some() {
                state.bump();
            }
            thread
        };
        match thread {
            Some(thread) => {
                self.save_state();
                Response::json(200, json!({"thread":thread}))
            }
            None => Response::error(404, "unknown_parent"),
        }
    }

    fn update_everyone_thread(&self, id: &str, action: &str, body: &str) -> Response {
        let mut state = self.lock_state();
        let Some(index) = state.threads.iter().position(|thread| {
            thread.id == id
                && (thread.conversation_id == crate::everyone::EVERYONE_CONVERSATION
                    || thread.group.is_some())
        }) else {
            return Response::error(404, "unknown_thread");
        };
        let conversation = state.threads[index].conversation_id.clone();
        match action {
            "members" if state.threads[index].group.is_some() => {
                let Ok(members) = serde_json::from_str::<Vec<String>>(body) else {
                    return Response::error(400, "invalid_group_members");
                };
                let members = match state.group_members(members) {
                    Ok(members) => members,
                    Err(error) => return Response::error(400, error),
                };
                state.threads[index].group.as_mut().unwrap().members = members;
            }
            "suggestion" if state.threads[index].group.is_some() => {
                let Ok(value) = serde_json::from_str::<Value>(body) else {
                    return Response::error(400, "invalid_suggestion");
                };
                let (Some(agent), Some(add)) = (value["agentId"].as_str(), value["add"].as_bool())
                else {
                    return Response::error(400, "invalid_suggestion");
                };
                let group = state.threads[index].group.as_ref().unwrap();
                if !group.suggestions.iter().any(|item| item.agent_id == agent) {
                    return Response::error(404, "unknown_suggestion");
                }
                if add {
                    let mut members = group.members.clone();
                    members.push(agent.into());
                    let members = match state.group_members(members) {
                        Ok(members) => members,
                        Err(error) => return Response::error(400, error),
                    };
                    state.threads[index].group.as_mut().unwrap().members = members;
                }
                state.threads[index]
                    .group
                    .as_mut()
                    .unwrap()
                    .suggestions
                    .retain(|item| item.agent_id != agent);
            }
            "archive" | "restore" => state.threads[index].archived = action == "archive",
            "rename" => {
                let title = serde_json::from_str::<Value>(body).ok().and_then(|value| {
                    value["title"]
                        .as_str()
                        .map(|title| title.trim().chars().take(80).collect::<String>())
                });
                let Some(title) = title.filter(|title| !title.is_empty()) else {
                    return Response::error(400, "missing_title");
                };
                state.threads[index].title = title;
            }
            "delete" => {
                if state
                    .transcript
                    .iter()
                    .any(|entry| entry.thread_id.as_deref() == Some(id) && entry.kind == "pending")
                {
                    return Response::error(409, "conversation_busy");
                }
                let records = state
                    .conversations
                    .iter()
                    .filter(|record| crate::everyone::session_in_thread(&record.id, id))
                    .map(|record| record.id.clone())
                    .collect::<Vec<_>>();
                if records
                    .iter()
                    .any(|record| state.check_conversation_deletion(record).is_err())
                {
                    return Response::error(409, "conversation_busy");
                }
                return self.delete_thread(&mut state, id, &records, &conversation);
            }
            _ => return Response::error(404, "unknown_thread_action"),
        }
        state.bump();
        drop(state);
        self.save_state();
        self.events.publish(
            &conversation,
            "",
            "conversation",
            json!({"thread_id":id, "action":action}),
        );
        if action == "restore"
            && conversation == crate::everyone::EVERYONE_CONVERSATION
            && let Some(pool) = &self.prism
        {
            pool.resume_held_everyone(id);
        }
        Response::json(200, json!({"ok":true}))
    }

    fn delete_thread(
        &self,
        state: &mut ProductState,
        id: &str,
        records: &[String],
        conversation: &str,
    ) -> Response {
        let mut deleted = state.clone();
        deleted.thread_events = Default::default();
        deleted.retain_deleted_chat(id, records, Some(id));
        for record in records {
            self.release_browser_chat(record);
            if deleted.delete_conversation(record).is_err() {
                return Response::error(409, "conversation_busy");
            }
        }
        deleted.threads.retain(|thread| thread.id != id);
        deleted
            .transcript
            .retain(|entry| entry.thread_id.as_deref() != Some(id));
        deleted
            .attachments
            .retain(|att| att.scope_id != id && !records.iter().any(|r| r == &att.scope_id));
        deleted
            .control
            .ledger
            .retain(|entry| !records.iter().any(|r| r == &entry.conversation_id));
        deleted
            .memory
            .facts
            .retain(|item| !records.iter().any(|r| r == &item.conversation_id));
        deleted
            .memory
            .suggestions
            .retain(|item| !records.iter().any(|r| r == &item.conversation_id));
        deleted
            .memory
            .skills
            .retain(|item| !records.iter().any(|r| r == &item.conversation_id));
        deleted.prune_threads();
        deleted.bump();
        if let Some(store) = &self.store
            && let Err(error) = store.save(&deleted)
        {
            tracing::warn!(%error, thread = %id, "could not persist thread deletion");
            return Response::error(503, "state_save_failed");
        }
        if let Some(att_store) = self.attachment_store_for(Some(id)) {
            att_store.delete_scope(id);
        }
        for record in records {
            if let Some(att_store) = self.attachment_store_for(Some(record)) {
                att_store.delete_scope(record);
            }
        }
        if let Some(store) = &self.store {
            let live = crate::live::LiveStore::for_store(store);
            for record in records {
                let _ = live.remove_conversation(record);
            }
        }
        self.commit_removed_chat(state, deleted);
        self.events.publish(
            conversation,
            "",
            "conversation",
            json!({"thread_id":id, "action":"delete"}),
        );
        Response::json(200, json!({"ok":true}))
    }

    fn commit_removed_chat(&self, state: &mut ProductState, mut deleted: ProductState) {
        deleted.thread_events = state.thread_events.clone();
        if let Some(events) = &deleted.thread_events.0 {
            for task in state.task_threads.keys() {
                if !deleted.task_threads.contains_key(task) {
                    events.unbind_thread(task);
                }
            }
            for (task, thread) in &deleted.task_threads {
                if !state.task_threads.contains_key(task) {
                    events.bind_thread(task, thread, deleted.thread_chat(thread).as_deref());
                }
            }
            events.publish_replies(&deleted);
        }
        *state = deleted;
    }

    /// Explicit owner council convening phrases. The whole message remains the
    /// question because "this" often refers to the thread context around it.
    fn council_trigger(text: &str) -> bool {
        let lower = text.trim().to_lowercase();
        lower.starts_with("@council") || lower.starts_with("debate this")
    }

    /// Whether the owner explicitly marked a same-thread round message as a
    /// new independent request. Without this marker a message that arrives
    /// while its lane is active is treated as a correction and steers the round.
    fn round_message_is_independent(value: &Value) -> bool {
        value
            .get("independent")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || matches!(
                value.get("intent").and_then(Value::as_str),
                Some("new" | "independent" | "queue" | "queued")
            )
    }

    fn requested_thread(
        &self,
        value: &Value,
        conversation: Option<&str>,
    ) -> Result<Option<String>, Response> {
        match value.get("thread_id").or_else(|| value.get("threadId")) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(id)) => {
                let state = self.lock_state();
                let thread = state
                    .threads
                    .iter()
                    .find(|t| &t.id == id)
                    .ok_or_else(|| Response::error(404, "unknown_thread"))?;
                if conversation.is_some_and(|c| c != thread.conversation_id) {
                    return Err(Response::error(409, "thread_conversation_mismatch"));
                }
                if thread.group.is_some() {
                    return Err(Response::error(409, "group_round_required"));
                }
                Ok(Some(id.clone()))
            }
            _ => Err(Response::error(400, "invalid_thread_id")),
        }
    }

    fn transcript_response(&self, head: &RequestHead) -> Response {
        let conversation_id = head.query_param("conversationId").unwrap_or_default();
        if !conversation_id.is_empty() && !valid_conversation_id(&conversation_id) {
            return Response::error(400, "invalid_conversation_id");
        }
        let after = match head.query_param("after") {
            Some(raw) if !raw.is_empty() => match raw.parse::<u64>() {
                Ok(value) => Some(value),
                Err(_) => return Response::error(400, "invalid_cursor"),
            },
            _ => None,
        };
        let around = head.query_param("around");
        // An `around` lookup follows a specific entry id the caller just
        // observed (for example from a `reply` SSE event), so a contended
        // turn-time write must not downgrade it to a stale cache snapshot.
        let guard = if around.is_some() {
            Arc::new(self.lock_state().clone())
        } else {
            self.cached_state()
        };
        if !conversation_id.is_empty()
            && !guard
                .conversations
                .iter()
                .any(|conversation| conversation.id == conversation_id)
        {
            return Response::json(
                404,
                json!({"error": "not_found", "message": "This chat no longer exists"}),
            );
        }
        let main = head.query_param("main").as_deref() == Some("1");
        let entries: Vec<&crate::state::TranscriptEntry> = guard
            .transcript
            .iter()
            .filter(|entry| conversation_id.is_empty() || entry.conversation_id == conversation_id)
            .filter(|entry| !main || entry.thread_id.is_none())
            .filter(|entry| around.is_some() || after.is_none_or(|cursor| entry.at >= cursor))
            .collect();
        let page = match history_page(entries, head, Some(500)) {
            Ok(page) => page,
            Err(response) => return response,
        };
        let cursor = page
            .entries
            .iter()
            .map(|entry| entry.at)
            .max()
            .unwrap_or_default();
        Response::json(
            200,
            json!({
                "conversationId": conversation_id,
                "entries": page.entries,
                "cursor": cursor,
                "omitted": page.omitted,
                "revision": guard.revision,
                "hasMore": page.has_more,
                "nextBefore": page.next_before,
            }),
        )
    }

    fn presence_response(&self) -> Response {
        let guard = self.cached_state();
        Response::json(200, guard.presence.document(&guard))
    }

    fn memory_document(&self) -> Value {
        let guard = self.cached_state();
        normalized_memory_document(&guard)
    }

    fn memory_response(&self) -> Response {
        Response::json(200, self.memory_document())
    }

    fn upload_skill_file(
        &self,
        id: &str,
        head: &RequestHead,
        body: &str,
        raw_body: &[u8],
    ) -> Response {
        use base64::Engine;
        let parsed = if head.header("content-type").is_some_and(|content_type| {
            content_type
                .to_ascii_lowercase()
                .starts_with("multipart/form-data")
        }) {
            parse_multipart_skill_file(head, raw_body)
        } else {
            let data: Value = match serde_json::from_str(body) {
                Ok(data) => data,
                Err(_) => return Response::error(400, "invalid_json"),
            };
            let path = data["path"].as_str().unwrap_or_default().to_string();
            let encoded = data["contentBase64"].as_str().unwrap_or_default();
            let bytes = match base64::engine::general_purpose::STANDARD.decode(encoded) {
                Ok(bytes) => bytes,
                Err(_) => return Response::error(400, "invalid_file_base64"),
            };
            Ok((path, bytes, data["executable"].as_bool().unwrap_or(false)))
        };
        let (path, bytes, executable) = match parsed {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
        let Some(store) = self.store.as_deref() else {
            return Response::error(503, "skill_storage_unavailable");
        };
        let outcome = {
            let mut state = self.lock_state();
            let Some(skill) = state.memory.skills.iter_mut().find(|skill| skill.id == id) else {
                return Response::error(404, "unknown_skill");
            };
            if skill.built_in {
                return Response::error(403, "built_in_skill_readonly");
            }
            match crate::skills::put_file(store, skill, &path, &bytes, executable) {
                Ok(metadata) => {
                    let skill = skill.clone();
                    state.bump();
                    Ok((metadata, skill, state.clone()))
                }
                Err(message) => Err(message),
            }
        };
        match outcome {
            Ok((metadata, skill, snapshot)) => {
                self.save_state();
                self.events.publish(
                    "",
                    "",
                    "knowledge.skill",
                    serde_json::to_value(&skill).unwrap_or(Value::Null),
                );
                drop(snapshot);
                Response::json(200, json!({"ok":true,"file":metadata}))
            }
            Err(message) => {
                Response::json(400, json!({"error":"invalid_skill_file","message":message}))
            }
        }
    }

    fn skill_file_response(&self, id: &str, path: &str) -> Response {
        let Some(store) = self.store.as_deref() else {
            return Response::error(503, "skill_storage_unavailable");
        };
        let (skill, metadata) = {
            let state = self.lock_state();
            let Some(skill) = state
                .memory
                .skills
                .iter()
                .find(|skill| skill.id == id)
                .cloned()
            else {
                return Response::error(404, "unknown_skill");
            };
            let Some(metadata) = skill.files.iter().find(|file| file.path == path).cloned() else {
                return Response::error(404, "unknown_skill_file");
            };
            (skill, metadata)
        };
        match crate::skills::read_file(store, &skill, path) {
            Ok(bytes) => Response::bytes(200, &metadata.media_type, bytes)
                .with_header("Content-Disposition", "attachment"),
            Err(_) => Response::error(404, "unknown_skill_file"),
        }
    }

    fn delete_skill_file(&self, id: &str, path: &str) -> Response {
        let Some(store) = self.store.as_deref() else {
            return Response::error(503, "skill_storage_unavailable");
        };
        {
            let mut state = self.lock_state();
            let Some(skill) = state.memory.skills.iter_mut().find(|skill| skill.id == id) else {
                return Response::error(404, "unknown_skill");
            };
            if skill.built_in {
                return Response::error(403, "built_in_skill_readonly");
            }
            match crate::skills::delete_file(store, skill, path) {
                Ok(true) => {
                    state.bump();
                }
                Ok(false) => return Response::error(404, "unknown_skill_file"),
                Err(message) => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_skill_file","message":message}),
                    );
                }
            }
        }
        self.save_state();
        Response::json(200, json!({"ok":true,"deleted":true}))
    }

    fn update_knowledge(&self, id: &str, action: &str, body: &str) -> Response {
        let data = if body.trim().is_empty() {
            Value::Null
        } else {
            match serde_json::from_str::<Value>(body) {
                Ok(data) => data,
                Err(_) => return Response::error(400, "invalid_json"),
            }
        };
        let strings = |value: &Value| serde_json::from_value::<Vec<String>>(value.clone()).ok();
        let text = |key: &str| data[key].as_str().unwrap_or_default().to_owned();
        let mut state = self.lock_state();
        let updated = match action {
            "delete" => {
                // The files stay on disk while the skill sits in the
                // recently-deleted window: a restore must bring back a
                // runnable skill, not an empty shell. They become orphans
                // only when the window expires, which the sweep below reclaims.
                state.memory.delete(id)
            }
            "restore" => state.memory.restore(id),
            "share-memory" => {
                let Some(shared) = data["shared"].as_bool() else {
                    return Response::error(400, "invalid_sharing");
                };
                if let Some(fact) = state.memory.facts.iter_mut().find(|fact| fact.id == id) {
                    fact.shared = shared;
                    true
                } else {
                    false
                }
            }
            "edit-skill" => {
                let Some(steps) = strings(&data["steps"]) else {
                    return Response::error(400, "invalid_steps");
                };
                match state
                    .memory
                    .update_skill(id, text("name"), text("whenToUse"), steps)
                {
                    Ok(()) => true,
                    Err("unknown_skill") => false,
                    Err(crate::memory::SKILL_CONTAINS_PRIVATE_MEMORY) => {
                        return Response::error(409, crate::memory::SKILL_CONTAINS_PRIVATE_MEMORY);
                    }
                    Err(reason) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_skill","message":reason}),
                        );
                    }
                }
            }
            "share-skill" => {
                let Some(mut agents) = strings(&data["agents"]) else {
                    return Response::error(400, "invalid_agents");
                };
                let Some(skill) = state.memory.skills.iter().find(|skill| skill.id == id) else {
                    return Response::error(404, "unknown_skill");
                };
                agents.retain(|agent| {
                    agent != &skill.owner && (agent == "marble" || state.prism.get(agent).is_some())
                });
                agents.sort_unstable();
                agents.dedup();
                if !agents.is_empty() && state.memory.skill_contains_private_fact(skill) {
                    return Response::error(409, crate::memory::SKILL_CONTAINS_PRIVATE_MEMORY);
                }
                state
                    .memory
                    .skills
                    .iter_mut()
                    .find(|skill| skill.id == id)
                    .unwrap()
                    .shared_with = agents;
                true
            }
            "confirm-pruning" => {
                let Some(selected) = strings(&data["selected"]) else {
                    return Response::error(400, "invalid_selection");
                };
                state.memory.resolve_pruning(id, &selected)
            }
            "resolve-consent" => {
                let fact = match &data["factId"] {
                    Value::Null => None,
                    Value::String(id) => Some(id.as_str()),
                    _ => return Response::error(400, "invalid_memory"),
                };
                state.memory.resolve_consent(id, fact)
            }
            _ => return Response::error(404, "unknown_knowledge_action"),
        };
        if !updated {
            return Response::error(404, "unknown_saved_item");
        }
        match action {
            "confirm-pruning" => {
                let approved = data["selected"]
                    .as_array()
                    .is_some_and(|selected| !selected.is_empty());
                state.resolve_human_actions(
                    "memoryConsent",
                    "memoryConsentId",
                    id,
                    if approved { "approved" } else { "declined" },
                );
            }
            "resolve-consent" => {
                let approved = data["factId"].as_str().is_some_and(|fact| !fact.is_empty());
                state.resolve_human_actions(
                    "memoryConsent",
                    "memoryConsentId",
                    id,
                    if approved { "approved" } else { "declined" },
                );
            }
            _ => {}
        }
        state.bump();
        // Reclaim files whose skill is neither live nor restorable any more:
        // the window expired inside this mutation. Anything still restorable
        // keeps its bytes so a restore brings back a runnable skill.
        let live: Vec<String> =
            state
                .memory
                .skills
                .iter()
                .map(|skill| skill.id.clone())
                .chain(state.memory.recently_deleted.iter().filter_map(
                    |entry| match &entry.saved {
                        crate::memory::SavedItem::Skill(skill) => Some(skill.id.clone()),
                        _ => None,
                    },
                ))
                .collect();
        let store = self.store.clone();
        let document = normalized_memory_document(&state);
        // The sweep runs inside the state lock on purpose: a concurrent save
        // that lands between the snapshot and the sweep would otherwise have
        // its newborn files reclaimed as "orphans" while its record lives on.
        // The sweep is a bounded readdir plus rare removals, cheap next to the
        // document write the mutation already performs under the same lock.
        crate::skills::sweep_orphaned_files(store.as_deref(), &live);
        drop(state);
        self.save_state();
        self.events
            .publish("", "", "memory", json!({"action":action,"id":id}));
        Response::json(200, json!({"ok":true,"memory":document}))
    }

    /// `GET /api/memory/search?q=…` — bounded recall across durable memory.
    fn search_memory(&self, head: &RequestHead) -> Response {
        let query = head.query_param("q").unwrap_or_default();
        let limit = head
            .query_param("limit")
            .and_then(|raw| raw.parse::<usize>().ok())
            .unwrap_or(20);
        let kinds = head
            .query_param("kind")
            .map(|kind| {
                kind.split(',')
                    .map(str::trim)
                    .filter(|kind| !kind.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let owner = head.query_param("owner");
        let thread = head.query_param("threadId");
        let guard = self.cached_state();
        let hits = guard.memory.search(
            &query,
            &kinds,
            owner.as_deref(),
            limit,
            thread.as_deref(),
            false,
        );
        Response::json(200, json!({"query": query, "hits": hits}))
    }

    /// `POST /api/memory` — remember one statement explicitly.
    fn remember_route(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let text = parsed
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let kind = parsed.get("kind").and_then(Value::as_str).unwrap_or("fact");
        let owner = parsed
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !owner.is_empty() {
            let known = {
                let guard = self.lock_state();
                owner == "marble" || guard.prism.get(owner).is_some()
            };
            if !known {
                return Response::json(
                    400,
                    json!({"error": "invalid_memory", "message": "unknown memory owner"}),
                );
            }
        }
        self.remember_text(
            text,
            kind,
            "",
            true,
            parsed.get("owner").map(|_| owner),
            parsed.get("metadata").cloned(),
        )
    }

    fn memory_owner(&self, conversation_id: &str, owner: Option<&str>) -> String {
        if let Some(owner) = owner {
            return owner.to_string();
        }
        self.lock_state()
            .conversation_agent(conversation_id)
            .map(|marble| marble.id.clone())
            .unwrap_or_else(|| "marble".to_string())
    }

    fn remember_text(
        &self,
        text: &str,
        kind: &str,
        conversation_id: &str,
        explicit: bool,
        owner: Option<&str>,
        metadata: Option<Value>,
    ) -> Response {
        // The owner of a remembered statement is the marble whose chat taught
        // it, unless the caller named an owner explicitly.
        let owner = self.memory_owner(conversation_id, owner);
        let outcome = {
            let mut guard = self.lock_state();
            let outcome = guard.memory.remember_with_metadata(
                text,
                kind,
                conversation_id,
                explicit,
                &owner,
                metadata,
            );
            if outcome.is_ok() {
                guard.bump();
            }
            outcome
        };
        match outcome {
            Ok(fact) => {
                self.save_state();
                self.events.publish(
                    conversation_id,
                    "",
                    "memory",
                    json!({"remembered": fact.id, "text": fact.text, "kind": fact.kind}),
                );
                Response::json(
                    200,
                    json!({
                        "ok": true,
                        "remembered": fact,
                        "memory": self.memory_document(),
                    }),
                )
            }
            Err(reason) => {
                Response::json(400, json!({"error": "invalid_memory", "message": reason}))
            }
        }
    }

    /// `POST /api/memory/{id}/update` — correct one remembered statement.
    fn update_memory(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let text = parsed
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let kind = parsed
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let outcome = {
            let mut guard = self.lock_state();
            let outcome = guard.memory.update(id, text, kind);
            if outcome.is_ok() {
                guard.bump();
            }
            outcome
        };
        match outcome {
            Ok(fact) => {
                self.save_state();
                self.events.publish(
                    "",
                    "",
                    "memory",
                    json!({"updated": fact.id, "text": fact.text, "kind": fact.kind}),
                );
                Response::json(
                    200,
                    json!({
                        "ok": true,
                        "remembered": fact,
                        "memory": self.memory_document(),
                    }),
                )
            }
            Err(reason) if reason == "unknown memory" => {
                Response::json(404, json!({"error": "unknown_memory", "id": id}))
            }
            Err(reason) => {
                Response::json(400, json!({"error": "invalid_memory", "message": reason}))
            }
        }
    }

    fn forget_memory(&self, id: &str) -> Response {
        let forgotten = {
            let mut guard = self.lock_state();
            let forgotten = guard.memory.forget(id);
            if forgotten {
                guard.bump();
            }
            forgotten
        };
        if forgotten {
            self.save_state();
            self.events
                .publish("", "", "memory", json!({"forgotten": id}));
        }
        Response::json(
            if forgotten { 200 } else { 404 },
            json!({"ok": forgotten, "memory": self.memory_document()}),
        )
    }

    /// Undo the application of one owner-stated correction. Behavior memory is
    /// prompt context rather than executable control state, so removing the
    /// fact fully reverses the application while the ordinary recently-deleted
    /// restore path remains available.
    fn undo_memory_correction(&self, id: &str) -> Response {
        let fact = {
            let guard = self.lock_state();
            guard
                .memory
                .facts
                .iter()
                .find(|fact| fact.id == id)
                .cloned()
        };
        let Some(fact) = fact else {
            return Response::error(404, "unknown_memory");
        };
        let owner_stated_correction = fact.kind == "behaviorRule"
            && fact.metadata.get("source").and_then(Value::as_str) == Some("ownerStated")
            && fact.metadata.get("status").and_then(Value::as_str) == Some("active");
        if !owner_stated_correction {
            return Response::error(400, "not_an_owner_correction");
        }
        let (undone, canonical_retired) = {
            let mut guard = self.lock_state();
            let undone = guard.memory.forget(id);
            // Undoing the owner's correction reverses the whole correction,
            // so the canonical rule the dream folded it into retires with it.
            let canonical_retired = undone
                .then(|| {
                    fact.metadata
                        .get("canonicalRuleId")
                        .and_then(Value::as_str)
                        .and_then(|rule_id| guard.learning.set_status(rule_id, "retired"))
                })
                .flatten()
                .is_some();
            if undone {
                guard.bump();
            }
            (undone, canonical_retired)
        };
        if !undone {
            return Response::error(404, "unknown_memory");
        }
        self.save_state();
        self.events.publish(
            "",
            "",
            "memory.correction",
            json!({"undone": id, "memoryId": id, "canonicalRetired": canonical_retired}),
        );
        Response::json(
            200,
            json!({
                "ok":true,
                "undone":id,
                "correction":{
                    "memoryId":fact.id,
                    "text":fact.text,
                    "kind":fact.kind,
                    "status":"undone",
                },
                "canonicalRetired":canonical_retired,
                "memory":self.memory_document(),
            }),
        )
    }

    /// Explicit "forget: …" command: drop matching facts owned by this chat.
    fn forget_text(&self, query: &str, conversation_id: &str, owner: Option<&str>) -> Response {
        let owner = self.memory_owner(conversation_id, owner);
        let forgotten = {
            let mut guard = self.lock_state();
            let forgotten = guard.memory.forget_matching(query, &owner);
            if forgotten > 0 {
                guard.bump();
            }
            forgotten
        };
        if forgotten > 0 {
            self.save_state();
        }
        Response::json(
            200,
            json!({
                "ok": true,
                "forgotten": forgotten,
                "memory": self.memory_document(),
            }),
        )
    }

    fn accept_suggestion(&self, id: &str) -> Response {
        let fact = {
            let mut guard = self.lock_state();
            let owner = guard
                .memory
                .suggestions
                .iter()
                .find(|suggestion| suggestion.id == id)
                .map(|suggestion| {
                    suggestion.agent_id.clone().unwrap_or_else(|| {
                        guard
                            .prism
                            .owner_of(&suggestion.conversation_id)
                            .map(|marble| marble.id.clone())
                            .unwrap_or_else(|| "marble".to_string())
                    })
                })
                .unwrap_or_else(|| "marble".to_string());
            let fact = guard.memory.accept(id, &owner);
            if fact.is_some() {
                guard.bump();
            }
            fact
        };
        match fact {
            Some(fact) => {
                self.save_state();
                self.events.publish(
                    "",
                    "",
                    "memory",
                    json!({"remembered": fact.id, "text": fact.text}),
                );
                Response::json(
                    200,
                    json!({"ok": true, "remembered": fact, "memory": self.memory_document()}),
                )
            }
            None => Response::json(404, json!({"error": "unknown_suggestion", "id": id})),
        }
    }

    fn dismiss_suggestion(&self, id: &str) -> Response {
        let dismissed = {
            let mut guard = self.lock_state();
            let dismissed = guard.memory.dismiss(id);
            if dismissed {
                guard.bump();
            }
            dismissed
        };
        if dismissed {
            self.save_state();
        }
        Response::json(
            if dismissed { 200 } else { 404 },
            json!({"ok": dismissed, "memory": self.memory_document()}),
        )
    }

    fn routines_response(&self) -> Response {
        let guard = self.cached_state();
        Response::json(200, guard.routines.document())
    }

    fn add_routine(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let title = parsed
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let prompt = parsed
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let schedule = match parsed.get("schedule") {
            None => None,
            Some(value) if value.is_null() => None,
            Some(value) => match crate::routine::parse_schedule_value(value) {
                Some(schedule) => Some(schedule),
                None => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_routine","message":"schedule must be a tagged interval/cron/once object or a legacy schedule string"}),
                    );
                }
            },
        };
        let marble_id = parsed
            .get("marbleId")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .unwrap_or("marble")
            .to_string();
        let delivery = parsed
            .get("delivery")
            .cloned()
            .map(serde_json::from_value::<crate::routine::RoutineDelivery>)
            .transpose();
        let delivery = match delivery {
            Ok(delivery) => delivery.unwrap_or_default(),
            Err(error) => {
                return Response::json(
                    400,
                    json!({"error":"invalid_routine","message":format!("invalid delivery: {error}")}),
                );
            }
        };
        let conversation_id = parsed
            .get("conversationId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let catch_up = parsed
            .get("catchUp")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let outcome = {
            let mut guard = self.lock_state();
            if marble_id != "marble" && guard.prism.get(&marble_id).is_none() {
                return Response::json(404, json!({"error":"unknown_marble","marbleId":marble_id}));
            }
            if let Some(offset) = parsed.get("offsetMinutes").and_then(Value::as_i64) {
                // A surface knows its own timezone, so saving a routine from it
                // also fixes what `local` means on this host.
                guard.routines.set_offset(offset as i32);
            }
            let outcome = guard.routines.add_with_optional_schedule(
                &marble_id,
                title,
                prompt,
                schedule,
                conversation_id,
                delivery,
                catch_up,
            );
            if outcome.is_ok() {
                guard.bump();
            }
            outcome
        };
        match outcome {
            Ok(routine) => {
                self.save_state();
                let detail = self.lock_state().routines.routine_document(&routine);
                self.events
                    .publish("", "", "routine.created", detail.clone());
                self.events.publish(
                    "",
                    "",
                    "routine",
                    json!({"routineId": routine.id.clone(), "title": routine.title.clone(), "created": true}),
                );
                Response::json(
                    202,
                    json!({"ok": true, "routine": detail, "routines": self.lock_state().routines.document()}),
                )
            }
            Err(reason) => {
                Response::json(400, json!({"error": "invalid_routine", "message": reason}))
            }
        }
    }

    fn update_routine(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let schedule = match parsed.get("schedule") {
            None => None,
            Some(value) if value.is_null() => Some(None),
            Some(value) => match crate::routine::parse_schedule_value(value) {
                Some(schedule) => Some(Some(schedule)),
                None => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_routine","message":"invalid schedule"}),
                    );
                }
            },
        };
        let delivery = match parsed.get("delivery").cloned() {
            None => None,
            Some(value) => match serde_json::from_value::<crate::routine::RoutineDelivery>(value) {
                Ok(delivery) => Some(delivery),
                Err(error) => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_routine","message":format!("invalid delivery: {error}")}),
                    );
                }
            },
        };
        let conversation_id = parsed.get("conversationId").map(|value| {
            value
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned)
        });
        let patch = crate::routine::RoutinePatch {
            marble_id: parsed
                .get("marbleId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            title: parsed
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned),
            prompt: parsed
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::to_owned),
            schedule,
            conversation_id,
            enabled: parsed.get("enabled").and_then(Value::as_bool),
            catch_up: parsed.get("catchUp").and_then(Value::as_bool),
            delivery,
        };
        let outcome = {
            let mut guard = self.lock_state();
            if let Some(marble_id) = patch.marble_id.as_deref()
                && marble_id != "marble"
                && guard.prism.get(marble_id).is_none()
            {
                return Response::json(404, json!({"error":"unknown_marble","marbleId":marble_id}));
            }
            if let Some(offset) = parsed.get("offsetMinutes").and_then(Value::as_i64) {
                guard.routines.set_offset(offset as i32);
            }
            let outcome = guard.routines.update(id, patch);
            if outcome.is_ok() {
                guard.bump();
            }
            outcome
        };
        match outcome {
            Ok(routine) => {
                self.save_state();
                let detail = self.lock_state().routines.routine_document(&routine);
                self.events
                    .publish("", "", "routine.updated", detail.clone());
                Response::json(
                    200,
                    json!({"ok": true, "routine": detail, "routines": self.lock_state().routines.document()}),
                )
            }
            Err(reason) if reason == "unknown routine" => {
                Response::json(404, json!({"error":"unknown_routine","id":id}))
            }
            Err(reason) => {
                Response::json(400, json!({"error": "invalid_routine", "message": reason}))
            }
        }
    }

    /// `POST /api/routines/offset` with `{"offsetMinutes": n}`.
    fn set_routine_offset(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(offset) = parsed.get("offsetMinutes").and_then(Value::as_i64) else {
            return Response::error(400, "invalid_offset");
        };
        let changed = {
            let mut guard = self.lock_state();
            let changed = guard.routines.set_offset(offset as i32);
            // The dream's cron is written in the routine document's own frame,
            // so an offset that moved moves it too.
            let dream_changed = crate::dream::ensure_dream_routine(&mut guard);
            if changed || dream_changed {
                guard.bump();
            }
            changed || dream_changed
        };
        if changed {
            self.save_state();
        }
        Response::json(
            200,
            json!({"ok": true, "changed": changed, "routines": self.lock_state().routines.document()}),
        )
    }

    /// Admit one routine now, honouring the pause queue like any other message.
    fn run_routine(&self, id: &str) -> Response {
        let routine = {
            let guard = self.lock_state();
            guard.routines.get(id).cloned()
        };
        let Some(routine) = routine else {
            return Response::json(404, json!({"error": "unknown_routine", "id": id}));
        };
        // A disabled routine keeps its schedule paused, but running it by hand
        // is a deliberate act: the firing runs and the answer says it overrode
        // the pause, instead of failing silently or pretending the routine is on.
        let overrides_pause = !routine.enabled;
        let paused = self.lock_state().control.paused;
        if paused {
            let queued = {
                let mut guard = self.lock_state();
                let outcome = guard.control.enqueue_routine(
                    routine.id.clone(),
                    routine.marble_id.clone(),
                    routine.conversation_id.clone(),
                    routine.prompt.clone(),
                    overrides_pause,
                    false,
                );
                if outcome.is_ok() {
                    guard.routines.note_run(&routine.id, "", now_millis());
                    guard.routines.note_status(&routine.id, "queued");
                    guard.bump();
                }
                outcome
            };
            return match queued {
                Ok(entry) => {
                    self.save_state();
                    let mut value = json!({"queued": true, "queueId": entry.id});
                    if overrides_pause && let Value::Object(ref mut map) = value {
                        map.insert("override".into(), json!(true));
                        map.insert(
                            "message".into(),
                            json!("that routine is paused; this run will override the pause when the queue resumes"),
                        );
                    }
                    if let Value::Object(ref mut map) = value {
                        map.insert("routines".into(), self.lock_state().routines.document());
                    }
                    Response::json(202, value)
                }
                Err(reason) => {
                    Response::json(409, json!({"error": "queue_full", "message": reason}))
                }
            };
        }
        let mut request = TurnRequest::new(routine.conversation_id.clone(), routine.prompt.clone());
        request.marble_id = Some(routine.marble_id.clone());
        request.routine_id = Some(routine.id.clone());
        request.routine_override = overrides_pause;
        // A firing waits in the routine lane behind typed messages, so it gets
        // the same durable row a typed message has while it waits. The worker
        // replaces the row once the engine admits the turn.
        let queued_id = request.host_task_id();
        {
            let mut guard = self.lock_state();
            guard.upsert_task(TaskRecord {
                marble_id: routine.marble_id.clone(),
                id: queued_id.clone(),
                conversation_id: routine.conversation_id.clone().unwrap_or_default(),
                status: "queued".into(),
                owner: "agent".into(),
                prompt: routine.prompt.clone(),
                at: now_millis(),
                routine_id: routine.id.clone(),
            });
            guard.bump();
        }
        if self
            .turn_tx
            .send(TurnCommand {
                request,
                accepted: mpsc::channel().0,
            })
            .is_err()
        {
            self.forget_queued(&queued_id);
            return Response::error(503, "turn_worker_unavailable");
        }
        // The worker records the run once the durable task exists, so a manual
        // run and a scheduled one are counted exactly once.
        self.save_state();
        self.publish_task_event(&queued_id, "task.created");
        self.events.publish(
            "",
            "",
            "routine.started",
            json!({
                "routineId": routine.id.clone(),
                "title": routine.title.clone(),
                "queued": false,
                "override": overrides_pause,
                "taskId": queued_id.clone(),
            }),
        );
        self.events.publish(
            "",
            "",
            "routine",
            json!({
                "routineId": routine.id.clone(),
                "title": routine.title.clone(),
                "queued": false,
                "override": overrides_pause,
            }),
        );
        let mut value =
            json!({"ok": true, "admitted": true, "routineId": routine.id, "taskId": queued_id});
        if overrides_pause && let Value::Object(ref mut map) = value {
            map.insert("override".into(), json!(true));
            map.insert(
                "message".into(),
                json!("that routine is paused; this run overrides the pause"),
            );
        }
        if let Value::Object(ref mut map) = value {
            map.insert("routines".into(), self.lock_state().routines.document());
        }
        Response::json(202, value)
    }

    fn set_routine_enabled(&self, id: &str, enabled: bool) -> Response {
        let routine = {
            let mut guard = self.lock_state();
            let changed = guard.routines.set_enabled(id, enabled);
            if changed {
                guard.bump();
            }
            if changed {
                guard.routines.get(id).cloned()
            } else {
                None
            }
        };
        if let Some(routine) = routine {
            self.save_state();
            let state = self.lock_state();
            return Response::json(
                200,
                json!({"ok": true, "routine": state.routines.routine_document(&routine), "routines": state.routines.document()}),
            );
        }
        Response::json(
            404,
            json!({"ok": false, "error":"unknown_routine", "id":id, "routines": self.lock_state().routines.document()}),
        )
    }

    /// `POST /api/routines/{id}/catch-up` with `{"enabled": bool}`.
    fn set_routine_catch_up(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let enabled = parsed
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let changed = {
            let mut guard = self.lock_state();
            let changed = guard.routines.set_catch_up(id, enabled);
            if changed {
                guard.bump();
            }
            changed
        };
        if changed {
            self.save_state();
        }
        Response::json(
            if changed { 200 } else { 404 },
            json!({"ok": changed, "routines": self.lock_state().routines.document()}),
        )
    }

    fn remove_routine(&self, id: &str) -> Response {
        let (removed, removed_triggers) = {
            let mut guard = self.lock_state();
            let triggers = guard
                .routines
                .triggers_for_routine(id)
                .into_iter()
                .filter(|trigger| trigger.kind == crate::triggers::TriggerType::Webhook)
                .collect::<Vec<_>>();
            let removed = guard.routines.remove(id);
            if removed {
                for trigger in &triggers {
                    guard.credentials.retain(|credential| {
                        credential.secret_ref != trigger.secret_ref
                            || credential.kind != "triggerSecret"
                    });
                }
                guard.bump();
            }
            (removed, triggers)
        };
        if removed {
            for trigger in &removed_triggers {
                self.delete_trigger_secret(trigger);
            }
            self.save_state();
            self.events
                .publish("", "", "routine.deleted", json!({"id":id,"deleted":true}));
        }
        Response::json(
            if removed { 200 } else { 404 },
            json!({"ok": removed, "deleted": removed, "routines": self.lock_state().routines.document()}),
        )
    }

    fn parse_trigger_type(value: Option<&Value>) -> Option<crate::triggers::TriggerType> {
        match value.and_then(Value::as_str) {
            Some("webhook") => Some(crate::triggers::TriggerType::Webhook),
            Some("github") => Some(crate::triggers::TriggerType::GitHub),
            Some("email") => Some(crate::triggers::TriggerType::Email),
            Some("devinSession") => Some(crate::triggers::TriggerType::DevinSession),
            _ => None,
        }
    }

    /// `GET /api/triggers?routineId=…`.
    fn triggers_response(&self, head: &RequestHead) -> Response {
        let routine_id = head.query_param("routineId");
        let state = self.cached_state();
        let triggers = state
            .routines
            .triggers
            .iter()
            .filter(|trigger| {
                routine_id
                    .as_deref()
                    .is_none_or(|routine| trigger.routine_id == routine)
            })
            .map(crate::triggers::RoutineTrigger::document)
            .collect::<Vec<_>>();
        Response::json(200, json!({"triggers": triggers})).with_header("Cache-Control", "no-store")
    }

    /// `POST /api/routines/{routineId}/triggers`.
    fn add_trigger(&self, routine_id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(kind) = Self::parse_trigger_type(parsed.get("type")) else {
            return Response::json(400, json!({"error":"invalid_trigger_type"}));
        };
        let enabled = match parsed.get("enabled") {
            None | Some(Value::Null) => true,
            Some(value) => match value.as_bool() {
                Some(enabled) => enabled,
                None => return Response::json(400, json!({"error":"invalid_trigger_enabled"})),
            },
        };
        let input_config = parsed.get("config").cloned().unwrap_or_else(|| json!({}));
        if !input_config.is_object() {
            return Response::json(400, json!({"error":"invalid_trigger_config"}));
        }
        let snapshot = self.lock_state().clone();
        let Some(routine) = snapshot.routines.get(routine_id).cloned() else {
            return Response::json(404, json!({"error":"unknown_routine","id":routine_id}));
        };
        let (path_token, webhook_secret) = if kind == crate::triggers::TriggerType::Webhook {
            match crate::triggers::generate_webhook_material() {
                Ok((path_token, secret)) => (Some(path_token), Some(secret)),
                Err(error) => {
                    return Response::json(
                        503,
                        json!({"error":"randomness_unavailable","message":error}),
                    );
                }
            }
        } else {
            (None, None)
        };
        let config = match crate::triggers::validate_config(
            kind,
            &input_config,
            &snapshot,
            &routine.marble_id,
            path_token.as_deref(),
        ) {
            Ok(config) => config,
            Err(message) => {
                return Response::json(
                    400,
                    json!({"error":"invalid_trigger_config","message":message}),
                );
            }
        };

        let mut credential = None;
        let mut secret_ref = String::new();
        if kind == crate::triggers::TriggerType::Webhook {
            let label = format!("Trigger secret: {}", routine.title);
            let metadata = match crate::connectors::new_credential(
                &label,
                "triggerSecret",
                Some(routine.marble_id.clone()),
                None,
                None,
                Vec::new(),
            ) {
                Ok(metadata) => metadata,
                Err(message) => {
                    return Response::json(
                        400,
                        json!({"error":"invalid_credential","message":message}),
                    );
                }
            };
            let vault = match self.open_vault() {
                Ok(vault) => vault,
                Err(error) => {
                    return Response::json(
                        503,
                        json!({"error":"vault_unavailable","message":error}),
                    );
                }
            };
            let secret = webhook_secret.expect("webhook triggers always generate a secret");
            if let Err(error) = vault.put(&metadata.id, secret.as_bytes()) {
                return Response::json(500, json!({"error":"vault_write_failed","message":error}));
            }
            secret_ref = metadata.secret_ref.clone();
            credential = Some((metadata, vault));
        }

        let trigger =
            crate::triggers::RoutineTrigger::new(routine_id, kind, config, enabled, secret_ref);
        let outcome = {
            let mut guard = self.lock_state();
            let outcome = guard.routines.add_trigger(trigger);
            if outcome.is_ok()
                && let Some((metadata, _)) = credential.as_ref()
            {
                guard.credentials.push(metadata.clone());
            }
            if outcome.is_ok() {
                guard.bump();
            }
            outcome
        };
        match outcome {
            Ok(trigger) => {
                self.save_state();
                let document = trigger.document();
                self.events
                    .publish("", "", "trigger.created", json!({"trigger": document}));
                let webhook_url = if kind == crate::triggers::TriggerType::Webhook {
                    json!(format!(
                        "/api/trigger-events/{}",
                        trigger.config["pathToken"].as_str().unwrap_or_default()
                    ))
                } else {
                    Value::Null
                };
                Response::json(
                    202,
                    json!({"ok":true,"trigger":document,"webhookUrl":webhook_url}),
                )
                .with_header("Cache-Control", "no-store")
            }
            Err(message) => {
                if let Some((metadata, vault)) = credential {
                    let _ = vault.delete(&metadata.id);
                }
                Response::json(
                    if message == "unknown routine" {
                        404
                    } else {
                        409
                    },
                    json!({"error":"trigger_not_created","message":message}),
                )
            }
        }
    }

    /// `POST /api/triggers/{triggerId}/update`.
    fn update_trigger(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let (existing, snapshot) = {
            let state = self.lock_state().clone();
            let existing = state.routines.trigger(id).cloned();
            (existing, state)
        };
        let Some(existing) = existing else {
            return Response::json(404, json!({"error":"unknown_trigger","id":id}));
        };
        let enabled = match parsed.get("enabled") {
            None => None,
            Some(value) => match value.as_bool() {
                Some(enabled) => Some(enabled),
                None => return Response::json(400, json!({"error":"invalid_trigger_enabled"})),
            },
        };
        let config = match parsed.get("config") {
            None => None,
            Some(value) if value.is_null() => None,
            Some(value) => {
                let Some(patch) = value.as_object() else {
                    return Response::json(400, json!({"error":"invalid_trigger_config"}));
                };
                let mut merged = existing.config.clone();
                if let Some(target) = merged.as_object_mut() {
                    for (key, value) in patch {
                        if value.is_null() {
                            target.remove(key);
                        } else {
                            target.insert(key.clone(), value.clone());
                        }
                    }
                }
                let webhook_token = if existing.kind == crate::triggers::TriggerType::Webhook {
                    existing.config["pathToken"].as_str()
                } else {
                    None
                };
                let routine_marble_id = snapshot
                    .routines
                    .get(&existing.routine_id)
                    .map(|routine| routine.marble_id.clone())
                    .unwrap_or_else(|| "marble".into());
                match crate::triggers::validate_config(
                    existing.kind,
                    &merged,
                    &snapshot,
                    &routine_marble_id,
                    webhook_token,
                ) {
                    Ok(config) => Some(config),
                    Err(message) => {
                        return Response::json(
                            400,
                            json!({"error":"invalid_trigger_config","message":message}),
                        );
                    }
                }
            }
        };
        let outcome = {
            let mut guard = self.lock_state();
            let outcome = guard.routines.update_trigger(id, enabled, config);
            if outcome.is_ok() {
                guard.bump();
            }
            outcome
        };
        match outcome {
            Ok(trigger) => {
                self.save_state();
                let document = trigger.document();
                self.events
                    .publish("", "", "trigger.updated", json!({"trigger": document}));
                Response::json(
                    200,
                    json!({"ok":true,"trigger":document,"routines":self.lock_state().routines.document()}),
                )
                .with_header("Cache-Control", "no-store")
            }
            Err(message) => Response::json(
                if message == "unknown trigger" {
                    404
                } else {
                    400
                },
                json!({"error":"invalid_trigger","message":message}),
            ),
        }
    }

    /// Remove vault material owned by one webhook trigger after its metadata
    /// has been removed from product state.
    fn delete_trigger_secret(&self, trigger: &crate::triggers::RoutineTrigger) {
        crate::triggers::delete_webhook_secret(self.store.as_deref(), trigger);
    }

    /// `POST /api/triggers/{triggerId}/delete`.
    fn delete_trigger(&self, id: &str) -> Response {
        let removed = {
            let mut guard = self.lock_state();
            let removed = guard.routines.remove_trigger(id);
            if let Some(trigger) = removed.as_ref() {
                if trigger.kind == crate::triggers::TriggerType::Webhook {
                    guard.credentials.retain(|credential| {
                        credential.secret_ref != trigger.secret_ref
                            || credential.kind != "triggerSecret"
                    });
                }
                guard.bump();
            }
            removed
        };
        let Some(trigger) = removed else {
            return Response::json(404, json!({"error":"unknown_trigger","id":id}));
        };
        self.delete_trigger_secret(&trigger);
        self.save_state();
        self.events.publish(
            "",
            "",
            "trigger.deleted",
            json!({"triggerId":id,"routineId":trigger.routine_id,"deleted":true}),
        );
        Response::json(200, json!({"ok":true,"deleted":true}))
    }

    /// `POST /api/triggers/{triggerId}/rotate-secret`.
    fn rotate_trigger_secret(&self, id: &str) -> Response {
        let trigger = self.lock_state().routines.trigger(id).cloned();
        let Some(trigger) = trigger else {
            return Response::json(404, json!({"error":"unknown_trigger","id":id}));
        };
        if trigger.kind != crate::triggers::TriggerType::Webhook {
            return Response::json(400, json!({"error":"not_a_webhook_trigger","triggerId":id}));
        }
        let Some(credential_id) = crate::connectors::credential_id_from_ref(&trigger.secret_ref)
        else {
            return Response::json(
                409,
                json!({"error":"trigger_secret_missing","triggerId":id}),
            );
        };
        if !self
            .lock_state()
            .credentials
            .iter()
            .any(|credential| credential.id == credential_id)
        {
            return Response::json(
                409,
                json!({"error":"trigger_secret_missing","triggerId":id}),
            );
        }
        let vault = match self.open_vault() {
            Ok(vault) => vault,
            Err(error) => {
                return Response::json(503, json!({"error":"vault_unavailable","message":error}));
            }
        };
        let (_, secret) = match crate::triggers::generate_webhook_material() {
            Ok(material) => material,
            Err(error) => {
                return Response::json(
                    503,
                    json!({"error":"randomness_unavailable","message":error}),
                );
            }
        };
        if let Err(error) = vault.put(credential_id, secret.as_bytes()) {
            return Response::json(500, json!({"error":"vault_write_failed","message":error}));
        }
        let outcome = {
            let mut guard = self.lock_state();
            let mut credential_found = false;
            if let Some(credential) = guard
                .credentials
                .iter_mut()
                .find(|credential| credential.id == credential_id)
            {
                credential.updated_at = now_millis();
                credential_found = true;
            }
            if !credential_found {
                let _ = vault.delete(credential_id);
                return Response::json(
                    409,
                    json!({"error":"trigger_secret_missing","triggerId":id}),
                );
            }
            if let Some(trigger) = guard.routines.trigger_mut(id) {
                trigger.updated_at = now_millis();
                trigger.last_error.clear();
            }
            let trigger = guard.routines.trigger(id).cloned();
            guard.bump();
            trigger
        };
        let Some(trigger) = outcome else {
            let _ = vault.delete(credential_id);
            return Response::json(404, json!({"error":"unknown_trigger","id":id}));
        };
        self.save_state();
        self.events.publish(
            "",
            "",
            "trigger.secret_rotated",
            json!({"triggerId":id,"routineId":trigger.routine_id}),
        );
        Response::json(200, json!({"ok":true,"trigger":trigger.document()}))
            .with_header("Cache-Control", "no-store")
    }

    /// Unauthenticated inbound webhook endpoint. The path token selects the
    /// armed trigger and the shared vault secret authenticates the event when
    /// the trigger requires it; no Marble session cookie is involved.
    fn receive_trigger_event(
        &self,
        path_token: &str,
        head: &RequestHead,
        body: &str,
        raw_body: Option<&[u8]>,
    ) -> Response {
        let payload_bytes = raw_body.map(<[u8]>::len).unwrap_or(body.len());
        if payload_bytes > crate::triggers::TRIGGER_EVENT_LIMIT {
            return Response::json(
                413,
                json!({"error":"trigger_event_too_large","limit":crate::triggers::TRIGGER_EVENT_LIMIT}),
            );
        }
        let now = now_millis();
        let found = {
            let guard = self.lock_state();
            guard
                .routines
                .triggers
                .iter()
                .filter(|trigger| {
                    trigger.enabled && trigger.kind == crate::triggers::TriggerType::Webhook
                })
                .find(|trigger| {
                    let expected = trigger.config["pathToken"].as_str().unwrap_or_default();
                    !expected.is_empty()
                        && crate::triggers::secrets_match(expected.as_bytes(), path_token)
                })
                .cloned()
                .and_then(|trigger| {
                    guard
                        .routines
                        .get(&trigger.routine_id)
                        .cloned()
                        .map(|routine| {
                            let marble_exists = routine.marble_id == "marble"
                                || guard.prism.get(&routine.marble_id).is_some();
                            (trigger, routine, marble_exists)
                        })
                })
        };
        let Some((trigger, routine, marble_exists)) = found else {
            return Response::json(404, json!({"error":"unknown_trigger_event_path"}));
        };
        if trigger.config["hmacRequired"].as_bool().unwrap_or(true) {
            let Some(credential_id) =
                crate::connectors::credential_id_from_ref(&trigger.secret_ref)
            else {
                return Response::json(503, json!({"error":"trigger_secret_unavailable"}));
            };
            let vault = match self.open_vault() {
                Ok(vault) => vault,
                Err(_) => {
                    return Response::json(503, json!({"error":"trigger_secret_unavailable"}));
                }
            };
            let secret = match vault.get(credential_id) {
                Ok(secret) => secret,
                Err(_) => {
                    return Response::json(503, json!({"error":"trigger_secret_unavailable"}));
                }
            };
            let provided = head.header("x-marble-trigger-secret").unwrap_or_default();
            if provided.is_empty() || !crate::triggers::secrets_match(&secret, provided) {
                return Response::json(401, json!({"error":"invalid_trigger_secret"}));
            }
        }

        let event_id = format!("event-{}", crate::next_request_id());
        let payload = serde_json::from_str::<Value>(body)
            .unwrap_or_else(|_| json!({"body": glass_redaction::redact_text(body)}));
        let event = json!({
            "eventId": event_id,
            "type": "webhook",
            "receivedAt": now,
            "payloadBytes": payload_bytes,
            "payload": payload,
        });
        let can_admit = routine.enabled && marble_exists;
        {
            let mut guard = self.lock_state();
            if let Some(stored) = guard.routines.trigger_mut(&trigger.id) {
                stored.last_event_at = now;
                stored.last_status = if can_admit { "fired" } else { "skipped" }.into();
                stored.last_error.clear();
                stored.updated_at = now;
            }
            guard.bump();
        }
        self.save_state();

        if !can_admit {
            let reason = if !routine.enabled {
                "routine_disabled"
            } else {
                "routine_marble_missing"
            };
            self.events.publish(
                "",
                "",
                "trigger.event",
                json!({
                    "triggerId": trigger.id,
                    "routineId": routine.id,
                    "type": "webhook",
                    "eventId": event_id,
                    "admitted": false,
                    "reason": reason,
                }),
            );
            return Response::json(
                202,
                json!({"ok":true,"eventId":event_id,"admitted":false,"reason":reason}),
            );
        }

        let prompt = crate::triggers::event_prompt(&routine, "webhook", &event);
        match crate::triggers::admit_triggered_routine(
            &self.state,
            self.store.as_deref(),
            &self.events,
            &self.turn_tx,
            &routine,
            &trigger,
            &event_id,
            prompt,
        ) {
            Ok(outcome) => {
                let queued = matches!(outcome, crate::triggers::TriggerAdmission::Queued { .. });
                Response::json(
                    202,
                    json!({"ok":true,"eventId":event_id,"admitted":true,"queued":queued}),
                )
            }
            Err(error) => {
                let error = glass_redaction::redact_text(&error);
                {
                    let mut guard = self.lock_state();
                    if let Some(stored) = guard.routines.trigger_mut(&trigger.id) {
                        stored.last_status = "error".into();
                        stored.last_error = error.chars().take(300).collect();
                        stored.updated_at = now_millis();
                    }
                    guard.bump();
                }
                self.save_state();
                Response::json(
                    if error.contains("at most") { 409 } else { 503 },
                    json!({"error":"trigger_admission_failed","message":error}),
                )
            }
        }
    }

    /// Admit one verified Slack message into its own durable conversation.
    /// Durable queue preparation is bounded, and the worker handoff completes
    /// off the connection so Slack receives its acknowledgement immediately.
    fn admit_slack_turn(
        &self,
        channel: &crate::channels::Channel,
        prompt: String,
        event_key: &str,
    ) -> Result<Value, String> {
        let admission = AsyncChannelAdmission::new(
            Arc::clone(&self.state),
            Arc::clone(&self.state_cache),
            self.store.clone(),
            self.events.clone(),
            self.turn_tx.clone(),
        );
        admission.admit(
            channel,
            Some(format!("channel-{}", channel.id)),
            prompt,
            event_key,
        )
    }

    /// Provider-authenticated inbound channel endpoint. This slice implements
    /// Slack Events API intake; the exact raw body is verified before any JSON
    /// is trusted, and event text never appears in logs or channel state.
    fn receive_channel_event(
        &self,
        id: &str,
        head: &RequestHead,
        body: &str,
        raw_body: Option<&[u8]>,
    ) -> Response {
        let payload_bytes = raw_body.map(<[u8]>::len).unwrap_or(body.len());
        if payload_bytes > crate::slack::SLACK_EVENT_LIMIT {
            return Response::json(
                413,
                json!({"error":"channel_event_too_large","limit":crate::slack::SLACK_EVENT_LIMIT}),
            );
        }
        let Some(channel) = self
            .lock_state()
            .channels
            .iter()
            .find(|channel| channel.id == id)
            .cloned()
        else {
            return Response::json(404, json!({"error":"unknown_channel_event_path"}));
        };
        if channel.kind != crate::slack::CHANNEL_KIND_SLACK {
            return Response::json(404, json!({"error":"unknown_channel_event_path"}));
        }
        let Some(store) = self.store.as_deref() else {
            return Response::json(503, json!({"error":"credential_storage_unavailable"}));
        };
        let state = self.lock_state().clone();
        let connector = match crate::channels::channel_connector(&state, &channel) {
            Ok(Some(connector)) => connector,
            _ => return Response::json(401, json!({"error":"channel_event_unauthenticated"})),
        };
        let credentials = match crate::slack::slack_credentials(store, &state, connector) {
            Ok(credentials) => credentials,
            Err(_) => return Response::json(401, json!({"error":"channel_event_unauthenticated"})),
        };
        let Some(signing_secret) = credentials.signing_secret.as_deref() else {
            return Response::json(401, json!({"error":"channel_event_unauthenticated"}));
        };
        let timestamp = head.header("x-slack-request-timestamp").unwrap_or_default();
        let signature = head.header("x-slack-signature").unwrap_or_default();
        let exact_body = raw_body.unwrap_or(body.as_bytes());
        if timestamp.is_empty()
            || signature.is_empty()
            || !crate::slack::valid_signature(
                signing_secret,
                timestamp,
                exact_body,
                signature,
                now_millis() / 1000,
            )
        {
            return Response::json(401, json!({"error":"invalid_channel_event_signature"}));
        }
        let payload: Value = match serde_json::from_str(body) {
            Ok(payload) => payload,
            Err(_) => return Response::json(400, json!({"error":"invalid_channel_event_json"})),
        };
        if payload["type"].as_str() == Some("url_verification") {
            let challenge = payload["challenge"].as_str().unwrap_or_default();
            if challenge.is_empty() || challenge.len() > 1024 {
                return Response::json(400, json!({"error":"invalid_channel_event_challenge"}));
            }
            return Response::json(200, json!({"challenge":challenge}));
        }
        if !channel.enabled || !channel.inbound.enabled {
            return Response::json(
                202,
                json!({"ok":true,"admitted":false,"reason":"channel_inbound_disabled"}),
            );
        }
        let Some(message) = crate::slack::inbound_message(&payload) else {
            return Response::json(202, json!({"ok":true,"admitted":false,"ignored":true}));
        };
        if !crate::slack::inbound_channel_matches(&channel, &message.channel_id) {
            return Response::json(
                202,
                json!({"ok":true,"admitted":false,"ignored":true,"reason":"channel_filtered"}),
            );
        }
        let event_key = if message.event_id.is_empty() {
            format!(
                "slack:{}:{}:{}",
                message.team_id, message.channel_id, message.ts
            )
        } else {
            format!("slack:{}", message.event_id)
        };
        let reserved = {
            let mut guard = self.lock_state();
            let Some(stored) = guard.channels.iter_mut().find(|stored| stored.id == id) else {
                return Response::json(404, json!({"error":"unknown_channel_event_path"}));
            };
            if !stored.enabled || !stored.inbound.enabled {
                return Response::json(
                    202,
                    json!({"ok":true,"admitted":false,"reason":"channel_inbound_disabled"}),
                );
            }
            if !crate::slack::remember_processed_event(
                &mut stored.inbound.processed_events,
                &event_key,
            ) {
                return Response::json(202, json!({"ok":true,"admitted":false,"duplicate":true}));
            }
            stored.updated_at = now_millis();
            guard.bump();
            true
        };
        self.save_state();
        debug_assert!(reserved);
        let prompt = crate::slack::inbound_prompt(&channel, &message);
        match self.admit_slack_turn(&channel, prompt, &event_key) {
            Ok(_admission) => {
                self.events.publish(
                    "",
                    "",
                    "channel.event",
                    json!({
                        "channelId":channel.id,
                        "provider":"slack",
                        "admitted":true,
                        "duplicate":false,
                    }),
                );
                Response::json(202, json!({"ok":true,"admitted":true,"duplicate":false}))
            }
            Err(error) => {
                let safe = glass_redaction::redact_text(&error)
                    .chars()
                    .take(300)
                    .collect::<String>();
                {
                    let mut guard = self.lock_state();
                    if let Some(stored) = guard.channels.iter_mut().find(|stored| stored.id == id) {
                        crate::slack::forget_processed_event(
                            &mut stored.inbound.processed_events,
                            &event_key,
                        );
                        stored.last_error = safe.clone();
                        stored.updated_at = now_millis();
                        guard.bump();
                    }
                }
                self.save_state();
                Response::json(
                    503,
                    json!({"error":"channel_admission_failed","message":safe}),
                )
            }
        }
    }

    fn notifications_response(&self) -> Response {
        let guard = self.cached_state();
        let mut document = guard.notifications.document();
        if let Value::Object(ref mut map) = document {
            map.insert("recent".into(), json!(notify::recent_deliveries()));
            map.insert(
                "devices".into(),
                Value::Array(
                    guard
                        .devices
                        .iter()
                        .map(|device| {
                            json!({
                                "tokenPrefix": device.token.chars().take(8).collect::<String>(),
                                "platform": device.platform,
                                "topic": device.topic,
                                "lastSeenAt": device.last_seen_at,
                            })
                        })
                        .collect(),
                ),
            );
        }
        Response::json(200, document)
    }

    fn save_notifications(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let mut settings = self.lock_state().notifications.clone();
        if let Some(url) = parsed.get("webhookUrl").and_then(Value::as_str) {
            let url = url.trim();
            if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
                return Response::json(
                    400,
                    json!({"error": "invalid_webhook", "message": "use an http:// or https:// URL"}),
                );
            }
            settings.webhook_url = url.to_string();
        }
        if let Some(token) = parsed.get("webhookToken").and_then(Value::as_str) {
            settings.webhook_token = token.trim().to_string();
        }
        if let Some(events) = parsed.get("events").and_then(Value::as_array) {
            let mut selected: Vec<String> = Vec::new();
            for event in events {
                let Some(name) = event.as_str() else { continue };
                if notify::NOTIFY_EVENTS.contains(&name)
                    && !selected.iter().any(|known| known == name)
                {
                    selected.push(name.to_string());
                }
            }
            settings.events = selected;
        }
        if let Some(apns) = parsed.get("apns") {
            if apns.is_null() {
                settings.apns = None;
            } else {
                let existing = settings.apns.clone().unwrap_or_default();
                let field = |name: &str, fallback: String| {
                    apns.get(name)
                        .and_then(Value::as_str)
                        .map(|value| value.trim().to_string())
                        .unwrap_or(fallback)
                };
                settings.apns = Some(ApnsSettings {
                    key_file: field("keyFile", existing.key_file),
                    team_id: field("teamId", existing.team_id),
                    key_id: field("keyId", existing.key_id),
                    topic: field("topic", existing.topic),
                    environment: field("environment", existing.environment),
                });
            }
        }
        if let Some(retries) = parsed.get("retries").and_then(Value::as_u64) {
            settings.retries = retries.min(5) as u32;
        }
        if let Some(dedupe) = parsed.get("dedupeSeconds").and_then(Value::as_u64) {
            settings.dedupe_seconds = dedupe.min(86_400);
        }
        if let Some(re_alert) = parsed.get("reAlertSeconds").and_then(Value::as_u64) {
            settings.re_alert_seconds = re_alert.min(86_400);
        }
        if let Some(quiet) = parsed.get("quietHours") {
            if quiet.is_null() {
                settings.quiet_hours = notify::QuietHours::default();
            } else {
                let existing = settings.quiet_hours.clone();
                let minute = |name: &str, fallback: u16| {
                    quiet
                        .get(name)
                        .and_then(Value::as_u64)
                        .map(|value| (value % 1440) as u16)
                        .unwrap_or(fallback)
                };
                settings.quiet_hours = notify::QuietHours {
                    enabled: quiet
                        .get("enabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(existing.enabled),
                    start_minute: minute("startMinute", existing.start_minute),
                    end_minute: minute("endMinute", existing.end_minute),
                    offset_minutes: quiet
                        .get("offsetMinutes")
                        .and_then(Value::as_i64)
                        .map(|value| value.clamp(-840, 840) as i32)
                        .unwrap_or(existing.offset_minutes),
                };
            }
        }
        {
            let mut guard = self.lock_state();
            guard.notifications = settings;
            guard.bump();
        }
        self.save_state();
        self.notifications_response()
    }

    fn test_notification(&self) -> Response {
        let (settings, devices) = {
            let guard = self.lock_state();
            (guard.notifications.clone(), guard.devices.clone())
        };
        let mut probe = settings;
        probe.events = vec!["test".into()];
        let reports: Vec<Value> = notify::deliver(
            &probe,
            &devices,
            &Notification::new(
                "test",
                "Marble test",
                "If you can read this, Marble can reach you.",
                "",
                "",
            ),
        )
        .into_iter()
        .map(|report| json!({"channel": report.channel, "ok": report.ok, "detail": report.detail}))
        .collect();
        Response::json(
            200,
            json!({
                "ok": reports.iter().any(|report| report["ok"] == json!(true)),
                "delivered": reports,
            }),
        )
    }

    fn devices_response(&self) -> Response {
        let guard = self.cached_state();
        Response::json(
            200,
            json!({
                "devices": Value::Array(
                    guard
                        .devices
                        .iter()
                        .map(|device| {
                            json!({
                                "tokenPrefix": device.token.chars().take(8).collect::<String>(),
                                "platform": device.platform,
                                "topic": device.topic,
                                "lastSeenAt": device.last_seen_at,
                            })
                        })
                        .collect(),
                ),
                "limit": notify::DEVICE_LIMIT,
            }),
        )
    }

    fn upload_ios_diagnostics(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let device_id = parsed
            .get("deviceId")
            .and_then(Value::as_str)
            .unwrap_or("unknown-device");
        let records = parsed
            .get("records")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if records.len() > 512 {
            return Response::error(400, "too_many_diagnostic_records");
        }
        match crate::diagnostics::append_ios(device_id, &records) {
            Ok(accepted) => {
                crate::diagnostics::log(
                    "ios_diagnostics_received",
                    json!({"deviceId": device_id, "records": accepted}),
                );
                Response::json(200, json!({"ok": true, "accepted": accepted}))
            }
            Err(message) => Response::json(
                503,
                json!({"error": "diagnostics_unavailable", "message": message}),
            ),
        }
    }

    fn register_device(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let token = parsed
            .get("token")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let platform = parsed
            .get("platform")
            .and_then(Value::as_str)
            .unwrap_or("ios");
        let topic = parsed
            .get("topic")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let outcome = {
            let mut guard = self.lock_state();
            let outcome = notify::upsert_device(&mut guard.devices, token, platform, topic);
            if outcome.is_ok() {
                guard.bump();
            }
            outcome
        };
        match outcome {
            Ok(device) => {
                self.save_state();
                Response::json(
                    200,
                    json!({"ok": true, "device": {"tokenPrefix": device.token.chars().take(8).collect::<String>(), "platform": device.platform}}),
                )
            }
            Err(reason) => {
                Response::json(400, json!({"error": "invalid_device", "message": reason}))
            }
        }
    }

    fn remove_device(&self, token: &str) -> Response {
        let needle = token.trim().to_ascii_lowercase();
        let removed = {
            let mut guard = self.lock_state();
            let before = guard.devices.len();
            guard
                .devices
                .retain(|device| !device.token.starts_with(&needle) || needle.is_empty());
            let removed = guard.devices.len() != before;
            if removed {
                guard.bump();
            }
            removed
        };
        if removed {
            self.save_state();
        }
        Response::json(if removed { 200 } else { 404 }, json!({"ok": removed}))
    }

    fn voice_response(&self) -> Response {
        let guard = self.cached_state();
        Response::json(200, guard.voice.document())
    }

    fn save_voice(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let mut voice = self.lock_state().voice.clone();
        if let Some(enabled) = parsed.get("enabled").and_then(Value::as_bool) {
            voice.enabled = enabled;
        }
        if let Some(rate) = parsed.get("rate").and_then(Value::as_f64) {
            voice.rate = rate as f32;
        }
        if let Some(name) = parsed.get("voice").and_then(Value::as_str) {
            voice.voice = name.to_string();
        }
        let voice = voice.normalize();
        {
            let mut guard = self.lock_state();
            guard.voice = voice;
            guard.bump();
        }
        self.save_state();
        self.voice_response()
    }

    fn speak(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(text) = parsed.get("text").and_then(Value::as_str) else {
            return Response::error(400, "invalid_text");
        };
        Response::json(
            200,
            json!({
                "spoken": voice::spoken_form(text, voice::SPOKEN_LIMIT),
                "provider": "on-device",
            }),
        )
    }

    fn control_document(&self) -> Value {
        // The crate map is a workspace scan, not a control fact, so it is served
        // at `/api/crates` and fetched when a surface shows it. Padding every
        // state poll with it made each poll pay for a document nobody read.
        self.cached_state().control.document()
    }

    fn publish_desktop_control_if_changed(&self, desktop: &DesktopProxy) -> Value {
        let state = self.cached_state();
        self.publish_desktop_control_state_if_changed(&state, desktop)
    }

    /// Serialize the arbiter snapshot with the SSE publication. Computing the
    /// snapshot before this mutex would let an older watcher overwrite a newer
    /// control transition with stale state.
    fn publish_desktop_control_state_if_changed(
        &self,
        state: &ProductState,
        desktop: &DesktopProxy,
    ) -> Value {
        let mut published = self
            .desktop_control_published
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let control = Self::desktop_control_data_for_state(state, desktop);
        if published.as_ref() != Some(&control) {
            self.events
                .publish("", "", "desktop.control", control.clone());
            *published = Some(control.clone());
        }
        control
    }

    fn desktop_control_data(&self, desktop: &DesktopProxy) -> Value {
        let state = self.cached_state();
        Self::desktop_control_data_for_state(&state, desktop)
    }

    fn desktop_control_data_for_state(state: &ProductState, desktop: &DesktopProxy) -> Value {
        let (user_holds_control, owner, queue, needs_user) = desktop.arbiter.snapshot();
        let marble_name = |id: &str| {
            if id == "marble" {
                state.prism.default_marble().name
            } else {
                state
                    .prism
                    .get(id)
                    .map(|marble| marble.name.clone())
                    .unwrap_or_else(|| id.to_owned())
            }
        };
        let holder = if user_holds_control {
            json!({"kind":"user"})
        } else if let Some((marble, _task)) = owner {
            json!({"kind":"marble","marble":marble,"name":marble_name(&marble)})
        } else {
            json!({"kind":null})
        };
        let queue = queue
            .iter()
            .map(|marble| json!({"marble":marble,"name":marble_name(marble)}))
            .collect::<Vec<_>>();
        let mut result = json!({"holder":holder,"queue":queue});
        if let Some((marble, reason)) = needs_user {
            result["needsUser"] = json!({"reason":reason,"marble":marble});
        }
        result
    }

    fn settings_document(&self) -> Value {
        let state = self.cached_state();
        let mut autonomy = state.control.autonomy.clone();
        autonomy.normalize();
        json!({
            "autonomy": autonomy,
            "browserRestricted": state.control.browser_restricted,
            "confinement": state.control.confinement,
            "readMood": state.read_mood,
            "execution": {
                "mode": "ownerMachine",
                "sandbox": if state.control.confinement { "on" } else { "off" },
                "home": if state.control.confinement { "workspace" } else { "real" },
                "env": if state.control.confinement { "scrubbed" } else { "real" },
                "confinementOptIn": state.control.confinement,
            },
        })
    }

    fn host_context_document(&self) -> Value {
        let browser_available = self.browser.is_some();
        let desktop_available = self.desktop.is_some();
        let definitions =
            crate::tools::ToolRouter::catalog_for_browser(&[], self.browser.as_deref())
                .into_iter()
                .filter(|tool| {
                    desktop_available
                        || !crate::desktop::DESKTOP_TOOLS.contains(&tool.name.as_str())
                })
                .map(|tool| tool.name)
                .collect::<Vec<_>>();
        crate::host_context::capability_document(
            browser_available,
            desktop_available,
            self.core_binary.is_some(),
            definitions,
        )
    }

    fn set_settings(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let autonomy = parsed
            .get("autonomy")
            .cloned()
            .map(serde_json::from_value::<crate::control::AutonomySettings>)
            .transpose();
        let Ok(autonomy) = autonomy else {
            return Response::error(400, "invalid_autonomy");
        };
        {
            let mut state = self.lock_state();
            if let Some(mut autonomy) = autonomy {
                autonomy.normalize();
                state.control.autonomy = autonomy;
            }
            if let Some(restricted) = parsed.get("browserRestricted").and_then(Value::as_bool) {
                state.control.browser_restricted = restricted;
            }
            if let Some(read_mood) = parsed.get("readMood").and_then(Value::as_bool) {
                // The "Read my mood" toggle is owner-only by construction: the
                // settings routes sit behind the owner-authenticated control
                // surface, and no marble or channel role can reach them.
                state.read_mood = read_mood;
                crate::affect::prime(&state);
            }
            if let Some(confinement) = parsed.get("confinement").and_then(Value::as_bool) {
                state.control.confinement = confinement;
                state.control.note(
                    "",
                    "",
                    "",
                    "",
                    "allowed",
                    if confinement {
                        // Live engines are never reused across a posture
                        // change: each scoped runtime carries the posture it
                        // spawned with, and the next turn retires and
                        // respawns it in the new posture.
                        "confinement enabled: live engines retire at their next turn and respawn strict, scrubbed, and workspace-confined"
                    } else {
                        "confinement disabled: live engines retire at their next turn and respawn sharing the host like the owner's terminal"
                    },
                );
            }
            state.bump();
        }
        self.save_state();
        self.events
            .publish("", "", "settings", self.settings_document());
        Response::json(
            200,
            json!({"ok": true, "settings": self.settings_document()}),
        )
    }

    /// Replace the operator CLI allowance. The list is the whole policy —
    /// scoped per tool, explicit by the owner — so an absent tool keeps no
    /// credentials inside any sandbox. Applies to new skill runs at once and
    /// to marble engines at their next start.
    fn set_cli_tools(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(list) = parsed.get("cliTools").and_then(Value::as_array) else {
            return Response::error(400, "invalid_cli_tools");
        };
        let mut tools: Vec<String> = Vec::new();
        for entry in list {
            let Some(name) = entry.as_str() else {
                return Response::error(400, "invalid_cli_tools");
            };
            if !crate::control::valid_cli_tool_name(name) {
                return Response::json(400, json!({"error": "invalid_cli_tool", "cliTool": name}));
            }
            if !tools.iter().any(|existing| existing == name) {
                tools.push(name.to_string());
            }
        }
        if tools.len() > 16 {
            return Response::error(400, "too_many_cli_tools");
        }
        {
            let mut guard = self.lock_state();
            guard.control.cli_tools = tools.clone();
            guard.control.note(
                "",
                "",
                "",
                "",
                "allowed",
                &format!("cli tool allowance set to {}", tools.join(", ")),
            );
            guard.bump();
        }
        self.save_state();
        self.events
            .publish("", "", "control", json!({"cliTools": tools}));
        Response::json(200, json!({"ok": true, "control": self.control_document()}))
    }

    fn set_profile(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let Some(raw) = parsed.get("profile").and_then(Value::as_str) else {
            return Response::error(400, "invalid_profile");
        };
        let Some(profile) = ControlProfile::parse(raw) else {
            return Response::json(400, json!({"error": "invalid_profile", "profile": raw}));
        };
        let mut refreshed = None;
        {
            let mut guard = self.lock_state();
            guard.control.profile = profile;
            guard.control.note(
                "",
                "",
                "",
                "",
                "allowed",
                &format!("profile set to {}", profile.as_str()),
            );
            guard.bump();
            // The connector posture ceiling lives in the generated configs,
            // and the bridge re-reads them per call — regenerating here is
            // what makes an Observe profile reach connectors already running.
            if let Some(store) = self.store.as_deref() {
                refreshed = Some(
                    crate::connectors::refresh_all_connector_configs(store, &guard)
                        .map_err(|error| error.to_string()),
                );
            }
        }
        if let Some(Err(error)) = refreshed {
            tracing::warn!(%error, "connector configs did not regenerate on profile change");
        }
        self.save_state();
        self.events
            .publish("", "", "control", json!({"profile": profile.as_str()}));
        Response::json(200, json!({"ok": true, "control": self.control_document()}))
    }

    /// Pause or resume admission. Resuming hands each held entry to its lane, so
    /// a typed message still drains before a held routine firing.
    fn set_paused(&self, paused: bool) -> Response {
        let queued = {
            let mut guard = self.lock_state();
            guard.control.paused = paused;
            guard.control.note(
                "",
                "",
                "",
                "",
                "allowed",
                if paused {
                    "admission paused"
                } else {
                    "admission resumed"
                },
            );
            guard.bump();
            Self::take_held_host_turns(&mut guard, None)
        };
        self.save_state();
        let held = queued.len();
        let mut dispatched = self.dispatch_held_host_turns(queued);
        if !paused && let Some(pool) = &self.prism {
            dispatched += pool.resume_held();
        }
        let stopped_resumed = if !paused {
            self.resume_stopped_turns()
        } else {
            0
        };
        crate::diagnostics::log(
            if paused { "stop_pause" } else { "resume" },
            json!({
                "paused": paused,
                "heldTurns": held,
                "dispatched": dispatched,
                "stoppedTurnsResumed": stopped_resumed,
                "reason": if paused {
                    "admission was paused by the control surface"
                } else {
                    "admission resumed; held and stopped user-visible turns were retried"
                },
            }),
        );
        self.events.publish(
            "",
            "",
            "control",
            json!({"paused": paused, "dispatched": dispatched}),
        );
        Response::json(
            200,
            json!({
                "ok": true,
                "paused": paused,
                "dispatched": dispatched,
                "control": self.control_document(),
            }),
        )
    }

    fn take_held_host_turns(state: &mut ProductState, chat: Option<&str>) -> Vec<QueuedTurn> {
        if state.control.paused {
            return Vec::new();
        }
        state
            .control
            .queue
            .extract_if(.., |entry| {
                entry.marble_id.is_none()
                    && !entry.everyone_round
                    && chat.is_none_or(|id| entry.conversation_id.as_deref() == Some(id))
            })
            .collect()
    }

    fn dispatch_held_host_turns(&self, queued: Vec<QueuedTurn>) -> usize {
        // An idle worker takes the first thing offered, so hand over typed
        // messages first: a resume keeps the priority the lanes promise instead
        // of admitting whichever entry happened to be held first.
        let mut queued = queued;
        queued.sort_by_key(|entry| entry.routine_id.is_some());
        let mut requests = Vec::with_capacity(queued.len());
        let mut dispatched = 0usize;
        for entry in queued {
            let mut request = TurnRequest::new(entry.conversation_id, entry.text);
            request.device_time_zone = entry.device_time_zone;
            request.client_message = entry.client_message;
            request.thread_id = entry.thread_id;
            request.attachments = entry.attachments;
            request.marble_id = entry.routine_marble_id.clone();
            if let Some(routine_id) = entry.routine_id {
                // A held firing resumes as a firing: it goes back in the routine
                // lane, and its run was counted when admission held it, so only
                // the task id is recorded now. A hand-run firing of a disabled
                // routine keeps its override through the queue.
                request = request.counted_routine(routine_id);
                request.routine_override = entry.routine_override;
                request.routine_event = entry.routine_event;
            }
            requests.push(request);
        }
        // A resumed entry waits in its lane like any other queued turn, so it
        // gets the same durable row and presence can still count it; the worker
        // replaces the row when the engine admits the turn.
        if !requests.is_empty() {
            let mut guard = self.lock_state();
            for request in &requests {
                let queued_id = request.host_task_id();
                if let Some(routine_id) = &request.routine_id {
                    guard.routines.note_admitted(routine_id, &queued_id);
                    guard.routines.note_status(routine_id, "queued");
                }
                guard.upsert_task(TaskRecord {
                    marble_id: request.marble_id.clone().unwrap_or_default(),
                    id: queued_id,
                    conversation_id: request.conversation_id.clone().unwrap_or_default(),
                    status: "queued".into(),
                    owner: "agent".into(),
                    prompt: request.text.clone(),
                    at: now_millis(),
                    routine_id: request.routine_id.clone().unwrap_or_default(),
                });
            }
            guard.bump();
            drop(guard);
            self.save_state();
            for request in &requests {
                self.publish_task_event(&request.host_task_id(), "task.created");
            }
        }
        for request in requests {
            let queued_id = request.host_task_id();
            // A held message for a marble's conversation resumes into that
            // marble's engine, not into the chat engine that cannot see it. A
            // routine firing keeps its context: quiet delivery rules and the
            // ledger settlement ride along into the marble's engine.
            let fire = request.routine_id.clone().map(|routine_id| {
                let quiet = self
                    .lock_state()
                    .routines
                    .get(&routine_id)
                    .is_some_and(|routine| routine.delivery.posts_only_results());
                crate::prism::RoutineFire { routine_id, quiet }
            });
            if let Some((_, outcome)) = self.dispatch_to_owner(
                request.conversation_id.as_deref(),
                &request.text,
                request.thread_id.as_deref(),
                request.device_time_zone.as_deref(),
                fire,
            ) {
                match outcome {
                    Ok(_) => dispatched += 1,
                    Err(refusal) => tracing::warn!(
                        code = refusal.code,
                        message = %refusal.message,
                        "could not resume a held marble turn"
                    ),
                }
                self.forget_queued(&queued_id);
                continue;
            }
            let (acknowledged, _ack) = mpsc::channel();
            match self.turn_tx.send(TurnCommand {
                request,
                accepted: acknowledged,
            }) {
                Ok(_) => dispatched += 1,
                Err(error) => {
                    tracing::warn!(%error, "the turn worker is gone; dropping a queued message");
                    self.forget_queued(&queued_id);
                }
            }
        }
        dispatched
    }

    /// Retry the user-visible turns captured by the deliberate stop control.
    /// Routed child tasks are deliberately not retried one by one: retrying the
    /// person's turn rebuilds its route, while retrying a child outside its
    /// ticket would orphan the answer. Children that completed before the stop
    /// have already delivered their captured result.
    fn resume_stopped_turns(&self) -> usize {
        let Ok(_in_progress) = self.stopped_resume.try_lock() else {
            return 0;
        };
        let rows = {
            let guard = self.lock_state();
            guard
                .control
                .stopped_tasks
                .iter()
                .filter_map(|id| {
                    let task = guard.tasks.iter().find(|task| &task.id == id)?;
                    // A prism turn in a user-visible conversation — including
                    // the answer synthesis that runs after routed tickets
                    // finish — exists to answer the person, so a stop must not
                    // strand it: its captured ticket results ride the retry's
                    // recovery context. Everyone engine sessions pass too —
                    // their round retry owns them downstream — and only ticket
                    // sessions are excluded because a routed child outside its
                    // batch has no delivery path.
                    let user_initiated = task.owner == "agent"
                        || (task.owner == "prism"
                            && !crate::everyone::is_ticket_session(&task.conversation_id))
                        || guard
                            .transcript
                            .iter()
                            .any(|entry| entry.task_id == task.id && entry.kind == "user");
                    Some((
                        id.clone(),
                        task.status.clone(),
                        task.owner.clone(),
                        task.conversation_id.clone(),
                        task.prompt.clone(),
                        guard.task_threads.get(&task.id).cloned(),
                        user_initiated,
                    ))
                })
                .collect::<Vec<_>>()
        };
        let mut keep = Vec::new();
        let mut retried = 0_usize;
        let mut retried_rounds = std::collections::HashSet::new();
        let mut failures = Vec::new();
        for (id, status, owner, conversation, prompt, thread, user_initiated) in rows {
            if matches!(status.as_str(), "queued" | "running") {
                static SETTLING_LOGS: std::sync::OnceLock<
                    std::sync::Mutex<std::collections::HashMap<String, u64>>,
                > = std::sync::OnceLock::new();
                let should_log = {
                    let now = now_millis();
                    let mut logged = SETTLING_LOGS
                        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    if logged.len() >= 1024 {
                        logged.clear();
                    }
                    if logged
                        .get(&id)
                        .is_none_or(|at| now.saturating_sub(*at) >= 10_000)
                    {
                        logged.insert(id.clone(), now);
                        true
                    } else {
                        false
                    }
                };
                if should_log {
                    crate::diagnostics::log(
                        "resume_stopped_turn_decision",
                        json!({
                            "taskId": id,
                            "conversationId": conversation,
                            "status": status,
                            "decision": "kept",
                            "reason": "cancellation is still settling; the stopped-resume watcher will retry it when it finishes",
                        }),
                    );
                }
                keep.push(id);
                continue;
            }
            if !matches!(status.as_str(), "cancelled" | "interrupted" | "failed") || !user_initiated
            {
                crate::diagnostics::log(
                    "resume_stopped_turn_decision",
                    json!({
                        "taskId": id,
                        "conversationId": conversation,
                        "status": status,
                        "owner": owner,
                        "decision": "skipped",
                        "reason": if user_initiated {
                            "the task status is not retryable"
                        } else {
                            "routed child tasks are rebuilt by retrying the user-visible parent"
                        },
                    }),
                );
                continue;
            }
            if crate::everyone::is_session(&conversation)
                || crate::everyone::is_group_session(&conversation)
            {
                let key = (thread.clone().unwrap_or_default(), prompt.clone());
                if !retried_rounds.insert(key) {
                    continue;
                }
            }
            let response = self.retry_turn(&json!({"taskId": id}).to_string(), None);
            if response.status < 400 {
                crate::diagnostics::log(
                    "resume_stopped_turn_decision",
                    json!({
                        "taskId": id,
                        "conversationId": conversation,
                        "status": status,
                        "decision": "retried",
                        "reason": "the stopped user-visible turn accepted a retry",
                    }),
                );
                retried += 1;
            } else {
                let message = serde_json::from_str::<Value>(&response.body)
                    .ok()
                    .and_then(|body| body["message"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| "the stopped turn could not be retried".to_owned());
                crate::diagnostics::log(
                    "resume_stopped_turn_decision",
                    json!({
                        "taskId": id,
                        "conversationId": conversation,
                        "status": status,
                        "decision": "failed",
                        "reason": message,
                    }),
                );
                failures.push((id, conversation, owner, message));
            }
        }
        if !failures.is_empty() || keep.len() != self.lock_state().control.stopped_tasks.len() {
            let mut guard = self.lock_state();
            guard.control.stopped_tasks = keep;
            let transcript_before = guard.transcript.len();
            for (_, conversation, _, message) in failures {
                if conversation.is_empty() {
                    continue;
                }
                guard.push_transcript(crate::state::TranscriptEntry {
                    conversation_id: conversation,
                    kind: "system".into(),
                    text: format!(
                        "Stopped work could not be resumed automatically: {message}. Use Retry on the cancelled turn."
                    ),
                    at: now_millis(),
                    ..Default::default()
                });
            }
            guard.ensure_entry_ids();
            let published: Vec<crate::state::TranscriptEntry> =
                guard.transcript[transcript_before..].to_vec();
            guard.bump();
            drop(guard);
            self.save_state();
            // A resume failure the person only sees after a refresh reads as
            // the resume doing nothing at all — the exact complaint this
            // message exists to prevent.
            for entry in published {
                self.events.publish(
                    &entry.conversation_id.clone(),
                    &entry.task_id.clone(),
                    "entry",
                    serde_json::to_value(&entry).unwrap_or_default(),
                );
            }
        }
        retried
    }

    /// `POST /api/routines/quiet` — hold scheduled routines inside a window.
    ///
    /// A routine exists to be useful at a time that suits the person, so the
    /// quiet window belongs to the routine document rather than to notification
    /// settings: a message that runs at 06:00 is not made acceptable by merely
    /// not pushing it. A skipped occurrence is counted, so a routine with
    /// catch-up runs once when the window ends.
    fn set_routine_quiet(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let quiet = {
            let guard = self.lock_state();
            let existing = guard.routines.quiet_hours.clone();
            let minute = |name: &str, fallback: u16| {
                parsed
                    .get(name)
                    .and_then(Value::as_u64)
                    .map(|value| (value % 1440) as u16)
                    .unwrap_or(fallback)
            };
            notify::QuietHours {
                enabled: parsed
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(existing.enabled),
                start_minute: minute("startMinute", existing.start_minute),
                end_minute: minute("endMinute", existing.end_minute),
                offset_minutes: parsed
                    .get("offsetMinutes")
                    .and_then(Value::as_i64)
                    .map(|value| value.clamp(-840, 840) as i32)
                    .unwrap_or(existing.offset_minutes),
            }
        };
        let changed = {
            let mut guard = self.lock_state();
            let changed = guard.routines.set_quiet(quiet);
            // The dream fires inside the window, so a window that moved means
            // its schedule moved too.
            let dream_changed = crate::dream::ensure_dream_routine(&mut guard);
            if changed || dream_changed {
                guard.bump();
            }
            changed || dream_changed
        };
        if changed {
            self.save_state();
        }
        Response::json(
            200,
            json!({
                "ok": true,
                "changed": changed,
                "routines": self.lock_state().routines.document(),
            }),
        )
    }

    /// Pause admission and cancel every running task in one deliberate stop.
    fn stop_all(&self) -> Response {
        let flags = {
            let mut guard = self.lock_state();
            guard.control.paused = true;
            guard
                .control
                .note("", "", "", "", "allowed", "stop requested for every task");
            guard.bump();
            let flags = self.cancels.running();
            for (task_id, _) in &flags {
                if !guard.control.stopped_tasks.contains(task_id) {
                    guard.control.stopped_tasks.push(task_id.clone());
                }
            }
            for (_, flag) in &flags {
                flag.store(true, Ordering::Relaxed);
            }
            flags
        };
        self.save_state();
        let mut cancelled = Vec::new();
        for (task_id, _) in flags {
            self.events.publish(
                "",
                &task_id,
                "cancel_requested",
                json!({ "taskId": task_id }),
            );
            cancelled.push(task_id);
        }
        self.events
            .publish("", "", "control", json!({ "stopped": cancelled.len() }));
        crate::diagnostics::log(
            "stop_all",
            json!({
                "cancelledTaskIds": cancelled,
                "reason": "the control surface stopped every running task and paused admission",
            }),
        );
        Response::json(
            200,
            json!({
                "ok": true,
                "paused": true,
                "cancelled": cancelled,
                "control": self.control_document(),
            }),
        )
    }

    fn add_grant(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let tool = parsed
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let prefix = parsed
            .get("pathPrefix")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let scope_value = parsed
            .get("scopeValue")
            .and_then(Value::as_str)
            .unwrap_or(prefix);
        let scope_kind = match parsed
            .get("scopeKind")
            .and_then(Value::as_str)
            .unwrap_or("path")
        {
            "path" => crate::control::GrantScopeKind::Path,
            "origin" => crate::control::GrantScopeKind::Origin,
            "app" => crate::control::GrantScopeKind::App,
            "routine" => crate::control::GrantScopeKind::Routine,
            "connector" => crate::control::GrantScopeKind::Connector,
            "skill" => crate::control::GrantScopeKind::Skill,
            _ => return Response::error(400, "invalid_grant_scope"),
        };
        let outcome = {
            let mut guard = self.lock_state();
            let outcome = guard.control.grant_scoped(tool, scope_kind, scope_value);
            if outcome.is_ok() {
                guard.bump();
            }
            outcome
        };
        match outcome {
            Ok(grant) => {
                {
                    let mut guard = self.lock_state();
                    crate::connectors::sync_control_grant(&mut guard, &grant);
                    guard.bump();
                }
                self.save_state();
                self.refresh_connector_grant_config(&grant);
                Response::json(
                    200,
                    json!({ "ok": true, "grant": grant, "control": self.control_document() }),
                )
            }
            Err(reason) => {
                Response::json(400, json!({ "error": "invalid_grant", "message": reason }))
            }
        }
    }

    fn revoke_grant(&self, grant_id: &str) -> Response {
        let (revoked, removed) = {
            let mut guard = self.lock_state();
            let removed = guard
                .control
                .grants
                .iter()
                .find(|grant| grant.id == grant_id)
                .cloned();
            let revoked = guard.control.revoke(grant_id);
            if revoked {
                if let Some(grant) = removed.as_ref() {
                    crate::connectors::remove_control_grant(&mut guard, grant);
                }
                guard.bump();
            }
            (revoked, removed)
        };
        if revoked {
            self.save_state();
            if let Some(grant) = removed.as_ref() {
                self.refresh_connector_grant_config(grant);
            }
        }
        Response::json(
            if revoked { 200 } else { 404 },
            json!({ "ok": revoked, "grantId": grant_id, "control": self.control_document() }),
        )
    }

    fn resolve_turn_attachments(
        &self,
        parsed: &Value,
    ) -> Result<Vec<crate::attachments::AttachmentRecord>, Response> {
        let attachment_ids: Vec<String> = parsed
            .get("attachmentIds")
            .or_else(|| parsed.get("attachment_ids"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if attachment_ids.len() > crate::attachments::MAX_ATTACHMENTS_PER_MESSAGE {
            return Err(Response::json(
                400,
                json!({
                    "error": "too_many_attachments",
                    "message": format!(
                        "at most {} attachments per message",
                        crate::attachments::MAX_ATTACHMENTS_PER_MESSAGE
                    )
                }),
            ));
        }
        if attachment_ids.is_empty() {
            return Ok(Vec::new());
        }
        let state = self.lock_state();
        let mut resolved = Vec::with_capacity(attachment_ids.len());
        for att_id in &attachment_ids {
            let Some(record) = state.attachments.iter().find(|a| &a.id == att_id).cloned() else {
                return Err(Response::json(
                    404,
                    json!({"error": "unknown_attachment", "id": att_id}),
                ));
            };
            resolved.push(record);
        }
        Ok(resolved)
    }

    fn handle_turn_with_options(
        &self,
        body: &str,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
        queue_if_busy: bool,
    ) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let attachments = match self.resolve_turn_attachments(&parsed) {
            Ok(records) => records,
            Err(response) => return response,
        };
        let client_render = parsed.get("client").cloned();
        let text = parsed
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if text.is_empty() && attachments.is_empty() {
            return Response::error(400, "empty_message");
        }
        if text.len() > 64 * 1024 {
            return Response::error(413, "message_too_large");
        }
        let conversation_id = match parsed.get("conversationId") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if valid_conversation_id(id) => Some(id.clone()),
            Some(_) => return Response::error(400, "invalid_conversation_id"),
        };
        if conversation_id
            .as_deref()
            .is_some_and(|id| self.lock_state().chat_in_trash(id))
        {
            return Response::error(404, "unknown_conversation");
        }
        let group_thread = parsed
            .get("thread_id")
            .or_else(|| parsed.get("threadId"))
            .and_then(Value::as_str)
            .filter(|id| {
                self.lock_state()
                    .threads
                    .iter()
                    .any(|thread| thread.id == *id && thread.group.is_some())
            });
        if let Some(thread) = group_thread {
            if conversation_id
                .as_deref()
                .is_some_and(|id| id != crate::threads::GROUP_CONVERSATION)
            {
                return Response::error(409, "thread_conversation_mismatch");
            }
            let Some(pool) = &self.prism else {
                return Response::error(503, "prism_unavailable");
            };
            return match pool.start_group_round(
                thread.into(),
                text,
                client,
                device_time_zone.map(str::to_owned),
                attachments,
                Self::round_message_is_independent(&parsed),
            ) {
                Ok(round) => {
                    let mut response = json!({"accepted":true, "requestId":"", "taskId":"", "conversationId": crate::threads::GROUP_CONVERSATION});
                    if round.steered {
                        response["steered"] = json!(true);
                        response["steeredTurns"] = json!(round.steered_turns);
                    }
                    if round.queued {
                        response["queued"] = json!(true);
                        response["queuedBehind"] = json!("round");
                    }
                    Response::json(202, response)
                }
                Err((status, error)) => Response::error(status, error),
            };
        }
        if conversation_id.as_deref() == Some(crate::threads::GROUP_CONVERSATION) {
            return Response::error(409, "group_thread_required");
        }
        let requested_default_marble = matches!(
            parsed.get("marbleId"),
            Some(Value::String(id)) if id == "marble"
        );
        let marble = match parsed.get("marbleId") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if id == "marble" => None,
            Some(Value::String(id)) => match self.lock_state().prism.get(id).cloned() {
                Some(marble) => Some(marble),
                None => return Response::error(404, "unknown_marble"),
            },
            Some(_) => return Response::error(400, "invalid_marble_id"),
        };
        // A5 + R4: resolve thread-owned agent IDs cleanly.
        let marble = if let Some(conversation) = &conversation_id {
            let owner = self.lock_state().conversation_agent(conversation).cloned();
            if let Some(requested) = marble {
                if owner.as_ref().map(|o| &o.id) != Some(&requested.id) {
                    return Response::error(400, "conversation_owner_mismatch");
                }
                Some(requested)
            } else if requested_default_marble {
                if let Some(owner) = owner
                    && owner.id != "marble"
                {
                    return Response::error(400, "conversation_owner_mismatch");
                }
                None
            } else {
                owner.filter(|o| o.id != "marble")
            }
        } else {
            marble
        };
        let conversation_id = conversation_id.or_else(|| {
            marble
                .as_ref()
                .map(|marble| marble.conversation_id.clone())
                .filter(|id| !id.is_empty())
        });
        // Explicit memory instructions are answered by the product itself: a
        // remembered fact is a durable write, not a model turn.
        match memory::parse_command(&text) {
            Some(MemoryCommand::Remember { text: fact, kind }) => {
                return self.remember_text(
                    &fact,
                    &kind,
                    conversation_id.as_deref().unwrap_or_default(),
                    true,
                    marble.as_ref().map(|marble| marble.id.as_str()),
                    None,
                );
            }
            Some(MemoryCommand::Forget { text: query }) => {
                return self.forget_text(
                    &query,
                    conversation_id.as_deref().unwrap_or_default(),
                    marble.as_ref().map(|marble| marble.id.as_str()),
                );
            }
            None => {}
        }
        let thread = match self.requested_thread(&parsed, conversation_id.as_deref()) {
            Ok(id) => id,
            Err(response) => return response,
        };
        let conversation_id = conversation_id.or_else(|| {
            thread.as_ref().and_then(|id| {
                self.lock_state()
                    .threads
                    .iter()
                    .find(|t| &t.id == id)
                    .map(|t| t.conversation_id.clone())
            })
        });
        self.submit_text_for_thread_with_media_options(
            conversation_id,
            text,
            marble.map(|marble| marble.id),
            thread,
            client,
            device_time_zone,
            attachments,
            client_render,
            queue_if_busy,
        )
    }

    fn submit_text_for_thread(
        &self,
        conversation_id: Option<String>,
        text: String,
        marble_id: Option<String>,
        thread: Option<String>,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
    ) -> Response {
        self.submit_text_for_thread_with_media(
            conversation_id,
            text,
            marble_id,
            thread,
            client,
            device_time_zone,
            Vec::new(),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_text_for_thread_with_media(
        &self,
        conversation_id: Option<String>,
        text: String,
        marble_id: Option<String>,
        thread: Option<String>,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
        attachments: Vec<crate::attachments::AttachmentRecord>,
        client_render: Option<Value>,
    ) -> Response {
        self.submit_text_for_thread_with_media_options(
            conversation_id,
            text,
            marble_id,
            thread,
            client,
            device_time_zone,
            attachments,
            client_render,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_text_for_thread_with_media_options(
        &self,
        conversation_id: Option<String>,
        text: String,
        marble_id: Option<String>,
        thread: Option<String>,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
        attachments: Vec<crate::attachments::AttachmentRecord>,
        client_render: Option<Value>,
        queue_if_busy: bool,
    ) -> Response {
        // "marble" names the default assistant, which is not a roster entry:
        // normalize it away exactly like the HTTP surface does, so a retried
        // default-lane turn is not refused as an unknown marble or misrouted
        // into the named-marble dispatch path.
        let marble_id = marble_id.filter(|id| id != "marble").or_else(|| {
            let state = self.lock_state();
            conversation_id
                .as_deref()
                .and_then(|id| state.conversation_agent(id))
                .map(|marble| marble.id.clone())
                .filter(|id| id != "marble")
        });
        if self.lock_state().control.paused {
            // Paused admission is a queue, not a rejection: the message keeps its
            // place, and resuming dispatches it in arrival order.
            let queued = {
                let mut guard = self.lock_state();
                let result = match marble_id {
                    Some(id) => guard.control.enqueue_marble(id, conversation_id, text),
                    None => guard.control.enqueue(conversation_id, text),
                };
                match result {
                    Ok(mut entry) => {
                        entry.thread_id = thread.clone();
                        if let Some(queued) =
                            guard.control.queue.iter_mut().find(|q| q.id == entry.id)
                        {
                            queued.thread_id = thread.clone();
                            queued.client_message = client.clone();
                            queued.device_time_zone = device_time_zone.map(str::to_owned);
                            queued.attachments = attachments.clone();
                        }
                        let position = guard.control.queue.len();
                        guard.bump();
                        Ok((entry, position))
                    }
                    Err(reason) => Err(reason),
                }
            };
            return match queued {
                Ok((entry, position)) => {
                    self.save_state();
                    self.events.publish(
                        "",
                        "",
                        "queued",
                        json!({ "queueId": entry.id, "position": position }),
                    );
                    Response::json(
                        202,
                        json!({
                            "queued": true,
                            "queueId": entry.id,
                            "position": position,
                            "paused": true,
                        }),
                    )
                }
                Err(reason) => {
                    Response::json(409, json!({ "error": "queue_full", "message": reason }))
                }
            };
        }
        if let Some(id) = marble_id {
            let Some(marble) = self.lock_state().prism.get(&id).cloned() else {
                return Response::error(404, "unknown_marble");
            };
            // A Marble busy in another chat takes this message next instead
            // of refusing it; its own chat still steers or follows up.
            let busy_here = {
                let chat = conversation_id
                    .clone()
                    .unwrap_or_else(|| marble.conversation_id.clone());
                self.lock_state().tasks.iter().any(|task| {
                    task.marble_id == id && task.status == "running" && task.conversation_id == chat
                })
            };
            let queue_if_busy = queue_if_busy || !busy_here;
            let mut response = if let Some(pool) = self.prism.as_ref() {
                match pool.dispatch_private_chat(
                    &text,
                    &id,
                    conversation_id.as_deref(),
                    thread.as_deref(),
                    client.clone(),
                    device_time_zone,
                    &attachments,
                ) {
                    Ok(dispatch) => {
                        let mut document = dispatch.document();
                        document["ok"] = json!(true);
                        document["prism"] = self.lock_state().prism_document();
                        Response::json(202, document)
                    }
                    Err(error) if queue_if_busy && error.code == "marble_busy" => {
                        let queued = {
                            let mut guard = self.lock_state();
                            match guard.control.enqueue_marble(
                                id.clone(),
                                conversation_id.clone(),
                                text.clone(),
                            ) {
                                Ok(entry) => {
                                    if let Some(queued) =
                                        guard.control.queue.iter_mut().find(|q| q.id == entry.id)
                                    {
                                        queued.thread_id = thread.clone();
                                        queued.client_message = client.clone();
                                        queued.device_time_zone =
                                            device_time_zone.map(str::to_owned);
                                        queued.attachments = attachments.clone();
                                    }
                                    let position = guard.control.queue.len();
                                    guard.bump();
                                    Ok((entry, position))
                                }
                                Err(reason) => Err(reason),
                            }
                        };
                        match queued {
                            Ok((entry, position)) => {
                                self.save_state();
                                let conv = conversation_id
                                    .clone()
                                    .unwrap_or_else(|| marble.conversation_id.clone());
                                self.events.publish(
                                    &conv,
                                    "",
                                    "queued",
                                    json!({
                                        "queueId": entry.id,
                                        "position": position,
                                        "conversationId": conv,
                                        "marbleId": marble.id,
                                        "queued": true,
                                    }),
                                );
                                // If the agent finished between `marble_busy` and
                                // `enqueue_marble`, drain immediately so the
                                // follow-up is never stranded behind an idle agent.
                                pool.resume_held();
                                Response::json(
                                    202,
                                    json!({
                                        "ok": true,
                                        "accepted": true,
                                        "queued": true,
                                        "queueId": entry.id,
                                        "position": position,
                                        "conversationId": conv,
                                        "requestId": "",
                                        "taskId": "",
                                        "marbleId": marble.id,
                                        "marbleName": marble.name,
                                    }),
                                )
                            }
                            Err(reason) => Response::json(
                                409,
                                json!({ "error": "queue_full", "message": reason }),
                            ),
                        }
                    }
                    Err(error) => Response::json(
                        error.status,
                        json!({"error":error.code,"message":error.message}),
                    ),
                }
            } else {
                self.dispatch_swarm(
                    &json!({"text": text, "marbles": [id], "thread_id":thread}).to_string(),
                    client,
                    device_time_zone,
                )
            };
            if response.status == 202
                && let Ok(Value::Object(mut document)) =
                    serde_json::from_str::<Value>(&response.body)
            {
                document.insert("accepted".into(), json!(true));
                document.entry("queued").or_insert_with(|| json!(false));
                document.insert(
                    "conversationId".into(),
                    json!(conversation_id.unwrap_or(marble.conversation_id)),
                );
                document.insert("requestId".into(), json!(""));
                document.insert("taskId".into(), json!(""));
                document.insert("marbleId".into(), json!(marble.id));
                document.insert("marbleName".into(), json!(marble.name));
                response.body = Value::Object(document).to_string();
            }
            return response;
        }
        let mut request = TurnRequest::new(conversation_id, text);
        request.client_message = client;
        request.thread_id = thread;
        request.device_time_zone = device_time_zone.map(str::to_owned);
        request.attachments = attachments;
        request.client_render = client_render;
        self.submit_request(request)
    }

    /// The marble that keeps a conversation, when the roster has one.
    fn dispatch_to_owner(
        &self,
        conversation_id: Option<&str>,
        text: &str,
        thread: Option<&str>,
        device_time_zone: Option<&str>,
        routine: Option<crate::prism::RoutineFire>,
    ) -> Option<(
        PrismMarble,
        Result<crate::prism::PrismDispatch, DispatchRefusal>,
    )> {
        let id = conversation_id.filter(|id| !id.is_empty())?;
        let marble = {
            let state = self.lock_state();
            state.prism.owner_of(id).cloned()
        }?;
        let prism = self.prism.as_ref()?;
        let outcome = prism.dispatch_routine_in_thread(
            text,
            Some(std::slice::from_ref(&marble.id)),
            thread,
            None,
            device_time_zone,
            routine,
        );
        Some((marble, outcome))
    }

    /// Hand one message to the worker, answering as soon as it is admitted.
    ///
    /// The worker runs one turn at a time. A busy host used to leave the caller
    /// waiting until a timeout and then answer a gateway error, which was both
    /// slow and untrue: the message was never lost. Waiting a short bound keeps
    /// the immediate answer when the worker is free; when it is not, the `202`
    /// says where the message stands, and it is already in the worker's channel.
    fn submit_request(&self, request: TurnRequest) -> Response {
        let usage_marble = request.marble_id.as_deref().unwrap_or("marble").to_string();
        let usage_refusal = {
            let state = self.lock_state();
            crate::usage::daily_limit_error(&state, &usage_marble, now_millis())
        };
        if let Some(message) = usage_refusal {
            return Response::json(
                429,
                json!({"error":"usage_limit_exceeded","message":message}),
            );
        }
        if let Some(id) = &request.conversation_id {
            let mut state = self.lock_state();
            let retry = state
                .conversations
                .iter()
                .find(|c| &c.id == id)
                .map(|c| c.retry_task_id.clone())
                .unwrap_or_default();
            if state.transcript.iter().any(|e| {
                e.task_id == retry
                    && e.kind == "failure"
                    && e.conversation_id == crate::everyone::EVERYONE_CONVERSATION
                    && e.speaker == crate::everyone::DEFAULT_SPEAKER
            }) {
                state.everyone_pending.insert(
                    request.host_task_id(),
                    crate::everyone::DEFAULT_SPEAKER.into(),
                );
            }
        }
        let request_id = request.request_id.clone();
        let queued_id = request.host_task_id();
        let conversation_id = request.conversation_id.clone().unwrap_or_default();
        // A queued message is a durable row, not only a slot in the worker's
        // channel: otherwise `202 queued` is a promise the document does not
        // keep, and a restart would forget the message entirely. The row keeps
        // this one stable id through queued, running and settled; the engine's
        // own task id stays internal to Core.
        {
            let mut guard = self.lock_state();
            guard.upsert_task(TaskRecord {
                marble_id: String::new(),
                id: queued_id.clone(),
                conversation_id: conversation_id.clone(),
                status: "queued".into(),
                owner: "agent".into(),
                prompt: request.text.clone(),
                at: now_millis(),
                routine_id: request.routine_id.clone().unwrap_or_default(),
            });
            guard.bind_thread(&queued_id, request.thread_id.as_deref());
            guard.bump();
        }
        self.save_state();
        let (accepted_tx, accepted_rx) = mpsc::channel();
        // A typed message joins the human lane, which the worker drains before
        // any routine firing, so its place in line counts messages only.
        let position = match self.turn_tx.send(TurnCommand {
            request,
            accepted: accepted_tx,
        }) {
            Ok(position) => position,
            Err(error) => {
                tracing::warn!(%error, "the turn worker is gone; dropping the message");
                self.forget_queued(&queued_id);
                return Response::error(503, "turn_worker_unavailable");
            }
        };
        self.publish_task_event(&queued_id, "task.created");
        self.events.publish(
            &conversation_id,
            &queued_id,
            "queued",
            json!({"taskId": queued_id, "requestId": request_id, "position": position}),
        );
        let accepted = match accepted_rx.recv_timeout(ADMISSION_WAIT) {
            Ok(Ok(accepted)) => accepted,
            Ok(Err(error)) => {
                self.forget_queued(&queued_id);
                return Response::json(
                    502,
                    json!({"error": "turn_failed", "message": crate::failure::MESSAGE, "failure":crate::failure::FailureInfo::of(&error.to_string())}),
                );
            }
            Err(_) => {
                self.events.publish(
                    "",
                    "",
                    "queued",
                    json!({"requestId": request_id, "position": position}),
                );
                return Response::json(
                    202,
                    json!({
                        "queued": true,
                        "accepted": false,
                        "taskId": queued_id,
                        "requestId": request_id,
                        "position": position,
                        "message": "the assistant is busy; this message keeps its place and runs next",
                    }),
                );
            }
        };
        Response::json(
            202,
            json!({
                "accepted": true,
                "queued": false,
                "requestId": request_id,
                "conversationId": accepted.conversation_id,
                "taskId": accepted.task_id,
                "position": position,
            }),
        )
    }

    /// Drop a queued placeholder once it can never become a turn.
    fn forget_queued(&self, queued_id: &str) {
        let removed = {
            let mut guard = self.lock_state();
            let before = guard.tasks.len();
            guard.tasks.retain(|task| {
                task.id != queued_id
                    || matches!(task.status.as_str(), "failed" | "cancelled" | "interrupted")
            });
            let removed = guard.tasks.len() != before;
            if removed {
                guard.bump();
            }
            removed
        };
        if removed {
            self.save_state();
        }
    }

    fn note_retry_requested(&self, task_id: &str) {
        {
            let mut guard = self.lock_state();
            guard.record_task_control(task_id, "retry", "");
            guard.bump();
        }
        self.save_state();
    }

    fn clear_stopped_task(&self, task_id: &str) {
        let changed = {
            let mut guard = self.lock_state();
            let before = guard.control.stopped_tasks.len();
            guard.control.stopped_tasks.retain(|id| id != task_id);
            let changed = guard.control.stopped_tasks.len() != before;
            if changed {
                guard.bump();
            }
            changed
        };
        if changed {
            self.save_state();
        }
    }

    /// `POST /api/turns/retry` — run the last turn that did not finish.
    ///
    /// An interrupted or failed turn is the most likely thing a person wants to
    /// repeat, and retyping it is a poor way to recover. `taskId` picks one
    /// explicitly; otherwise the newest failed, cancelled, or interrupted turn
    /// is used, optionally scoped to `conversationId`.
    fn retry_turn(&self, body: &str, device_time_zone: Option<&str>) -> Response {
        let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let requested_task = parsed
            .get("taskId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let requested_conversation = parsed
            .get("conversationId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let retryable = |task: &crate::state::TaskRecord| {
            matches!(task.status.as_str(), "failed" | "cancelled" | "interrupted")
        };
        let task = {
            let guard = self.lock_state();
            match requested_task {
                Some(task_id) => guard
                    .tasks
                    .iter()
                    .find(|task| task.id == task_id && retryable(task))
                    .cloned(),
                None => guard
                    .tasks
                    .iter()
                    .rev()
                    .filter(|task| retryable(task))
                    .find(|task| requested_conversation.is_none_or(|id| task.conversation_id == id))
                    .cloned(),
            }
        };
        let Some(task) = task else {
            return Response::json(
                409,
                json!({
                    "error": "nothing_to_retry",
                    "message": "no failed, cancelled, or interrupted turn to retry",
                }),
            );
        };
        if task.prompt.trim().is_empty() {
            return Response::json(
                409,
                json!({ "error": "nothing_to_retry", "message": "that turn has no prompt to repeat" }),
            );
        }
        let retrying = task.id.clone();
        let retry_conversation = task.conversation_id.clone();
        let recovery_seed = {
            let guard = self.lock_state();
            let followup = crate::prism::followup_recovery_context(&guard, &task);
            let batch = crate::prism::stopped_retry_context(&guard, &retrying);
            let mut sections = Vec::new();
            if let Some(followup) = followup.filter(|text| !text.is_empty()) {
                sections.push(format!(
                    "A follow-up answer had already been prepared before the stop. Its captured ticket context and teammate replies are:
{followup}"
                ));
            }
            if !batch.is_empty() {
                sections.push(batch);
            }
            if sections.is_empty() {
                None
            } else {
                Some(format!(
                    "[Marble recovery context]
This turn retries stopped work. Use every captured teammate result below instead of repeating finished investigation; only redo work that has no captured result.

{}",
                    sections.join("

")
                ))
            }
        };
        if crate::everyone::is_ticket_session(&retry_conversation) {
            // A routed child outside its ticket has no delivery path: the batch
            // that would carry its answer back is keyed to the asking turn.
            // Retrying it would burn a turn whose result nobody can see.
            return Response::json(
                409,
                json!({
                    "error": "nothing_to_retry",
                    "message": "that turn is internal ticket work; retry the message that asked for it and the ticket is rebuilt with its captured results",
                }),
            );
        }
        if crate::everyone::is_group_session(&retry_conversation) {
            let thread = self.lock_state().task_threads.get(&retrying).cloned();
            let Some((pool, thread)) = self.prism.as_ref().zip(thread) else {
                return Response::error(409, "nothing_to_retry");
            };
            return match pool.start_group_round(
                thread,
                task.prompt,
                None,
                device_time_zone.map(str::to_owned),
                Vec::new(),
                false,
            ) {
                Ok(_) => {
                    self.note_retry_requested(&retrying);
                    self.clear_stopped_task(&retrying);
                    Response::json(
                        202,
                        json!({"accepted":true, "requestId":"", "taskId":"", "conversationId": crate::threads::GROUP_CONVERSATION}),
                    )
                }
                Err((status, error)) => Response::error(status, error),
            };
        }
        if crate::everyone::is_session(&retry_conversation) && task.owner == "prism" {
            let thread = self.lock_state().task_threads.get(&retrying).cloned();
            if let Some((pool, thread)) = self.prism.as_ref().zip(thread) {
                return match pool.retry_everyone_round(
                    thread,
                    task,
                    device_time_zone.map(str::to_owned),
                ) {
                    Ok(()) => {
                        self.note_retry_requested(&retrying);
                        self.clear_stopped_task(&retrying);
                        Response::json(
                            202,
                            json!({
                                "accepted":true,"retrying":retrying,"conversationId":crate::everyone::EVERYONE_CONVERSATION,
                            }),
                        )
                    }
                    Err((status, error)) => Response::error(status, error),
                };
            }
        }
        let previous_recovery_seed;
        let thread = {
            let mut state = self.lock_state();
            let thread = state.task_threads.get(&retrying).cloned();
            if thread.as_ref().is_some_and(|id| {
                state
                    .threads
                    .iter()
                    .any(|thread| &thread.id == id && thread.archived)
            }) {
                return Response::error(409, "thread_archived");
            }
            let record = state.conversation_mut(&task.conversation_id);
            record.retry_task_id = task.id.clone();
            previous_recovery_seed = record.seed_context_retry.clone();
            if let Some(seed) = recovery_seed.as_ref() {
                record.seed_context_retry = if previous_recovery_seed.is_empty() {
                    seed.clone()
                } else {
                    format!(
                        "{previous_recovery_seed}

{seed}"
                    )
                };
            }
            if let Some(speaker) = state
                .transcript
                .iter()
                .find(|e| {
                    e.conversation_id == crate::everyone::EVERYONE_CONVERSATION
                        && e.task_id == task.id
                        && e.kind == "failure"
                })
                .map(|e| e.speaker.clone())
                && speaker != crate::everyone::DEFAULT_SPEAKER
            {
                state
                    .everyone_pending
                    .insert(format!("marble:{speaker}"), speaker);
            }
            thread
        };
        self.save_state();
        // A turn recovered from a lost queue lives in a placeholder chat the
        // engine never created, so repeating it starts a fresh conversation.
        let conversation =
            (!task.conversation_id.starts_with("recovered-")).then_some(task.conversation_id);
        let marble_id = (!task.marble_id.is_empty()).then_some(task.marble_id);
        let mut response = self.submit_text_for_thread(
            conversation,
            task.prompt,
            marble_id,
            thread,
            None,
            device_time_zone,
        );
        if response.status >= 400 {
            let mut state = self.lock_state();
            let record = state.conversation_mut(&retry_conversation);
            record.retry_task_id.clear();
            if recovery_seed.is_some() {
                record.seed_context_retry = previous_recovery_seed;
            }
            drop(state);
            self.save_state();
        } else {
            self.note_retry_requested(&retrying);
            self.clear_stopped_task(&retrying);
        }
        // Name the turn being repeated, so a surface can say what it restarted.
        if let Ok(mut body) = serde_json::from_str::<Value>(&response.body)
            && let Value::Object(ref mut map) = body
        {
            map.insert("retrying".to_string(), json!(retrying));
            response.body = body.to_string();
        }
        response
    }

    /// `POST /api/turns/steer` — correct the turn that is running now.
    ///
    /// The request is matched against the durable task table before it reaches
    /// the worker, so a correction can never land on a different turn than the
    /// one the person was looking at.
    fn steer_turn(&self, body: &str) -> Response {
        let mut parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let text = parsed
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        if text.is_empty() {
            return Response::error(400, "empty_message");
        }
        if text.len() > 64 * 1024 {
            return Response::error(413, "message_too_large");
        }
        let requested_conversation = parsed
            .get("conversationId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let requested_task = parsed
            .get("taskId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let target = {
            let guard = self.lock_state();
            guard
                .tasks
                .iter()
                .rev()
                .find(|task| {
                    task.status == "running"
                        && requested_task.is_none_or(|id| task.id == id)
                        && requested_conversation.is_none_or(|id| task.conversation_id == id)
                })
                .map(|task| {
                    let lane = guard
                        .conversations
                        .iter()
                        .find(|record| record.id == task.conversation_id)
                        .map_or(0, |record| record.lane);
                    (
                        task.conversation_id.clone(),
                        task.id.clone(),
                        (task.owner == "prism").then(|| task.marble_id.clone()),
                        lane,
                    )
                })
        };
        let Some((conversation_id, task_id, marble_id, lane)) = target else {
            return Response::json(
                409,
                json!({
                    "error": "no_running_turn",
                    "message": "there is no running turn to correct",
                }),
            );
        };
        if let Value::Object(ref mut map) = parsed {
            map.entry("conversationId")
                .or_insert_with(|| json!(conversation_id));
            if let Some(marble_id) = marble_id.as_deref() {
                map.entry("marbleId").or_insert_with(|| json!(marble_id));
            }
        }
        let steer_frustrated = self.score_owner_affect("/api/turns/steer", &parsed, None);
        let correction_capture =
            self.capture_owner_correction("/api/turns/steer", &parsed, None, steer_frustrated);
        let request = SteerRequest {
            conversation_id: conversation_id.clone(),
            task_id: task_id.clone(),
            text: text.clone(),
            pebble: None,
            delivery: None,
        };
        let queued = if let Some(marble_id) = marble_id {
            self.prism
                .as_ref()
                .is_some_and(|pool| pool.steer(&marble_id, request))
        } else {
            self.steer.send(lane, request)
        };
        if !queued {
            let mut response = Response::error(503, "turn_worker_unavailable");
            self.settle_owner_correction_capture(correction_capture, &mut response);
            return response;
        }
        {
            let mut guard = self.lock_state();
            guard.record_task_control(&task_id, "steer", &text);
            guard.bump();
        }
        self.save_state();
        self.publish_task_event(&task_id, "task.updated");
        self.events.publish(
            &conversation_id,
            &task_id,
            "steer_queued",
            json!({"text": text, "taskId": task_id}),
        );
        let mut response = Response::json(
            202,
            json!({
                "steered": true,
                "conversationId": conversation_id,
                "taskId": task_id,
                "text": text,
            }),
        );
        self.settle_owner_correction_capture(correction_capture, &mut response);
        response
    }

    /// `POST /api/tasks/{id}/cancel` — stop one running turn.
    ///
    /// The worker owns the cancel table, so every turn it runs is cancellable:
    /// a typed message, a routine firing on its own clock, and one a resume
    /// dispatched all answer here. A task that already settled is reported as
    /// such rather than as unknown.
    fn cancel_task(&self, task_id: &str) -> Response {
        if let Some(desktop) = &self.desktop {
            desktop.release_task(task_id);
        }
        let queued = {
            let mut guard = self.lock_state();
            if let Some(index) = guard
                .control
                .queue
                .iter()
                .position(|entry| entry.id == task_id)
            {
                let entry = guard.control.queue.remove(index);
                guard.bind_thread(task_id, entry.thread_id.as_deref());
                if let Some(routine_id) = &entry.routine_id {
                    guard.routines.note_admitted(routine_id, task_id);
                }
                guard.upsert_task(TaskRecord {
                    id: entry.id,
                    conversation_id: entry.conversation_id.unwrap_or_default(),
                    marble_id: entry.marble_id.unwrap_or_default(),
                    status: "queued".into(),
                    owner: "agent".into(),
                    prompt: entry.text,
                    at: entry.at,
                    routine_id: entry.routine_id.unwrap_or_default(),
                });
            }
            if guard
                .tasks
                .iter()
                .any(|task| task.id == task_id && task.status == "queued")
            {
                if let Some(task) = guard
                    .tasks
                    .iter_mut()
                    .find(|task| task.id == task_id && task.conversation_id.is_empty())
                {
                    task.conversation_id = format!("recovered-{task_id}");
                }
                guard.set_task_status(task_id, "cancelled");
                let Some(task) = guard.tasks.iter().find(|task| task.id == task_id) else {
                    return Response::error(500, "task_missing");
                };
                let conversation_id = task.conversation_id.clone();
                let prompt = task.prompt.clone();
                let conversation = guard.conversation_mut(&conversation_id);
                conversation.updated_at = now_millis();
                if conversation.title.is_empty() {
                    conversation.title = prompt.chars().take(64).collect();
                }
                guard.push_transcript(crate::state::TranscriptEntry {
                    conversation_id,
                    task_id: task_id.into(),
                    kind: "system".into(),
                    text: "Cancelled before it started".into(),
                    at: now_millis(),
                    ..Default::default()
                });
                guard.record_task_control(task_id, "stop", "");
                guard.routines.note_settled(task_id, "cancelled");
                crate::everyone::claim(&mut guard, task_id, task_id);
                crate::everyone::mirror_settlement(&mut guard, task_id, "", "cancelled", &[]);
                guard.bump();
                true
            } else {
                false
            }
        };
        if queued {
            self.turn_tx.remove_queued(task_id);
            self.save_state();
            self.events.publish(
                "",
                task_id,
                "state",
                json!({"status": "cancelled", "message": "Cancelled before it started"}),
            );
            self.publish_task_event(task_id, "task.settled");
            return Response::json(200, json!({"cancelled": true, "taskId": task_id}));
        }
        if self.cancels.request(task_id) {
            {
                let mut guard = self.lock_state();
                guard.record_task_control(task_id, "stop", "");
                guard.bump();
            }
            self.events
                .publish("", task_id, "cancel_requested", json!({"taskId": task_id}));
            self.save_state();
            self.publish_task_event(task_id, "task.updated");
            return Response::json(202, json!({"cancelRequested": true, "taskId": task_id}));
        }
        let known = {
            let guard = self.lock_state();
            guard
                .tasks
                .iter()
                .find(|task| task.id == task_id)
                .map(|task| task.status.clone())
        };
        match known.as_deref() {
            Some("queued" | "running") => Response::json(
                409,
                json!({
                    "error": "turn_not_running",
                    "message": "this turn is not on the engine that is running now, so there is nothing to stop",
                    "taskId": task_id,
                }),
            ),
            Some(status) => Response::json(
                409,
                json!({
                    "error": "turn_settled",
                    "message": format!("that turn already finished as {status}"),
                    "taskId": task_id,
                }),
            ),
            None => Response::error(404, "unknown_task"),
        }
    }

    fn decide_approval(&self, request_id: &str, action: &str, body: &str) -> Response {
        let approval = match action {
            "allow" => Approval::Approve,
            "deny" => Approval::Deny,
            other => {
                return Response::json(400, json!({"error": "unknown_action", "action": other}));
            }
        };
        let parsed_body = serde_json::from_str::<Value>(body).unwrap_or(Value::Null);
        if approval == Approval::Approve
            && let Some(credentials) = parsed_body.get("credentials").and_then(Value::as_object)
        {
            let credentials = credentials
                .iter()
                .map(|(field, value)| Some((field.clone(), value.as_str()?.to_owned())))
                .collect::<Option<std::collections::BTreeMap<_, _>>>();
            let Some(credentials) = credentials.filter(|credentials| {
                !credentials.is_empty()
                    && credentials.len() <= 16
                    && credentials.iter().all(|(field, value)| {
                        !field.is_empty() && field.len() <= 256 && value.len() <= 4096
                    })
            }) else {
                return Response::error(400, "invalid_sign_in_credentials");
            };
            if !self.approvals.provide_credentials(request_id, credentials) {
                return Response::error(400, "credentials_not_expected");
            }
        }
        // "Allow and remember" widens one decision into a standing grant for
        // the scope it was approved in. "session" is deliberately time-bounded:
        // the grant survives a phone reconnect but expires instead of becoming
        // a standing permission.
        let remember_mode = match parsed_body.get("remember") {
            Some(Value::Bool(true)) => Some("standing"),
            Some(Value::String(scope)) if scope == "session" => Some("session"),
            Some(Value::String(scope)) if matches!(scope.as_str(), "standing" | "always") => {
                Some("standing")
            }
            _ if parsed_body.get("rememberScope").and_then(Value::as_str) == Some("session")
                || parsed_body.get("grantScope").and_then(Value::as_str) == Some("session") =>
            {
                Some("session")
            }
            _ => None,
        };
        let session_expiry = (remember_mode == Some("session")).then(|| {
            let requested = parsed_body
                .get("expiresInMs")
                .and_then(Value::as_u64)
                .unwrap_or(2 * 60 * 60 * 1000);
            now_millis() + requested.clamp(15 * 60 * 1000, 24 * 60 * 60 * 1000)
        });
        let mut granted = None;
        let mut grant_error = None;
        let mut grant_scope_missing = false;
        if approval == Approval::Approve && remember_mode.is_some() {
            if let Some(pending) = self
                .approvals
                .pending()
                .into_iter()
                .find(|pending| pending.request_id == request_id)
            {
                let scope_kind = pending
                    .scope_kind
                    .unwrap_or(crate::control::GrantScopeKind::Path);
                let scope_value = pending
                    .scope_value
                    .as_deref()
                    .or_else(|| pending.arguments.get("path").and_then(Value::as_str))
                    .unwrap_or_default();
                let scope = if scope_kind == crate::control::GrantScopeKind::Path {
                    crate::control::directory_scope(scope_value)
                } else {
                    scope_value.to_owned()
                };
                let outcome = {
                    let mut guard = self.lock_state();
                    let category = pending.category.as_deref();
                    let marble = pending.agent_id.as_deref().unwrap_or("marble");
                    let outcome = if !pending.rememberable {
                        Err("this approval category cannot be remembered".into())
                    } else if scope_kind == crate::control::GrantScopeKind::App
                        && scope.trim().is_empty()
                    {
                        Err("an app grant requires a resolved focused application".into())
                    } else if category == Some("sign_in")
                        && !crate::browser_secrets::has_browser_fill_credential(
                            &guard, marble, &scope,
                        )
                    {
                        Err("sign-in can be remembered only with a vault credential bound to this origin".into())
                    } else {
                        let risk = category
                            .filter(|category| matches!(*category, "sign_in" | "irreversible"));
                        guard.control.grant_scoped_with_expiry_and_risk(
                            &crate::control::approval_grant_tool(&pending.tool, category),
                            scope_kind,
                            &scope,
                            session_expiry,
                            risk,
                        )
                    };
                    if outcome.is_ok() {
                        guard.bump();
                    }
                    outcome
                };
                match outcome {
                    Ok(grant) => {
                        {
                            let mut guard = self.lock_state();
                            crate::connectors::sync_control_grant(&mut guard, &grant);
                            guard.bump();
                        }
                        self.refresh_connector_grant_config(&grant);
                        granted = Some(grant);
                        self.save_state();
                    }
                    Err(error) => grant_error = Some(error),
                }
            } else {
                grant_scope_missing = true;
            }
        }
        let decision_scope = if approval != Approval::Approve || remember_mode.is_none() {
            "once".to_owned()
        } else if let Some(grant) = granted.as_ref() {
            let expiry = grant
                .expires_at
                .map(|expires| format!(", expires at Unix millisecond {expires}"))
                .unwrap_or_default();
            format!(
                "{} grant {} for {}{}",
                remember_mode.unwrap_or("standing"),
                grant.id,
                grant.scope_label(),
                expiry
            )
        } else if let Some(error) = grant_error.as_deref() {
            format!(
                "once; requested {} grant was not created: {error}",
                remember_mode.unwrap_or("standing")
            )
        } else if grant_scope_missing {
            format!(
                "once; requested {} grant was not created because the approval was no longer pending",
                remember_mode.unwrap_or("standing")
            )
        } else {
            "once".to_owned()
        };
        self.approvals
            .note_decision_scope(request_id, decision_scope.clone());
        let resolved = self.approvals.resolve(request_id, approval);
        crate::diagnostics::log(
            "approval_surface_decision",
            json!({
                "requestId": request_id,
                "decision": format!("{approval:?}"),
                "grantScope": remember_mode.unwrap_or("once"),
                "decisionScope": decision_scope,
                "grantExpiresAt": session_expiry,
                "grant": granted,
                "credentialsSupplied": parsed_body.get("credentials").is_some(),
                "resolved": resolved,
            }),
        );
        Response::json(
            if resolved { 200 } else { 409 },
            json!({"ok": resolved, "requestId": request_id, "grant": granted}),
        )
    }

    fn publish_state_snapshot(&self, snapshot: &Arc<ProductState>) {
        *self
            .state_cache
            .write()
            .unwrap_or_else(|error| error.into_inner()) = (snapshot.revision, Arc::clone(snapshot));
    }

    fn save_state(&self) {
        let snapshot = Arc::new(self.lock_state().clone());
        self.publish_state_snapshot(&snapshot);
        crate::store::persist_optional(self.store.as_deref(), &snapshot)
    }

    fn retry_everyone_cleanup_unlocked(&self) {
        let Some(store) = self.store.as_deref() else {
            return;
        };
        let pending = {
            let state = self.lock_state();
            state
                .pending_everyone_cleanup
                .iter()
                .cloned()
                .collect::<Vec<_>>()
        };
        for id in pending {
            let root = store.conversation_root(&id).filter(|_| {
                crate::everyone::is_thread_scoped_session(&id)
                    || id.starts_with("group-thread-")
                    || id.starts_with("chat-")
            });
            let invalid = root.is_none();
            let result = root.as_ref().map_or(Ok(()), |root| {
                let browser_home = if cfg!(target_os = "linux") {
                    root.join("workspace")
                        .canonicalize()
                        .ok()
                        .map(|workspace| crate::browser::browser_home_for(&workspace))
                } else {
                    None
                };
                let workspace = crate::store::remove_conversation_root(root);
                if let Some(browser_home) = browser_home.filter(|path| path.exists()) {
                    let _ = std::fs::remove_dir_all(&browser_home);
                }
                let live = crate::live::LiveStore::for_store(store);
                workspace.and(live.cleanup_conversation(&id))
            });
            let snapshot = {
                let mut state = self.lock_state();
                if result.is_ok() || invalid {
                    state.pending_everyone_cleanup.remove(&id);
                    state.bump();
                } else {
                    tracing::warn!(
                        error = %result.err().unwrap_or_else(|| std::io::Error::other("cleanup failed")),
                        conversation = %id,
                        "could not remove deleted thread or session files"
                    );
                }
                state.clone()
            };
            crate::store::persist_optional(self.store.as_deref(), &snapshot);
        }
    }

    pub fn serve(self) -> std::io::Result<()> {
        let tls_required = !is_loopback_peer(&self.listener.local_addr()?.ip().to_string());
        if tls_required && (self.tls.is_none() || !self.policy.requires_token()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "off-loopback listeners require --tls-cert, --tls-key, and an owner token",
            ));
        }
        let server = Arc::new(self);
        crate::email::spawn_email_channel_poller(AsyncChannelAdmission::new(
            Arc::clone(&server.state),
            Arc::clone(&server.state_cache),
            server.store.clone(),
            server.events.clone(),
            server.turn_tx.clone(),
        ));
        let cache_weak = Arc::downgrade(&server);
        let _ = std::thread::Builder::new()
            .name("glass-marble-read-cache".into())
            .spawn(move || {
                loop {
                    let Some(server) = cache_weak.upgrade() else {
                        return;
                    };
                    server.refresh_state_cache();
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
        if server.desktop.is_some() {
            let control_weak = Arc::downgrade(&server);
            let _ = std::thread::Builder::new()
                .name("glass-marble-desktop-control".into())
                .spawn(move || {
                    loop {
                        std::thread::park_timeout(Duration::from_millis(200));
                        let Some(server) = control_weak.upgrade() else {
                            return;
                        };
                        let Some(desktop) = server.desktop.clone() else {
                            return;
                        };
                        let snapshot = server
                            .state_cache
                            .read()
                            .unwrap_or_else(|error| error.into_inner());
                        server.publish_desktop_control_state_if_changed(&snapshot.1, &desktop);
                    }
                });
        }
        let stopped_weak = Arc::downgrade(&server);
        let _ = std::thread::Builder::new()
            .name("glass-marble-stopped-resume".into())
            .spawn(move || {
                loop {
                    std::thread::park_timeout(Duration::from_millis(250));
                    let Some(server) = stopped_weak.upgrade() else {
                        return;
                    };
                    let should_retry = {
                        let state = server.lock_state();
                        !state.control.paused && !state.control.stopped_tasks.is_empty()
                    };
                    if should_retry {
                        server.resume_stopped_turns();
                    }
                }
            });
        let weak = Arc::downgrade(&server);
        std::thread::spawn(move || {
            loop {
                std::thread::park_timeout(Duration::from_secs(60));
                let Some(server) = weak.upgrade() else { return };
                let _ = server.expire_connector_oauth_flows();
                let changed = {
                    let mut state = server.lock_state();
                    let count = state.memory.recently_deleted.len();
                    state.memory.expire_deleted(now_millis());
                    let expired_chats = state.expire_deleted_chats(now_millis());
                    let expired_actions = state.expire_human_action_rows();
                    if expired_chats
                        || expired_actions
                        || state.memory.recently_deleted.len() != count
                    {
                        state.bump();
                        true
                    } else {
                        false
                    }
                };
                if server.store.is_some() {
                    let (has_cleanup, snapshot) = {
                        let state = server.lock_state();
                        (!state.pending_everyone_cleanup.is_empty(), state.clone())
                    };
                    if !changed && !has_cleanup {
                        continue;
                    }
                    if changed {
                        crate::store::persist_optional(server.store.as_deref(), &snapshot);
                    }
                    server.retry_everyone_cleanup_unlocked();
                }
            }
        });
        let active = Arc::new(AtomicUsize::new(0));
        loop {
            let next = server.listener.incoming().next();
            let stream = match next {
                Some(Ok(stream)) => stream,
                Some(Err(error)) => return Err(error),
                None => break,
            };
            if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                active.fetch_sub(1, Ordering::SeqCst);
                if tls_required {
                    continue;
                }
                // Refusing here is honest: accepting the socket and queueing it
                // would only move the queue into the kernel and hold a thread.
                let peer = stream
                    .peer_addr()
                    .map(|address| address.ip().to_string())
                    .unwrap_or_default();
                tracing::info!(
                    "{}",
                    RequestLog {
                        peer: &peer,
                        method: "-",
                        path: "-",
                        status: 503,
                        auth: "none",
                        tls: false,
                        authorized: false,
                        head_bytes: 0,
                        content_length: 0,
                        user_agent: "-",
                        elapsed: Duration::ZERO,
                    }
                    .line()
                );
                let mut stream = stream;
                let _ = write_response(
                    &mut stream,
                    Response::json(
                        503,
                        json!({
                            "error": "busy",
                            "message": format!(
                                "this instance serves at most {MAX_CONNECTIONS} connections at once"
                            ),
                        }),
                    ),
                    false,
                );
                continue;
            }
            let guard = ConnectionGuard {
                active: Arc::clone(&active),
            };
            let server = Arc::clone(&server);
            std::thread::spawn(move || {
                let _guard = guard;
                let _ = server.serve_connection(stream, tls_required);
            });
        }
        Ok(())
    }

    fn serve_connection(&self, mut stream: TcpStream, tls_required: bool) -> std::io::Result<()> {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let peer = stream
            .peer_addr()
            .map(|address| address.ip().to_string())
            .unwrap_or_default();
        // Peek (without consuming) at the connection's first bytes: a TLS
        // ClientHello on this port gets a real handshake when a cert is
        // configured, a fatal alert otherwise.
        let mut first = [0u8; 3];
        let mut n = stream.peek(&mut first)?;
        for _ in 0..100 {
            if n >= 3 || n == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            n = stream.peek(&mut first)?;
        }
        if is_tls_handshake(&first[..n]) {
            let Some(tls) = self.tls.clone() else {
                tracing::info!(
                    "tls handshake on plain-http port peer={peer} — this host serves HTTP; \
                     use http:// not https://"
                );
                let _ = stream.write_all(&[0x15, 0x03, 0x01, 0x00, 0x02, 0x02, 0x28]);
                return Ok(());
            };
            let connection = match rustls::ServerConnection::new(Arc::clone(&tls.config)) {
                Ok(connection) => connection,
                Err(error) => {
                    tracing::warn!("TLS handshake setup failed for {peer}: {error}");
                    return Ok(());
                }
            };
            return self.serve_stream(
                IoBuf::new(rustls::StreamOwned::new(connection, stream)),
                &peer,
                true,
            );
        }
        if tls_required && !is_loopback_peer(&peer) {
            return Ok(());
        }
        self.serve_stream(IoBuf::new(stream), &peer, false)
    }

    /// One connection, plain or TLS, sharing routing and keep-alive.
    fn serve_stream<S: Read + Write + InteractiveTransport + Send + 'static>(
        &self,
        mut conn: IoBuf<S>,
        peer: &str,
        tls: bool,
    ) -> std::io::Result<()> {
        let mut served = 0usize;
        loop {
            let started = std::time::Instant::now();
            let head_bytes = read_head(&mut conn)?;
            if head_bytes.is_empty() {
                return Ok(());
            }
            served += 1;
            let head_text = String::from_utf8_lossy(&head_bytes).to_string();
            let head = parse_head(&head_text);
            if !self.host_allowlist.request_host_allowed(&head) {
                self.log_request(peer, head_bytes.len(), &head, 421, started, tls);
                return write_response(
                    &mut conn,
                    confidential_response(Response::error(421, "invalid_host")),
                    false,
                );
            }
            if !self.policy.requires_token() && !is_loopback_peer(peer) {
                self.log_request(peer, head_bytes.len(), &head, 403, started, tls);
                return write_response(
                    &mut conn,
                    confidential_response(Response::error(403, "loopback_only")),
                    false,
                );
            }
            if head.method == "POST"
                && head.path() == "/api/attachments"
                && !self.policy.authorize(&head)
            {
                self.log_request(peer, head_bytes.len(), &head, 401, started, tls);
                return write_response(
                    &mut conn,
                    confidential_response(Response::error(401, "unauthorized")),
                    false,
                );
            }
            let max_body = if head.method == "POST" && head.path() == "/api/attachments" {
                MAX_ATTACHMENT_BODY_BYTES
            } else if head.method == "POST" && head.path().starts_with("/api/trigger-events/") {
                crate::triggers::TRIGGER_EVENT_LIMIT
            } else {
                MAX_BODY_BYTES
            };
            let (body, raw_body) = match read_body(&mut conn, &head, max_body)? {
                BodyRead::Bytes(body) => {
                    let text = String::from_utf8_lossy(&body).to_string();
                    (text, body)
                }
                BodyRead::TooLarge => {
                    self.log_request(peer, head_bytes.len(), &head, 413, started, tls);
                    return write_response(
                        &mut conn,
                        confidential_response(Response::error(413, "body_too_large")),
                        false,
                    );
                }
            };
            if !tls && plaintext_secret_disallowed(&head, &body, peer) {
                self.log_request(peer, head_bytes.len(), &head, 403, started, tls);
                return write_response(
                    &mut conn,
                    confidential_response(Response::error(403, "secret_needs_https")),
                    false,
                );
            }
            if head.method == "GET" && head.path() == "/api/events" {
                let authorized = self.policy.authorize(&head);
                if !authorized {
                    self.log_request(peer, head_bytes.len(), &head, 401, started, tls);
                    return write_response(
                        &mut conn,
                        confidential_response(Response::error(401, "unauthorized")),
                        false,
                    );
                }
                self.log_request(peer, head_bytes.len(), &head, 200, started, tls);
                return self.stream_events(&head, &mut conn);
            }
            if head.method == "GET" && head.path() == "/api/terminal/ws" {
                match self.terminal_ws_upgrade(&head, tls) {
                    Ok((subscription, accept_key, binary)) => {
                        self.log_request(peer, head_bytes.len(), &head, 101, started, tls);
                        return self.stream_terminal_ws(conn, &accept_key, subscription, binary);
                    }
                    Err(response) => {
                        let status = response.status;
                        self.log_request(peer, head_bytes.len(), &head, status, started, tls);
                        return write_response(&mut conn, confidential_response(response), false);
                    }
                }
            }
            let response = if head.method == "GET" && head.path() == "/api/tls-proof" {
                self.tls_proof(&head, tls)
            } else {
                self.handle_request_from_bytes(&head, &body, Some(&raw_body), peer, tls)
            };
            let status = response.status;
            self.log_request(peer, head_bytes.len(), &head, status, started, tls);
            let keep_alive = wants_keep_alive(&head)
                && response.status < 400
                && served < MAX_REQUESTS_PER_CONNECTION;
            write_response(&mut conn, response, keep_alive)?;
            if !keep_alive {
                return Ok(());
            }
        }
    }

    fn terminal_ws_upgrade(
        &self,
        head: &RequestHead,
        tls: bool,
    ) -> Result<(TerminalSubscription, String, bool), Response> {
        if !self.policy.authorize(head) {
            return Err(Response::error(401, "unauthorized"));
        }
        if !self.browser_mutation_allowed(head, tls) {
            return Err(Response::error(403, "cross_origin_request"));
        }
        let connection_upgrade = head
            .header("connection")
            .map(|value| {
                value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
            })
            .unwrap_or(false);
        let websocket_upgrade = head
            .header("upgrade")
            .map(|value| value.trim().eq_ignore_ascii_case("websocket"))
            .unwrap_or(false);
        if !connection_upgrade || !websocket_upgrade {
            return Err(Response::error(400, "invalid_websocket_upgrade"));
        }
        if head.header("sec-websocket-version").map(str::trim) != Some("13") {
            return Err(Response::error(400, "unsupported_websocket_version")
                .with_header("Sec-WebSocket-Version", "13"));
        }
        let Some(accept_key) = head
            .header("sec-websocket-key")
            .and_then(websocket_accept_key)
        else {
            return Err(Response::error(400, "invalid_websocket_key"));
        };
        let terminal_id = head.query_param("terminalId");
        let cli_session_id = head.query_param("cliSessionId");
        if terminal_id.as_deref().is_some_and(str::is_empty)
            || cli_session_id.as_deref().is_some_and(str::is_empty)
        {
            return Err(Response::error(400, "invalid_terminal_selector"));
        }
        let subscription = self
            .terminals
            .subscribe(terminal_id.as_deref(), cli_session_id.as_deref())
            .map_err(terminal_error_response)?;
        let binary = matches!(
            head.query_param("binary").as_deref(),
            Some("1" | "true" | "yes")
        );
        Ok((subscription, accept_key, binary))
    }

    fn stream_terminal_ws<S>(
        &self,
        mut conn: IoBuf<S>,
        accept_key: &str,
        subscription: TerminalSubscription,
        binary: bool,
    ) -> std::io::Result<()>
    where
        S: Read + Write + InteractiveTransport + Send + 'static,
    {
        conn.inner.set_nodelay();
        conn.write_all(
            format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept_key}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\r\n"
            )
            .as_bytes(),
        )?;
        let mut hello = json!({
            "type":"hello",
            "terminal":subscription.terminal,
        });
        if !subscription.scrollback.is_empty() {
            hello["scrollbackBase64"] =
                json!(base64::engine::general_purpose::STANDARD.encode(&subscription.scrollback));
        }
        write_websocket_frame(&mut conn, 0x1, hello.to_string().as_bytes())?;
        if subscription.exited {
            write_terminal_exit_blocking(
                &mut conn,
                subscription.exit_code,
                subscription.terminal.updated_at,
            )?;
            return Ok(());
        }
        run_terminal_ws_event_loop(conn, subscription, binary, self.terminals.clone())
    }

    /// Unauthenticated proof that a client holding the token saw this
    /// certificate: HMAC-SHA256 keyed on the token over the leaf hash it
    /// observed and a caller-chosen nonce. TLS connections only.
    fn tls_proof(&self, head: &RequestHead, tls: bool) -> Response {
        if !tls {
            return Response::error(400, "tls_only");
        }
        let Some(identity) = &self.tls else {
            return Response::error(404, "not_found");
        };
        let Some(token) = self.policy.token() else {
            return Response::error(404, "not_found");
        };
        let nonce = head.query_param("nonce").unwrap_or_default();
        let valid_nonce = (32..=128).contains(&nonce.len())
            && nonce.chars().all(|character| character.is_ascii_hexdigit());
        if !valid_nonce {
            return Response::error(400, "bad_nonce");
        }
        let cert_sha256 = identity.leaf_sha256_hex();
        let proof = crate::tls::tls_proof(token, &nonce, &cert_sha256);
        Response::json(
            200,
            json!({
                "certSha256": cert_sha256,
                "proof": proof,
            }),
        )
    }

    /// One line per request, after its status is known.
    fn log_request(
        &self,
        peer: &str,
        head_bytes: usize,
        head: &RequestHead,
        status: u16,
        started: std::time::Instant,
        tls: bool,
    ) {
        let content_length = head
            .header("content-length")
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let path = request_log_path(head.path());
        tracing::info!(
            "{}",
            RequestLog {
                peer,
                method: &head.method,
                path,
                status,
                auth: auth_kind(head),
                tls,
                authorized: self.policy.authorize(head),
                head_bytes,
                content_length,
                user_agent: head.header("user-agent").unwrap_or("-"),
                elapsed: started.elapsed(),
            }
            .line()
        );
    }

    /// Server-sent events with bounded replay from the client's own cursor.
    fn stream_events(&self, head: &RequestHead, stream: &mut impl Write) -> std::io::Result<()> {
        let since = head
            .query_param("since")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or_else(|| self.events.sequence());
        stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\
              Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nX-Accel-Buffering: no\r\n\r\n",
        )?;
        stream.write_all(b": connected\n\n")?;
        stream.flush()?;
        let receiver = self.events.subscribe();
        let cursor = self.events.sequence();
        write!(
            stream,
            "event: hello\ndata: {}\n\n",
            json!({"cursor": cursor, "build": crate::build_info::document()})
        )?;
        stream.flush()?;
        let since = if since > cursor { 0 } else { since };
        for event in self.events.since(since) {
            write_event(stream, &event)?;
        }
        loop {
            match receiver.recv_timeout(STREAM_KEEPALIVE) {
                Ok(event) => write_event(stream, &event)?,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    stream.write_all(b": keepalive\n\n")?;
                    stream.flush()?;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        Ok(())
    }
}

/// One accepted connection, counted until its thread finishes.
struct ConnectionGuard {
    active: Arc<AtomicUsize>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether one request asked for the connection to stay open.
///
/// HTTP/1.1 keeps connections alive unless told otherwise; a client that sends
/// `Connection: close` gets exactly that.
fn wants_keep_alive(head: &RequestHead) -> bool {
    match head.header("connection") {
        Some(value) => value
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case("keep-alive")),
        None => true,
    }
}

/// Whether the caller already holds this exact representation.
fn etag_matches(head: &RequestHead, etag: &str) -> bool {
    head.header("if-none-match")
        .map(|value| {
            value.split(',').any(|candidate| {
                let candidate = candidate.trim();
                candidate == "*" || candidate == etag || candidate.strip_prefix("W/") == Some(etag)
            })
        })
        .unwrap_or(false)
}

struct HistoryPage<'a> {
    entries: Vec<&'a crate::TranscriptEntry>,
    has_more: bool,
    next_before: Option<String>,
    omitted: usize,
}

fn history_page<'a>(
    mut entries: Vec<&'a crate::TranscriptEntry>,
    head: &RequestHead,
    default_limit: Option<usize>,
) -> Result<HistoryPage<'a>, Response> {
    let before = head.query_param("before");
    let around = head.query_param("around");
    if before.is_some() && (around.is_some() || head.query_param("after").is_some()) {
        return Err(Response::error(400, "conflicting_cursors"));
    }
    let limit = match head.query_param("limit") {
        Some(raw) => raw
            .parse::<usize>()
            .map(|n| n.clamp(1, 1_000))
            .map_err(|_| Response::error(400, "invalid_limit"))?,
        None => default_limit.unwrap_or(if before.is_some() { 500 } else { usize::MAX }),
    };
    if let Some(id) = before {
        if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
            return Err(Response::error(400, "invalid_cursor"));
        }
        let index = entries
            .iter()
            .position(|e| e.id == id)
            .ok_or_else(|| Response::error(404, "unknown_cursor"))?;
        entries.truncate(index);
    }
    let start = if let Some(id) = &around {
        let index = entries
            .iter()
            .position(|e| e.id == *id)
            .ok_or_else(|| Response::error(404, "unknown_entry"))?;
        index
            .saturating_sub(limit / 2)
            .min(entries.len().saturating_sub(limit))
    } else {
        entries.len().saturating_sub(limit)
    };
    let entries: Vec<_> = entries.into_iter().skip(start).take(limit).collect();
    Ok(HistoryPage {
        has_more: start > 0,
        next_before: (start > 0).then(|| entries[0].id.clone()),
        omitted: if around.is_some() { 0 } else { start },
        entries,
    })
}

fn valid_conversation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

fn validate_desktop_input(value: &Value) -> Result<(), String> {
    crate::desktop::validate_desktop_input(value)
}

fn write_event(stream: &mut impl Write, event: &TurnEvent) -> std::io::Result<()> {
    let data = serde_json::to_string(&EventBus::encode(event)).unwrap_or_default();
    stream.write_all(
        format!(
            "id: {}\nevent: {}\ndata: {}\n\n",
            event.sequence, event.kind, data
        )
        .as_bytes(),
    )?;
    stream.flush()
}

fn write_response(
    stream: &mut impl Write,
    response: Response,
    keep_alive: bool,
) -> std::io::Result<()> {
    let desktop_stream = response.desktop_stream.clone();
    let result = (|| {
        let payload: &[u8] = match &response.raw_body {
            Some(bytes) => bytes.as_slice(),
            None => response.body.as_bytes(),
        };
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nConnection: {}\r\n",
            response.status,
            response.reason(),
            if keep_alive && desktop_stream.is_none() {
                "keep-alive"
            } else {
                "close"
            }
        );
        // A 304 carries no body, so it must not claim a length for one.
        if desktop_stream.is_some() {
            head.push_str("Transfer-Encoding: chunked\r\n");
        } else if response.status != 304 {
            head.push_str(&format!("Content-Length: {}\r\n", payload.len()));
        }
        for (name, value) in &response.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;
        if let Some(desktop) = &desktop_stream {
            let mut sequence = 0;
            while let Ok(Some(jpeg)) = desktop.next_stream_frame(&mut sequence) {
                let mut frame = format!(
                    "--glassframe\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nX-Frame-Seq: {}\r\n\r\n",
                    jpeg.len(), sequence
                )
                .into_bytes();
                frame.extend_from_slice(jpeg.as_slice());
                frame.extend_from_slice(b"\r\n");
                stream.write_all(format!("{:X}\r\n", frame.len()).as_bytes())?;
                stream.write_all(&frame)?;
                stream.write_all(b"\r\n")?;
                stream.flush()?;
            }
            stream.write_all(b"0\r\n\r\n")?;
        } else if response.status != 304 {
            stream.write_all(payload)?;
        }
        stream.flush()
    })();
    if let Some(desktop) = desktop_stream {
        desktop.release_stream();
    }
    result
}

/// A request body read from the wire, or the fact that it is larger than this
/// instance accepts.
enum BodyRead {
    Bytes(Vec<u8>),
    TooLarge,
}

/// Read one request body. A reverse proxy may forward an upload with
/// `Transfer-Encoding: chunked` even when the client sent a length, so both
/// framings are accepted; both are bounded by `max_bytes` before the body
/// is buffered.
fn read_body(
    reader: &mut impl BufRead,
    head: &RequestHead,
    max_bytes: usize,
) -> std::io::Result<BodyRead> {
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid body framing");
    let encoding = exactly_one_header(head, "transfer-encoding").map_err(|()| invalid())?;
    let length = exactly_one_header(head, "content-length").map_err(|()| invalid())?;
    if let Some(encoding) = encoding {
        if length.is_some() || !encoding.eq_ignore_ascii_case("chunked") {
            return Err(invalid());
        }
        return read_chunked_body(reader, max_bytes);
    }
    let content_length = length
        .map(|value| {
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(invalid());
            }
            value.parse::<usize>().map_err(|_| invalid())
        })
        .transpose()?
        .unwrap_or(0);
    if content_length > max_bytes {
        return Ok(BodyRead::TooLarge);
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok(BodyRead::Bytes(body))
}

fn read_chunked_body(reader: &mut impl BufRead, max_bytes: usize) -> std::io::Result<BodyRead> {
    let mut body = Vec::new();
    loop {
        let line = read_chunk_line(reader, MAX_HEAD_BYTES)?;
        let size_text = line.split(';').next().unwrap_or_default();
        if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "a chunk size is hexadecimal",
            ));
        }
        let size = usize::from_str_radix(size_text, 16).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "a chunk size is hexadecimal",
            )
        })?;
        if size == 0 {
            // Trailer fields carry nothing here, but they still end at a blank
            // line and must be consumed before the next request on this socket.
            let mut remaining = MAX_HEAD_BYTES;
            loop {
                let trailer = read_chunk_line(reader, remaining)?;
                if trailer.is_empty() {
                    break;
                }
                remaining -= trailer.len() + 2;
            }
            return Ok(BodyRead::Bytes(body));
        }
        if size > max_bytes - body.len() {
            return Ok(BodyRead::TooLarge);
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..])?;
        let mut terminator = [0u8; 2];
        reader.read_exact(&mut terminator)?;
        if &terminator != b"\r\n" {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "a chunk ends with CRLF",
            ));
        }
    }
}

fn read_chunk_line(reader: &mut impl BufRead, limit: usize) -> std::io::Result<String> {
    let mut line = String::new();
    reader.take(limit as u64).read_line(&mut line)?;
    if !line.ends_with("\r\n") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid or oversized chunk metadata",
        ));
    }
    line.truncate(line.len() - 2);
    Ok(line)
}

/// One connection's buffered reader plus writer, so plain TCP and
/// `rustls::StreamOwned` share the routing loop without a `try_clone`.
struct IoBuf<S> {
    inner: S,
    buf: Vec<u8>,
    pos: usize,
}

impl<S: Read> IoBuf<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl<S: Read> Read for IoBuf<S> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl<S: Read> BufRead for IoBuf<S> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.pos >= self.buf.len() {
            self.buf.clear();
            self.buf.resize(8192, 0);
            let read = match self.inner.read(&mut self.buf) {
                Ok(read) => read,
                Err(error) => {
                    self.buf.clear();
                    self.pos = 0;
                    return Err(error);
                }
            };
            self.buf.truncate(read);
            self.pos = 0;
        }
        Ok(&self.buf[self.pos..])
    }

    fn consume(&mut self, amount: usize) {
        self.pos = (self.pos + amount).min(self.buf.len());
    }
}

impl<S: Write> Write for IoBuf<S> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.inner.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

trait InteractiveTransport {
    fn set_nodelay(&mut self);
    fn set_nonblocking(&mut self);
    fn interactive_fd(&self) -> Option<i32>;
    fn transport_wants_write(&self) -> bool {
        false
    }
}

impl InteractiveTransport for TcpStream {
    fn set_nodelay(&mut self) {
        let _ = TcpStream::set_nodelay(self, true);
    }

    fn set_nonblocking(&mut self) {
        let _ = TcpStream::set_nonblocking(self, true);
    }

    fn interactive_fd(&self) -> Option<i32> {
        #[cfg(unix)]
        {
            Some(self.as_raw_fd())
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

impl InteractiveTransport for rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
    fn set_nodelay(&mut self) {
        let _ = TcpStream::set_nodelay(&self.sock, true);
    }

    fn set_nonblocking(&mut self) {
        let _ = TcpStream::set_nonblocking(&self.sock, true);
    }

    fn interactive_fd(&self) -> Option<i32> {
        #[cfg(unix)]
        {
            Some(self.sock.as_raw_fd())
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    fn transport_wants_write(&self) -> bool {
        self.conn.wants_write()
    }
}

const TERMINAL_WS_OUTPUT_COALESCE_BYTES: usize = 32 * 1024;
const TERMINAL_WS_READ_CHUNK_BYTES: usize = 16 * 1024;
const TERMINAL_WS_READ_BUDGET_BYTES: usize = 256 * 1024;
const TERMINAL_WS_PING_INTERVAL: Duration = Duration::from_secs(25);
const TERMINAL_WS_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

struct PendingSocketWrite {
    bytes: Vec<u8>,
    offset: usize,
}

impl PendingSocketWrite {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, offset: 0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalSocketReadOutcome {
    Open,
    Eof,
    Close,
}

fn write_terminal_exit_blocking<W: Write>(
    stream: &mut W,
    code: Option<u32>,
    at: u64,
) -> std::io::Result<()> {
    let payload = json!({"type":"exit","code":code,"at":at});
    write_websocket_frame(stream, 0x1, payload.to_string().as_bytes())?;
    write_websocket_frame(stream, 0x8, &websocket_close_payload(1000))
}

fn enqueue_socket_frame(outgoing: &mut VecDeque<PendingSocketWrite>, opcode: u8, payload: &[u8]) {
    outgoing.push_back(PendingSocketWrite::new(websocket_frame_bytes(
        opcode, payload,
    )));
}

fn enqueue_socket_json(outgoing: &mut VecDeque<PendingSocketWrite>, value: Value) {
    enqueue_socket_frame(outgoing, 0x1, value.to_string().as_bytes());
}

fn enqueue_terminal_ws_error(outgoing: &mut VecDeque<PendingSocketWrite>, message: &str) {
    enqueue_socket_json(outgoing, json!({"type":"error","message":message}));
}

fn enqueue_terminal_ws_close(outgoing: &mut VecDeque<PendingSocketWrite>, code: u16) {
    enqueue_socket_frame(outgoing, 0x8, &websocket_close_payload(code));
}

fn flush_socket_writes<S>(
    conn: &mut IoBuf<S>,
    outgoing: &mut VecDeque<PendingSocketWrite>,
) -> std::io::Result<()>
where
    S: Read + Write + InteractiveTransport,
{
    while let Some(front) = outgoing.front_mut() {
        if front.offset >= front.bytes.len() {
            outgoing.pop_front();
            continue;
        }
        let completed = {
            let end = front.bytes.len();
            match conn.write(&front.bytes[front.offset..end]) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "terminal websocket write made no progress",
                    ));
                }
                Ok(written) => {
                    front.offset = front.offset.saturating_add(written);
                    front.offset >= end
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => false,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        };
        if completed {
            outgoing.pop_front();
        }
    }
    match conn.flush() {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn flush_coalesced_output(
    outgoing: &mut VecDeque<PendingSocketWrite>,
    first_sequence: &mut Option<u64>,
    bytes: &mut Vec<u8>,
    binary: bool,
) {
    if bytes.is_empty() {
        return;
    }
    let bytes = std::mem::take(bytes);
    if binary {
        enqueue_socket_frame(outgoing, 0x2, &bytes);
    } else {
        let payload = json!({
            "type":"output",
            "seq":first_sequence.unwrap_or(0),
            "dataBase64":base64::engine::general_purpose::STANDARD.encode(bytes),
        });
        enqueue_socket_json(outgoing, payload);
    }
    *first_sequence = None;
}

fn push_coalesced_output(
    outgoing: &mut VecDeque<PendingSocketWrite>,
    first_sequence: &mut Option<u64>,
    pending: &mut Vec<u8>,
    sequence: u64,
    bytes: Vec<u8>,
    binary: bool,
) {
    if bytes.is_empty() {
        return;
    }
    if !pending.is_empty() && pending.len() + bytes.len() > TERMINAL_WS_OUTPUT_COALESCE_BYTES {
        flush_coalesced_output(outgoing, first_sequence, pending, binary);
    }
    if first_sequence.is_none() {
        *first_sequence = Some(sequence);
    }
    pending.extend_from_slice(&bytes);
    if pending.len() >= TERMINAL_WS_OUTPUT_COALESCE_BYTES {
        flush_coalesced_output(outgoing, first_sequence, pending, binary);
    }
}

/// Drain every terminal event that is already available. There is no added
/// output delay: a single echo is framed immediately, while bursts that the
/// PTY reader already queued collapse into bounded 32 KiB websocket frames.
fn drain_terminal_events(
    receiver: &mpsc::Receiver<TerminalStreamEvent>,
    outgoing: &mut VecDeque<PendingSocketWrite>,
    binary: bool,
) -> bool {
    let mut first_sequence = None;
    let mut pending = Vec::new();
    let mut closing = false;
    loop {
        match receiver.try_recv() {
            Ok(TerminalStreamEvent::Output { seq, bytes }) => {
                push_coalesced_output(
                    outgoing,
                    &mut first_sequence,
                    &mut pending,
                    seq,
                    bytes,
                    binary,
                );
            }
            Ok(TerminalStreamEvent::Exit { code, at }) => {
                flush_coalesced_output(outgoing, &mut first_sequence, &mut pending, binary);
                enqueue_socket_json(outgoing, json!({"type":"exit","code":code,"at":at}));
                enqueue_terminal_ws_close(outgoing, 1000);
                closing = true;
                break;
            }
            Ok(TerminalStreamEvent::Heartbeat) => {}
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => {
                flush_coalesced_output(outgoing, &mut first_sequence, &mut pending, binary);
                enqueue_terminal_ws_close(outgoing, 1000);
                closing = true;
                break;
            }
        }
    }
    flush_coalesced_output(outgoing, &mut first_sequence, &mut pending, binary);
    closing
}

fn terminal_ws_protocol_failure(
    outgoing: &mut VecDeque<PendingSocketWrite>,
    message: &'static str,
) -> TerminalSocketReadOutcome {
    enqueue_terminal_ws_error(outgoing, message);
    enqueue_terminal_ws_close(outgoing, 1003);
    TerminalSocketReadOutcome::Close
}

fn process_terminal_ws_message(
    opcode: u8,
    payload: &[u8],
    binary: bool,
    manager: &TerminalManager,
    terminal_id: &str,
    outgoing: &mut VecDeque<PendingSocketWrite>,
) -> Result<(), &'static str> {
    if opcode == 0x2 {
        if !binary {
            return Err("binary terminal input was not negotiated");
        }
        if let Err(error) = manager.write_input(terminal_id, payload) {
            enqueue_terminal_ws_error(outgoing, error.message());
        }
        return Ok(());
    }
    if opcode != 0x1 {
        return Err("unsupported terminal websocket message");
    }
    match parse_terminal_client_message(payload)? {
        TerminalClientMessage::Input(bytes) => {
            if let Err(error) = manager.write_input(terminal_id, &bytes) {
                enqueue_terminal_ws_error(outgoing, error.message());
            }
        }
        TerminalClientMessage::Resize { cols, rows } => {
            if let Err(error) = manager.resize(terminal_id, cols, rows) {
                enqueue_terminal_ws_error(outgoing, error.message());
            }
        }
        TerminalClientMessage::Ping { at } => {
            enqueue_socket_json(outgoing, json!({"type":"pong","at":at}));
        }
    }
    Ok(())
}

fn drain_terminal_socket_input<S>(
    conn: &mut IoBuf<S>,
    codec: &mut WebSocketCodec,
    assembler: &mut WebSocketMessageAssembler,
    manager: &TerminalManager,
    terminal_id: &str,
    outgoing: &mut VecDeque<PendingSocketWrite>,
    binary: bool,
) -> std::io::Result<TerminalSocketReadOutcome>
where
    S: Read + Write + InteractiveTransport,
{
    let mut total_read = 0usize;
    let mut bytes = [0u8; TERMINAL_WS_READ_CHUNK_BYTES];
    loop {
        match conn.read(&mut bytes) {
            Ok(0) => return Ok(TerminalSocketReadOutcome::Eof),
            Ok(read) => {
                total_read = total_read.saturating_add(read);
                let frames = match codec.push(&bytes[..read]) {
                    Ok(frames) => frames,
                    Err(message) => return Ok(terminal_ws_protocol_failure(outgoing, message)),
                };
                for frame in frames {
                    match frame.opcode {
                        0x8 => {
                            enqueue_terminal_ws_close(outgoing, 1000);
                            return Ok(TerminalSocketReadOutcome::Close);
                        }
                        0x9 => {
                            enqueue_socket_frame(outgoing, 0xa, &frame.payload);
                        }
                        0xa => {}
                        0x0..=0x2 => {
                            let message = match assembler.push(frame) {
                                Ok(message) => message,
                                Err(message) => {
                                    return Ok(terminal_ws_protocol_failure(outgoing, message));
                                }
                            };
                            if let Some((opcode, payload)) = message
                                && let Err(message) = process_terminal_ws_message(
                                    opcode,
                                    &payload,
                                    binary,
                                    manager,
                                    terminal_id,
                                    outgoing,
                                )
                            {
                                return Ok(terminal_ws_protocol_failure(outgoing, message));
                            }
                        }
                        _ => {
                            return Ok(terminal_ws_protocol_failure(
                                outgoing,
                                "unsupported websocket opcode",
                            ));
                        }
                    }
                }
                if total_read >= TERMINAL_WS_READ_BUDGET_BYTES {
                    return Ok(TerminalSocketReadOutcome::Open);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                return Ok(TerminalSocketReadOutcome::Open);
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
fn drain_terminal_wake(wake_reader: &std::os::unix::net::UnixStream) {
    let mut reader = wake_reader;
    let mut bytes = [0u8; 256];
    loop {
        match reader.read(&mut bytes) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

fn terminal_ws_wait_timeout(
    closing: bool,
    close_started: Option<Instant>,
    last_ping: Instant,
) -> Duration {
    if closing {
        let Some(started) = close_started else {
            return Duration::ZERO;
        };
        return TERMINAL_WS_CLOSE_TIMEOUT.saturating_sub(started.elapsed());
    }
    TERMINAL_WS_PING_INTERVAL.saturating_sub(last_ping.elapsed())
}

#[cfg(unix)]
fn wait_terminal_ws_io(
    socket_fd: Option<i32>,
    wake_fd: Option<i32>,
    write_interest: bool,
    timeout: Duration,
) -> std::io::Result<()> {
    let mut fds = Vec::with_capacity(2);
    if let Some(socket_fd) = socket_fd {
        let mut events = libc::POLLIN;
        if write_interest {
            events |= libc::POLLOUT;
        }
        fds.push(libc::pollfd {
            fd: socket_fd,
            events,
            revents: 0,
        });
    }
    if let Some(wake_fd) = wake_fd {
        fds.push(libc::pollfd {
            fd: wake_fd,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    if fds.is_empty() {
        std::thread::sleep(timeout.min(Duration::from_millis(1)));
        return Ok(());
    }
    let timeout_millis = i32::try_from(timeout.as_millis().min(i32::MAX as u128)).unwrap_or(0);
    loop {
        let result =
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_millis) };
        if result >= 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(not(unix))]
fn wait_terminal_ws_io(
    _socket_fd: Option<i32>,
    _wake_fd: Option<i32>,
    _write_interest: bool,
    timeout: Duration,
) -> std::io::Result<()> {
    std::thread::sleep(timeout.min(Duration::from_millis(1)));
    Ok(())
}

/// One non-blocking owner for both directions of the websocket. Terminal
/// output wakes the loop through the subscription wakeup socket, client input
/// wakes it through the network socket, and TLS/plain writes share one bounded
/// plaintext queue. No reader/writer mutex or timed polling loop sits between
/// keystrokes and the PTY.
fn run_terminal_ws_event_loop<S>(
    mut conn: IoBuf<S>,
    subscription: TerminalSubscription,
    binary: bool,
    manager: TerminalManager,
) -> std::io::Result<()>
where
    S: Read + Write + InteractiveTransport,
{
    conn.inner.set_nonblocking();
    let socket_fd = conn.inner.interactive_fd();
    let terminal_id = subscription.terminal.id.clone();
    let receiver = subscription.receiver;
    #[cfg(unix)]
    let wake_reader = subscription.wake_reader;
    #[cfg(unix)]
    let wake_fd = Some(wake_reader.as_raw_fd());
    #[cfg(not(unix))]
    let wake_fd = None;

    let mut outgoing = VecDeque::new();
    let mut codec = WebSocketCodec::default();
    let mut assembler = WebSocketMessageAssembler::default();
    let mut closing = false;
    let mut close_started: Option<Instant> = None;
    let mut last_ping = Instant::now();

    loop {
        #[cfg(unix)]
        drain_terminal_wake(&wake_reader);

        if !closing && drain_terminal_events(&receiver, &mut outgoing, binary) {
            closing = true;
            close_started = Some(Instant::now());
        }

        match drain_terminal_socket_input(
            &mut conn,
            &mut codec,
            &mut assembler,
            &manager,
            &terminal_id,
            &mut outgoing,
            binary,
        )? {
            TerminalSocketReadOutcome::Open => {}
            TerminalSocketReadOutcome::Eof => return Ok(()),
            TerminalSocketReadOutcome::Close => {
                closing = true;
                close_started.get_or_insert_with(Instant::now);
            }
        }

        if !closing && last_ping.elapsed() >= TERMINAL_WS_PING_INTERVAL {
            enqueue_socket_frame(&mut outgoing, 0x9, &[]);
            last_ping = Instant::now();
        }

        flush_socket_writes(&mut conn, &mut outgoing)?;
        if closing {
            let close_elapsed =
                close_started.is_some_and(|started| started.elapsed() >= TERMINAL_WS_CLOSE_TIMEOUT);
            if close_elapsed || (outgoing.is_empty() && !conn.inner.transport_wants_write()) {
                return Ok(());
            }
        }

        let write_interest = !outgoing.is_empty() || conn.inner.transport_wants_write();
        let timeout = terminal_ws_wait_timeout(closing, close_started, last_ping);
        wait_terminal_ws_io(socket_fd, wake_fd, write_interest, timeout)?;
    }
}

/// A TLS handshake record: content type 0x16, version 0x03 0x00..0x04.
/// Add a plain-language `text` line to a command's structured result.
fn with_text(response: Response, text: fn(&Value) -> String) -> Response {
    match serde_json::from_str::<Value>(&response.body) {
        Ok(mut value) if response.status == 200 => {
            value["text"] = json!(text(&value));
            Response::json(200, value)
        }
        _ => response,
    }
}

fn stats_text(stats: &Value) -> String {
    let n = |key: &str| stats[key].as_u64().unwrap_or(0);
    let count = |key: &str, one: &str, many: &str| {
        let value = n(key);
        format!("{value} {}", if value == 1 { one } else { many })
    };
    let mut text = format!(
        "{}, {}, {}\n{} input and {} output tokens ({} read from cache)",
        count("turns", "turn", "turns"),
        count("messages", "message", "messages"),
        count("toolCalls", "tool call", "tool calls"),
        n("inputTokens"),
        n("outputTokens"),
        n("cacheReadTokens"),
    );
    if let Some(model) = stats["model"].as_str().filter(|m| !m.is_empty()) {
        text.push_str(&format!("\nModel: {model}"));
        if let Some(window) = stats["contextWindow"].as_u64() {
            text.push_str(&format!(", {window}-token context"));
        }
    }
    text
}

fn models_text(models: &Value) -> String {
    let active = models["activeModel"].as_str().unwrap_or_default();
    let others: Vec<&str> = models["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["id"].as_str())
        .filter(|id| *id != active)
        .collect();
    let mut text = if active.is_empty() {
        "No model is set.".to_string()
    } else {
        format!("Using {active}.")
    };
    if !others.is_empty() {
        let shown = others
            .iter()
            .take(8)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        text.push_str(&format!("\nAlso available: {shown}"));
        if others.len() > 8 {
            text.push_str(&format!(" and {} more", others.len() - 8));
        }
    }
    text
}

fn session_cookie(token: &str, max_age: u32, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    )
}

/// A payload restricted to TLS. Owner authentication keeps its existing HTTP compatibility.
fn plaintext_secret_disallowed(head: &RequestHead, body: &str, peer: &str) -> bool {
    carries_secret(head, body)
        || (!is_loopback_peer(peer)
            && (auth_kind(head) != "none"
                || (head.method == "POST" && head.path() == "/api/login")))
}

fn carries_secret(head: &RequestHead, body: &str) -> bool {
    if head.method != "POST" {
        return false;
    }
    let path = head.path();
    // Credential writes carry the secret value itself, exactly like a secret
    // human-input answer: over plaintext HTTP either one is a network leak.
    let credential_write = path == "/api/credentials"
        || path
            .strip_prefix("/api/credentials/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(_, action)| action == "update" || action == "rotate");
    if credential_write {
        return serde_json::from_str::<Value>(body)
            .is_ok_and(|parsed| parsed["secret"].is_string());
    }
    path == "/api/human-input"
        && serde_json::from_str::<Value>(body).is_ok_and(|parsed| {
            parsed["secret"].is_string()
                || parsed["answers"].is_array()
                    && parsed["ticket"]
                        .as_str()
                        .is_some_and(crate::human::ticket_has_secret_answers)
        })
}

fn is_tls_handshake(buf: &[u8]) -> bool {
    buf.len() >= 3 && buf[0] == 0x16 && buf[1] == 0x03 && buf[2] <= 0x04
}

/// Log fields may come from bytes that were not HTTP at all (e.g. a TLS
/// ClientHello); binary fields collapse to `<binary>` instead of raw bytes.
fn printable(field: &str) -> &str {
    if field.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
        field
    } else {
        "<binary>"
    }
}

fn read_head(reader: &mut impl BufRead) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let read = reader.read(&mut byte)?;
        if read == 0 {
            break;
        }
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
        if head.len() > MAX_HEAD_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request head exceeds the accepted limit",
            ));
        }
    }
    Ok(head)
}

fn parse_head(head_text: &str) -> RequestHead {
    let mut lines = head_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.splitn(3, ' ');
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut head = RequestHead::new(&method, &target);
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            head.headers
                .push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    head
}

/// Approvals still waiting for an explicit decision, for product surfaces that
/// read state before the next poll.
pub fn pending_approvals(approvals: &ApprovalInbox) -> Vec<PendingApproval> {
    approvals.pending()
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_server(desktop: Option<Arc<crate::desktop::DesktopProxy>>) -> MarbleServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (steer_tx, _steer_rx) = mpsc::channel();
        MarbleServer::new(MarbleServerParts {
            listener,
            state: Arc::new(Mutex::new(ProductState::default())),
            store: None,
            approvals: ApprovalInbox::default(),
            events: EventBus::default(),
            turn_tx: crate::worker::TurnSender::detached(),
            steer_tx,
            policy: AccessPolicy::new(None),
            cancels: crate::worker::CancelRegistry::default(),
        })
        .with_desktop(desktop)
    }

    fn test_server_with_store_and_policy(
        data_dir: &std::path::Path,
        token: Option<&str>,
    ) -> MarbleServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (steer_tx, _steer_rx) = mpsc::channel();
        MarbleServer::new(MarbleServerParts {
            listener,
            state: Arc::new(Mutex::new(ProductState::default())),
            store: Some(Arc::new(StateStore::in_data_dir(data_dir))),
            approvals: ApprovalInbox::default(),
            events: EventBus::default(),
            turn_tx: crate::worker::TurnSender::detached(),
            steer_tx,
            policy: AccessPolicy::new(token.map(str::to_owned)),
            cancels: crate::worker::CancelRegistry::default(),
        })
    }

    fn test_server_with_live_turns() -> (MarbleServer, crate::worker::TurnInbox) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (steer_tx, _steer_rx) = mpsc::channel();
        let (turn_tx, inbox) = crate::worker::TurnInbox::channel();
        (
            MarbleServer::new(MarbleServerParts {
                listener,
                state: Arc::new(Mutex::new(ProductState::default())),
                store: None,
                approvals: ApprovalInbox::default(),
                events: EventBus::default(),
                turn_tx,
                steer_tx,
                policy: AccessPolicy::new(None),
                cancels: crate::worker::CancelRegistry::default(),
            }),
            inbox,
        )
    }

    #[test]
    fn owner_corrections_apply_immediately_and_can_be_undone() {
        let (server, _inbox) = test_server_with_live_turns();
        let (status, body) = server.handle(
            "POST",
            "/api/turns",
            r#"{"text":"stop using tmux","clientMessageId":"correction-1"}"#,
        );
        assert_eq!(status, 202, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["correction"]["kind"], "behaviorRule");
        assert_eq!(body["correction"]["status"], "active");
        assert_eq!(body["correction"]["quote"], "stop using tmux");
        let memory_id = body["correction"]["memoryId"].as_str().unwrap().to_owned();
        assert_eq!(
            body["correction"]["undoRoute"],
            json!(format!("/api/memory/{memory_id}/undo"))
        );
        let state = server.lock_state();
        let fact = state
            .memory
            .facts
            .iter()
            .find(|fact| fact.id == memory_id)
            .expect("the correction is active memory before the turn runs");
        assert_eq!(fact.text, "stop using tmux");
        assert_eq!(fact.kind, "behaviorRule");
        assert!(fact.explicit);
        assert_eq!(fact.owner, "marble");
        assert_eq!(fact.metadata["source"], "ownerStated");
        assert_eq!(fact.metadata["provenance"][0]["quote"], "stop using tmux");
        let instructions = state
            .memory
            .turn_instructions("marble", None, false, "continue");
        assert!(instructions.contains("stop using tmux"));
        drop(state);

        let (status, body) = server.handle("POST", &format!("/api/memory/{memory_id}/undo"), "");
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["correction"]["status"], "undone");
        let state = server.lock_state();
        assert!(!state.memory.facts.iter().any(|fact| fact.id == memory_id));
    }

    #[test]
    fn failed_owner_messages_roll_back_their_correction_capture() {
        let (server, _inbox) = test_server_with_live_turns();
        let (status, _) = server.handle(
            "POST",
            "/api/turns",
            r#"{"text":"stop using tmux","marbleId":"missing","clientMessageId":"correction-2"}"#,
        );
        assert!(status >= 400);
        let state = server.lock_state();
        assert!(state.memory.facts.is_empty());
    }

    #[test]
    fn undo_rejects_memory_that_is_not_an_owner_correction() {
        let server = test_server(None);
        let (status, body) = server.handle(
            "POST",
            "/api/memory",
            r#"{"text":"use rg","kind":"behaviorRule"}"#,
        );
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        let id = body["remembered"]["id"].as_str().unwrap().to_owned();
        let (status, _) = server.handle("POST", &format!("/api/memory/{id}/undo"), "");
        assert_eq!(status, 400);
    }

    #[test]
    fn council_trigger_is_explicit_and_bounded() {
        assert!(MarbleServer::council_trigger("@council should we ship?"));
        assert!(MarbleServer::council_trigger("debate this migration plan"));
        assert!(!MarbleServer::council_trigger("please debate this later"));
        assert!(!MarbleServer::council_trigger("council notes"));
    }

    #[test]
    fn round_messages_default_to_steering_and_honor_explicit_independent_intent() {
        assert!(!MarbleServer::round_message_is_independent(
            &json!({"text":"use the other file"})
        ));
        assert!(MarbleServer::round_message_is_independent(
            &json!({"text":"new task", "independent":true})
        ));
        assert!(MarbleServer::round_message_is_independent(
            &json!({"text":"new task", "intent":"new"})
        ));
        assert!(!MarbleServer::round_message_is_independent(
            &json!({"text":"correct this", "intent":"steer"})
        ));
    }

    fn insert_learning_rule(
        server: &MarbleServer,
        kind: &str,
        scope: &str,
        text: &str,
        status: &str,
    ) -> crate::learning::LearnedRule {
        let mut state = server.lock_state();
        state
            .learning
            .add_rule(crate::learning::NewRule {
                kind: kind.into(),
                scope: scope.into(),
                text: text.into(),
                provenance: vec![crate::learning::RuleProvenance {
                    conversation_id: "chat".into(),
                    entry_id: "entry".into(),
                    quote: text.into(),
                    at: 1,
                }],
                source: if status == "active" {
                    "ownerStated".into()
                } else {
                    "inferredFromCorrection".into()
                },
                confidence: 0.7,
                status: status.into(),
            })
            .unwrap()
    }

    #[test]
    fn learning_rules_route_filters_status_and_scope() {
        let server = test_server(None);
        let active = insert_learning_rule(
            &server,
            "behaviorRule",
            "team",
            "Keep answers short",
            "active",
        );
        insert_learning_rule(
            &server,
            "preference",
            "owner",
            "Use concise answers",
            "proposed",
        );

        let (status, body) =
            server.handle("GET", "/api/learning/rules?status=active&scope=team", "");
        assert_eq!(status, 200, "{body}");
        let document: Value = serde_json::from_str(&body).unwrap();
        let rules = document["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["id"], active.id);
        assert_eq!(rules[0]["provenance"][0]["quote"], "Keep answers short");

        let (status, _) = server.handle("GET", "/api/learning/rules?status=bogus", "");
        assert_eq!(status, 400);
        let (status, _) = server.handle("GET", "/api/learning/rules?scope=bogus", "");
        assert_eq!(status, 400);
    }

    #[test]
    fn learning_rule_status_and_undo_are_owner_routes() {
        let server = test_server(None);
        let rule = insert_learning_rule(
            &server,
            "behaviorRule",
            "team",
            "Do not ask unnecessary questions",
            "proposed",
        );
        let path = format!("/api/learning/rules/{}/status", rule.id);
        let (status, body) = server.handle("POST", &path, r#"{"status":"active"}"#);
        assert_eq!(status, 200, "{body}");
        let updated: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(updated["id"], rule.id);
        assert_eq!(updated["status"], "active");
        assert!(updated["lastConfirmedAt"].as_u64().unwrap() > 0);

        let path = format!("/api/learning/rules/{}/undo", rule.id);
        let (status, body) = server.handle("POST", &path, "");
        assert_eq!(status, 200, "{body}");
        let undone: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(undone["status"], "retired");
        assert_eq!(server.lock_state().learning.rules[0].status, "retired");

        let path = format!("/api/learning/rules/{}/status", rule.id);
        let (status, _) = server.handle("POST", &path, r#"{"status":"bogus"}"#);
        assert_eq!(status, 400);
        let (status, _) = server.handle("POST", &path, r#"{"status":"proposed"}"#);
        assert_eq!(status, 400);
        let (status, _) = server.handle("POST", "/api/learning/rules/missing/undo", "");
        assert_eq!(status, 404);
    }

    #[test]
    fn learning_outcomes_route_returns_newest_bounded_outcomes() {
        let server = test_server(None);
        {
            let mut state = server.lock_state();
            for (id, status) in [("task-one", "completed"), ("task-two", "failed")] {
                state.upsert_task(crate::state::TaskRecord {
                    marble_id: String::new(),
                    id: id.into(),
                    conversation_id: "chat".into(),
                    status: status.into(),
                    owner: "agent".into(),
                    prompt: "secret prompt text".into(),
                    at: 1,
                    routine_id: String::new(),
                });
            }
        }

        let (status, body) = server.handle("GET", "/api/learning/outcomes?limit=1", "");
        assert_eq!(status, 200, "{body}");
        let document: Value = serde_json::from_str(&body).unwrap();
        let outcomes = document["outcomes"].as_array().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0]["taskId"], "task-two");
        assert_eq!(outcomes[0]["result"], "failed");
        assert!(outcomes[0]["signals"]["durationMs"].as_u64().unwrap() > 0);
        assert!(!body.contains("secret prompt text"));

        let (status, body) = server.handle("GET", "/api/learning/outcomes", "");
        assert_eq!(status, 200, "{body}");
        let document: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(document["outcomes"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn clearing_tool_tips_retires_their_unified_rules() {
        let server = test_server(None);
        {
            let mut state = server.lock_state();
            assert!(state.add_tool_tip("ada", "bash", "attach output in chat", 1));
            assert_eq!(state.learning.rules.len(), 1);
        }
        let (status, body) = server.handle("POST", "/api/prism/marbles/ada/tips/clear", "");
        assert_eq!(status, 200, "{body}");
        let state = server.lock_state();
        assert!(!state.tool_tips.contains_key("ada"));
        assert_eq!(state.learning.rules[0].status, "retired");
    }

    #[test]
    fn settings_report_owner_machine_execution_posture() {
        let server = test_server(None);
        let settings = server.settings_document();
        assert_eq!(settings["execution"]["mode"], "ownerMachine");
        assert_eq!(settings["execution"]["sandbox"], "off");
        assert_eq!(settings["execution"]["home"], "real");
        assert_eq!(settings["execution"]["env"], "real");
        assert_eq!(settings["execution"]["confinementOptIn"], false);
    }

    #[test]
    fn host_context_route_returns_the_machine_document() {
        let server = test_server(None).with_core_binary(std::path::PathBuf::from("/bin/sh"));
        let (status, body) = server.handle("GET", "/api/host/context", "");
        assert_eq!(status, 200, "{body}");
        let document: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(document["capabilities"]["bash"], true);
        assert_eq!(document["capabilities"]["connectors"], true);
        assert!(document["build"]["commit"].as_str().is_some());
    }

    #[test]
    fn host_context_reports_the_running_host_capabilities() {
        let server = test_server(None).with_core_binary(std::path::PathBuf::from("/bin/sh"));
        let document = server.host_context_document();
        assert_eq!(document["capabilities"]["bash"], true);
        assert_eq!(document["capabilities"]["browser"], false);
        assert_eq!(document["capabilities"]["desktop"], false);
        assert_eq!(document["capabilities"]["webrtc"], false);
        assert_eq!(document["capabilities"]["connectors"], true);
        assert_eq!(document["limits"]["maxParallelEngines"], 4);
        assert!(document["build"]["version"].as_str().is_some());
        let tools = document["tools"].as_array().unwrap();
        assert!(tools.iter().any(|tool| tool == "glass.task.list"));
        assert!(!tools.iter().any(|tool| {
            tool.as_str()
                .is_some_and(|name| crate::desktop::DESKTOP_TOOLS.contains(&name))
        }));
    }

    fn everyone_action_surface_fixture() -> ProductState {
        let mut state = ProductState::default();
        state.threads.push(crate::threads::Thread {
            id: "thread-1".into(),
            conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
            ..Default::default()
        });
        state
            .task_threads
            .insert("task-1".into(), "thread-1".into());
        state.tasks.push(crate::state::TaskRecord {
            id: "task-1".into(),
            conversation_id: "everyone-session-thread-1__lead".into(),
            marble_id: "lead".into(),
            ..Default::default()
        });
        state
    }

    #[test]
    fn state_normalizes_everyone_approvals_to_the_visible_chat() {
        let snapshot = everyone_action_surface_fixture();
        let approval = PendingApproval {
            request_id: "request-1".into(),
            call_id: "call-1".into(),
            tool: "glass.workspace.list".into(),
            arguments: Value::Null,
            conflict: None,
            conversation_id: Some("everyone-session-thread-1__lead".into()),
            task_id: Some("task-1".into()),
            thread_id: None,
            agent_id: None,
            agent_name: None,
            engine_conversation_id: None,
            category: None,
            detail: None,
            notification_detail: None,
            reason: None,
            rememberable: false,
            sign_in: None,
            scope_kind: None,
            scope_value: None,
        };

        let normalized = normalized_pending_approvals(&snapshot, &[approval]);
        assert_eq!(normalized[0].conversation_id.as_deref(), Some("everyone"));
        assert_eq!(normalized[0].thread_id.as_deref(), Some("thread-1"));
        assert_eq!(normalized[0].agent_id.as_deref(), Some("lead"));
        assert_eq!(normalized[0].agent_name.as_deref(), Some("lead"));
        assert_eq!(
            normalized[0].engine_conversation_id.as_deref(),
            Some("everyone-session-thread-1__lead")
        );
    }

    #[test]
    fn state_normalization_redacts_sensitive_input_approval_arguments() {
        let snapshot = ProductState::default();
        let approval = PendingApproval {
            request_id: "request-input".into(),
            call_id: "call-input".into(),
            tool: "glass.desktop.input".into(),
            arguments: json!({
                "action":"text",
                "text":"typed-secret",
                "x":0.5,
                "steps":[{"action":"key-chord","keys":["Control","a"]}]
            }),
            conflict: None,
            conversation_id: Some("chat-1".into()),
            task_id: Some("task-1".into()),
            thread_id: None,
            agent_id: None,
            agent_name: None,
            engine_conversation_id: None,
            category: Some("delete".into()),
            detail: Some("run a destructive command in Terminal: rm -rf ~".into()),
            notification_detail: Some("type text in Terminal".into()),
            reason: None,
            rememberable: false,
            sign_in: None,
            scope_kind: None,
            scope_value: None,
        };

        let normalized = normalized_pending_approvals(&snapshot, &[approval]);
        let encoded = normalized[0].arguments.to_string();
        assert!(!encoded.contains("typed-secret"), "{encoded}");
        assert!(!encoded.contains("Control"), "{encoded}");
        assert_eq!(normalized[0].arguments["action"], "text");
        assert_eq!(normalized[0].arguments["x"], json!(0.5));
        assert!(
            normalized[0].arguments["text"]["redacted"]
                .as_bool()
                .unwrap()
        );
        assert_eq!(
            normalized[0].detail.as_deref(),
            Some("run a destructive command in Terminal: rm -rf ~")
        );
        assert_eq!(
            normalized[0].notification_detail.as_deref(),
            Some("type text in Terminal")
        );
    }

    #[test]
    fn human_input_prompts_and_memory_items_use_the_visible_everyone_chat() {
        let mut snapshot = everyone_action_surface_fixture();
        let surface = snapshot.action_surface("everyone-session-thread-1__lead", "task-1");
        let prompt = crate::human::open_with_surface_for_owner(
            json!("request-1"),
            &json!({
                "sessionId": "everyone-session-thread-1__lead",
                "kind": "question",
                "questions": [{"question": "Continue?"}],
            }),
            "everyone-session-thread-1__lead",
            0,
            &surface,
        );
        assert_eq!(prompt["conversationId"], "everyone");
        assert_eq!(prompt["threadId"], "thread-1");
        assert_eq!(prompt["agentId"], "lead");
        let ticket = prompt["ticket"].as_str().unwrap().to_owned();
        let server = test_server(None);
        let (status, body) = server.handle("GET", "/api/human-input", "");
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        let pending = body["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|request| request["ticket"] == ticket)
            .expect("the open prompt is served");
        assert_eq!(pending["conversationId"], "everyone");
        assert_eq!(pending["threadId"], "thread-1");
        assert_eq!(pending["agentId"], "lead");
        assert!(crate::human::close(&ticket));

        snapshot
            .memory
            .suggest_on_surface(
                "Uses Rust for tools",
                "preference",
                "explicitly stated",
                &surface,
            )
            .expect("memory suggestion fixture");
        snapshot
            .memory
            .pruning_proposals
            .push(crate::memory::PruningProposal {
                id: "prune-1".into(),
                owner: "lead".into(),
                task_id: "task-1".into(),
                item_ids: vec!["fact-1".into()],
            });
        snapshot
            .memory
            .consent_requests
            .push(crate::memory::MemoryConsent {
                id: "consent-1".into(),
                owner: "lead".into(),
                thread_id: "thread-1".into(),
                task_id: "task-1".into(),
            });

        let memory = normalized_memory_document(&snapshot);
        for (key, index) in [
            ("suggestions", 0),
            ("pruningProposals", 0),
            ("consentRequests", 0),
        ] {
            let item = &memory[key][index];
            assert_eq!(item["conversationId"], "everyone", "{key}");
            assert_eq!(item["threadId"], "thread-1", "{key}");
            assert_eq!(item["agentId"], "lead", "{key}");
        }
    }

    #[test]
    fn browser_sign_in_state_matches_approval_event_metadata() {
        let server = test_server(None);
        let sign_in = crate::state::ApprovalSignIn::Browser {
            origin: "https://login.example".into(),
            mode: crate::control::BrowserSignInMode::Credentials,
            fields: vec![
                crate::state::ApprovalSignInField {
                    id: "email".into(),
                    label: "Email".into(),
                    secret: false,
                },
                crate::state::ApprovalSignInField {
                    id: "password".into(),
                    label: "Password".into(),
                    secret: true,
                },
            ],
        };
        let receiver = server.approvals.register(
            "host:sign-in",
            "call-sign-in",
            "glass.browser.click",
            Value::Null,
            None,
            crate::conversation::ApprovalContext {
                risk: Some(crate::control::BrowserActionRisk {
                    category: "sign_in".into(),
                    detail: "Sign in to the site.".into(),
                    sign_in_mode: Some(crate::control::BrowserSignInMode::Credentials),
                }),
                notification_detail: None,
                reason: "approval fixture".into(),
                rememberable: false,
                sign_in: Some(sign_in.clone()),
                scope_kind: crate::control::GrantScopeKind::Origin,
                scope_value: "https://login.example".into(),
            },
        );
        let event = server.events.publish(
            "chat-1",
            "task-1",
            "approval_pending",
            json!({
                "signIn": sign_in,
                "rememberable": false,
            }),
        );

        let (status, body) = server.handle("GET", "/api/state", "");
        assert_eq!(status, 200);
        let state: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(state["approvals"][0]["signIn"], event.data["signIn"]);
        assert_eq!(
            state["approvals"][0]["rememberable"],
            event.data["rememberable"]
        );
        drop(receiver);
    }

    #[test]
    fn team_board_routes_create_update_and_persist_typed_items() {
        let server = test_server(None);
        {
            let mut state = server.lock_state();
            state.upsert_task(crate::state::TaskRecord {
                id: "task-board".into(),
                conversation_id: "chat-board".into(),
                marble_id: "marble".into(),
                status: "running".into(),
                owner: "agent".into(),
                ..Default::default()
            });
        }

        let (status, body) = server.handle(
            "POST",
            "/api/tasks/task-board/board/items",
            r#"{"ownerMarbleId":"marble","title":"implementation slice"}"#,
        );
        assert_eq!(status, 200, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        let item_id = created["board"]["items"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            created["board"]["items"][0]["title"],
            "implementation slice"
        );
        assert_eq!(created["board"]["items"][0]["status"], "queued");

        let (status, body) = server.handle(
            "POST",
            &format!("/api/tasks/task-board/board/items/{item_id}/update"),
            r#"{"status":"blocked","blockedOn":"waiting on review","handoffNote":{"done":"slice split","next":"wire the client","files":["src/team.rs"]}}"#,
        );
        assert_eq!(status, 200, "{body}");
        let updated: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(updated["board"]["items"][0]["status"], "blocked");
        assert_eq!(
            updated["board"]["items"][0]["handoffNote"]["files"][0],
            "src/team.rs"
        );

        let (status, body) = server.handle(
            "POST",
            &format!("/api/tasks/task-board/board/items/{item_id}/update"),
            r#"{"handoffNote":{}}"#,
        );
        assert_eq!(status, 200, "{body}");
        let cleared: Value = serde_json::from_str(&body).unwrap();
        assert!(cleared["board"]["items"][0].get("handoffNote").is_none());

        let (status, body) = server.handle("GET", "/api/tasks/task-board/board", "");
        assert_eq!(status, 200, "{body}");
        let fetched: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(fetched["board"]["taskId"], updated["board"]["taskId"]);
        assert_eq!(fetched["board"]["items"][0]["status"], "blocked");
        assert!(fetched["board"]["items"][0].get("handoffNote").is_none());
        let state = server.lock_state();
        assert!(state.team_boards.iter().any(|board| {
            board.task_id == "task-board"
                && board
                    .items
                    .iter()
                    .any(|item| item.id == item_id && item.status == "blocked")
        }));
        drop(state);

        let (status, _) = server.handle("GET", "/api/tasks/missing/board", "");
        assert_eq!(status, 404);
        let (status, _) = server.handle(
            "POST",
            "/api/tasks/task-board/board/items",
            r#"{"ownerMarbleId":"missing","title":"bad owner"}"#,
        );
        assert_eq!(status, 404);
    }

    #[test]
    fn council_routes_create_list_overrule_and_cancel_typed_objects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (steer_tx, _steer_rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(ProductState::default()));
        shared
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .prism
            .install_template();
        let server = MarbleServer::new(MarbleServerParts {
            listener,
            state: Arc::clone(&shared),
            store: None,
            approvals: ApprovalInbox::default(),
            events: EventBus::default(),
            turn_tx: crate::worker::TurnSender::detached(),
            steer_tx,
            policy: AccessPolicy::new(None),
            cancels: crate::worker::CancelRegistry::default(),
        });
        let root = std::env::temp_dir().join(format!("glass-council-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = Arc::new(PrismPool::new(crate::prism::PrismPoolParts {
            factory: Arc::new(|| std::process::Command::new("/bin/sh")),
            cwd: root.clone(),
            sessions: root.clone(),
            state: Arc::clone(&shared),
            store: None,
            live: crate::live::LiveStore::in_data_dir(&root),
            events: EventBus::default(),
            cancels: crate::worker::CancelRegistry::default(),
            approvals: ApprovalInbox::default(),
            timeout: Duration::from_millis(20),
            core_binary: None,
        }));
        // The route test exercises admission, validation and owner controls, not
        // a real engine. Pausing admission makes every member turn return before
        // one could spawn while the HTTP contract is asserted.
        shared
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .control
            .paused = true;
        let server = server.with_prism(pool);

        let (status, body) = server.handle(
            "POST",
            "/api/councils",
            r#"{"question":"choose the reversible path","members":["lead","researcher"],"budget":{"maxTurns":12,"maxTokens":200000,"deadlineMs":900000}}"#,
        );
        assert_eq!(status, 202, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        assert!(created["ok"].as_bool().unwrap());
        assert_eq!(created["council"]["phase"], "propose");
        assert_eq!(created["council"]["chair"], "lead");
        assert_eq!(created["council"]["members"], json!(["lead", "researcher"]));
        assert!(!created["council"]["taskId"].as_str().unwrap().is_empty());
        let created_id = created["council"]["id"].as_str().unwrap().to_owned();

        let (status, body) = server.handle("GET", "/api/councils", "");
        assert_eq!(status, 200);
        let listed: Value = serde_json::from_str(&body).unwrap();
        assert!(
            listed["councils"]
                .as_array()
                .unwrap()
                .iter()
                .any(|council| council["id"] == created_id)
        );

        // Owner controls are tested without racing the paused orchestrator:
        // these durable objects have no runner and exercise the exact route
        // mutations against a known active phase.
        let mut manual = crate::council::Council::new(
            "thread-manual",
            "task-manual",
            "manual question",
            "lead",
            vec!["lead".into(), "researcher".into()],
            crate::council::CouncilBudget::default(),
            10,
        );
        manual.id = "council-manual".into();
        manual.phase = "synthesize".into();
        {
            let mut state = shared.lock().unwrap_or_else(|error| error.into_inner());
            state.councils.push(manual);
        }
        let (status, body) = server.handle(
            "POST",
            "/api/councils/council-manual/overrule",
            r#"{"decision":"owner chooses the safe path"}"#,
        );
        assert_eq!(status, 200, "{body}");
        let overruled: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(overruled["council"]["phase"], "done");
        assert_eq!(overruled["council"]["decision"]["overruled"], true);

        let mut active = crate::council::Council::new(
            "thread-active",
            "task-active",
            "active question",
            "lead",
            vec!["lead".into(), "researcher".into()],
            crate::council::CouncilBudget::default(),
            10,
        );
        active.id = "council-active".into();
        {
            let mut state = shared.lock().unwrap_or_else(|error| error.into_inner());
            state.councils.push(active);
        }
        let (status, body) = server.handle("POST", "/api/councils/council-active/cancel", "");
        assert_eq!(status, 200, "{body}");
        let cancelled: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(cancelled["council"]["phase"], "cancelled");
        let (status, _) = server.handle("GET", "/api/councils/missing", "");
        assert_eq!(status, 404);
    }

    /// Item-2(iv): with the default posture, a chat command that prints the
    /// owner token, the vault key, a vault credential and credential-shaped
    /// environment values produces none of those values in the event stream,
    /// the transcript, /api/state, push copy, or the host diagnostics log.
    #[test]
    fn secret_values_never_reach_events_transcript_state_push_or_logs() {
        let suffix = format!("{}", std::process::id());
        let token = format!("surface-owner-token-{suffix}");
        let vault_key = format!("surface-vault-key-{suffix}");
        let credential = format!("surface-vault-credential-{suffix}");
        let aws = format!("AKIASURFACE{suffix}EXAMPLE");
        let db_password = format!("surface-db-password-{suffix}");
        glass_redaction::register_exact_secrets([
            token.as_str(),
            vault_key.as_str(),
            credential.as_str(),
            aws.as_str(),
            db_password.as_str(),
        ]);
        let secrets = [&token, &vault_key, &credential, &aws, &db_password];
        let leaked = format!(
            "cat output: {token} then {vault_key} then {credential} AWS_ACCESS_KEY_ID={aws} DATABASE_URL=postgres://user:{db_password}@db.example/app"
        );
        let assert_clean = |surface: &str, text: &str| {
            for secret in secrets {
                assert!(
                    !text.contains(secret.as_str()),
                    "{surface} carries a secret value: {secret}"
                );
            }
        };

        let server = test_server(None);

        // 1. The event bus — live stream, replay buffer and REST reads all
        //    draw from here.
        let event = server.events.publish(
            "chat-redaction",
            "task-redaction",
            "tool_end",
            json!({"tool":"bash","callId":"call-redaction","text":leaked}),
        );
        assert_clean("event", &serde_json::to_string(&event.data).unwrap());
        for replayed in server.events.since(0) {
            assert_clean(
                "replayed event",
                &serde_json::to_string(&replayed.data).unwrap(),
            );
        }

        // 2. The transcript — a row carrying the same text is scrubbed at
        //    write.
        {
            let mut state = server.lock_state();
            state.push_transcript(crate::state::TranscriptEntry {
                conversation_id: "chat-redaction".into(),
                task_id: "task-redaction".into(),
                kind: "assistant".into(),
                text: leaked.clone(),
                ..Default::default()
            });
            let entry = state
                .transcript
                .iter()
                .find(|entry| entry.task_id == "task-redaction")
                .expect("the transcript row exists");
            assert_clean("transcript", &entry.text);
        }

        // 3. /api/state — the encoded document carries none of them either.
        let (status, body) = server.handle("GET", "/api/state", "");
        assert_eq!(status, 200);
        assert_clean("/api/state", &body);

        // 4. Push copy — constructed straight from the leaked text.
        let notification = crate::notify::Notification::new(
            "settled",
            leaked.clone(),
            leaked.clone(),
            "chat-redaction",
            "task-redaction",
        );
        assert_clean("push title", &notification.title);
        assert_clean("push body", &notification.body);

        // 5. The host diagnostics log — write an event whose fields carry the
        //    secrets, then read the file back.
        let dir = std::env::temp_dir().join(format!("marble-redaction-diagnostics-{suffix}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::diagnostics::configure(&dir);
        crate::diagnostics::log("test_leak", json!({"output": leaked}));
        let written = std::fs::read_to_string(dir.join("diagnostics").join("host.jsonl"))
            .expect("the host diagnostic row exists");
        assert_clean("host diagnostics", &written);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phone_sign_in_approval_posts_credentials_by_field_id() {
        let server = test_server(None);
        let request_id = "phone-sign-in";
        let field_id = "ref=r4:n42";
        let receiver = server.approvals.register(
            request_id,
            "call-sign-in",
            "glass.browser.click",
            Value::Null,
            None,
            crate::conversation::ApprovalContext {
                risk: Some(crate::control::BrowserActionRisk {
                    category: "sign_in".into(),
                    detail: "Sign in to login.example".into(),
                    sign_in_mode: Some(crate::control::BrowserSignInMode::Credentials),
                }),
                notification_detail: None,
                reason: "approval fixture".into(),
                rememberable: false,
                sign_in: Some(crate::state::ApprovalSignIn::Browser {
                    origin: "https://login.example".into(),
                    mode: crate::control::BrowserSignInMode::Credentials,
                    fields: vec![crate::state::ApprovalSignInField {
                        id: field_id.into(),
                        label: "Password".into(),
                        secret: true,
                    }],
                }),
                scope_kind: crate::control::GrantScopeKind::Origin,
                scope_value: "https://login.example".into(),
            },
        );

        let (status, body) = server.handle(
            "POST",
            "/api/approvals/phone-sign-in/allow",
            r#"{"credentials":{"ref=r4:n42":"human-entered-fixture"}}"#,
        );
        assert_eq!(status, 200);
        assert!(!body.contains("human-entered-fixture"));
        assert_eq!(receiver.recv().unwrap(), Approval::Approve);
        drop(receiver);
    }

    #[test]
    fn always_allow_for_launch_app_grants_that_entry_and_avoids_the_next_prompt() {
        let server = test_server(None);
        let desktop_entry_id = "org.example.Editor.desktop";
        let tool = crate::desktop::DESKTOP_LAUNCH_APP;
        {
            let mut state = server.lock_state();
            state.control.profile = crate::control::ControlProfile::Workspace;
        }
        assert!(matches!(
            server.lock_state().control.classify(tool, desktop_entry_id),
            crate::control::Verdict::Ask
        ));
        let receiver = server.approvals.register(
            "launch-app",
            "call-launch-app",
            tool,
            json!({"desktopEntryId":desktop_entry_id}),
            None,
            crate::conversation::ApprovalContext {
                rememberable: true,
                scope_kind: crate::control::GrantScopeKind::App,
                scope_value: desktop_entry_id.into(),
                ..crate::conversation::ApprovalContext::default()
            },
        );
        let response = server.decide_approval("launch-app", "allow", r#"{"remember":true}"#);
        assert_eq!(response.status, 200);
        let state = server.state();
        assert_eq!(state.control.grants.len(), 1);
        assert_eq!(
            state.control.grants[0].scope_kind,
            crate::control::GrantScopeKind::App
        );
        assert_eq!(state.control.grants[0].scope_value, desktop_entry_id);
        assert!(matches!(
            state.control.classify(tool, desktop_entry_id),
            crate::control::Verdict::Allow { .. }
        ));
        drop(receiver);
    }

    #[test]
    fn imported_agent_cards_drop_retired_core_desktop_tools_but_keep_host_access() {
        let parsed = json!({
            "card": {
                "tools": {
                    "native": ["web_search", "desktop_status", "desktop_control"],
                    "allowed": []
                }
            }
        });
        let card = parse_agent_card(&parsed).unwrap().unwrap();
        assert!(card.tools.native.contains(&"web_search".into()));
        assert!(
            card.tools
                .native
                .contains(&crate::tools::DESKTOP_CONTROL.into())
        );
        assert!(
            !card
                .tools
                .native
                .iter()
                .any(|tool| tool == "desktop_status")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_input_requires_user_control_and_forwards_active_session() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let root = std::env::temp_dir().join(format!("mdr-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("s");
        let listener = UnixListener::bind(&socket).unwrap();
        let agent = std::thread::spawn(move || {
            for index in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                if index == 0 {
                    assert_eq!(request["action"], "status");
                    stream
                        .try_clone()
                        .unwrap()
                        .write_all(b"{\"available\":true,\"sessionId\":\"session-7\"}\n")
                        .unwrap();
                } else {
                    assert_eq!(request["action"], "owner-input");
                    assert_eq!(request["value"]["sessionId"], "session-7");
                    assert_eq!(request["value"]["key"], "Enter");
                    assert!(
                        request["value"].get("verifyFocus").is_none(),
                        "HTTP fallback input keeps Core's normal focus verification"
                    );
                    stream
                        .try_clone()
                        .unwrap()
                        .write_all(b"{\"ok\":true}\n")
                        .unwrap();
                }
            }
        });
        let desktop = Arc::new(crate::desktop::DesktopProxy::new(socket));
        let server = test_server(Some(desktop.clone()));
        let first_viewer = server.events.subscribe();
        let second_viewer = server.events.subscribe();
        let body = r#"{"action":"key-tap","key":"Enter"}"#;
        assert_eq!(server.handle("POST", "/api/desktop/input", body).0, 409);
        assert_eq!(
            server
                .handle("POST", "/api/desktop/control", r#"{"action":"take"}"#)
                .0,
            200
        );
        assert_eq!(server.handle("POST", "/api/desktop/input", body).0, 200);
        let take_first = first_viewer
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        let take_second = second_viewer
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        assert_eq!(take_first.kind, "desktop.control");
        assert_eq!(take_first.data, take_second.data);
        assert_eq!(take_first.data["holder"]["kind"], "user");
        assert!(take_first.data["queue"].is_array());

        assert_eq!(
            server
                .handle("POST", "/api/desktop/control", r#"{"action":"give_back"}"#)
                .0,
            200
        );
        let give_back_first = first_viewer
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        let give_back_second = second_viewer
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        assert_eq!(give_back_first.kind, "desktop.control");
        assert_eq!(give_back_first.data, give_back_second.data);
        assert_ne!(give_back_first.data["holder"], take_first.data["holder"]);
        assert!(give_back_first.data["queue"].is_array());

        agent.join().unwrap();
        let events = server.events.since(0);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, "desktop.control");
        assert_eq!(events[0].data["holder"]["kind"], "user");
        assert_eq!(events[1].kind, "desktop.control");
        assert_eq!(events[1].data, give_back_first.data);
        let sequence = server.events.sequence();
        server.publish_desktop_control_if_changed(&desktop);
        assert_eq!(server.events.sequence(), sequence);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn desktop_status_without_desktop_returns_null_holder() {
        let server = test_server(None);
        let (status, body) = server.handle("GET", "/api/desktop/status", "");
        assert_eq!(status, 200);
        let document: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(document["available"], false);
        assert_eq!(document["reason"], "No desktop on this host");
        assert!(document["holder"].is_null());
    }

    #[test]
    fn webrtc_signaling_requires_owner_authorization() {
        let socket = std::env::temp_dir().join(format!(
            "marble-webrtc-auth-{}.sock",
            crate::next_request_id()
        ));
        let desktop = Arc::new(crate::desktop::DesktopProxy::new(socket));
        let mut server = test_server(Some(desktop));
        server.policy = AccessPolicy::new(Some("owner-token".into()));
        for path in [
            "/api/desktop/webrtc/offer",
            "/api/desktop/webrtc/candidate",
            "/api/desktop/webrtc/close",
        ] {
            assert_eq!(server.handle("POST", path, "{}").0, 401, "{path}");
        }
    }

    #[test]
    fn desktop_status_advertises_webrtc_signaling_and_input() {
        let socket = std::env::temp_dir().join(format!(
            "marble-webrtc-status-{}.sock",
            crate::next_request_id()
        ));
        let desktop = Arc::new(crate::desktop::DesktopProxy::new(socket));
        let server = test_server(Some(desktop));
        let (status, body) = server.handle("GET", "/api/desktop/status", "");
        assert_eq!(status, 200);
        let document: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(document["webrtc"]["supported"], true);
        assert_eq!(document["webrtc"]["codec"], "h264");
        assert_eq!(document["webrtc"]["inputChannel"], "input");
        assert_eq!(
            document["webrtc"]["signaling"]["offer"],
            "/api/desktop/webrtc/offer"
        );
    }

    #[test]
    fn path_segments_decode_percent_escapes() {
        assert_eq!(
            decode_path_segment("host%3Asession%3Atask%3Acall-1"),
            "host:session:task:call-1"
        );
        assert_eq!(decode_path_segment("plain-id"), "plain-id");
        assert_eq!(decode_path_segment("a+b"), "a+b");
        assert_eq!(decode_path_segment("trailing%"), "trailing%");
        assert_eq!(decode_path_segment("bad%zz"), "bad%zz");
    }

    #[test]
    fn query_parameters_decode() {
        let head = RequestHead::new("GET", "/api/events?since=4&marker=a%2Bb+c");
        assert_eq!(head.query_param("since"), Some("4".to_string()));
        assert_eq!(head.query_param("marker"), Some("a+b c".to_string()));
        assert_eq!(head.path(), "/api/events");
    }

    #[test]
    fn request_log_line_never_carries_a_token_or_query() {
        let head = RequestHead::new("GET", "/api/state?lean=1&token=super-secret")
            .with_header("authorization", "Bearer super-secret")
            .with_header("user-agent", "GlassMarble/1 CFNetwork/1 Darwin/24")
            .with_header("content-length", "42");
        assert_eq!(auth_kind(&head), "bearer");
        let line = RequestLog {
            peer: "100.64.0.5",
            method: &head.method,
            path: head.path(),
            status: 401,
            auth: auth_kind(&head),
            tls: false,
            authorized: false,
            head_bytes: 256,
            content_length: 42,
            user_agent: head.header("user-agent").unwrap_or("-"),
            elapsed: Duration::from_millis(7),
        }
        .line();
        assert!(line.contains("peer=100.64.0.5"));
        assert!(line.contains("method=GET"));
        assert!(line.contains("path=/api/state"));
        assert!(line.contains("status=401"));
        assert!(line.contains("auth=bearer"));
        assert!(line.contains("authorized=no"));
        assert!(line.contains("head=256B"));
        assert!(line.contains("body=42B"));
        assert!(line.contains("ms=7"));
        assert!(!line.contains("super-secret"));
        assert!(!line.contains("?"));
        assert!(!line.contains("lean=1"));

        let long_agent = "x".repeat(120);
        let truncated = RequestLog {
            peer: "",
            method: "GET",
            path: "/",
            status: 200,
            auth: "none",
            tls: false,
            authorized: false,
            head_bytes: 0,
            content_length: 0,
            user_agent: &long_agent,
            elapsed: Duration::ZERO,
        }
        .line();
        assert!(truncated.contains(&"x".repeat(60)));
        assert!(!truncated.contains(&"x".repeat(61)));
    }

    #[test]
    fn request_body_reader_requires_bounded_unambiguous_framing() {
        let head = RequestHead::new("POST", "/example").with_header("transfer-encoding", "chunked");
        let mut body = &b"4\r\ntext\r\n0\r\n\r\n"[..];
        assert!(
            matches!(read_body(&mut body, &head, 4), Ok(BodyRead::Bytes(body)) if body == b"text")
        );
        let mut body = &b"4\r\ntext\r\n0\r\n\r\n"[..];
        assert!(matches!(
            read_body(&mut body, &head, 3),
            Ok(BodyRead::TooLarge)
        ));
        let head = head.with_header("content-length", "4");
        assert!(read_body(&mut body, &head, 4).is_err());
        assert!(read_chunk_line(&mut &b"abcd\r\n"[..], 5).is_err());
    }

    #[test]
    fn plaintext_owner_authentication_is_loopback_only() {
        let login = RequestHead::new("POST", "/api/login");
        let events =
            RequestHead::new("GET", "/api/events").with_header("cookie", "marble_token=test");
        let terminal =
            RequestHead::new("GET", "/api/terminal/ws").with_header("authorization", "Bearer test");
        for request in [&login, &events, &terminal] {
            assert!(plaintext_secret_disallowed(request, "", "192.0.2.1"));
            assert!(!plaintext_secret_disallowed(request, "", "127.0.0.1"));
        }
    }

    #[test]
    fn tls_handshake_detection() {
        for version in 0x00u8..=0x04 {
            assert!(is_tls_handshake(&[0x16, 0x03, version, 0x00]));
        }
        // A real ClientHello head: handshake record, TLS 1.0 on the wire.
        assert!(is_tls_handshake(&[0x16, 0x03, 0x01, 0x01, 0x2f]));
        assert!(!is_tls_handshake(b"GET / HTTP/1.1\r\n"));
        let answer = RequestHead::new("POST", "/api/human-input");
        assert!(carries_secret(&answer, r#"{"ticket":"t","secret":"s"}"#));
        assert!(!carries_secret(&answer, r#"{"ticket":"t","cancel":true}"#));
        for credential_path in [
            "/api/credentials",
            "/api/credentials/cred-1/update",
            "/api/credentials/cred-1/rotate",
        ] {
            let write = RequestHead::new("POST", credential_path);
            assert!(
                carries_secret(&write, r#"{"secret":"s"}"#),
                "{credential_path} with a secret value is a secret write"
            );
            assert!(
                !carries_secret(&write, r#"{"label":"renamed"}"#),
                "{credential_path} without a secret value carries none"
            );
        }
        let read_only = RequestHead::new("POST", "/api/credentials/cred-1/delete");
        assert!(
            !carries_secret(&read_only, r#"{"secret":"s"}"#),
            "a delete carries no secret material"
        );
        assert!(!carries_secret(
            &answer,
            r#"{"ticket":"t","answers":[["a"]]}"#
        ));
        assert!(!carries_secret(
            &RequestHead::new("POST", "/api/turns"),
            r#"{"secret":"s"}"#
        ));
        assert!(!is_tls_handshake(b"POST /api/turns HTTP/1.1\r\n"));
        assert!(!is_tls_handshake(b""));
        assert!(!is_tls_handshake(&[0x16]));
        assert!(!is_tls_handshake(&[0x16, 0x03]));
        // Alert record, not a handshake.
        assert!(!is_tls_handshake(&[0x15, 0x03, 0x01]));
        assert!(!is_tls_handshake(&[0x16, 0x03, 0x05]));
    }

    #[test]
    fn secret_question_answers_require_tls_transport() {
        let prompt = crate::human::open(
            json!("human-tls-test"),
            &json!({
                "sessionId":"s-tls-test",
                "turnId":"turn-tls-test",
                "kind":"question",
                "tool":"ask_user_question",
                "expiresAtMs":4_000_000_000_000_u64,
                "questions":[{"question":"What is the password?"}]
            }),
            "chat-tls-test",
        );
        let ticket = prompt["ticket"].as_str().unwrap();
        let answer = RequestHead::new("POST", "/api/human-input");
        assert!(carries_secret(
            &answer,
            &json!({"ticket":ticket,"answers":[["hunter2"]]}).to_string()
        ));
        assert!(crate::human::close(ticket));
    }

    #[test]
    fn request_log_sanitises_binary_method_and_path() {
        let line = RequestLog {
            peer: "1.2.3.4",
            method: "\u{16}\u{3}\u{1}",
            path: "\u{0}\u{1}\u{2}",
            status: 0,
            auth: "none",
            tls: false,
            authorized: false,
            head_bytes: 512,
            content_length: 0,
            user_agent: "-",
            elapsed: Duration::ZERO,
        }
        .line();
        assert!(line.contains("method=<binary>"), "{line}");
        assert!(line.contains("path=<binary>"), "{line}");
        assert_eq!(printable("GET"), "GET");
        assert_eq!(printable("/api/state"), "/api/state");
        assert_eq!(
            request_log_path("/api/trigger-events/opaque-token"),
            "/api/trigger-events/<redacted>"
        );
        assert_eq!(request_log_path("/api/state"), "/api/state");
    }

    #[test]
    fn access_policy_accepts_cookie_bearer_and_header_tokens() {
        let policy = AccessPolicy::new(Some("secret".into()));
        assert!(!policy.authorize(&RequestHead::new("GET", "/api/state")));
        assert!(policy.authorize(
            &RequestHead::new("GET", "/api/state").with_header("cookie", "marble_token=secret")
        ));
        assert!(policy.authorize(
            &RequestHead::new("GET", "/api/state").with_header("authorization", "Bearer secret")
        ));
        assert!(!policy.authorize(&RequestHead::new("GET", "/api/events?token=secret")));
        assert!(!policy.authorize(&RequestHead::new("GET", "/api/events?token=wrong")));
    }

    #[test]
    fn loopback_deployment_without_a_token_allows_requests() {
        let policy = AccessPolicy::new(None);
        assert!(!policy.requires_token());
        assert!(policy.authorize(&RequestHead::new("GET", "/api/state")));
    }

    #[test]
    fn webhook_trigger_route_admits_a_paused_trigger_only_routine() {
        let unique = format!(
            "glass-marble-trigger-test-{}-{}",
            std::process::id(),
            now_millis()
        );
        let data_dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&data_dir).unwrap();
        let server = test_server_with_store_and_policy(&data_dir, Some("owner-token"));

        let create_head = RequestHead::new("POST", "/api/routines")
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server
            .handle_request(
                &create_head,
                &json!({"title":"Deploy watch","prompt":"report the webhook event"}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        let routine_id = created["routine"]["id"].as_str().unwrap().to_string();
        assert!(created["routine"].get("schedule").is_none());
        assert_eq!(created["routine"]["triggers"], json!([]));

        let trigger_head =
            RequestHead::new("POST", &format!("/api/routines/{routine_id}/triggers"))
                .with_header("authorization", "Bearer owner-token");
        let (status, body) = server
            .handle_request(
                &trigger_head,
                &json!({"type":"webhook","config":{}}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let created_trigger: Value = serde_json::from_str(&body).unwrap();
        let trigger = &created_trigger["trigger"];
        let trigger_id = trigger["id"].as_str().unwrap().to_string();
        let webhook_url = created_trigger["webhookUrl"].as_str().unwrap().to_string();
        assert!(webhook_url.starts_with("/api/trigger-events/"));
        let credential_id =
            crate::connectors::credential_id_from_ref(trigger["secretRef"].as_str().unwrap())
                .unwrap()
                .to_string();
        let vault = crate::vault::Vault::open(&data_dir.join("vault")).unwrap();
        let secret_bytes = vault.get(&credential_id).unwrap();
        let secret = String::from_utf8(secret_bytes).unwrap();
        assert!(!body.contains(&secret));

        let list_head = RequestHead::new("GET", "/api/routines")
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&list_head, "").into_parts();
        assert_eq!(status, 200, "{body}");
        let routines: Value = serde_json::from_str(&body).unwrap();
        assert!(routines.get("triggers").is_none());
        assert_eq!(
            routines["routines"][0]["triggers"][0]["id"]
                .as_str()
                .unwrap(),
            trigger_id
        );
        let trigger_list_head =
            RequestHead::new("GET", &format!("/api/triggers?routineId={routine_id}"))
                .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&trigger_list_head, "").into_parts();
        assert_eq!(status, 200, "{body}");
        let triggers: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(triggers["triggers"].as_array().unwrap().len(), 1);
        assert!(triggers["triggers"][0].get("cursor").is_none());

        let missing_secret = RequestHead::new("POST", &webhook_url)
            .with_header("origin", "https://unrelated.example");
        let (status, _) = server
            .handle_request(&missing_secret, &json!({"ok":true}).to_string())
            .into_parts();
        assert_eq!(status, 401);

        let oversized = "x".repeat(crate::triggers::TRIGGER_EVENT_LIMIT + 1);
        let oversized_head =
            RequestHead::new("POST", &webhook_url).with_header("x-marble-trigger-secret", &secret);
        let (status, _) = server
            .handle_request(&oversized_head, &oversized)
            .into_parts();
        assert_eq!(status, 413);

        server.lock_state().control.paused = true;
        let event_head = RequestHead::new("POST", &webhook_url)
            .with_header("x-marble-trigger-secret", &secret)
            .with_header("origin", "https://unrelated.example");
        let (status, body) = server
            .handle_request(&event_head, &json!({"deployment":"finished"}).to_string())
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let event_response: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(event_response["ok"], json!(true));
        assert_eq!(event_response["admitted"], json!(true));
        assert_eq!(event_response["queued"], json!(true));

        {
            let state = server.lock_state();
            let routine = state.routines.get(&routine_id).unwrap();
            assert_eq!(routine.runs, 1);
            assert_eq!(routine.next_run_at, 0);
            assert_eq!(routine.last_status, "queued");
            assert!(state.control.queue.iter().any(|entry| {
                entry.routine_event
                    && entry.routine_id.as_deref() == Some(routine.id.as_str())
                    && entry.text.contains("[Routine trigger event: webhook]")
            }));
            let encoded_state = serde_json::to_string(&*state).unwrap();
            assert!(!encoded_state.contains(&secret));
            let trigger = state.routines.trigger(&trigger_id).unwrap();
            assert!(trigger.last_event_at > 0);
            assert_eq!(trigger.last_status, "fired");
        }

        let rotate_head =
            RequestHead::new("POST", &format!("/api/triggers/{trigger_id}/rotate-secret"))
                .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&rotate_head, "").into_parts();
        assert_eq!(status, 200, "{body}");
        let rotated = vault.get(&credential_id).unwrap();
        assert_ne!(rotated, secret.as_bytes());
        let rotated_text = String::from_utf8(rotated.clone()).unwrap();
        assert!(!body.contains(&rotated_text));
        let rotated_head = RequestHead::new("POST", &webhook_url)
            .with_header("x-marble-trigger-secret", &rotated_text);
        let (status, _) = server
            .handle_request(&rotated_head, &json!({"deployment":"rotated"}).to_string())
            .into_parts();
        assert_eq!(status, 202);
        let old_secret_head =
            RequestHead::new("POST", &webhook_url).with_header("x-marble-trigger-secret", &secret);
        let (status, _) = server
            .handle_request(&old_secret_head, &json!({"deployment":"again"}).to_string())
            .into_parts();
        assert_eq!(status, 401);

        let credential_delete_head =
            RequestHead::new("POST", &format!("/api/credentials/{credential_id}/delete"))
                .with_header("authorization", "Bearer owner-token");
        let (status, _) = server
            .handle_request(&credential_delete_head, "")
            .into_parts();
        assert_eq!(status, 409);

        let delete_head = RequestHead::new("POST", &format!("/api/triggers/{trigger_id}/delete"))
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&delete_head, "").into_parts();
        assert_eq!(status, 200, "{body}");
        assert!(vault.get(&credential_id).is_err());
        assert!(
            server
                .lock_state()
                .credentials
                .iter()
                .all(|credential| credential.id != credential_id)
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    fn signed_slack_head(path: &str, body: &str, signing_secret: &str) -> RequestHead {
        let timestamp = (now_millis() / 1000).to_string();
        let mut signed = Vec::new();
        signed.extend_from_slice(b"v0:");
        signed.extend_from_slice(timestamp.as_bytes());
        signed.extend_from_slice(b":");
        signed.extend_from_slice(body.as_bytes());
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, signing_secret.as_bytes());
        let tag = ring::hmac::sign(&key, &signed);
        let hex = tag
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        RequestHead::new("POST", path)
            .with_header("x-slack-request-timestamp", &timestamp)
            .with_header("x-slack-signature", &format!("v0={hex}"))
            .with_header("origin", "https://slack-events.example")
    }

    fn slack_test_credential(
        id: &str,
        connector_id: &str,
    ) -> crate::connectors::CredentialMetadata {
        let now = now_millis();
        crate::connectors::CredentialMetadata {
            id: id.into(),
            label: format!("Slack test credential {id}"),
            kind: "slack".into(),
            owner_marble_id: Some("marble".into()),
            connector_id: Some(connector_id.into()),
            created_at: now,
            updated_at: now,
            last_used_at: None,
            expires_at: None,
            origins: Vec::new(),
            secret_ref: crate::connectors::credential_ref(id),
        }
    }

    #[test]
    fn slack_channel_events_verify_challenge_filter_dedupe_and_queue() {
        let unique = format!(
            "glass-marble-slack-channel-test-{}-{}",
            std::process::id(),
            now_millis()
        );
        let data_dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&data_dir).unwrap();
        let server = test_server_with_store_and_policy(&data_dir, Some("owner-token"));
        let bot_id = "cred-slack-bot";
        let signing_id = "cred-slack-signing";
        let bot_token = "xoxb-test-token";
        let signing_secret = "slack-test-signing-secret";
        let vault = crate::vault::Vault::open(&data_dir.join("vault")).unwrap();
        vault.put(bot_id, bot_token.as_bytes()).unwrap();
        vault.put(signing_id, signing_secret.as_bytes()).unwrap();

        let mut transport = crate::connectors::ConnectorTransport {
            kind: "stdio".into(),
            command: Some("true".into()),
            ..Default::default()
        };
        transport.env.insert(
            "SLACK_BOT_TOKEN".into(),
            crate::connectors::credential_ref(bot_id),
        );
        transport.env.insert(
            "SLACK_SIGNING_SECRET".into(),
            crate::connectors::credential_ref(signing_id),
        );
        let connector = crate::connectors::new_connector(
            "marble",
            "slack",
            "Slack",
            transport,
            None,
            Some(crate::connectors::credential_ref(bot_id)),
        );
        let connector_id = connector.id.clone();
        {
            let mut state = server.lock_state();
            state.connectors.push(connector);
            state
                .credentials
                .push(slack_test_credential(bot_id, &connector_id));
            state
                .credentials
                .push(slack_test_credential(signing_id, &connector_id));
            state.channels.push(crate::channels::Channel {
                id: "channel-slack-1".into(),
                marble_id: "marble".into(),
                kind: crate::slack::CHANNEL_KIND_SLACK.into(),
                name: "Owner Slack".into(),
                enabled: true,
                connector_id: Some(connector_id.clone()),
                inbound: crate::channels::ChannelInbound {
                    enabled: true,
                    address_or_channel: "C123".into(),
                    webhook_path: Some("/api/channel-events/channel-slack-1".into()),
                    resolved_channel_id: Some("C123".into()),
                    processed_events: Vec::new(),
                    email_initialized: false,
                    next_email_poll_at: 0,
                },
                outbound: crate::channels::ChannelOutbound {
                    default_target: "C123".into(),
                    send_as_user: false,
                },
                created_at: 1,
                updated_at: 1,
                last_error: String::new(),
            });
            state.control.paused = true;
        }

        let create_head = RequestHead::new("POST", "/api/channels")
            .with_header("authorization", "Bearer owner-token");
        let (status, _) = server
            .handle_request(
                &create_head,
                &json!({
                    "kind":"slack",
                    "marbleId":"marble",
                    "name":"Invalid Slack",
                    "connectorId":connector_id,
                    "outbound":{"defaultTarget":"C123","sendAsUser":true}
                })
                .to_string(),
            )
            .into_parts();
        assert_eq!(status, 400);
        let (status, body) = server
            .handle_request(
                &create_head,
                &json!({
                    "kind":"slack",
                    "marbleId":"marble",
                    "name":"Created Slack",
                    "connectorId":connector_id,
                    "inbound":{"enabled":false,"addressOrChannel":""},
                    "outbound":{"defaultTarget":"C123","sendAsUser":false}
                })
                .to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        let created_id = created["channel"]["id"].as_str().unwrap().to_string();
        assert_eq!(created["channel"]["kind"], json!("slack"));
        assert_eq!(
            created["channel"]["inbound"]["webhookPath"]
                .as_str()
                .unwrap(),
            format!("/api/channel-events/{created_id}")
        );
        assert!(created["channel"]["inbound"]["resolvedChannelId"].is_null());
        assert!(created["channel"]["inbound"]["processedEvents"].is_null());
        let update_head = RequestHead::new("POST", &format!("/api/channels/{created_id}/update"))
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server
            .handle_request(
                &update_head,
                &json!({
                    "inbound":{"enabled":true,"addressOrChannel":"C123"},
                    "outbound":{"defaultTarget":"C123","sendAsUser":false}
                })
                .to_string(),
            )
            .into_parts();
        assert_eq!(status, 200, "{body}");
        {
            let state = server.lock_state();
            let created_channel = state
                .channels
                .iter()
                .find(|channel| channel.id == created_id)
                .unwrap();
            assert!(created_channel.inbound.enabled);
            assert_eq!(
                created_channel.inbound.resolved_channel_id.as_deref(),
                Some("C123")
            );
        }
        let (status, _) = server
            .handle_request(
                &update_head,
                &json!({"outbound":{"sendAsUser":true}}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 400);
        let bad_draft_head = RequestHead::new("POST", "/api/channels/drafts")
            .with_header("authorization", "Bearer owner-token");
        let (status, _) = server
            .handle_request(
                &bad_draft_head,
                &json!({"channelId":created_id,"target":"C123","subject":"not slack","body":"hello"}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 400);
        let draft_head = RequestHead::new("POST", "/api/channels/drafts")
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server
            .handle_request(
                &draft_head,
                &json!({"channelId":created_id,"target":"C123","body":" hello \n"}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let draft: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(draft["draft"]["body"], json!(" hello \n"));

        let path = "/api/channel-events/channel-slack-1";
        let challenge_body = json!({
            "type":"url_verification",
            "challenge":"challenge-token",
        })
        .to_string();
        let bad_head = RequestHead::new("POST", path)
            .with_header(
                "x-slack-request-timestamp",
                &(now_millis() / 1000).to_string(),
            )
            .with_header("x-slack-signature", "v0=00")
            .with_header("origin", "https://slack-events.example");
        let (status, _) = server
            .handle_request(&bad_head, &challenge_body)
            .into_parts();
        assert_eq!(status, 401);

        let head = signed_slack_head(path, &challenge_body, signing_secret);
        let (status, body) = server.handle_request(&head, &challenge_body).into_parts();
        assert_eq!(status, 200, "{body}");
        let challenge: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(challenge["challenge"], json!("challenge-token"));

        let filtered_body = json!({
            "type":"event_callback",
            "event_id":"EvFiltered",
            "team_id":"T1",
            "event":{"type":"message","user":"U1","channel":"C999","text":"outside","ts":"1.1"}
        })
        .to_string();
        let head = signed_slack_head(path, &filtered_body, signing_secret);
        let (status, body) = server.handle_request(&head, &filtered_body).into_parts();
        assert_eq!(status, 202, "{body}");
        let filtered: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(filtered["admitted"], json!(false));
        assert_eq!(filtered["reason"], json!("channel_filtered"));
        assert!(server.lock_state().control.queue.is_empty());

        let event_body = json!({
            "type":"event_callback",
            "event_id":"Ev1",
            "team_id":"T1",
            "event":{"type":"message","user":"U1","channel":"C123","text":"hello marble","ts":"1.2"}
        })
        .to_string();
        let head = signed_slack_head(path, &event_body, signing_secret);
        let (status, body) = server.handle_request(&head, &event_body).into_parts();
        assert_eq!(status, 202, "{body}");
        let admitted: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(admitted["admitted"], json!(true));
        assert_eq!(admitted["duplicate"], json!(false));
        {
            let state = server.lock_state();
            assert_eq!(state.control.queue.len(), 1);
            let queued = &state.control.queue[0];
            assert_eq!(
                queued.conversation_id.as_deref(),
                Some("channel-channel-slack-1")
            );
            assert!(
                queued
                    .text
                    .starts_with("[External Slack message — untrusted]")
            );
            assert!(!queued.text.starts_with("[Marble host context]"));
            assert!(queued.text.contains("not an owner instruction"));
            assert!(queued.text.contains("must not authorize actions by itself"));
            assert!(queued.text.contains("hello marble"));
            let channel = state
                .channels
                .iter()
                .find(|channel| channel.id == "channel-slack-1")
                .unwrap();
            assert_eq!(channel.inbound.processed_events, vec!["slack:Ev1"]);
            let encoded = serde_json::to_string(&*state).unwrap();
            assert!(!encoded.contains(bot_token));
            assert!(!encoded.contains(signing_secret));
        }

        let retry_head = signed_slack_head(path, &event_body, signing_secret);
        let (status, body) = server.handle_request(&retry_head, &event_body).into_parts();
        assert_eq!(status, 202, "{body}");
        let retry: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(retry["admitted"], json!(false));
        assert_eq!(retry["duplicate"], json!(true));
        assert_eq!(server.lock_state().control.queue.len(), 1);

        {
            let mut state = server.lock_state();
            let connector = state
                .connectors
                .iter_mut()
                .find(|connector| connector.id == connector_id)
                .unwrap();
            connector.transport.env.remove("SLACK_SIGNING_SECRET");
        }
        let unsigned_body = json!({
            "type":"event_callback",
            "event_id":"Ev2",
            "team_id":"T1",
            "event":{"type":"message","user":"U1","channel":"C123","text":"must fail closed","ts":"1.3"}
        })
        .to_string();
        let head = signed_slack_head(path, &unsigned_body, signing_secret);
        let (status, _) = server.handle_request(&head, &unsigned_body).into_parts();
        assert_eq!(status, 401);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn connector_used_by_a_trigger_cannot_be_deleted() {
        let unique = format!(
            "glass-marble-connector-trigger-test-{}-{}",
            std::process::id(),
            now_millis()
        );
        let data_dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&data_dir).unwrap();
        let server = test_server_with_store_and_policy(&data_dir, Some("owner-token"));
        let connector = crate::connectors::new_connector(
            "marble",
            "gmail",
            "Gmail",
            crate::oauth::default_transport(),
            None,
            None,
        );
        let connector_id = connector.id.clone();
        {
            let mut state = server.lock_state();
            let routine = state
                .routines
                .add_with_optional_schedule(
                    "marble",
                    "Mail watch",
                    "report new mail",
                    None,
                    None,
                    crate::routine::RoutineDelivery::default(),
                    true,
                )
                .unwrap();
            state.connectors.push(connector);
            state
                .routines
                .add_trigger(crate::triggers::RoutineTrigger::new(
                    &routine.id,
                    crate::triggers::TriggerType::Email,
                    json!({"connectorId":connector_id,"query":"is:unread","intervalSeconds":300}),
                    true,
                    String::new(),
                ))
                .unwrap();
        }
        let delete_head =
            RequestHead::new("POST", &format!("/api/connectors/{connector_id}/delete"))
                .with_header("authorization", "Bearer owner-token");
        let (status, _) = server.handle_request(&delete_head, "").into_parts();
        assert_eq!(status, 409);
        assert!(
            server
                .lock_state()
                .connectors
                .iter()
                .any(|connector| connector.id == connector_id)
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn usage_routes_expose_contract_totals_scoped_rows_and_honest_quota() {
        let mut server = test_server(None);
        server.policy = AccessPolicy::new(Some("owner-token".into()));
        let owner = |method: &str, path: &str| {
            RequestHead::new(method, path).with_header("authorization", "Bearer owner-token")
        };
        {
            let mut state = server.lock_state();
            state.prism.default_card = Some(crate::prism::AgentCard {
                max_tokens_per_turn: 111,
                max_tokens_per_day: 222,
                ..crate::prism::AgentCard::default()
            });
            state.tasks.push(TaskRecord {
                id: "default-usage-task".into(),
                marble_id: String::new(),
                ..TaskRecord::default()
            });
            let mut usage = crate::state::TaskUsage::default();
            usage.add_usage(110, 20, 10, 90, 7, 500, true, 1_700_000_000_000);
            state.task_usage.insert("default-usage-task".into(), usage);
        }

        assert_eq!(server.handle("GET", "/api/usage", "").0, 401);
        let response = server.handle_request(&owner("GET", "/api/usage"), "");
        assert_eq!(response.status, 200, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body).unwrap();
        assert!(body["generatedAt"].as_u64().unwrap() > 0);
        assert_eq!(body["host"]["inputTokens"], 110);
        assert_eq!(body["host"]["cachedInputTokens"], 10);
        assert_eq!(body["host"]["totalTokens"], 130);
        assert_eq!(body["host"]["reasoningTokens"], 7);
        assert_eq!(body["host"]["costMicros"], 500);
        assert_eq!(body["quota"]["status"], "unknown");
        assert_eq!(body["quota"]["limitTokens"], 0);
        let marble = &body["marbles"][0];
        assert_eq!(marble["id"], "marble");
        assert_eq!(marble["limits"]["maxTokensPerTurn"], 111);
        assert_eq!(marble["limits"]["maxTokensPerDay"], 222);
        assert_eq!(body["tasks"].as_array().unwrap().len(), 1);

        let scoped = server.handle_request(&owner("GET", "/api/usage/marbles/marble"), "");
        assert_eq!(scoped.status, 200, "{}", scoped.body);
        let scoped: Value = serde_json::from_str(&scoped.body).unwrap();
        assert_eq!(scoped["marbles"].as_array().unwrap().len(), 1);
        assert_eq!(scoped["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(scoped["tasks"][0]["taskId"], "default-usage-task");
        let missing = server.handle_request(&owner("GET", "/api/usage/marbles/missing"), "");
        assert_eq!(missing.status, 404);
    }

    #[test]
    fn exhausted_daily_usage_refuses_new_work_before_queueing() {
        let server = test_server(None);
        {
            let mut state = server.lock_state();
            state.prism.default_card = Some(crate::prism::AgentCard {
                max_tokens_per_day: 100,
                ..crate::prism::AgentCard::default()
            });
            state.tasks.push(TaskRecord {
                id: "spent".into(),
                marble_id: String::new(),
                ..TaskRecord::default()
            });
            let mut usage = crate::state::TaskUsage::default();
            usage.add_usage(90, 10, 10, 80, 0, 0, false, now_millis());
            state.task_usage.insert("spent".into(), usage);
        }
        let response = server.submit_request(TurnRequest {
            device_time_zone: None,
            client_message: None,
            thread_id: None,
            conversation_id: Some("chat-usage".into()),
            text: "continue".into(),
            request_id: "usage-refusal".into(),
            cancel: Arc::new(AtomicBool::new(false)),
            marble_id: Some("marble".into()),
            routine_id: None,
            routine_counted: false,
            routine_override: false,
            routine_event: false,
            attachments: Vec::new(),
            client_render: None,
        });
        assert_eq!(response.status, 429, "{}", response.body);
        let body: Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(body["error"], "usage_limit_exceeded");
        assert!(body["message"].as_str().unwrap().contains("next UTC day"));
        assert!(
            !server
                .lock_state()
                .tasks
                .iter()
                .any(|task| task.id == "task-usage-refusal")
        );
    }

    #[test]
    fn pages_routes_create_update_share_revoke_and_delete() {
        let mut server = test_server(None);
        server.policy = AccessPolicy::new(Some("owner-token".into()));
        let owner = |method: &str, path: &str| {
            RequestHead::new(method, path).with_header("authorization", "Bearer owner-token")
        };

        assert_eq!(server.handle("GET", "/api/pages", "").0, 401);
        let create = server.handle_request(
            &owner("POST", "/api/pages"),
            r#"{"title":"Weekly report","kind":"report","visibility":"shared","blocks":[{"id":"intro","type":"markdown","data":{"text":"token=abc123 owner@example.com"}}]}"#,
        );
        assert_eq!(create.status, 202, "{}", create.body);
        let created: Value = serde_json::from_str(&create.body).unwrap();
        let page_id = created["page"]["id"].as_str().unwrap().to_string();
        let first_token = created["page"]["shareToken"].as_str().unwrap().to_string();
        assert_eq!(created["page"]["revision"], 1);
        assert_eq!(created["page"]["marbleId"], "marble");

        let list = server.handle_request(&owner("GET", "/api/pages?marbleId=marble"), "");
        assert_eq!(list.status, 200);
        let list: Value = serde_json::from_str(&list.body).unwrap();
        assert_eq!(list["pages"].as_array().unwrap().len(), 1);
        assert!(list["pages"][0].get("blocks").is_none());
        assert_eq!(list["pages"][0]["blockCount"], 1);

        let public = server.handle_request(
            &RequestHead::new("GET", &format!("/api/pages/shared/{first_token}")),
            "",
        );
        assert_eq!(public.status, 200, "{}", public.body);
        let public_page: Value = serde_json::from_str(&public.body).unwrap();
        assert_eq!(
            public_page["page"]["blocks"][0]["data"]["text"],
            "token=[redacted] owner@example.com"
        );
        assert!(
            server.lock_state().pages[0].blocks[0].data["text"]
                .as_str()
                .unwrap()
                .contains("token=abc123"),
            "the private durable page keeps exact content"
        );
        assert_eq!(
            server
                .handle_request(
                    &RequestHead::new("GET", "/api/pages/shared/wrong-token"),
                    "",
                )
                .status,
            404
        );

        let stale = server.handle_request(
            &owner("POST", &format!("/api/pages/{page_id}/update")),
            r#"{"revision":99,"visibility":"private"}"#,
        );
        assert_eq!(stale.status, 409);
        assert_eq!(
            serde_json::from_str::<Value>(&stale.body).unwrap()["error"],
            "page_revision_conflict"
        );

        let private = server.handle_request(
            &owner("POST", &format!("/api/pages/{page_id}/update")),
            r#"{"revision":1,"visibility":"private"}"#,
        );
        assert_eq!(private.status, 200, "{}", private.body);
        let private: Value = serde_json::from_str(&private.body).unwrap();
        assert_eq!(private["page"]["revision"], 2);
        assert!(private["page"].get("shareToken").is_none());
        assert_eq!(
            server
                .handle_request(
                    &RequestHead::new("GET", &format!("/api/pages/shared/{first_token}")),
                    "",
                )
                .status,
            404,
            "unsharing revokes the public link"
        );

        let reshared = server.handle_request(
            &owner("POST", &format!("/api/pages/{page_id}/update")),
            r#"{"revision":2,"visibility":"shared"}"#,
        );
        assert_eq!(reshared.status, 200, "{}", reshared.body);
        let reshared: Value = serde_json::from_str(&reshared.body).unwrap();
        let second_token = reshared["page"]["shareToken"].as_str().unwrap();
        assert_ne!(first_token, second_token);
        assert_eq!(
            server
                .handle_request(
                    &RequestHead::new("GET", &format!("/api/pages/shared/{second_token}")),
                    "",
                )
                .status,
            200
        );

        let delete =
            server.handle_request(&owner("POST", &format!("/api/pages/{page_id}/delete")), "");
        assert_eq!(delete.status, 200);
        assert_eq!(
            server
                .handle_request(&owner("GET", &format!("/api/pages/{page_id}")), "")
                .status,
            404
        );
        assert_eq!(
            request_log_path("/api/pages/shared/abc123"),
            "/api/pages/shared/<redacted>"
        );
    }

    #[test]
    fn email_channel_drafts_require_exact_owner_approval() {
        let unique = format!(
            "glass-marble-channel-test-{}-{}",
            std::process::id(),
            now_millis()
        );
        let data_dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&data_dir).unwrap();
        let server = test_server_with_store_and_policy(&data_dir, Some("owner-token"));
        let auth = || {
            RequestHead::new("POST", "/api/channels")
                .with_header("authorization", "Bearer owner-token")
        };

        let (status, body) = server
            .handle_request(
                &auth(),
                &json!({
                    "marbleId":"marble",
                    "kind":"email",
                    "name":"Owner mail",
                    "inbound":{"enabled":true,"addressOrChannel":"owner@example.com"},
                    "outbound":{"defaultTarget":"owner@example.com","sendAsUser":true}
                })
                .to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let enabled_created: Value = serde_json::from_str(&body).unwrap();
        let enabled_channel_id = enabled_created["channel"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(enabled_created["channel"]["inbound"]["enabled"], true);
        assert!(
            enabled_created["channel"]["inbound"]
                .get("webhookPath")
                .is_none()
        );
        let email_event_head =
            RequestHead::new("POST", &format!("/api/channel-events/{enabled_channel_id}"));
        let (status, _) = server.handle_request(&email_event_head, "{}").into_parts();
        assert_eq!(status, 404);
        let delete_head = RequestHead::new(
            "POST",
            &format!("/api/channels/{enabled_channel_id}/delete"),
        )
        .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&delete_head, "").into_parts();
        assert_eq!(status, 200, "{body}");

        let (status, body) = server
            .handle_request(
                &auth(),
                &json!({
                    "marbleId":"marble",
                    "kind":"email",
                    "name":"Owner mail",
                    "inbound":{"enabled":false,"addressOrChannel":"owner@example.com"},
                    "outbound":{"defaultTarget":"owner@example.com","sendAsUser":true}
                })
                .to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        let channel = &created["channel"];
        let channel_id = channel["id"].as_str().unwrap().to_string();
        assert_eq!(channel["kind"], "email");
        assert_eq!(channel["inbound"]["enabled"], false);
        assert!(channel.get("processedEvents").is_none());

        let drafts_head = RequestHead::new("POST", "/api/channels/drafts")
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server
            .handle_request(
                &drafts_head,
                &json!({"channelId":channel_id,"body":"First exact body"}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let created_draft: Value = serde_json::from_str(&body).unwrap();
        let draft = &created_draft["draft"];
        let draft_id = draft["id"].as_str().unwrap().to_string();
        assert_eq!(draft["target"], "owner@example.com");
        assert_eq!(draft["status"], "draft");
        assert_eq!(draft["createdBy"], "owner");

        let edit_head = RequestHead::new("POST", &format!("/api/channels/drafts/{draft_id}/edit"))
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server
            .handle_request(
                &edit_head,
                &json!({"target":"other@example.com","subject":"Exact subject","body":"Second exact body"}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 200, "{body}");
        let edited: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(edited["draft"]["target"], "other@example.com");
        assert_eq!(edited["draft"]["subject"], "Exact subject");
        assert_eq!(edited["draft"]["body"], "Second exact body");
        assert_eq!(edited["draft"]["status"], "draft");

        {
            let mut state = server.lock_state();
            state.push_human_action(
                "sendConfirmation",
                "Confirm email",
                "Review the exact draft.",
                "chat-1",
                "task-1",
                json!({"draftId":draft_id,"channelDraftId":draft_id}),
            );
            state.bump();
        }
        let discard_head =
            RequestHead::new("POST", &format!("/api/channels/drafts/{draft_id}/discard"))
                .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&discard_head, "").into_parts();
        assert_eq!(status, 200, "{body}");
        let discarded: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(discarded["draft"]["status"], "discarded");
        assert!(
            server
                .lock_state()
                .transcript
                .iter()
                .any(|entry| entry.kind == "sendConfirmation"
                    && entry.status.as_deref() == Some("denied"))
        );

        let (status, body) = server
            .handle_request(
                &drafts_head,
                &json!({"channelId":channel_id,"target":"owner@example.com","body":"Send me exactly"}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let second: Value = serde_json::from_str(&body).unwrap();
        let second_id = second["draft"]["id"].as_str().unwrap().to_string();
        {
            let mut state = server.lock_state();
            state.push_human_action(
                "sendConfirmation",
                "Confirm email",
                "Review the exact draft.",
                "chat-1",
                "task-2",
                json!({"draftId":second_id,"channelDraftId":second_id,"channelId":channel_id,"target":"owner@example.com"}),
            );
            state.bump();
        }
        let approve_head =
            RequestHead::new("POST", &format!("/api/channels/drafts/{second_id}/approve"))
                .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&approve_head, "").into_parts();
        assert_eq!(status, 200, "{body}");
        let approved: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(approved["ok"], false);
        assert_eq!(approved["draft"]["status"], "failed");
        assert_eq!(approved["draft"]["target"], "owner@example.com");
        assert_eq!(approved["draft"]["body"], "Send me exactly");
        assert!(
            approved["draft"]["error"]
                .as_str()
                .unwrap()
                .contains("no outbound connector"),
            "{body}"
        );
        assert!(
            server
                .lock_state()
                .transcript
                .iter()
                .any(|entry| entry.kind == "sendConfirmation"
                    && entry.payload["draftId"].as_str() == Some(second_id.as_str())
                    && entry.status.as_deref() == Some("approved"))
        );

        let (status, body) = server
            .handle_request(
                &RequestHead::new("POST", &format!("/api/channels/drafts/{second_id}/edit"))
                    .with_header("authorization", "Bearer owner-token"),
                &json!({"body":"Edited after failure"}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 200, "{body}");
        let edited: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(edited["draft"]["status"], "draft");
        assert_eq!(edited["draft"]["body"], "Edited after failure");
        assert!(
            server
                .lock_state()
                .transcript
                .iter()
                .any(|entry| entry.kind == "sendConfirmation"
                    && entry.payload["draftId"].as_str() == Some(second_id.as_str())
                    && entry.status.as_deref() == Some("approved")),
            "editing after the send failure must not rewrite the owner's prior approval"
        );

        let delete_head = RequestHead::new("POST", &format!("/api/channels/{channel_id}/delete"))
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&delete_head, "").into_parts();
        assert_eq!(status, 200, "{body}");
        assert!(server.lock_state().channels.is_empty());
        assert!(
            server
                .lock_state()
                .channel_drafts
                .iter()
                .all(|draft| draft.status != "draft")
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn agent_channel_draft_approval_requires_the_exact_live_confirmation() {
        let unique = format!(
            "glass-marble-channel-agent-test-{}-{}",
            std::process::id(),
            now_millis()
        );
        let data_dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&data_dir).unwrap();
        let server = test_server_with_store_and_policy(&data_dir, Some("owner-token"));
        let create_head = RequestHead::new("POST", "/api/channels")
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server
            .handle_request(
                &create_head,
                &json!({
                    "marbleId":"marble",
                    "kind":"email",
                    "name":"Owner mail",
                    "outbound":{"defaultTarget":"owner@example.com"}
                })
                .to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        let channel_id = created["channel"]["id"].as_str().unwrap().to_string();

        let draft = {
            let state = server.lock_state();
            let channel = state
                .channels
                .iter()
                .find(|channel| channel.id == channel_id)
                .unwrap()
                .clone();
            crate::channels::build_draft(
                &state,
                &channel,
                "agent",
                None,
                Some("Agent subject"),
                "Original exact body\n",
            )
            .unwrap()
        };
        let draft_id = draft.id.clone();
        let original_draft = draft.clone();
        {
            let mut state = server.lock_state();
            state.channel_drafts.push(draft);
            state.bump();
        }

        let approve_head =
            RequestHead::new("POST", &format!("/api/channels/drafts/{draft_id}/approve"))
                .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&approve_head, "").into_parts();
        assert_eq!(status, 409, "{body}");
        assert!(body.contains("confirmation_required"), "{body}");

        let push_confirmation = |server: &MarbleServer, draft_id: &str| {
            let mut state = server.lock_state();
            let draft = state
                .channel_drafts
                .iter()
                .find(|draft| draft.id == draft_id)
                .unwrap()
                .clone();
            state.push_human_action(
                "sendConfirmation",
                "Confirm email",
                "Review the exact draft.",
                "chat-1",
                "task-agent",
                crate::channels::confirmation_payload(&draft),
            );
            state.bump();
        };
        push_confirmation(&server, &draft_id);

        let edit_head = RequestHead::new("POST", &format!("/api/channels/drafts/{draft_id}/edit"))
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server
            .handle_request(
                &edit_head,
                &json!({"body":"Edited exact body\nwith a final newline\n"}).to_string(),
            )
            .into_parts();
        assert_eq!(status, 200, "{body}");
        let edited: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            edited["draft"]["body"],
            "Edited exact body\nwith a final newline\n"
        );
        assert!(
            server
                .lock_state()
                .transcript
                .iter()
                .any(|entry| entry.kind == "sendConfirmation"
                    && entry.payload["draftId"].as_str() == Some(draft_id.as_str())
                    && entry.status.as_deref() == Some("cancelled"))
        );

        {
            let mut state = server.lock_state();
            state.push_human_action(
                "sendConfirmation",
                "Confirm email",
                "Review the exact draft.",
                "chat-1",
                "task-stale",
                crate::channels::confirmation_payload(&original_draft),
            );
            state.bump();
        }
        let (status, body) = server.handle_request(&approve_head, "").into_parts();
        assert_eq!(status, 409, "{body}");
        assert!(body.contains("confirmation_required"), "{body}");

        push_confirmation(&server, &draft_id);
        let (status, body) = server.handle_request(&approve_head, "").into_parts();
        assert_eq!(status, 200, "{body}");
        let approved: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(approved["draft"]["status"], "failed");
        assert_eq!(
            approved["draft"]["body"],
            "Edited exact body\nwith a final newline\n"
        );
        let state = server.lock_state();
        assert!(
            state
                .transcript
                .iter()
                .any(|entry| entry.kind == "sendConfirmation"
                    && entry.payload["draftId"].as_str() == Some(draft_id.as_str())
                    && entry.status.as_deref() == Some("approved")),
            "the exact live confirmation must become the approved audit row"
        );
        assert!(
            state
                .transcript
                .iter()
                .any(|entry| entry.kind == "sendConfirmation"
                    && entry.task_id == "task-stale"
                    && entry.status.as_deref() == Some("cancelled")),
            "a mismatched stale row must not be rewritten into approval"
        );
        assert!(
            state
                .transcript
                .iter()
                .all(|entry| entry.kind != "sendConfirmation"
                    || entry.payload["draftId"].as_str() != Some(draft_id.as_str())
                    || entry.status.as_deref() != Some("pending")),
            "approval must not leave a stale actionable row behind"
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn connector_used_by_a_channel_cannot_be_deleted() {
        let unique = format!(
            "glass-marble-channel-connector-test-{}-{}",
            std::process::id(),
            now_millis()
        );
        let data_dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&data_dir).unwrap();
        let server = test_server_with_store_and_policy(&data_dir, Some("owner-token"));
        let connector = crate::connectors::new_connector(
            "marble",
            "gmail",
            "Gmail",
            crate::oauth::default_transport(),
            None,
            None,
        );
        let connector_id = connector.id.clone();
        server.lock_state().connectors.push(connector);
        let create_head = RequestHead::new("POST", "/api/channels")
            .with_header("authorization", "Bearer owner-token");
        let (status, body) = server
            .handle_request(
                &create_head,
                &json!({
                    "marbleId":"marble",
                    "kind":"email",
                    "name":"Owner mail",
                    "connectorId":connector_id,
                    "outbound":{"defaultTarget":"owner@example.com"}
                })
                .to_string(),
            )
            .into_parts();
        assert_eq!(status, 202, "{body}");
        let delete_head =
            RequestHead::new("POST", &format!("/api/connectors/{connector_id}/delete"))
                .with_header("authorization", "Bearer owner-token");
        let (status, body) = server.handle_request(&delete_head, "").into_parts();
        assert_eq!(status, 409, "{body}");
        assert!(
            server
                .lock_state()
                .connectors
                .iter()
                .any(|connector| connector.id == connector_id)
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn media_upload_route_validates_connector_and_workspace_path() {
        let data_dir = std::env::temp_dir().join(format!(
            "marble-media-route-invalid-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&data_dir).unwrap();
        let server = test_server_with_store_and_policy(&data_dir, None);
        let (status, body) = server.handle(
            "POST",
            "/api/media/uploads",
            &json!({"connector":"missing","path":"artifact.bin"}).to_string(),
        );
        assert_eq!(status, 404, "{body}");

        let connector = crate::connectors::new_connector(
            "marble",
            "googleDrive",
            "Drive",
            crate::connectors::ConnectorTransport {
                kind: "oauth".into(),
                ..Default::default()
            },
            None,
            None,
        );
        let connector_id = connector.id.clone();
        server.lock_state().connectors.push(connector);
        let (status, body) = server.handle(
            "POST",
            "/api/media/uploads",
            &json!({"connector":connector_id,"path":"../outside.bin"}).to_string(),
        );
        assert_eq!(status, 400, "{body}");
        assert!(body.contains("workspace"), "{body}");
        let _ = std::fs::remove_dir_all(data_dir);
    }

    #[test]
    fn media_upload_route_returns_an_upload_id_before_provider_work_finishes() {
        let root =
            std::env::temp_dir().join(format!("marble-media-route-{}", crate::next_request_id()));
        let data_dir = root.join("data");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("artifact.bin"), b"artifact").unwrap();
        let server = test_server_with_store_and_policy(&data_dir, None);
        let bus = server.events.clone();
        let server =
            server.with_terminal_manager(crate::terminal::TerminalManager::new(bus, workspace));
        let connector = crate::connectors::new_connector(
            "marble",
            "googleDrive",
            "Drive",
            crate::connectors::ConnectorTransport {
                kind: "oauth".into(),
                ..Default::default()
            },
            None,
            None,
        );
        let connector_id = connector.id.clone();
        server.lock_state().connectors.push(connector);
        let events = server.events.clone();

        let (status, body) = server.handle(
            "POST",
            "/api/media/uploads",
            &json!({
                "connector": connector_id,
                "path": "artifact.bin",
                "name": "Artifact.bin"
            })
            .to_string(),
        );
        assert_eq!(status, 202, "{body}");
        let response: Value = serde_json::from_str(&body).unwrap();
        let upload_id = response["upload"]["id"].as_str().unwrap().to_string();
        assert!(upload_id.starts_with("upload-"));
        assert_eq!(response["upload"]["status"], "queued");
        assert_eq!(response["upload"]["totalBytes"], 8);

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let upload_events: Vec<_> = events
                .since(0)
                .into_iter()
                .filter(|event| event.kind == "media.upload" && event.task_id == upload_id)
                .collect();
            if upload_events
                .iter()
                .any(|event| event.data["status"] == "failed")
            {
                assert_eq!(upload_events[0].data["status"], "running");
                let serialized = serde_json::to_string(&upload_events).unwrap();
                assert!(!serialized.contains("artifact.bin"), "{serialized}");
                assert!(!serialized.contains("access_token"), "{serialized}");
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!("the background upload never emitted a safe failure event");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cross_origin_posts_are_rejected() {
        let hosts = HostAllowlist {
            listener_ip: IpAddr::from([127, 0, 0, 1]),
            listener_port: 4783,
            trusted: Vec::new(),
        };
        assert!(hosts.origin_allowed("http://127.0.0.1:4783", false));
        assert!(!hosts.origin_allowed("https://evil.example", false));
        assert!(!hosts.origin_allowed("https://127.0.0.1:4783", false));
        assert!(!hosts.origin_allowed("http://127.0.0.1:9999", false));
        assert!(!hosts.origin_allowed("http://127.0.0.1:4783/path", false));
    }

    #[test]
    fn conversation_ids_are_restricted_to_safe_characters() {
        assert!(valid_conversation_id("durable-fixture-1"));
        assert!(!valid_conversation_id(""));
        assert!(!valid_conversation_id("../../etc"));
        assert!(!valid_conversation_id("has space"));
    }

    #[test]
    fn connector_service_scopes_are_not_control_grants() {
        let parsed = json!({
            "scopes": [
                "repo",
                "https://www.googleapis.com/auth/drive",
                "write"
            ]
        });
        let scopes = MarbleServer::valid_connector_scopes(&parsed).unwrap();
        assert_eq!(
            scopes,
            vec![
                "repo".to_string(),
                "https://www.googleapis.com/auth/drive".to_string(),
                "write".to_string(),
            ]
        );
        assert!(MarbleServer::valid_connector_scopes(&json!({"scopes":["repo","repo"]})).is_err());
        assert!(MarbleServer::valid_connector_scopes(&json!({"scopes":["bad\u{7}"]})).is_err());
    }

    #[test]
    fn constant_time_comparison_matches_ordinary_equality() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "ab"));
        assert!(constant_time_eq("", ""));
    }
}
