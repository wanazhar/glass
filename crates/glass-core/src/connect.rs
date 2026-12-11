//! Opt-in browser gateway. Normal GC startup never starts listeners or workers.
//! The Unix session owner executes tools; this process only projects and routes.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{TcpListener, TcpStream},
    os::unix::{fs::OpenOptionsExt, net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroize;
const MAX_BODY: usize = 65536;
const MAX_EVENTS: usize = 1024;
const MAX_EVENT_BYTES: usize = 1024 * 1024;
#[derive(Clone, Serialize, Deserialize)]
struct Settings {
    port: u16,
    #[serde(default)]
    https_backend_port: u16,
    #[serde(default)]
    https_active: bool,
    https: u16,
    #[serde(default)]
    http: u16,
    #[serde(default)]
    http_host: String,
    host: String,
    login: String,
    token: String,
    pid: u32,
    stamp: String,
    local: bool,
    workspace: PathBuf,
    assets: PathBuf,
    #[serde(default)]
    security: Value,
}
/// Carry explicit launch restrictions into detached workers; administrator rules
/// are applied afterward by main. This contains policy names, never credentials.
pub fn inherit_security(cfg: &mut crate::config::Config, args: &[String]) -> Result<(), String> {
    if !(args.first().is_some_and(|s| s == "serve")
        || (args.first().is_some_and(|s| s == "connect")
            && args.get(1).is_some_and(|s| s == "_serve")))
    {
        return Ok(());
    }
    let Ok(raw) = std::env::var("GC_CONNECT_SECURITY") else {
        return Ok(());
    };
    if raw.len() > 16384 {
        return Err("Inherited connect policy exceeds bounds".into());
    }
    let value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    if value.is_null() {
        return Ok(());
    }
    cfg.permission_profile = crate::sandbox::PermissionProfile::parse(
        value["profile"]
            .as_str()
            .ok_or("Missing inherited profile")?,
    )
    .ok_or("Invalid inherited profile")?;
    cfg.sandbox = crate::sandbox::Policy::parse(
        value["sandbox"]
            .as_str()
            .ok_or("Missing inherited sandbox")?,
    )
    .ok_or("Invalid inherited sandbox")?;
    cfg.sandbox_ports =
        serde_json::from_value(value["ports"].clone()).map_err(|e| e.to_string())?;
    cfg.sandbox_env = value["env"]
        .as_str()
        .ok_or("Missing inherited environment policy")?
        .into();
    cfg.extension_isolation = value["extensionIsolation"]
        .as_str()
        .ok_or("Missing inherited extension policy")?
        .into();
    cfg.sandbox_egress = value["egress"]
        .as_str()
        .ok_or("Missing inherited egress policy")?
        .into();
    cfg.egress_allow = serde_json::from_value(value["allow"].clone()).map_err(|e| e.to_string())?;
    Ok(())
}
pub(crate) fn security(cfg: &crate::config::Config) -> Value {
    json!({"profile":match cfg.permission_profile{crate::sandbox::PermissionProfile::Unrestricted=>"unrestricted",crate::sandbox::PermissionProfile::WorkspaceEdit=>"workspace-edit",crate::sandbox::PermissionProfile::ReadOnly=>"read-only"},"sandbox":match cfg.sandbox{crate::sandbox::Policy::Off=>"off",crate::sandbox::Policy::Workspace=>"workspace",crate::sandbox::Policy::Strict=>"strict"},"ports":cfg.sandbox_ports,"env":cfg.sandbox_env,"extensionIsolation":cfg.extension_isolation,"egress":cfg.sandbox_egress,"allow":cfg.egress_allow})
}

fn state_path() -> PathBuf {
    crate::config::data_dir().join("connect.json")
}
fn load() -> Result<Settings, String> {
    serde_json::from_slice(&crate::requests::bounded(&state_path(), 16384)?)
        .map_err(|e| e.to_string())
}
fn load_status() -> Result<Option<Settings>, String> {
    parse_status_settings(crate::requests::bounded_optional(&state_path(), 16384)?)
}
fn parse_status_settings(bytes: Option<Vec<u8>>) -> Result<Option<Settings>, String> {
    bytes
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
        .transpose()
}
fn status_output(settings: Option<&Settings>, product: &str) -> String {
    match settings {
        Some(settings) => {
            let primary = primary_public_url(settings);
            let mut lines = format!(
                "{product} · {}\n{}",
                if alive(settings) {
                    "running"
                } else {
                    "stopped"
                },
                primary.split('#').next().unwrap_or(&primary)
            );
            if settings.http > 0 && settings.https > 0 && !settings.local {
                lines.push_str(&format!(
                    "\nhttp://{}:{}",
                    settings.http_host, settings.http
                ));
            }
            lines
        }
        None => format!("{product} · stopped"),
    }
}
fn save(settings: &Settings) -> Result<(), String> {
    crate::auth::secure_write(
        &state_path(),
        &serde_json::to_vec(settings).map_err(|e| e.to_string())?,
    )
}
fn alive(settings: &Settings) -> bool {
    crate::navigation::process_stamp(settings.pid).as_deref() == Some(settings.stamp.as_str())
        && !settings.stamp.is_empty()
}
fn cli(args: &[&str]) -> Result<Value, String> {
    let out = Command::new("tailscale")
        .args(args)
        .output()
        .map_err(|e| format!("Tailscale is required: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr)
            .chars()
            .take(1000)
            .collect());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("Invalid Tailscale response: {e}"))
}
// Tailscale's HTTP router appends the tailnet DNS suffix even to IP Hosts.
// Add just that alias through its local API, with CAS to protect other routes.
fn tailscale_api(method: &str, body: &[u8], etag: &str) -> Result<(u16, String, Vec<u8>), String> {
    let path = std::env::var_os("GC_TAILSCALE_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/run/tailscale/tailscaled.sock"));
    let mut stream = UnixStream::connect(path).map_err(|e| format!("Tailscale local API: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    if !etag
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'"' || b == b'-')
    {
        return Err("Invalid Tailscale configuration version".into());
    }
    write!(stream, "{method} /localapi/v0/serve-config HTTP/1.0\r\nHost: local-tailscaled.sock\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\nIf-Match: {etag}\r\n\r\n", body.len()).map_err(|e| e.to_string())?;
    stream.write_all(body).map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    stream
        .take(1024 * 1024 + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() > 1024 * 1024 {
        return Err("Tailscale configuration exceeds bounds".into());
    }
    let split = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("Invalid Tailscale API response")?;
    let headers = std::str::from_utf8(&data[..split]).map_err(|e| e.to_string())?;
    let status = headers
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or("Invalid Tailscale API status")?;
    let etag = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default();
    Ok((status, etag, data[split + 4..].to_vec()))
}
fn http_alias(settings: &Settings, add: bool) -> Result<(), String> {
    if settings.http == 0 {
        return Ok(());
    }
    let suffix = settings
        .host
        .split_once('.')
        .ok_or("Invalid Tailscale hostname")?
        .1;
    let key = format!("{}.{}:{}", settings.http_host, suffix, settings.http);
    for _ in 0..3 {
        let (status, etag, body) = tailscale_api("GET", b"", "")?;
        if status != 200 || etag.is_empty() {
            return Err(format!(
                "Cannot read Tailscale route version: HTTP {status}"
            ));
        }
        let mut config: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        let web = config["Web"]
            .as_object_mut()
            .ok_or("Tailscale web routes unavailable")?;
        if add {
            let source = format!("{}:{}", settings.host, settings.http);
            let handler = web
                .get(&source)
                .filter(|h| h["Handlers"]["/"]["Proxy"] == route(settings))
                .cloned()
                .ok_or("GC HTTP route changed during setup")?;
            if web.get(&key).is_some_and(|h| h != &handler) {
                return Err("HTTP IP alias belongs to another service".into());
            }
            web.insert(key.clone(), handler);
        } else if web
            .get(&key)
            .is_some_and(|h| h["Handlers"]["/"]["Proxy"] == route(settings))
        {
            web.remove(&key);
        } else {
            return Ok(());
        }
        let encoded = serde_json::to_vec(&config).map_err(|e| e.to_string())?;
        let (status, _, _) = tailscale_api("POST", &encoded, &etag)?;
        if status == 200 {
            return Ok(());
        }
        if status != 412 {
            return Err(format!("Cannot update GC HTTP IP route: HTTP {status}"));
        }
    }
    Err(format!(
        "Tailscale routes changed concurrently; retry {}",
        crate::cli::connect_command()
    ))
}
fn port_available(port: u16) -> bool {
    match TcpListener::bind(("0.0.0.0", port)) {
        Ok(listener) => drop(listener),
        Err(_) => return false,
    }
    match TcpListener::bind(("::", port)) {
        Ok(listener) => {
            drop(listener);
            true
        }
        Err(error) => matches!(
            error.kind(),
            std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
        ),
    }
}
fn loopback_port_avoiding(excluded: &[u16]) -> Result<u16, String> {
    for _ in 0..16 {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        if !excluded.contains(&port) {
            return Ok(port);
        }
    }
    Err("Could not allocate distinct local Connect listeners".into())
}
fn route(settings: &Settings) -> String {
    format!("http://127.0.0.1:{}", settings.port)
}
fn https_route(settings: &Settings) -> String {
    if settings.https_backend_port == 0 {
        route(settings)
    } else {
        format!("http://127.0.0.1:{}", settings.https_backend_port)
    }
}
pub(crate) fn secret_transport_available() -> bool {
    load_status()
        .ok()
        .flatten()
        .is_some_and(|settings| secret_transport_available_for(&settings))
}
fn secret_transport_available_for(settings: &Settings) -> bool {
    !settings.local
        && settings.https_active
        && settings.https_backend_port > 0
        && settings.token.len() == 64
}

/// An independent owner capability, not proxy headers, authorizes secret entry.
/// The random token is read only from the owner's private Connect state or an
/// explicit fragment link, and exchanged for an origin-bound header capability.
/// Cookies are deliberately avoided because they cross HTTPS port boundaries.
fn bootstrap_token(settings: &Settings, purpose: &str, request_origin: &str) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, settings.token.as_bytes());
    let message = format!("glass-connect-{purpose}-bootstrap-v1\0{request_origin}");
    ring::hmac::sign(&key, message.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// Keep terminal links within a narrow mobile terminal line. This 128-bit
// bootstrap remains bound to the exact origin and authenticated Tailscale owner;
// the exchanged access capability is still the full 256-bit value.
fn compact_owner_token(settings: &Settings, request_origin: &str) -> String {
    use base64::Engine;
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, settings.token.as_bytes());
    let message = format!("glass-connect-owner-compact-bootstrap-v1\0{request_origin}");
    let signed = ring::hmac::sign(&key, message.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&signed.as_ref()[..16])
}

fn owner_bootstrap_matches(settings: &Settings, request_origin: &str, value: &str) -> bool {
    capability_matches(&bootstrap_token(settings, "owner", request_origin), value)
        || (value.len() == 22
            && capability_proof_matches(&compact_owner_token(settings, request_origin), value))
}

fn secret_submission_capability(settings: &Settings) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, settings.token.as_bytes());
    let message = format!(
        "glass-connect-secret-submission-v1\0{}",
        https_url(settings)
    );
    ring::hmac::sign(&key, message.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn capability_matches(expected: &str, value: &str) -> bool {
    if value.len() != 64 {
        return false;
    }
    capability_proof_matches(expected, value)
}

fn capability_proof_matches(expected: &str, value: &str) -> bool {
    let candidate_key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, value.as_bytes());
    let candidate = ring::hmac::sign(&candidate_key, b"glass-connect-capability-proof-v1");
    let expected_key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, expected.as_bytes());
    ring::hmac::verify(
        &expected_key,
        b"glass-connect-capability-proof-v1",
        candidate.as_ref(),
    )
    .is_ok()
}

fn secret_owner_authenticated(settings: &Settings, request: &Request) -> bool {
    request
        .headers
        .get("x-glass-secret-capability")
        .is_some_and(|value| capability_matches(&secret_submission_capability(settings), value))
}

fn access_link(settings: &Settings) -> String {
    if settings.local {
        web_url(settings)
    } else {
        let base = primary_public_url(settings);
        format!("{}#owner={}", base, compact_owner_token(settings, &base))
    }
}

fn secret_link(settings: &Settings) -> Result<String, String> {
    if !secret_transport_available_for(settings) {
        return Err("Start an HTTPS Connect endpoint before requesting a secret-entry link".into());
    }
    Ok(format!(
        "{}#secret={}",
        https_url(settings),
        bootstrap_token(settings, "secret", &https_url(settings))
    ))
}
fn web_url(settings: &Settings) -> String {
    if settings.http > 0 {
        return format!("http://{}:{}", settings.http_host, settings.http);
    }
    https_url(settings)
}
/// Owner links and status output prefer HTTPS unless Connect was started with `--http` only.
fn primary_public_url(settings: &Settings) -> String {
    if settings.local {
        web_url(settings)
    } else if settings.https > 0 {
        https_url(settings)
    } else if settings.http > 0 {
        format!("http://{}:{}", settings.http_host, settings.http)
    } else {
        https_url(settings)
    }
}
fn https_url(settings: &Settings) -> String {
    if settings.local {
        format!("http://127.0.0.1:{}/#{}", settings.port, settings.token)
    } else {
        format!(
            "https://{}{}",
            settings.host,
            if settings.https == 443 {
                String::new()
            } else {
                format!(":{}", settings.https)
            }
        )
    }
}
fn ready_output(product: &str, url: &str, command: &str) -> String {
    format!(
        "{product} · ready\n{url}\n\nOpen in Safari → Share → Add to Home Screen.\nSame threads · tasks continue when you disconnect.\n{command} status · {command} qr · {command} stop"
    )
}

/// Native clients read these from `/api/status` to detect an incompatible gateway.
/// Bump the version only for breaking changes; add a capability for each new feature.
const CONNECT_PROTOCOL_VERSION: u32 = 1;
const CONNECT_CAPABILITIES: &[&str] = &[
    "owner-capability",
    "events-resume",
    "agent-events",
    "agent-control",
    "secret-submission",
    "uploads",
    "artifacts",
    "commands",
    "settings",
    "files",
    "export",
    "desktop",
    "reply-components",
];

/// Renders `text` as a QR code of half-block characters, two modules per line.
/// With `ansi`, colors are forced to dark-on-light so the code scans on any terminal theme.
fn terminal_qr(text: &str, ansi: bool) -> Result<String, String> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M)
        .map_err(|_| "The link is too long for a QR code")?;
    let width = code.width();
    let quiet = 2;
    let size = width + quiet * 2;
    let dark = |x: usize, y: usize| {
        x >= quiet
            && y >= quiet
            && x < width + quiet
            && y < width + quiet
            && code[(x - quiet, y - quiet)] == qrcode::Color::Dark
    };
    let mut out = String::new();
    for y in (0..size).step_by(2) {
        if ansi {
            out.push_str("\x1b[30;107m");
        }
        for x in 0..size {
            out.push(match (dark(x, y), dark(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        if ansi {
            out.push_str("\x1b[0m");
        }
        out.push('\n');
    }
    Ok(out)
}
fn assets() -> Result<PathBuf, String> {
    let mut paths = Vec::new();
    if let Some(path) = std::env::var_os("GC_WEB_ASSETS") {
        paths.push(PathBuf::from(path));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        paths.push(parent.join("../share/glass-core/web"));
    }
    paths
        .push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../products/glass-core/web/dist"));
    paths.into_iter().find(|p|p.join("app.js").is_file()&&p.join("index.html").is_file()).and_then(|p|p.canonicalize().ok()).ok_or("Web assets are missing. Install the GC web asset bundle, or build it with npm run build:web. Set GC_WEB_ASSETS to its directory.".into())
}
pub fn command(cfg: crate::config::Config, args: &[String]) -> Result<(), String> {
    if args
        .first()
        .is_some_and(|argument| argument == "_desktop-agent")
    {
        if !(2..=3).contains(&args.len()) {
            return Err("usage: connect _desktop-agent WORKSPACE [SOCKET]".into());
        }
        crate::desktop::arm_shutdown();
        let desktop = Arc::new(crate::desktop::Desktop::new(PathBuf::from(&args[1])));
        let warming = Arc::clone(&desktop);
        std::thread::spawn(move || {
            if warming.status()["sessionId"].is_null() {
                let _ = warming.start_selected("gnome", "reusable");
            }
        });
        return if let Some(socket) = args.get(2) {
            desktop.serve_agent_socket_at(PathBuf::from(socket))
        } else {
            desktop.serve_agent_socket()
        };
    }
    if args
        .first()
        .is_some_and(|argument| argument == "_desktop-supervisor")
    {
        if args.len() != 4 {
            return Err("usage: connect _desktop-supervisor PROFILE WORKSPACE ENVIRONMENT".into());
        }
        return crate::desktop::run_supervisor(
            PathBuf::from(&args[1]).as_path(),
            PathBuf::from(&args[2]).as_path(),
            &args[3],
        );
    }
    let lock_path = crate::config::data_dir().join("connect.lock");
    if !args.first().is_some_and(|s| s == "_serve") {
        std::fs::create_dir_all(crate::config::data_dir()).map_err(|e| e.to_string())?;
        if std::fs::symlink_metadata(&lock_path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err("Connect lock must not be a symlink".into());
        }
    }
    let _lock = if args.first().is_some_and(|s| s == "_serve") {
        None
    } else {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| e.to_string())?;
        fs2::FileExt::try_lock_exclusive(&file)
            .map_err(|_| "Another gc connect command is running")?;
        Some(file)
    };
    match args.first().map(String::as_str) {
        Some("_serve") => return gateway(cfg, load()?),
        Some("qr") => {
            let settings = load()?;
            if !alive(&settings) {
                return Err("Connect is not running".into());
            }
            let link = zeroize::Zeroizing::new(access_link(&settings));
            let ansi = std::io::IsTerminal::is_terminal(&std::io::stdout())
                && std::env::var_os("NO_COLOR").is_none();
            crate::cli_println!(
                "{}Scan with Glass on iPhone, or paste the link:\n{}",
                terminal_qr(&link, ansi)?,
                link.as_str()
            );
            return Ok(());
        }
        Some("secret-link") => {
            let settings = load()?;
            if !alive(&settings) {
                return Err("Connect is not running".into());
            }
            crate::cli_println!("{}", secret_link(&settings)?);
            return Ok(());
        }
        Some("status") => {
            crate::cli_println!(
                "{}",
                status_output(load_status()?.as_ref(), crate::cli::connect_product_name())
            );
            return Ok(());
        }
        Some("stop") => {
            let s = load()?;
            if !s.local {
                http_alias(&s, false)?;
                let status = cli(&["serve", "status", "--json"])?;
                for (protocol, port) in [("https", s.https), ("http", s.http)] {
                    if port == 0 {
                        continue;
                    }
                    let key = format!("{}:{}", s.host, port);
                    let expected_route = if protocol == "https" {
                        https_route(&s)
                    } else {
                        route(&s)
                    };
                    if status["Web"][&key]["Handlers"]["/"]["Proxy"] == expected_route {
                        let out = Command::new("tailscale")
                            .args(["serve", &format!("--{protocol}={port}"), "off"])
                            .output()
                            .map_err(|e| e.to_string())?;
                        if !out.status.success() {
                            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
                        }
                    }
                }
            }
            if alive(&s) {
                unsafe {
                    libc::kill(s.pid as i32, libc::SIGTERM);
                }
            }
            let _ = std::fs::remove_file(state_path());
            crate::cli_println!(
                "{} · stopped\nSession workers and running tasks are preserved.",
                crate::cli::connect_product_name()
            );
            return Ok(());
        }
        None | Some("--local" | "--http") => {}
        _ => {
            return Err(format!(
                "usage: {} [--local | --http] | {} status | {} qr | {} stop | secret-link",
                crate::cli::connect_command(),
                crate::cli::connect_command(),
                crate::cli::connect_command(),
                crate::cli::connect_command()
            ));
        }
    }
    if args.len() > 1 {
        return Err("Unexpected connect arguments".into());
    }
    if let Ok(s) = load()
        && alive(&s)
    {
        if args.first().is_some_and(|a| a == "--http") && s.http == 0 {
            return Err(format!(
                "Remote access is already running. Run {} stop, then {} --http. Served tasks continue.",
                crate::cli::connect_command(),
                crate::cli::connect_command()
            ));
        }
        crate::cli_println!(
            "{}",
            ready_output(
                crate::cli::connect_product_name(),
                &access_link(&s),
                crate::cli::connect_command()
            )
        );
        return Ok(());
    }
    let local = args.first().is_some_and(|s| s == "--local");
    let (host, login, https) = if local {
        ("127.0.0.1".into(), String::new(), 0)
    } else {
        let status = cli(&["status", "--json"])?;
        if status["BackendState"] != "Running" {
            return Err("Tailscale is not connected. Run tailscale up first.".into());
        }
        let host = status["Self"]["DNSName"]
            .as_str()
            .ok_or("Tailscale DNS name is unavailable")?
            .trim_end_matches('.')
            .to_string();
        let user = status["Self"]["UserID"]
            .as_u64()
            .ok_or("Tailscale user identity is unavailable on this node; use a user-owned node")?
            .to_string();
        let login = status["User"][&user]["LoginName"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Cannot resolve this node's Tailscale user")?
            .to_string();
        let routes = cli(&["serve", "status", "--json"])?;
        let previous = load().ok().filter(|s| {
            !s.local
                && s.host == host
                && [route(s), https_route(s)].iter().any(|expected| {
                    routes["Web"][format!("{}:{}", s.host, s.https)]["Handlers"]["/"]["Proxy"]
                        == *expected
                })
        });
        let https = previous
            .map(|s| s.https)
            .or_else(|| {
                [443, 8443, 8444, 8445]
                    .into_iter()
                    .find(|port| routes["TCP"][port.to_string()].is_null() && port_available(*port))
            })
            .or_else(|| args.first().is_some_and(|a| a == "--http").then_some(0))
            .ok_or("No free GC HTTPS port; existing Tailscale routes were preserved")?;
        (host, login, https)
    };
    let (http, http_host) = if args.first().is_some_and(|a| a == "--http") {
        let status = cli(&["status", "--json"])?;
        let ip = status["TailscaleIPs"]
            .as_array()
            .and_then(|ips| {
                ips.iter()
                    .filter_map(Value::as_str)
                    .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
            })
            .ok_or("Tailscale IPv4 address is unavailable")?
            .to_string();
        let routes = cli(&["serve", "status", "--json"])?;
        let http = [8080, 8081, 8082, 8083]
            .into_iter()
            .find(|port| routes["TCP"][port.to_string()].is_null() && port_available(*port))
            .ok_or("No free GC HTTP port; existing routes were preserved")?;
        (http, ip)
    } else {
        (0, String::new())
    };
    let port = loopback_port_avoiding(&[])?;
    let mut random = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut random)
        .map_err(|_| "Secure random unavailable")?;
    let mut settings = Settings {
        port,
        https_backend_port: if !local && https > 0 {
            loopback_port_avoiding(&[port])?
        } else {
            0
        },
        https_active: false,
        https,
        http,
        http_host,
        host,
        login,
        token: random.iter().map(|b| format!("{b:02x}")).collect(),
        pid: 0,
        stamp: String::new(),
        local,
        workspace: cfg.workspace.clone(),
        assets: assets()?,
        security: security(&cfg),
    };
    save(&settings)?;
    let log_path = crate::config::data_dir().join("connect.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|e| e.to_string())?;
    let mut command = Command::new(crate::executable::path()?);
    command
        .args(["connect", "_serve"])
        .env("GC_CONNECT_SECURITY", settings.security.to_string())
        .current_dir(&cfg.workspace)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    settings.pid = child.id();
    settings.stamp =
        crate::navigation::process_stamp(settings.pid).ok_or("Gateway process did not start")?;
    save(&settings)?;
    let start = Instant::now();
    loop {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Err("Gateway startup failed; see gc data directory/connect.log".into());
        }
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            return Err("Gateway did not become ready".into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    if !local {
        for (protocol, port) in [("https", https), ("http", http)] {
            if port == 0 {
                continue;
            }
            let backend_route = if protocol == "https" {
                https_route(&settings)
            } else {
                route(&settings)
            };
            let out = Command::new("tailscale")
                .args([
                    "serve",
                    "--bg",
                    &format!("--{protocol}={port}"),
                    &backend_route,
                ])
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                if protocol == "https" && http > 0 {
                    crate::cli_println!("HTTPS setup unavailable; continuing with tailnet HTTP.");
                    continue;
                }
                // Keep the verified HTTPS gateway available if optional HTTP setup fails.
                return Err(format!(
                    "Tailscale {protocol} Serve could not start: {}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            if protocol == "https" {
                settings.https_active = true;
                save(&settings)?;
            }
        }
    }
    http_alias(&settings, true)?;
    crate::cli_println!(
        "{}",
        ready_output(
            crate::cli::connect_product_name(),
            &access_link(&settings),
            crate::cli::connect_command()
        )
    );
    Ok(())
}

/// Human TUI desktop controls use the same workspace manager as the web UI.
/// Inspection never starts a manager; changing desktop types requires an
/// explicit stop. Existing routes and input leases are preserved on attach.
pub(crate) fn desktop_for_tui(cfg: crate::config::Config, action: &str) -> Result<Value, String> {
    let manager_started = !crate::desktop::service_running();
    if manager_started && action == "attach" {
        return Err("No desktop is running. Use /desktop quick or /desktop reusable".into());
    }
    if manager_started && matches!(action, "status" | "stop") {
        return Ok(json!({"running":false,"available":false,"stopped":action=="stop"}));
    }
    if manager_started {
        let executable = crate::executable::path()?;
        let mut output = Command::new(executable)
            .args(["connect", "--local"])
            .current_dir(&cfg.workspace)
            .stdin(Stdio::null())
            .output()
            .map_err(|_| "Could not start the local Connect desktop manager".to_owned())?;
        let success = output.status.success();
        output.stdout.zeroize();
        output.stderr.zeroize();
        if !success {
            return Err("Could not start the local Connect desktop manager; run `gc connect --local` for details".into());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !crate::desktop::service_running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(40));
        }
        if !crate::desktop::service_running() {
            return Err("The local Connect manager did not become ready".into());
        }
    }

    let settings = load_status()?
        .filter(alive)
        .ok_or("Connect manager settings are unavailable")?;

    let mut status = crate::desktop::Desktop::agent_status()?;
    let manager_workspace = status
        .get("workspaceRoot")
        .and_then(Value::as_str)
        .ok_or("Connect manager did not report its workspace")?;
    let expected_workspace = cfg
        .workspace
        .canonicalize()
        .map_err(|_| "Current workspace is unavailable")?;
    let manager_workspace = PathBuf::from(manager_workspace)
        .canonicalize()
        .map_err(|_| "Connect manager workspace is unavailable")?;
    if manager_workspace != expected_workspace {
        return Err(
            "Connect manages a different workspace; switch to it or stop it explicitly before attaching".into(),
        );
    }

    if action == "status" {
        status["running"] = json!(!status["sessionId"].is_null());
        status["managerStarted"] = json!(false);
        status["sessionStarted"] = json!(false);
        status["connectionMode"] = json!(if settings.local { "local" } else { "remote" });
        return Ok(status);
    }
    if action == "stop" {
        if let Some(id) = status["sessionId"].as_str() {
            tui_desktop_control(&settings, &json!({"action":"stop","sessionId":id}))?;
        }
        return Ok(json!({"stopped":true}));
    }
    let selected = match action {
        "quick" => Some(("xfce", "disposable")),
        "reusable" => Some(("gnome", "reusable")),
        "attach" => None,
        _ => return Err("Use /desktop quick, reusable, status, or stop".into()),
    };
    let session_started = status.get("sessionId").is_none_or(Value::is_null);
    if session_started && action == "attach" {
        return Err("No desktop is running. Use /desktop quick or /desktop reusable".into());
    }
    if session_started {
        if let Some((environment, lifecycle)) = selected {
            tui_desktop_control(
                &settings,
                &json!({"action":"start_selected","environment":environment,"lifecycle":lifecycle}),
            )?;
        } else {
            crate::desktop::Desktop::agent_start()?;
        }
    } else if selected.is_some_and(|(environment, lifecycle)| {
        status["environment"] != environment || status["lifecycle"] != lifecycle
    }) {
        return Err("Another desktop is running. Use /desktop stop before selecting a different desktop; stopping GNOME retains its saved profile.".into());
    }
    let mut status = crate::desktop::Desktop::agent_status()?;
    if session_started && status["available"].as_bool() != Some(true) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while status["available"].as_bool() != Some(true) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(80));
            status = crate::desktop::Desktop::agent_status()?;
        }
    }
    Ok(json!({
        "managerStarted": manager_started,
        "connectionMode": if settings.local { "local" } else { "remote" },
        "sessionStarted": session_started,
        "sessionId": status.get("sessionId"),
        "available": status.get("available"),
        "environment": status.get("environment"),
        "lifecycle": status.get("lifecycle"),
        "lease": status.get("lease"),
    }))
}

// Older managers already expose the human-authenticated web lifecycle API.
// Use it only when their Unix protocol explicitly lacks the new operation;
// upgrading a TUI must not tear down an active disposable desktop.
fn tui_desktop_control(settings: &Settings, value: &Value) -> Result<Value, String> {
    match crate::desktop::Desktop::agent_control(value) {
        Err(error) if error == "Unsupported desktop agent operation" => {
            legacy_tui_desktop_control(settings, value)
        }
        other => other,
    }
}
fn legacy_tui_desktop_control(settings: &Settings, value: &Value) -> Result<Value, String> {
    let mut body = value.clone();
    match value["action"].as_str() {
        Some("start_selected") => body["action"] = json!("start"),
        Some("stop") => {}
        _ => return Err("Unsupported TUI desktop lifecycle action".into()),
    }
    let request_origin = origin(settings);
    let authority = origin_authority(&request_origin).ok_or("Invalid desktop manager origin")?;
    if [
        authority,
        request_origin.as_str(),
        settings.token.as_str(),
        settings.login.as_str(),
    ]
    .iter()
    .any(|s| s.contains(['\r', '\n']))
    {
        return Err("Invalid desktop manager settings".into());
    }
    let mut stream = TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], settings.port)),
        Duration::from_secs(5),
    )
    .map_err(|_| "Desktop manager connection unavailable")?;
    stream
        .set_read_timeout(Some(Duration::from_secs(90)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let body = body.to_string();
    write!(stream,"POST /api/desktop/session HTTP/1.1\r\nHost: {authority}\r\nOrigin: {request_origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",body.len()).map_err(|e|e.to_string())?;
    if settings.local {
        write!(stream, "Authorization: Bearer {}\r\n", settings.token)
            .map_err(|e| e.to_string())?;
    } else {
        write!(
            stream,
            "Tailscale-User-Login: {}\r\nX-Glass-Owner-Capability: {}\r\n",
            settings.login,
            owner_access_capability(settings, &request_origin)
        )
        .map_err(|e| e.to_string())?;
    }
    write!(stream, "\r\n{body}").map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    stream
        .take((MAX_BODY + 8192 + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "Desktop manager response timed out")?;
    if bytes.len() > MAX_BODY + 8192 {
        return Err("Desktop manager response exceeds bounds".into());
    }
    let split = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("Invalid desktop manager response")?;
    let response: Value = serde_json::from_slice(&bytes[split + 4..])
        .map_err(|_| "Invalid desktop manager response")?;
    let header =
        std::str::from_utf8(&bytes[..split]).map_err(|_| "Invalid desktop manager response")?;
    if !header.starts_with("HTTP/1.1 200 ") {
        return Err(response["error"]
            .as_str()
            .unwrap_or("Desktop manager rejected the action")
            .into());
    }
    Ok(response)
}

struct Feed {
    seq: u64,
    bytes: usize,
    events: VecDeque<(u64, Value, usize)>,
    snapshot: Value,
    active: bool,
    interaction: Option<Value>,
    secret_submission: Option<String>,
    connected: bool,
    live: VecDeque<Value>,
    live_bytes: usize,
    live_clipped: bool,
}
struct Bridge {
    epoch: u64,
    writer: Mutex<UnixStream>,
    feed: Mutex<Feed>,
    changed: Condvar,
    closing: AtomicBool,
}
impl Bridge {
    fn send(&self, value: &Value) -> Result<(), String> {
        if self.closing.load(Ordering::Acquire) {
            return Err("Conversation is being released; retry after it closes".into());
        }
        let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_BODY {
            return Err("Input exceeds 64 KiB".into());
        }
        let mut stream = self.writer.lock().unwrap();
        stream
            .write_all(&bytes)
            .and_then(|_| stream.write_all(b"\n"))
            .map_err(|e| e.to_string())
    }
    fn release_idle(&self) -> Result<(), String> {
        if self
            .closing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("Conversation release is already in progress".into());
        }
        let mut feed = self.feed.lock().map_err(|_| "Session state unavailable")?;
        if feed.snapshot["idle_release"] != true {
            self.closing.store(false, Ordering::Release);
            return Err("This conversation uses an older runtime. Close it in its owning app or update its runtime before handing it off.".into());
        }
        if feed.active || feed.interaction.is_some() || feed.snapshot["can_write"] != true {
            self.closing.store(false, Ordering::Release);
            return Err("session_active_elsewhere: Finish or cancel the active work before releasing this conversation.".into());
        }
        feed.snapshot["releaseError"] = Value::Null;
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| "Session connection unavailable")?;
        let write = writer
            .write_all(b"{\"t\":\"stop\",\"idle_only\":true}\n")
            .map_err(|e| e.to_string());
        drop(writer);
        drop(feed);
        if let Err(error) = write {
            self.closing.store(false, Ordering::Release);
            return Err(error);
        }
        Ok(())
    }
    fn send_secret_answer(&self, interaction_id: &str, secret: &str) -> Result<(), String> {
        #[derive(serde::Serialize)]
        struct SecretAnswer<'a> {
            t: &'static str,
            id: &'a str,
            secret: &'a str,
        }
        let mut bytes = zeroize::Zeroizing::new(
            serde_json::to_vec(&SecretAnswer {
                t: "secret_answer",
                id: interaction_id,
                secret,
            })
            .map_err(|e| e.to_string())?,
        );
        if bytes.len() > MAX_BODY {
            return Err("Secret submission exceeds the request limit".into());
        }
        let mut stream = self
            .writer
            .lock()
            .map_err(|_| "Session bridge unavailable")?;
        stream
            .write_all(bytes.as_slice())
            .and_then(|_| stream.write_all(b"\n"))
            .map_err(|e| e.to_string())?;
        zeroize::Zeroize::zeroize(&mut *bytes);
        Ok(())
    }
    fn push(&self, value: Value) {
        let size = value.to_string().len();
        let mut f = self.feed.lock().unwrap();
        f.seq += 1;
        let seq = f.seq;
        let kind = value["t"].as_str().unwrap_or("");
        if matches!(
            kind,
            "turn_start"
                | "waiting"
                | "tool"
                | "tool_end"
                | "done"
                | "command_start"
                | "command_done"
        ) {
            f.live.clear();
            f.live_bytes = 0;
            f.live_clipped = false;
        }
        if matches!(kind, "waiting" | "text" | "reasoning" | "tool") {
            let delta = value["delta"].as_str().unwrap_or("");
            let merged = if matches!(kind, "text" | "reasoning") {
                if let Some(last) = f.live.back_mut() {
                    if last["t"] == kind {
                        if let Value::String(text) = &mut last["delta"] {
                            text.push_str(delta);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if merged {
                f.live_bytes += delta.len();
            } else {
                f.live.push_back(value.clone());
                f.live_bytes += size;
            }
            while f.live_bytes > 512 * 1024 || f.live.len() > 256 {
                if let Some(old) = f.live.pop_front() {
                    f.live_bytes = f.live_bytes.saturating_sub(old.to_string().len());
                    f.live_clipped = true;
                } else {
                    break;
                }
            }
        }
        match value["t"].as_str() {
            Some("release_rejected") => {
                f.snapshot["releaseError"] = value["message"].clone();
                self.closing.store(false, Ordering::Release);
            }
            Some("replay") => f.snapshot = value.clone(),
            Some("command_catalogue") => {
                f.snapshot["commands"] = value["commands"].clone();
            }
            Some("control") => {
                f.snapshot["can_write"] = value["can_write"].clone();
            }
            Some("command_start" | "turn_start" | "waiting" | "text" | "tool" | "reasoning") => {
                f.active = true
            }
            Some("error") if value["settled"] == true => {
                f.active = false;
                f.interaction = None;
                f.secret_submission = None;
            }
            Some("error")
                if f.secret_submission.as_deref() == value["secretRequestId"].as_str() =>
            {
                f.secret_submission = None;
            }
            Some("command_done" | "done") => {
                f.active = false;
                f.interaction = None;
                f.secret_submission = None;
            }
            Some("interaction") => {
                f.interaction = Some(value.clone());
                f.secret_submission = None;
            }
            Some("interaction_done") => {
                f.interaction = None;
                f.secret_submission = None;
            }
            _ => {}
        }
        while !f.events.is_empty()
            && (f.events.len() >= MAX_EVENTS || f.bytes + size > MAX_EVENT_BYTES)
        {
            let (_, _, old) = f.events.pop_front().unwrap();
            f.bytes -= old;
        }
        f.bytes += size;
        f.events.push_back((seq, value, size));
        self.changed.notify_all();
    }
}
struct App {
    settings: Settings,
    cfg: crate::config::Config,
    desktop: Arc<crate::desktop::Desktop>,
    bridges: Mutex<HashMap<String, Arc<Bridge>>>,
    clients: AtomicUsize,
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() < 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn thread_path(id: &str) -> Result<PathBuf, String> {
    if !valid_id(id) {
        return Err("Invalid thread ID".into());
    }
    let root = crate::config::data_dir()
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let path = root
        .join(format!("{id}.jsonl"))
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if path.parent() != Some(root.as_path()) {
        return Err("Thread path escapes storage".into());
    }
    if crate::navigation::thread_preferences(&path).deleted {
        return Err("Conversation was deleted".into());
    }
    Ok(path)
}
fn shared_thread_path(app: &App, id: &str, source_ref: &str) -> Result<PathBuf, String> {
    if source_ref.is_empty() {
        return thread_path(id);
    }
    if !valid_id(id) {
        return Err("Invalid thread ID".into());
    }
    let requested = PathBuf::from(source_ref);
    if !requested.is_absolute()
        || requested.extension().is_none_or(|ext| ext != "jsonl")
        || !std::fs::symlink_metadata(&requested).is_ok_and(|meta| meta.file_type().is_file())
    {
        return Err("Invalid shared session reference".into());
    }
    let path = requested.canonicalize().map_err(|e| e.to_string())?;
    if path.file_stem().and_then(|name| name.to_str()) != Some(id) {
        return Err("Shared session reference does not match its ID".into());
    }
    let data_root = crate::config::data_dir()
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let parent = path.parent().ok_or("Shared session has no parent")?;
    let registered_stores = crate::resume_picker::registered_project_stores();
    let project_root = if parent == data_root {
        None
    } else if registered_stores.iter().any(|store| store == parent)
        || app
            .settings
            .workspace
            .join(".glass/agent-sessions")
            .canonicalize()
            .is_ok_and(|store| store == parent)
    {
        Some(
            parent
                .parent()
                .and_then(Path::parent)
                .ok_or("Invalid project session store")?
                .to_path_buf(),
        )
    } else {
        return Err("Shared session reference is outside registered project stores".into());
    };
    let metadata = if path.with_extension("meta.json").exists() {
        crate::polish::metadata_at(&path.with_extension("meta.json"))?
    } else if let Some(project_root) = &project_root {
        crate::polish::Metadata {
            workspace: project_root.clone(),
            origin: Some(crate::polish::SessionOrigin::Glass),
            ..crate::polish::Metadata::default()
        }
    } else {
        return Err("Global session has no trusted project identity".into());
    };
    let recorded_workspace = metadata
        .workspace
        .canonicalize()
        .map_err(|_| "Shared session has no valid project identity")?;
    if project_root
        .as_ref()
        .is_some_and(|project| project != &recorded_workspace)
    {
        return Err("Shared session belongs to another project".into());
    }
    if metadata.workspace.as_os_str().is_empty() {
        return Err("Shared session belongs to another project".into());
    }
    if crate::navigation::thread_preferences(&path).deleted {
        return Err("Conversation was deleted".into());
    }
    Ok(path)
}
// Global legacy archives may lack project metadata, but their exact canonical
// path is still safe to read. Keep mutation and live-session routing stricter.
fn readable_thread_path(app: &App, id: &str, source_ref: &str) -> Result<PathBuf, String> {
    if !source_ref.is_empty()
        && let Ok(path) = thread_path(id)
        && Path::new(source_ref) == path
    {
        return Ok(path);
    }
    shared_thread_path(app, id, source_ref)
}

fn agent_owner_path(app: &App, id: &str, source_ref: &str) -> Result<PathBuf, String> {
    let path = shared_thread_path(app, id, source_ref)?;
    if path.parent() != crate::config::data_dir().canonicalize().ok().as_deref()
        && crate::config::data_dir()
            .join(format!("{id}.jsonl"))
            .is_file()
    {
        return Err("Teammate state is ambiguous for this shared session reference".into());
    }
    Ok(path)
}

fn agent_control(app: &App, path: &str, body: &[u8]) -> Result<Value, String> {
    let request: Value = serde_json::from_slice(body).map_err(|_| "Invalid agent request")?;
    let id = request["id"].as_str().ok_or("Missing thread")?;
    let source_ref = request["sourceRef"].as_str().unwrap_or("");
    let owner_path = agent_owner_path(app, id, source_ref)?;
    let agent = match request.get("agent") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Invalid agent")?,
        ),
    };
    let bridge = bridge_for_path(app, id, Some(&owner_path))?;
    if bridge
        .feed
        .lock()
        .map_err(|_| "Session state unavailable")?
        .snapshot["can_write"]
        != true
    {
        return Err("Take control before changing agent work".into());
    }
    match (path, agent) {
        ("/api/agent/stop", Some(agent)) => crate::team::client(
            id,
            &json!({"action":"stop-child","from":"human","id":agent}),
        ),
        ("/api/agent/stop", None) => {
            bridge.send(&json!({"t":"cancel"}))?;
            Ok(json!({"sent":true}))
        }
        ("/api/agent/send", agent) => crate::team::client(
            id,
            &json!({"action":"send","from":"human","id":agent.ok_or("Missing agent")?,"text":request["text"].as_str().ok_or("Missing message")?}),
        ),
        _ => Err("Unsupported agent action".into()),
    }
}

fn shared_metadata(app: &App, path: &Path) -> Result<crate::polish::Metadata, String> {
    let sidecar = path.with_extension("meta.json");
    if sidecar.exists() {
        return crate::polish::metadata_at(&sidecar);
    }
    let project = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(|root| root.canonicalize().ok())
        .ok_or("Global session has no trusted project identity")?;
    let store = project.join(".glass/agent-sessions");
    if path.parent() == store.canonicalize().ok().as_deref()
        && (project
            == app
                .settings
                .workspace
                .canonicalize()
                .map_err(|e| e.to_string())?
            || crate::resume_picker::registered_project_stores()
                .iter()
                .any(|registered| registered == path.parent().unwrap_or(Path::new(""))))
    {
        return Ok(crate::polish::Metadata {
            workspace: project,
            origin: Some(crate::polish::SessionOrigin::Glass),
            ..crate::polish::Metadata::default()
        });
    }
    Err("Global session has no trusted project identity".into())
}
fn shared_thread_workspace(app: &App, path: &Path) -> Result<PathBuf, String> {
    shared_metadata(app, path)?
        .workspace
        .canonicalize()
        .map_err(|e| e.to_string())
}
fn thread_workspace(id: &str) -> Result<PathBuf, String> {
    thread_path(id)?;
    let meta = crate::requests::bounded(
        &crate::config::data_dir().join(format!("{id}.meta.json")),
        4 * 1024 * 1024,
    )?;
    let meta: crate::polish::Metadata = serde_json::from_slice(&meta).map_err(|e| e.to_string())?;
    meta.workspace.canonicalize().map_err(|e| e.to_string())
}
fn bridge(app: &App, id: &str) -> Result<Arc<Bridge>, String> {
    let path = thread_path(id)?;
    bridge_for_path(app, id, Some(&path))
}
fn shared_socket_path(id: &str, session_path: &Path) -> PathBuf {
    let data_root = crate::config::data_dir();
    if data_root.canonicalize().ok().as_deref() == session_path.parent() {
        data_root.join(format!("serve-{id}.sock"))
    } else {
        let digest = crate::hashing::sha256(session_path.as_os_str().as_encoded_bytes());
        data_root.join(format!("serve-shared-{}.sock", &digest[..20]))
    }
}
fn bridge_for_path(app: &App, id: &str, source_path: Option<&Path>) -> Result<Arc<Bridge>, String> {
    let mut map = app.bridges.lock().unwrap();
    let key = source_path
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| id.to_owned());
    if let Some(b) = map.get(&key) {
        if b.feed.lock().unwrap().connected {
            return Ok(b.clone());
        }
        map.remove(&key);
    }
    if map.len() >= 16
        && let Some(key) = map.iter().find_map(|(key, b)| {
            let f = b.feed.lock().unwrap();
            (!f.active && f.interaction.is_none() && Arc::strong_count(b) <= 2).then(|| key.clone())
        })
        && let Some(b) = map.remove(&key)
    {
        let _ = b.writer.lock().unwrap().shutdown(std::net::Shutdown::Both);
    }
    if map.len() >= 16 {
        return Err(
            "16 active threads are connected; restart the gateway to release idle connections"
                .into(),
        );
    }
    let session_path = source_path
        .map(Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(|| thread_path(id))?;
    let workspace = if source_path.is_some() {
        shared_metadata(app, &session_path)?
            .workspace
            .canonicalize()
            .map_err(|e| e.to_string())?
    } else {
        thread_workspace(id)?
    };
    let socket = shared_socket_path(id, &session_path);
    let stream = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(_) => {
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(crate::config::data_dir().join(format!("serve-{id}.log")))
                .map_err(|e| e.to_string())?;
            let mut command = Command::new(crate::executable::path()?);
            command
                .arg("serve")
                .arg(&session_path)
                .args([
                    "--socket",
                    socket.to_str().ok_or("Invalid session socket path")?,
                ])
                .env("GC_CONNECT_SECURITY", app.settings.security.to_string())
                .current_dir(workspace)
                .stdin(Stdio::null())
                .stdout(log.try_clone().map_err(|e| e.to_string())?)
                .stderr(log);
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = command.spawn().map_err(|e| e.to_string())?;
            let start = Instant::now();
            loop {
                if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                    return Err("session_active_elsewhere: Conversation is open in another app, or its worker failed. Close it there, then retry; the writer lock was not stolen.".into());
                }
                if let Ok(stream) = UnixStream::connect(&socket) {
                    break stream;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    return Err("Session worker startup timed out; inspect gc logs".into());
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        }
    };
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    let reader = stream.try_clone().map_err(|e| e.to_string())?;
    static EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let b = Arc::new(Bridge {
        epoch: (u64::from(std::process::id()) << 32) | EPOCH.fetch_add(1, Ordering::Relaxed),
        writer: Mutex::new(stream),
        feed: Mutex::new(Feed {
            seq: 0,
            bytes: 0,
            events: VecDeque::new(),
            snapshot: Value::Null,
            active: false,
            interaction: None,
            secret_submission: None,
            connected: true,
            live: VecDeque::new(),
            live_bytes: 0,
            live_clipped: false,
        }),
        changed: Condvar::new(),
        closing: AtomicBool::new(false),
    });
    b.send(&json!({"t":"attach","protocol_version":1,"human":true,"observe":true}))?;
    let worker = b.clone();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        loop {
            let mut line = Vec::new();
            match reader
                .by_ref()
                .take(1024 * 1024 + 1)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line.len() > 1024 * 1024 || !line.ends_with(b"\n") {
                        break;
                    }
                    if let Ok(value) = serde_json::from_slice(&line) {
                        worker.push(value);
                    }
                }
            }
        }
        worker.push(json!({"t":"disconnected","message":"Session connection closed; reconnect to inspect retained history"}));
        worker.feed.lock().unwrap().connected = false;
        worker.changed.notify_all();
    });
    let mut feed = b.feed.lock().unwrap();
    let started = Instant::now();
    while feed.snapshot.is_null() && feed.connected && started.elapsed() < Duration::from_secs(5) {
        feed = b
            .changed
            .wait_timeout(feed, Duration::from_millis(100))
            .unwrap()
            .0;
    }
    if feed.snapshot.is_null() || feed.snapshot["security"] != app.settings.security {
        drop(feed);
        let _ = b.writer.lock().unwrap().shutdown(std::net::Shutdown::Both);
        return Err("The served thread uses a different execution policy or an older protocol. Stop that idle session worker and reopen it with GC Connect; its policy was not changed.".into());
    }
    drop(feed);
    b.send(&json!({"t":"control","action":"claim"}))?;
    map.insert(key, b.clone());
    Ok(b)
}
#[derive(Clone)]
struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: zeroize::Zeroizing<Vec<u8>>,
}
fn request(stream: &mut TcpStream) -> Result<Request, String> {
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        if header.len() >= 16384 {
            return Err("Headers exceed 16 KiB".into());
        }
        let mut b = [0];
        stream.read_exact(&mut b).map_err(|e| e.to_string())?;
        header.push(b[0]);
    }
    let text = std::str::from_utf8(&header).map_err(|_| "Invalid headers")?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().ok_or("Missing request")?.split_whitespace();
    let method = first.next().ok_or("Missing method")?.to_string();
    let path = first.next().ok_or("Missing path")?.to_string();
    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines.filter(|s| !s.is_empty()) {
        let (k, v) = line.split_once(':').ok_or("Invalid header")?;
        if headers
            .insert(k.to_ascii_lowercase(), v.trim().into())
            .is_some()
        {
            return Err("Duplicate header".into());
        }
    }
    if headers.contains_key("transfer-encoding") {
        return Err("Chunked requests are not accepted".into());
    }
    let len = headers
        .get("content-length")
        .map(|s| s.parse::<usize>())
        .transpose()
        .map_err(|_| "Invalid body length")?
        .unwrap_or(0);
    let limit = match (method.as_str(), path.split('?').next()) {
        ("POST", Some("/api/upload")) => 8 * 1024 * 1024,
        ("POST", Some("/api/artifact")) => 512 * 1024,
        _ => MAX_BODY,
    };
    if len > limit {
        return Err(format!("Input exceeds {} bytes", limit));
    }
    let mut body = zeroize::Zeroizing::new(vec![0; len]);
    stream
        .read_exact(body.as_mut_slice())
        .map_err(|e| e.to_string())?;
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}
fn response(
    stream: &mut TcpStream,
    status: u16,
    kind: &str,
    body: &[u8],
    extra: &str,
    cache_control: &str,
) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} {}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: {cache_control}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; frame-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'\r\n{extra}\r\n",
        if status < 400 { "OK" } else { "Error" },
        body.len()
    )?;
    stream.write_all(body)
}
/// Shell assets use HTTP caching on plain Connect links; HTTPS still relies on the SW cohort.
fn shell_asset_cache_control(path: &str, versioned: bool) -> &'static str {
    if path == "/" {
        return "no-cache";
    }
    match path.rsplit('/').next().unwrap_or(path) {
        "index.html" | "sw.js" | "manifest.webmanifest" | "build.json" => "no-cache",
        _ if path.starts_with("/chunks/") || path.starts_with("/assets/") => {
            "public, max-age=31536000, immutable"
        }
        _ if path.starts_with("/fonts/") => "public, max-age=31536000, immutable",
        _ if versioned => "public, max-age=31536000, immutable",
        _ => "public, max-age=86400",
    }
}
fn json_response(stream: &mut TcpStream, status: u16, value: Value) -> std::io::Result<()> {
    response(
        stream,
        status,
        "application/json",
        value.to_string().as_bytes(),
        "",
        "no-store",
    )
}
fn origin(settings: &Settings) -> String {
    if settings.local {
        format!("http://127.0.0.1:{}", settings.port)
    } else {
        web_url(settings)
    }
}
fn origin_authority(value: &str) -> Option<&str> {
    let (scheme, authority) = value.split_once("://")?;
    (!scheme.is_empty() && !authority.is_empty()).then_some(authority)
}
fn proxy_authorized(settings: &Settings, r: &Request) -> bool {
    let candidates = [origin(settings), https_url(settings)];
    let Some(expected) = candidates.iter().find(|candidate| {
        let Some(authority) = origin_authority(candidate) else {
            return false;
        };
        r.headers.get("host").is_some_and(|host| host == authority)
    }) else {
        return false;
    };
    if r.headers.get("origin").is_some_and(|o| o != expected) {
        return false;
    }
    if r.headers
        .get("sec-fetch-site")
        .is_some_and(|s| !matches!(s.as_str(), "same-origin" | "none"))
    {
        return false;
    }
    if settings.local {
        r.headers.get("authorization") == Some(&format!("Bearer {}", settings.token))
            || r.headers.get("cookie").is_some_and(|s| {
                s.split(';')
                    .any(|part| part.trim() == format!("gc_local={}", settings.token))
            })
    } else {
        r.headers.get("tailscale-user-login") == Some(&settings.login)
    }
}
fn owner_access_capability(settings: &Settings, request_origin: &str) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, settings.token.as_bytes());
    let message = format!("glass-connect-owner-access-v1\0{request_origin}");
    ring::hmac::sign(&key, message.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn request_origin(settings: &Settings, request: &Request) -> Option<String> {
    [origin(settings), https_url(settings)]
        .into_iter()
        .find(|expected| {
            origin_authority(expected).is_some_and(|host| {
                request
                    .headers
                    .get("host")
                    .is_some_and(|value| value == host)
            })
        })
}

fn authorized(settings: &Settings, request: &Request) -> bool {
    proxy_authorized(settings, request)
        && (settings.local
            || request_origin(settings, request).is_some_and(|origin| {
                let expected = owner_access_capability(settings, &origin);
                request
                    .headers
                    .get("x-glass-owner-capability")
                    .is_some_and(|value| capability_matches(&expected, value))
            }))
}

fn same_origin_owner_unlock(settings: &Settings, request: &Request, https_ingress: bool) -> bool {
    if https_ingress {
        return same_origin_https_mutation(settings, request);
    }
    let expected = origin(settings);
    !settings.local
        && settings.http > 0
        && expected.starts_with("http://")
        && request.method == "POST"
        && request.headers.get("origin") == Some(&expected)
        && same_origin_desktop_mutation(settings, request)
        && request.headers.get("content-type").is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
        })
}

fn same_origin_desktop_mutation(settings: &Settings, r: &Request) -> bool {
    if r.method != "POST" {
        return true;
    }
    let (Some(host), Some(request_origin)) = (r.headers.get("host"), r.headers.get("origin"))
    else {
        return false;
    };
    [origin(settings), https_url(settings)]
        .iter()
        .any(|expected| {
            origin_authority(expected) == Some(host.as_str()) && expected == request_origin
        })
}
fn same_origin_https_mutation(settings: &Settings, r: &Request) -> bool {
    if r.method != "POST" || settings.local {
        return false;
    }
    let expected = https_url(settings);
    let Some(authority) = origin_authority(&expected) else {
        return false;
    };
    r.headers.get("content-type").is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("application/json"))
    }) && r.headers.get("host").is_some_and(|host| host == authority)
        && r.headers
            .get("origin")
            .is_some_and(|origin| origin == &expected)
        && !r
            .headers
            .get("sec-fetch-site")
            .is_some_and(|site| !matches!(site.as_str(), "same-origin" | "none"))
}
fn secret_submission_allowed(
    https_ingress: bool,
    transport_active: bool,
    owner_capability_enabled: bool,
    settings: &Settings,
    r: &Request,
) -> bool {
    https_ingress
        && transport_active
        && owner_capability_enabled
        && same_origin_https_mutation(settings, r)
}
/// The mobile transcript walks complete lines from the cursor backwards. A
/// short page should not deserialize or serialize an entire byte window.
pub(crate) fn chat_history(path: &Path, before: usize) -> Result<Value, String> {
    chat_history_page(path, before, 40)
}

pub(crate) fn chat_history_page(
    path: &Path,
    before: usize,
    page_records: usize,
) -> Result<Value, String> {
    const CHUNK: usize = 16 * 1024;
    const INLINE_LINE: usize = 512 * 1024;
    const PAGE_BYTES: usize = 96 * 1024;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let length =
        usize::try_from(file.metadata().map_err(|e| e.to_string())?.len()).unwrap_or(usize::MAX);
    let end = length.min(before);
    let floor = end.saturating_sub(17 * 1024 * 1024);
    let mut chunk_end = end;
    let mut line_end = end;
    let mut reversed = Vec::new();
    let mut terminated = false;
    let mut records = VecDeque::new();
    let mut omitted = VecDeque::new();
    let mut bytes = 0;
    let mut cursor = end;

    let mut visit = |start: usize, end: usize, line: &mut Vec<u8>| -> Result<bool, String> {
        let len = end - start;
        if len > INLINE_LINE {
            if crate::reasoning::private_at(path, start as u64)? {
                return Ok(true);
            }
            if records.len() + omitted.len() >= page_records {
                return Ok(false);
            }
            omitted
                .push_front(json!({"recordOffset":start,"bytes":len,"readable":len<=8*1024*1024}));
        } else {
            if line.iter().all(u8::is_ascii_whitespace) {
                return Ok(true);
            }
            line.reverse();
            let record: Value = serde_json::from_slice(line).map_err(|e| e.to_string())?;
            let Some(item) = chat_history_item(start, record) else {
                return Ok(true);
            };
            // Short lines use their on-disk size. Large tool previews have
            // already been reduced, so their raw byte count would dominate.
            let size = if len <= 2048 {
                len
            } else {
                serde_json::to_vec(&item).map_err(|e| e.to_string())?.len()
            };
            if records.len() + omitted.len() >= page_records
                || (!records.is_empty() && bytes + size > PAGE_BYTES)
            {
                return Ok(false);
            }
            bytes += size;
            records.push_front(item);
        }
        Ok(true)
    };

    let mut chunk = [0; CHUNK];
    'scan: while chunk_end > floor {
        let start = chunk_end.saturating_sub(CHUNK).max(floor);
        let chunk = &mut chunk[..chunk_end - start];
        file.seek(SeekFrom::Start(start as u64))
            .map_err(|e| e.to_string())?;
        file.read_exact(chunk).map_err(|e| e.to_string())?;
        for (index, byte) in chunk.iter().enumerate().rev() {
            if *byte == b'\n' {
                let boundary = start + index + 1;
                if terminated {
                    if !visit(boundary, line_end, &mut reversed)? {
                        break 'scan;
                    }
                    cursor = boundary;
                }
                line_end = boundary;
                terminated = true;
                reversed.clear();
            } else if terminated && reversed.len() < INLINE_LINE {
                reversed.push(*byte);
            }
        }
        chunk_end = start;
        if start == 0 {
            if !terminated || visit(0, line_end, &mut reversed)? {
                cursor = 0;
            }
        } else if start == floor {
            cursor = line_end;
        }
    }
    if cursor == end && end > 0 {
        // A malformed oversized/incomplete line must still allow a caller
        // to move backwards. The legacy bounded reader handles this case.
        return history_path(path, end, true);
    }
    Ok(json!({"records":records,"omitted":omitted,"before":cursor,"totalBytes":length}))
}

pub(crate) fn last_message(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let start = end.saturating_sub(32 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(end - start).read_to_end(&mut bytes).ok()?;
    let mut lines = bytes.split(|byte| *byte == b'\n').peekable();
    if start > 0 {
        lines.next();
    }
    let complete = bytes.last() == Some(&b'\n');
    let mut message = None;
    while let Some(line) = lines.next() {
        if !complete && lines.peek().is_none() {
            break;
        }
        if let Some(record) = serde_json::from_slice::<Value>(line).ok()
            && matches!(record["k"].as_str(), Some("user" | "assistant"))
            && let Some(text) = record["t"].as_str()
        {
            let snippet = glass_tui::markdown::sanitize(text)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !snippet.is_empty() {
                message = Some(snippet.chars().take(160).collect());
            }
        }
    }
    message
}

fn chat_history_item(index: usize, mut record: Value) -> Option<Value> {
    let output = match record["k"].as_str()? {
        "custom" if record["c"] == "display/assistant" => {
            record = json!({"k":"assistant","t":record["d"].as_str()?,"streamSegment":true});
            None
        }
        "custom"
            if matches!(
                record["c"].as_str(),
                Some("state/todo" | "team/delivery" | "display/turn-seconds")
            ) =>
        {
            None
        }
        "assistant" => {
            if let Some(from) = record["displayFrom"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
            {
                let tail = record["t"].as_str()?.get(from..)?;
                if tail.is_empty() {
                    return None;
                }
                record = json!({"k":"assistant","t":tail,"streamSegment":true});
            }
            None
        }
        "meta"
            if record["t"].as_str().is_some_and(|text| {
                ["error:", "failed:", "stopped:"]
                    .iter()
                    .any(|marker| text.contains(marker))
            }) =>
        {
            None
        }
        "user" | "reasoning" | "call" | "tool_call" | "image" => None,
        "tool" if record["name"] != "display_image" => Some("t"),
        "tool" => None,
        "bash" => Some("out"),
        _ => return None,
    };
    let mut output_bytes = None;
    if let Some(field) = output
        && let Some(text) = record[field].as_str()
        && text.len() > 1024
    {
        let size = text.len();
        let mut limit = 1024;
        while !text.is_char_boundary(limit) {
            limit -= 1;
        }
        record[field] = json!(&text[..limit]);
        output_bytes = Some(size);
    }
    let mut item = json!({"index":index,"record":record});
    if let Some(size) = output_bytes {
        item["previewTruncated"] = json!(true);
        item["outputBytes"] = json!(size);
    }
    Some(item)
}

fn history_path(path: &std::path::Path, before: usize, compact: bool) -> Result<Value, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let length = file
        .metadata()
        .map_err(|e| e.to_string())?
        .len()
        .try_into()
        .unwrap_or(usize::MAX);
    let end = before.min(length);
    let offset = end.saturating_sub(512 * 1024);
    let starts_mid_record = if offset > 0 {
        file.seek(SeekFrom::Start(offset as u64 - 1))
            .map_err(|e| e.to_string())?;
        let mut previous = [0];
        file.read_exact(&mut previous).map_err(|e| e.to_string())?;
        previous[0] != b'\n'
    } else {
        false
    };
    file.seek(SeekFrom::Start(offset as u64))
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take((end - offset) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let mut pos = offset;
    let mut records = VecDeque::new();
    let mut sizes = VecDeque::new();
    let mut page_bytes = 0usize;
    let record_limit = if compact { 240 } else { 60 };
    let mut first = true;
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        let index = pos;
        pos += line.len();
        if first && starts_mid_record {
            first = false;
            continue;
        }
        first = false;
        if !line.ends_with(b"\n") || line.len() == 1 {
            continue;
        }
        let mut record: Value = serde_json::from_slice(line).map_err(|e| e.to_string())?;
        if crate::reasoning::private_value(&record) {
            continue;
        }
        if record["k"] == "custom" && record["c"] == "display/assistant"
            || record["k"] == "assistant" && record.get("displayFrom").is_some()
        {
            let Some(item) = chat_history_item(index, record) else {
                continue;
            };
            record = item["record"].clone();
        }
        if compact
            && !matches!(
                record["k"].as_str(),
                Some(
                    "user"
                        | "assistant"
                        | "reasoning"
                        | "call"
                        | "tool_call"
                        | "bash"
                        | "tool"
                        | "image"
                        | "meta"
                        | "custom"
                )
            )
        {
            continue;
        }
        if compact
            && record["k"] == "custom"
            && !matches!(record["c"].as_str(), Some("state/todo" | "team/delivery"))
        {
            continue;
        }
        let output_key = match record["k"].as_str() {
            Some("tool") if record["name"] != "display_image" => Some("t"),
            Some("bash") => Some("out"),
            _ => None,
        };
        let mut preview_bytes = None;
        if compact
            && let Some(key) = output_key
            && let Some(output) = record[key].as_str()
            && output.len() > 4096
        {
            let mut end = 4096;
            while !output.is_char_boundary(end) {
                end -= 1;
            }
            preview_bytes = Some(output.len());
            record[key] = json!(&output[..end]);
        }
        let mut item = json!({"index":index,"record":record});
        if let Some(bytes) = preview_bytes {
            item["previewTruncated"] = json!(true);
            item["outputBytes"] = json!(bytes);
        }
        let size = if compact {
            serde_json::to_vec(&item).map_err(|e| e.to_string())?.len()
        } else {
            0
        };
        while records.len() >= record_limit
            || (compact && !records.is_empty() && page_bytes.saturating_add(size) > 256 * 1024)
        {
            records.pop_front();
            page_bytes = page_bytes.saturating_sub(sizes.pop_front().unwrap_or(0));
        }
        records.push_back(item);
        sizes.push_back(size);
        page_bytes = page_bytes.saturating_add(size);
    }
    let mut omitted = Vec::new();
    let mut private_before = None;
    if starts_mid_record {
        let mut prefix_file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let floor = offset.saturating_sub(8 * 1024 * 1024);
        let mut cursor = offset;
        let mut record_start = None;
        // Usually one 32 KiB read locates the preceding boundary. Never read
        // an 8 MiB prefix eagerly for an ordinary history page.
        while cursor > floor {
            let start = cursor.saturating_sub(32768).max(floor);
            prefix_file
                .seek(SeekFrom::Start(start as u64))
                .map_err(|e| e.to_string())?;
            let mut chunk = vec![0; cursor - start];
            prefix_file
                .read_exact(&mut chunk)
                .map_err(|e| e.to_string())?;
            if let Some(n) = chunk.iter().rposition(|b| *b == b'\n') {
                record_start = Some(start + n + 1);
                break;
            }
            cursor = start;
        }
        if record_start.is_none() && cursor == 0 {
            record_start = Some(0);
        }
        let record_end = bytes
            .iter()
            .position(|b| *b == b'\n')
            .map(|n| offset + n + 1)
            .or_else(|| (end < length).then_some(end));
        if let (Some(start), Some(finish)) = (record_start, record_end) {
            if crate::reasoning::private_at(path, start as u64)? {
                private_before = Some(start as u64);
            } else if finish - start > 512 * 1024 {
                omitted.push(json!({"recordOffset":start,"bytes":finish-start,"readable":finish-start<=8*1024*1024}));
            }
        }
    }
    let start = records
        .front()
        .and_then(|v| v["index"].as_u64())
        .unwrap_or_else(|| {
            omitted
                .first()
                .and_then(|v| v["recordOffset"].as_u64())
                .unwrap_or(private_before.unwrap_or(offset as u64))
        });
    Ok(
        json!({"omitted":omitted,"records":records,"before":start,"totalBytes":length,"windowBytes":512*1024,"compact":compact,"recordLimit":record_limit,"omittedLargeRecord":records.is_empty()&&end>0}),
    )
}
// Deliberate message actions resolve the byte cursor once, never on every
// history page. Known native records define ordinal space; blank/unknown JSON
// lines must not shift quote/rewrite indices.
fn activity_location(path: &Path, requested: usize) -> Result<Value, String> {
    use std::io::BufRead;
    if requested > 64 * 1024 * 1024 {
        return Err("Activity mapping exceeds 64 MiB; use native history controls".into());
    }
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut reader = std::io::BufReader::new(file.take((requested + 8 * 1024 * 1024 + 1) as u64));
    let mut offset = 0usize;
    let mut ordinal = 0usize;
    let mut turn = 0usize;
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader
            .by_ref()
            .take(8 * 1024 * 1024 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        if n > 8 * 1024 * 1024 {
            return Err("Activity record exceeds 8 MiB".into());
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&line)
            && let Some(record) = crate::session::Record::from_json(&value)
        {
            if matches!(record, crate::session::Record::User(_)) {
                turn += 1;
            }
            if offset == requested {
                return Ok(
                    json!({"recordOffset":offset,"record":ordinal,"turn":turn,"revision":match &record {
                crate::session::Record::User(t)|crate::session::Record::Assistant(t) | crate::session::Record::AssistantTail { text: t, .. }=>Some(crate::workspace::hash(t.as_bytes())),
                crate::session::Record::ToolResult{body:t,..}|crate::session::Record::Bash{output:t,..}=>Some(crate::workspace::hash(t.as_bytes())),
                _=>None}}),
                );
            }
            ordinal += 1;
        }
        offset += n;
        if offset > requested {
            break;
        }
    }
    Err("Activity no longer exists at this byte cursor; reload history".into())
}
struct ActivityText {
    created: Instant,
    text: String,
    kind: String,
    revision: String,
}
fn activity_texts() -> &'static Mutex<HashMap<String, ActivityText>> {
    static STORE: std::sync::OnceLock<Mutex<HashMap<String, ActivityText>>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(Default::default)
}
fn activity_text(
    path: &Path,
    record_offset: usize,
    offset: usize,
    expected: &str,
) -> Result<Value, String> {
    use std::io::BufRead;
    if crate::reasoning::private_at(path, record_offset as u64)? {
        return Err("Provider replay metadata is private; use the reasoning view".into());
    }
    if offset > 0 && expected.is_empty() {
        return Err("Text continuation requires its previous revision".into());
    }
    let key = format!("{}:{record_offset}:{expected}", path.display());
    let page = |entry: &ActivityText| -> Result<Value, String> {
        if offset > entry.text.len() || !entry.text.is_char_boundary(offset) {
            return Err("Invalid UTF-8 text cursor".into());
        }
        let mut end = (offset + 128 * 1024).min(entry.text.len());
        while !entry.text.is_char_boundary(end) {
            end -= 1;
        }
        Ok(
            json!({"recordOffset":record_offset,"offset":offset,"text":&entry.text[offset..end],"nextOffset":end,"eof":end==entry.text.len(),"totalBytes":entry.text.len(),"kind":entry.kind,"revision":entry.revision}),
        )
    };
    {
        let mut store = activity_texts()
            .lock()
            .map_err(|_| "Activity reader unavailable")?;
        store.retain(|_, entry| entry.created.elapsed() < Duration::from_secs(120));
        if offset > 0
            && let Some(entry) = store.get(&key)
        {
            return page(entry);
        }
    }
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if record_offset > 0 {
        file.seek(SeekFrom::Start(record_offset as u64 - 1))
            .map_err(|e| e.to_string())?;
        let mut previous = [0];
        file.read_exact(&mut previous).map_err(|e| e.to_string())?;
        if previous[0] != b'\n' {
            return Err("recordOffset must identify a record boundary".into());
        }
    }
    file.seek(SeekFrom::Start(record_offset as u64))
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    std::io::BufReader::new(file.take(8 * 1024 * 1024 + 1))
        .read_until(b'\n', &mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err("Activity exceeds 8 MiB; export the transcript".into());
    }
    if !bytes.ends_with(b"\n") {
        return Err("Activity is incomplete; retry after it settles".into());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let kind = value["k"]
        .as_str()
        .ok_or("Activity kind unavailable")?
        .to_string();
    let text = value["t"]
        .as_str()
        .or_else(|| value["out"].as_str())
        .or_else(|| value["summary"].as_str())
        .ok_or("This activity has no text body; use its normal viewer or transcript export")?
        .to_string();
    let revision = crate::workspace::hash(text.as_bytes());
    if !expected.is_empty() && revision != expected {
        return Err("Activity changed; reopen the reader".into());
    }
    let entry = ActivityText {
        created: Instant::now(),
        text,
        kind,
        revision,
    };
    let result = page(&entry)?;
    let key = format!("{}:{record_offset}:{}", path.display(), entry.revision);
    let mut store = activity_texts()
        .lock()
        .map_err(|_| "Activity reader unavailable")?;
    store.retain(|_, entry| entry.created.elapsed() < Duration::from_secs(120));
    store.remove(&key);
    while store.len() >= 16
        || store.values().map(|v| v.text.len()).sum::<usize>() + entry.text.len() > 16 * 1024 * 1024
    {
        let oldest = store
            .iter()
            .min_by_key(|(_, v)| v.created)
            .map(|(k, _)| k.clone());
        if let Some(key) = oldest {
            store.remove(&key);
        } else {
            break;
        }
    }
    store.insert(key, entry);
    Ok(result)
}
fn history_record_path(
    record_path: &Path,
    record_offset: usize,
    offset: usize,
) -> Result<Value, String> {
    use base64::Engine;
    if crate::reasoning::private_at(record_path, record_offset as u64)? {
        return Err("Provider replay metadata is private; use the reasoning view".into());
    }
    if offset >= 8 * 1024 * 1024 {
        return Err("Large activity exceeds the 8 MiB reader limit; export the transcript".into());
    }
    let mut file = std::fs::File::open(record_path).map_err(|e| e.to_string())?;
    if record_offset > 0 {
        file.seek(SeekFrom::Start(record_offset as u64 - 1))
            .map_err(|e| e.to_string())?;
        let mut previous = [0];
        file.read_exact(&mut previous).map_err(|e| e.to_string())?;
        if previous[0] != b'\n' {
            return Err("recordOffset must identify a record boundary".into());
        }
    }
    file.seek(SeekFrom::Start(record_offset as u64))
        .map_err(|e| e.to_string())?;
    let mut first = [0];
    file.read_exact(&mut first).map_err(|e| e.to_string())?;
    if first[0] != b'{' {
        return Err("recordOffset must identify JSON activity".into());
    }
    file.seek(SeekFrom::Start(
        record_offset
            .checked_add(offset)
            .ok_or("Invalid activity offset")? as u64,
    ))
    .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take((32768usize.min(8 * 1024 * 1024 - offset)) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let eof = bytes
        .iter()
        .position(|b| *b == b'\n')
        .map(|n| {
            bytes.truncate(n + 1);
            true
        })
        .unwrap_or(false);
    if bytes.is_empty() {
        return Err("Activity is incomplete or no longer available".into());
    }
    Ok(
        json!({"recordOffset":record_offset,"offset":offset,"nextOffset":offset+bytes.len(),"eof":eof,"data":base64::engine::general_purpose::STANDARD.encode(bytes)}),
    )
}
fn browse_path(settings: &Settings, path: &str) -> Result<PathBuf, String> {
    let root = settings
        .workspace
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let requested = if path.is_empty() {
        root.clone()
    } else {
        let path = PathBuf::from(path);
        if path.is_absolute() {
            path
        } else {
            root.join(path)
        }
    };
    let resolved = requested.canonicalize().map_err(|e| e.to_string())?;
    let unrestricted =
        settings.security["profile"] == "unrestricted" && settings.security["sandbox"] == "off";
    if !unrestricted && !resolved.starts_with(&root) {
        return Err("Browsing is limited to the permitted workspace".into());
    }
    Ok(resolved)
}
struct Directory(*mut libc::DIR);
impl Drop for Directory {
    fn drop(&mut self) {
        unsafe {
            libc::closedir(self.0);
        }
    }
}
impl Directory {
    fn open(path: &std::path::Path) -> Result<Self, String> {
        use std::os::fd::{AsRawFd, FromRawFd};
        let mut file = std::fs::File::open("/").map_err(|e| e.to_string())?;
        for component in path.components() {
            if let std::path::Component::Normal(name) = component {
                use std::os::unix::ffi::OsStrExt;
                let name = std::ffi::CString::new(name.as_bytes()).map_err(|e| e.to_string())?;
                let fd = unsafe {
                    libc::openat(
                        file.as_raw_fd(),
                        name.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error().to_string());
                }
                file = unsafe { std::fs::File::from_raw_fd(fd) };
            }
        }
        use std::os::fd::IntoRawFd;
        let fd = file.into_raw_fd();
        let dir = unsafe { libc::fdopendir(fd) };
        if dir.is_null() {
            unsafe {
                libc::close(fd);
            }
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self(dir))
    }
    fn next(&self) -> Option<(String, libc::stat)> {
        for _ in 0..512 {
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                return None;
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
            let Ok(text) = name.to_str() else {
                continue;
            };
            if matches!(text, "." | "..") {
                continue;
            }
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            if unsafe {
                libc::fstatat(
                    libc::dirfd(self.0),
                    name.as_ptr(),
                    stat.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                continue;
            }
            return Some((text.to_string(), unsafe { stat.assume_init() }));
        }
        None
    }
}
fn browse(settings: &Settings, query: &HashMap<String, String>) -> Result<Value, String> {
    let path = browse_path(
        settings,
        query.get("path").map(String::as_str).unwrap_or(""),
    )?;
    let dir = Directory::open(&path)?;
    let offset = query
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0)
        .min(8192);
    let start = Instant::now();
    for _ in 0..offset {
        if dir.next().is_none() {
            break;
        }
    }
    let mut entries = Vec::new();
    let mut more = false;
    for _ in 0..257 {
        let Some((name, stat)) = dir.next() else {
            break;
        };
        if entries.len() == 256 {
            more = true;
            break;
        }
        let kind = match stat.st_mode & libc::S_IFMT {
            libc::S_IFDIR => "directory",
            libc::S_IFREG => "file",
            libc::S_IFLNK => "link",
            _ => "special",
        };
        entries.push(json!({"name":name,"kind":kind,"size":stat.st_size.max(0),"bytes":allocation_bytes(stat.st_blocks)}));
        if start.elapsed() > Duration::from_millis(150) {
            more = true;
            break;
        }
    }
    let scanned = entries.len();
    entries.sort_by(|a, b| {
        (a["kind"] != "directory", a["name"].as_str().unwrap_or(""))
            .cmp(&(b["kind"] != "directory", b["name"].as_str().unwrap_or("")))
    });
    let parent = path
        .parent()
        .filter(|p| browse_path(settings, &p.to_string_lossy()).is_ok())
        .map(|p| p.to_string_lossy().into_owned());
    Ok(
        json!({"path":path,"parent":parent,"entries":entries,"next":if more && offset+scanned<8192{Some(offset+scanned)}else{None},"limited":more,"limit":256}),
    )
}
fn disk_usage(settings: &Settings, path: &str) -> Result<Value, String> {
    let root = browse_path(settings, path)?;
    let start = Instant::now();
    let mut pending = VecDeque::from([(root.clone(), 0usize)]);
    let mut bytes = 0u64;
    let mut count = 0usize;
    let mut partial = false;
    use std::os::unix::fs::MetadataExt;
    let device = root.metadata().map_err(|e| e.to_string())?.dev();
    let mut visited = std::collections::HashSet::new();
    while let Some((path, depth)) = pending.pop_front() {
        let Ok(dir) = Directory::open(&path) else {
            partial = true;
            continue;
        };
        while let Some((name, stat)) = dir.next() {
            count += 1;
            if i128::from(stat.st_dev) != i128::from(device)
                || !visited.insert((stat.st_dev, stat.st_ino))
            {
                partial |= i128::from(stat.st_dev) != i128::from(device);
                if count >= 4096 || start.elapsed() >= Duration::from_millis(100) {
                    return Ok(json!({"path":root,"bytes":bytes,"entries":count,"partial":true}));
                }
                continue;
            }
            bytes = bytes.saturating_add(allocation_bytes(stat.st_blocks));
            if stat.st_mode & libc::S_IFMT == libc::S_IFDIR {
                if depth < 16 && pending.len() < 256 {
                    pending.push_back((path.join(name), depth + 1));
                } else {
                    partial = true;
                }
            }
            if count >= 4096 || start.elapsed() >= Duration::from_millis(100) {
                return Ok(json!({"path":root,"bytes":bytes,"entries":count,"partial":true}));
            }
        }
    }
    Ok(json!({"path":root,"bytes":bytes,"entries":count,"partial":partial}))
}

fn allocation_bytes(blocks: libc::blkcnt_t) -> u64 {
    u64::try_from(blocks.max(0))
        .unwrap_or(u64::MAX)
        .saturating_mul(512)
}
struct Artifact {
    created: Instant,
    html: Vec<u8>,
}
fn artifacts() -> &'static Mutex<HashMap<String, Artifact>> {
    static STORE: std::sync::OnceLock<Mutex<HashMap<String, Artifact>>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(Default::default)
}
fn create_artifact(session_path: &Path, html: &[u8]) -> Result<Value, String> {
    use ring::rand::SecureRandom;
    if !session_path.is_file() {
        return Err("Session is unavailable".into());
    }
    if html.is_empty() || html.len() > 512 * 1024 {
        return Err("Interactive HTML must be between 1 byte and 512 KiB".into());
    }
    std::str::from_utf8(html).map_err(|_| "Interactive HTML must be UTF-8")?;
    let mut random = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| "Artifact token unavailable")?;
    let token = crate::workspace::hash(&random);
    let mut store = artifacts()
        .lock()
        .map_err(|_| "Artifact storage unavailable")?;
    store.retain(|_, v| v.created.elapsed() < Duration::from_secs(600));
    while store.len() >= 16
        || store.values().map(|v| v.html.len()).sum::<usize>() + html.len() > 4 * 1024 * 1024
    {
        let oldest = store
            .iter()
            .min_by_key(|(_, v)| v.created)
            .map(|(k, _)| k.clone());
        if let Some(key) = oldest {
            store.remove(&key);
        } else {
            break;
        }
    }
    store.insert(
        token.clone(),
        Artifact {
            created: Instant::now(),
            html: html.to_vec(),
        },
    );
    Ok(json!({"token":token,"url":format!("/api/artifact?token={token}"),"expiresIn":600}))
}
fn artifact_document(stream: &mut TcpStream, token: &str) -> Result<(), String> {
    let html = {
        let mut store = artifacts()
            .lock()
            .map_err(|_| "Artifact storage unavailable")?;
        store.retain(|_, v| v.created.elapsed() < Duration::from_secs(600));
        store
            .get(token)
            .ok_or("Artifact expired; choose Run scripts again")?
            .html
            .clone()
    };
    // This response intentionally has its own policy, rather than trying to
    // relax the app's CSP from srcdoc. Both header and iframe sandbox omit
    // allow-same-origin: scripts receive an opaque origin, never host APIs.
    // Navigation by the frame itself is not an absolute no-network guarantee.
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nPermissions-Policy: camera=(), microphone=(), geolocation=(), payment=(), usb=(), clipboard-read=(), clipboard-write=()\r\nContent-Security-Policy: sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'\r\n\r\n",html.len()).map_err(|e|e.to_string())?;
    stream.write_all(&html).map_err(|e| e.to_string())
}
fn context_attachments(path: &Path) -> Result<Value, String> {
    // Context chips need metadata only, not a parse of the entire transcript.
    let bytes = crate::requests::bounded(&path.with_extension("meta.json"), 4 * 1024 * 1024)?;
    let meta: crate::polish::Metadata =
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let attachments=meta.attachments.iter().take(128).map(|a|json!({"path":a.path,"source":a.source,"bytes":a.text.len()+a.data.as_ref().map(|d|d.len()*3/4).unwrap_or(0),"mediaType":a.media_type})).collect::<Vec<_>>();
    Ok(json!({"attachments":attachments,"usage":null}))
}
// Upload storage is private, bounded per thread, and outside the project. An
// upload alone never enters model context; the actor's attach command does that.
fn upload(app: &App, query: &HashMap<String, String>, body: &[u8]) -> Result<Value, String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    static UPLOAD_LOCK: Mutex<()> = Mutex::new(());
    let _guard = UPLOAD_LOCK
        .lock()
        .map_err(|_| "Upload storage unavailable")?;
    let id = query.get("id").ok_or("Missing thread")?;
    let source_ref = query.get("sourceRef").map(String::as_str).unwrap_or("");
    let session_path = shared_thread_path(app, id, source_ref)?;
    let b = if source_ref.is_empty() {
        bridge(app, id)?
    } else {
        bridge_for_path(app, id, Some(&session_path))?
    };
    if b.feed
        .lock()
        .map_err(|_| "Thread state unavailable")?
        .snapshot["can_write"]
        != true
    {
        return Err("Read-only observer: take control before uploading".into());
    }
    if body.is_empty() {
        return Err("Attachment is empty".into());
    }
    let image = crate::polish::image_media_type(body).is_some();
    if !image && (body.len() > 32768 || std::str::from_utf8(body).is_err() || body.contains(&0)) {
        return Err("Choose an image up to 8 MiB or UTF-8 text up to 32 KiB".into());
    }
    let name = query
        .get("name")
        .map(String::as_str)
        .unwrap_or("attachment");
    let name: String = name
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .take(120)
        .collect();
    let token = crate::workspace::hash(&[name.as_bytes(), b"\0", body].concat());
    let dir = crate::web_commands::upload_dir(&session_path);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| e.to_string())?;
    Directory::open(&dir)?;
    let path = dir.join(&token);
    if !path.exists() {
        let mut count = 0;
        let mut bytes = 0u64;
        for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.take(65) {
            let entry = entry.map_err(|e| e.to_string())?;
            count += 1;
            bytes += entry.metadata().map_err(|e| e.to_string())?.len();
        }
        if count >= 64 || bytes + body.len() as u64 > 32 * 1024 * 1024 {
            return Err("Thread upload budget reached (64 files / 32 MiB)".into());
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| e.to_string())?;
        if let Err(error) = file.write_all(body).and_then(|_| file.sync_all()) {
            let _ = std::fs::remove_file(&path);
            return Err(error.to_string());
        }
    }
    Ok(
        json!({"token":token,"name":name,"bytes":body.len(),"kind":if image {"image"} else {"text"}}),
    )
}
fn edit_file(root: &Path, path: &str) -> Result<Value, String> {
    let root = root.to_path_buf();
    let file = PathBuf::from(path);
    let file = if file.is_absolute() {
        file
    } else {
        root.join(file)
    };
    let file = file.canonicalize().map_err(|e| e.to_string())?;
    let relative = file
        .strip_prefix(&root)
        .map_err(|_| "Editing is limited to the thread workspace")?;
    let relative = relative.to_str().ok_or("File path must be UTF-8")?;
    let bytes = crate::files::read_workspace_bytes(&root, relative)?;
    if bytes.len() > 32768 {
        return Err("Browser editing is limited to 32 KiB text files".into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "Only UTF-8 text files can be edited")?;
    if text.contains('\0') {
        return Err("Binary files cannot be edited as text".into());
    }
    Ok(
        json!({"path":relative,"text":text,"revision":crate::files::revision(&bytes),"maxBytes":32768}),
    )
}
fn preview_file(root: &Path, path: &str) -> Result<(String, Vec<u8>), String> {
    preview_path(root, path)
}
fn preview_attachment_at(
    data_root: &Path,
    id: &str,
    attachment: &str,
) -> Result<(String, Vec<u8>), String> {
    crate::shared_attachments::read_thread(data_root, id, attachment)
        .map(|(kind, bytes)| (kind.to_owned(), bytes))
        .map_err(|_| "Image attachment unavailable".into())
}
fn preview_path(root: &std::path::Path, path: &str) -> Result<(String, Vec<u8>), String> {
    let requested = PathBuf::from(path);
    let file = if requested.is_absolute() {
        requested
    } else {
        root.join(requested)
    }
    .canonicalize()
    .map_err(|e| e.to_string())?;
    if !file.starts_with(root) {
        return Err("File previews are limited to the thread workspace".into());
    }
    let relative = file.strip_prefix(root).map_err(|_| "File path rejected")?;
    let bytes = crate::files::read_workspace_bytes(
        root,
        relative.to_str().ok_or("File path must be UTF-8")?,
    )?;
    if bytes.starts_with(b"%PDF-") {
        return Ok(("application/pdf".into(), bytes));
    }
    if let Some(mime) = crate::polish::image_media_type(&bytes) {
        let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
        if u64::from(width) * u64::from(height) > 16_000_000 {
            return Err("Image preview exceeds 16 million pixels".into());
        }
        return Ok((mime.into(), bytes));
    }
    if bytes.len() > 512 * 1024 {
        return Err("Text preview exceeds 512 KiB; inspect it with the read tool".into());
    }
    std::str::from_utf8(&bytes).map_err(|_| "Binary file cannot be previewed as text")?;
    Ok(("text/plain; charset=utf-8".into(), bytes))
}
fn event_stream_requires_reset(cursor: u64, current: u64, oldest: Option<u64>) -> bool {
    cursor == 0
        || cursor > current
        || oldest.is_some_and(|oldest| cursor.saturating_add(1) < oldest)
}

fn event_stream(mut stream: TcpStream, b: Arc<Bridge>, since: u64) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;
    let mut cursor = since;
    loop {
        let mut f = b.feed.lock().unwrap();
        if f.seq <= cursor && f.connected {
            f = b
                .changed
                .wait_timeout(f, Duration::from_secs(15))
                .unwrap()
                .0;
        }
        if crate::desktop::stopping() {
            return Ok(());
        }
        let reset =
            event_stream_requires_reset(cursor, f.seq, f.events.front().map(|(seq, _, _)| *seq));
        let data = if reset {
            json!({"reset":true,"cursor":f.seq,"active":f.active,"control":f.snapshot,"interaction":f.interaction,"live":if f.active{f.live.iter().cloned().collect::<Vec<_>>()}else{Vec::new()},"liveClipped":f.live_clipped})
        } else {
            json!({"cursor":f.seq,"events":f.events.iter().filter(|(seq,_,_)|*seq>cursor).map(|(_,v,_)|v).collect::<Vec<_>>()})
        };
        cursor = f.seq;
        let connected = f.connected;
        drop(f);
        write!(stream, "id: {}:{cursor}\ndata: {data}\n\n", b.epoch)?;
        stream.flush()?;
        if !connected {
            return Ok(());
        }
    }
}
fn handle(stream: TcpStream, app: Arc<App>, https_ingress: bool) -> Result<(), String> {
    handle_with_transport(
        stream,
        app,
        https_ingress,
        secret_transport_available(),
        true,
    )
}

fn handle_with_transport(
    mut stream: TcpStream,
    app: Arc<App>,
    https_ingress: bool,
    transport_active: bool,
    owner_capability_enabled: bool,
) -> Result<(), String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut r = match request(&mut stream) {
        Ok(r) => r,
        Err(e) => {
            let _ = json_response(&mut stream, 400, json!({"error":e}));
            return Ok(());
        }
    };
    let url = url::Url::parse(&format!("http://gateway{}", r.path)).map_err(|e| e.to_string())?;
    let query: HashMap<String, String> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let path = url.path();
    if path == "/api/secret"
        && !secret_submission_allowed(
            https_ingress,
            transport_active,
            owner_capability_enabled && secret_owner_authenticated(&app.settings, &r),
            &app.settings,
            &r,
        )
    {
        zeroize::Zeroize::zeroize(&mut r.body);
        return json_response(
            &mut stream,
            403,
            json!({"error":"Secret entry requires HTTPS and the private owner secret-entry link"}),
        )
        .map_err(|e| e.to_string());
    }
    if path == "/api/local" && !app.settings.local && r.method == "POST" {
        if (https_ingress && !transport_active)
            || !same_origin_owner_unlock(&app.settings, &r, https_ingress)
            || !proxy_authorized(&app.settings, &r)
        {
            return json_response(
                &mut stream,
                403,
                json!({"error":"Secret unlock requires the authenticated HTTPS endpoint"}),
            )
            .map_err(|e| e.to_string());
        }
        let bootstrap_body = zeroize::Zeroizing::new(std::mem::take(&mut r.body));
        let mut value: Value = serde_json::from_slice(&bootstrap_body)
            .map_err(|_| "Invalid owner capability request")?;
        drop(bootstrap_body);
        let token = match value["token"].take() {
            Value::String(token) => zeroize::Zeroizing::new(token),
            _ => {
                return json_response(
                    &mut stream,
                    403,
                    json!({"error":"Invalid owner capability"}),
                )
                .map_err(|e| e.to_string());
            }
        };
        let request_origin = request_origin(&app.settings, &r).ok_or("Origin rejected")?;
        let secret_unlock = https_ingress
            && capability_matches(
                &bootstrap_token(&app.settings, "secret", &request_origin),
                &token,
            );
        let access_unlock = owner_bootstrap_matches(&app.settings, &request_origin, &token);
        if !secret_unlock && !access_unlock {
            return json_response(
                &mut stream,
                403,
                json!({"error":"Invalid owner capability"}),
            )
            .map_err(|e| e.to_string());
        }
        return json_response(
            &mut stream,
            200,
            json!({
                "ownerCapability":owner_access_capability(&app.settings, &request_origin),
                "secretCapability":if secret_unlock { Some(secret_submission_capability(&app.settings)) } else { None }
            }),
        )
        .map_err(|e| e.to_string());
    }
    if path == "/api/local" && app.settings.local && r.method == "POST" {
        let expected = origin(&app.settings);
        let Some(expected_authority) = origin_authority(&expected) else {
            return json_response(&mut stream, 403, json!({"error":"Origin rejected"}))
                .map_err(|e| e.to_string());
        };
        if r.headers.get("host").map(String::as_str) != Some(expected_authority)
            || r.headers.get("origin") != Some(&expected)
        {
            return json_response(&mut stream, 403, json!({"error":"Origin rejected"}))
                .map_err(|e| e.to_string());
        }
        let v: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
        if v["token"] != app.settings.token {
            return json_response(&mut stream, 403, json!({"error":"Access rejected"}))
                .map_err(|e| e.to_string());
        }
        return response(
            &mut stream,
            200,
            "application/json",
            b"{}",
            &format!(
                "Set-Cookie: gc_local={}; HttpOnly; SameSite=Strict; Path=/\r\n",
                app.settings.token
            ),
            "no-store",
        )
        .map_err(|e| e.to_string());
    }
    let is_asset = !path.starts_with("/api/");
    let scoped_artifact = path == "/api/artifact" && r.method == "GET";
    if if is_asset || scoped_artifact {
        !app.settings.local && !proxy_authorized(&app.settings, &r)
    } else {
        !authorized(&app.settings, &r)
    } {
        if matches!(path, "/api/secret" | "/api/settings") {
            zeroize::Zeroize::zeroize(&mut r.body);
        }
        return json_response(
            &mut stream,
            403,
            json!({"error":"Open the private Connect owner link from the host terminal to authenticate this workspace","ownerAuthRequired":true,"connectCommand":crate::cli::connect_command()}),
        )
        .map_err(|e| e.to_string());
    }
    if (path.starts_with("/api/desktop/")
        || matches!(
            path,
            "/api/settings" | "/api/thread-preferences" | "/api/agent/stop" | "/api/agent/send"
        ))
        && !same_origin_desktop_mutation(&app.settings, &r)
    {
        if path == "/api/settings" {
            zeroize::Zeroize::zeroize(&mut r.body);
        }
        return json_response(
            &mut stream,
            403,
            json!({"error":match path {
                "/api/settings" => "Settings changes require the same authenticated origin",
                "/api/thread-preferences" => "Conversation changes require the same authenticated origin",
                "/api/agent/stop" | "/api/agent/send" => "Agent actions require the same authenticated origin",
                _ => "Desktop actions require the same authenticated origin",
            }}),
        )
        .map_err(|e| e.to_string());
    }
    if is_asset {
        if r.method != "GET" {
            return Err("Unsupported method".into());
        }
        let file = if path == "/" {
            app.settings.assets.join("index.html")
        } else {
            app.settings.assets.join(path.trim_start_matches('/'))
        };
        let file = file.canonicalize().map_err(|_| "Asset not found")?;
        if !file.starts_with(&app.settings.assets) {
            return Err("Asset path rejected".into());
        }
        let kind = match file.extension().and_then(|s| s.to_str()).unwrap_or("") {
            "html" => "text/html; charset=utf-8",
            "js" | "mjs" => "text/javascript",
            "css" => "text/css",
            "json" | "webmanifest" => "application/manifest+json",
            "svg" => "image/svg+xml",
            "png" => "image/png",
            "woff2" => "font/woff2",
            "woff" => "font/woff",
            "ttf" => "font/ttf",
            _ => "application/octet-stream",
        };
        let gzip = file.with_file_name(format!(
            "{}.gz",
            file.file_name().unwrap().to_string_lossy()
        ));
        let zipped = r
            .headers
            .get("accept-encoding")
            .is_some_and(|s| s.split(',').any(|s| s.trim() == "gzip"))
            && gzip.is_file();
        let data = crate::requests::bounded(if zipped { &gzip } else { &file }, 16 * 1024 * 1024)?;
        let cache = shell_asset_cache_control(path, query.contains_key("version"));
        return response(
            &mut stream,
            200,
            kind,
            &data,
            if zipped {
                "Content-Encoding: gzip\r\nVary: Accept-Encoding\r\n"
            } else {
                ""
            },
            cache,
        )
        .map_err(|e| e.to_string());
    }
    if path == "/api/artifact" && r.method == "GET" {
        let result = artifact_document(
            &mut stream,
            query.get("token").map(String::as_str).unwrap_or(""),
        );
        return match result {
            Ok(()) => Ok(()),
            Err(error) => {
                json_response(&mut stream, 410, json!({"error":error})).map_err(|e| e.to_string())
            }
        };
    }
    if path == "/api/export" && r.method == "GET" {
        let result = (|| -> Result<Vec<u8>, String> {
            let path = readable_thread_path(
                &app,
                query.get("id").ok_or("Missing thread")?,
                query.get("sourceRef").map(String::as_str).unwrap_or(""),
            )?;
            crate::requests::bounded(&path, 64 * 1024 * 1024)?;
            let session = crate::session::Session::open_readonly(
                &crate::config::data_dir(),
                path.to_str().ok_or("Invalid session path")?,
            )
            .map_err(|e| e.to_string())?;
            Ok(
                crate::export::markdown(&session, false, &crate::export::raw_records(&session))
                    .into_bytes(),
            )
        })();
        return match result {
            Ok(bytes) => response(
                &mut stream,
                200,
                "text/markdown; charset=utf-8",
                &bytes,
                "Content-Disposition: attachment; filename=glass-transcript.md\r\n",
                "no-store",
            )
            .map_err(|e| e.to_string()),
            Err(error) => {
                json_response(&mut stream, 400, json!({"error":error})).map_err(|e| e.to_string())
            }
        };
    }
    if path == "/api/file" && r.method == "GET" {
        let result = (|| {
            if let Some(workspace) = query.get("workspace") {
                let root = browse_path(&app.settings, workspace)?;
                preview_path(&root, query.get("path").ok_or("Missing file path")?)
            } else {
                preview_file(
                    &shared_thread_workspace(
                        &app,
                        &shared_thread_path(
                            &app,
                            query.get("id").ok_or("Missing thread")?,
                            query.get("sourceRef").map(String::as_str).unwrap_or(""),
                        )?,
                    )?,
                    query.get("path").ok_or("Missing file path")?,
                )
            }
        })();
        match result {
            Ok((kind, body)) => {
                return response(&mut stream, 200, &kind, &body, "", "no-store")
                    .map_err(|e| e.to_string());
            }
            Err(e) => {
                return json_response(&mut stream, 400, json!({"error":e}))
                    .map_err(|e| e.to_string());
            }
        }
    }
    if path == "/api/attachment" && r.method == "GET" {
        let id = query.get("id").map(String::as_str).unwrap_or_default();
        let session_path = shared_thread_path(
            &app,
            id,
            query.get("sourceRef").map(String::as_str).unwrap_or(""),
        )?;
        let result = preview_attachment_at(
            session_path.parent().ok_or("Session has no parent")?,
            id,
            query
                .get("attachment")
                .map(String::as_str)
                .unwrap_or_default(),
        );
        return match result {
            Ok((kind, body)) => {
                response(&mut stream, 200, &kind, &body, "", "no-store").map_err(|e| e.to_string())
            }
            Err(error) => {
                json_response(&mut stream, 404, json!({"error":error})).map_err(|e| e.to_string())
            }
        };
    }
    if path == "/api/desktop/stream" && r.method == "GET" {
        let width = query
            .get("width")
            .map(|value| value.parse::<u32>().map_err(|_| "Invalid stream width"))
            .transpose();
        let width = match width {
            Ok(Some(width @ 320..=1280)) => width,
            Ok(None) => 1280,
            Ok(Some(_)) | Err(_) => {
                return json_response(
                    &mut stream,
                    400,
                    json!({"error":"Stream width must be between 320 and 1280 pixels"}),
                )
                .map_err(|e| e.to_string());
            }
        };
        return desktop_stream(&mut stream, &app.desktop, width);
    }
    if path == "/api/desktop/updates" && r.method == "POST" {
        return match app.desktop.frame_updates(&r.body) {
            Ok(Some(value)) => json_response(&mut stream, 200, value).map_err(|e| e.to_string()),
            Ok(None) => response(&mut stream, 204, "application/json", b"", "", "no-store")
                .map_err(|e| e.to_string()),
            Err(_) => json_response(
                &mut stream,
                409,
                json!({"error":"Desktop update checkpoint is unavailable; refresh desktop status"}),
            )
            .map_err(|e| e.to_string()),
        };
    }
    if path == "/api/desktop/frame" && r.method == "GET" {
        return desktop_frame(&mut stream, &app.desktop);
    }
    if path == "/api/agent-events" && r.method == "GET" {
        let id = query.get("id").ok_or("Missing thread")?;
        let session_path = shared_thread_path(
            &app,
            id,
            query.get("sourceRef").map(String::as_str).unwrap_or(""),
        )?;
        if session_path.parent() != crate::config::data_dir().canonicalize().ok().as_deref()
            && crate::config::data_dir()
                .join(format!("{id}.jsonl"))
                .is_file()
        {
            return Err("Teammate state is ambiguous for this shared session reference".into());
        }
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n").map_err(|e|e.to_string())?;
        let mut revision = u64::MAX;
        while !crate::desktop::stopping() {
            match crate::team::client(id, &json!({"action":"watch","since":revision})) {
                Ok(value) => {
                    let next = value["revision"].as_u64().unwrap_or(0);
                    if next != revision {
                        write!(stream, "data: {}\n\n", json!({"revision":next}))
                            .map_err(|e| e.to_string())?;
                        revision = next;
                    } else {
                        write!(stream, ": heartbeat\n\n").map_err(|e| e.to_string())?;
                    }
                    if value["closed"] == true {
                        break;
                    }
                }
                Err(_) => {
                    write!(stream, "data: {{\"offline\":true}}\n\n").map_err(|e| e.to_string())?;
                    break;
                }
            }
        }
        return Ok(());
    }
    if path == "/api/desktop/status" && r.method == "GET" {
        return json_response(&mut stream, 200, app.desktop.status()).map_err(|e| e.to_string());
    }
    if path == "/api/desktop/session" && r.method == "POST" {
        let result = (|| {
            let value: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            match value["action"].as_str() {
                Some("start") => match (value["environment"].as_str(), value["lifecycle"].as_str())
                {
                    (None, None) => app.desktop.start(),
                    (Some(environment), Some(lifecycle)) => {
                        app.desktop.start_selected(environment, lifecycle)
                    }
                    _ => Err("environment and lifecycle must be supplied together".into()),
                },
                Some("stop") => app.desktop.stop(),
                _ => Err("action must be start or stop".into()),
            }
        })();
        return match result {
            Ok(value) => json_response(&mut stream, 200, value).map_err(|e| e.to_string()),
            Err(error) => {
                json_response(&mut stream, 400, json!({"error":error})).map_err(|e| e.to_string())
            }
        };
    }
    if path == "/api/desktop/profile" && r.method == "POST" {
        let result = (|| {
            let value: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            if value["action"].as_str() != Some("delete") {
                return Err("action must be delete".to_owned());
            }
            let profile_id = value["profileId"].as_str().ok_or("profileId is required")?;
            app.desktop.delete_profile(profile_id)
        })();
        return match result {
            Ok(value) => json_response(&mut stream, 200, value).map_err(|e| e.to_string()),
            Err(error) => {
                let status =
                    if error == "Stop the reusable desktop before deleting its saved profile" {
                        409
                    } else {
                        400
                    };
                json_response(&mut stream, status, json!({"error":error}))
                    .map_err(|e| e.to_string())
            }
        };
    }
    if path == "/api/desktop/lease" && r.method == "POST" {
        let result = (|| {
            let value: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            app.desktop.set_lease_for_session(
                value["action"].as_str().ok_or("Missing action")?,
                value["sessionId"].as_str(),
            )
        })();
        return match result {
            Ok(value) => json_response(&mut stream, 200, value).map_err(|e| e.to_string()),
            Err(error) => {
                json_response(&mut stream, 400, json!({"error":error})).map_err(|e| e.to_string())
            }
        };
    }
    if path == "/api/desktop/input" && r.method == "POST" {
        let result = serde_json::from_slice::<Value>(&r.body)
            .map_err(|e| crate::desktop::InputError::Display(e.to_string()))
            .and_then(|value| app.desktop.input(crate::desktop::Lease::Human, &value));
        return match result {
            Ok(value) => json_response(&mut stream, 200, value).map_err(|e| e.to_string()),
            Err(error) => json_response(
                &mut stream,
                if error.lease().is_some() { 409 } else { 400 },
                json!({"error":error.message(),"lease":error.lease()}),
            )
            .map_err(|e| e.to_string()),
        };
    }
    let result: Result<Value, String> = (|| match (r.method.as_str(), path) {
        ("GET", "/api/status") => Ok(
            json!({"workspace":app.settings.workspace,"remote":!app.settings.local,"name":"Glass","protocolVersion":CONNECT_PROTOCOL_VERSION,"capabilities":CONNECT_CAPABILITIES,"web_workflows":1,"interactive_artifacts":1,"connectCommand":crate::cli::connect_command(),"secret_submission_unlocked":https_ingress && secret_owner_authenticated(&app.settings, &r),"profile":crate::sandbox::permission_profile_label(),"security":app.settings.security}),
        ),
        ("GET", "/api/diagnostics") => {
            let selected = query
                .get("id")
                .map(|id| {
                    shared_thread_path(
                        &app,
                        id,
                        query.get("sourceRef").map(String::as_str).unwrap_or(""),
                    )
                })
                .transpose()?;
            let workspace = selected
                .as_ref()
                .map(|path| shared_metadata(&app, path).map(|m| m.workspace))
                .transpose()?
                .unwrap_or_else(|| app.settings.workspace.clone());
            let mut report = crate::suite_diagnostics::snapshot(&app.cfg, &workspace);
            report["gateway"] = json!({"httpsActive":app.settings.https_active,"local":app.settings.local,"clients":app.clients.load(Ordering::Relaxed),"bridgeStatus":"busy","bridgeSamples":[]});
            if let Ok(bridges) = app.bridges.try_lock() {
                let states=bridges.values().filter_map(|b|b.feed.try_lock().ok()).map(|feed|json!({"connected":feed.connected,"active":feed.active,"eventCount":feed.events.len(),"eventBytes":feed.bytes,"liveCount":feed.live.len(),"liveClipped":feed.live_clipped,"interactionPending":feed.interaction.is_some()})).take(32).collect::<Vec<_>>();
                report["gateway"]["bridgeStatus"] = json!(if states.len() == bridges.len() {
                    "available"
                } else {
                    "partial"
                });
                report["gateway"]["bridgeCount"] = json!(bridges.len());
                report["gateway"]["bridgeSamples"] = json!(states);
            }
            report["session"] = selected
                .as_ref()
                .map(|p| crate::suite_diagnostics::session(p))
                .unwrap_or_else(|| json!({"status":"not_selected"}));
            Ok(report)
        }
        ("GET", "/api/settings") => crate::web_settings::snapshot(),
        ("POST", "/api/settings") => {
            let parsed = serde_json::from_slice::<Value>(&r.body);
            zeroize::Zeroize::zeroize(&mut r.body);
            let mut value = parsed.map_err(|_| "Invalid settings request")?;
            let outcome = crate::web_settings::update(&value);
            if let Some(Value::String(secret)) = value.get_mut("secret") {
                zeroize::Zeroize::zeroize(secret);
            }
            outcome
        }
        ("GET", "/api/commands") => Ok(json!({"commands":crate::web_commands::catalogue(None)})),
        ("POST", "/api/upgrade") => {
            let value: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            let id = value["id"].as_str().ok_or("Missing thread")?;
            let source_ref = value["sourceRef"].as_str().unwrap_or("");
            let session_path = shared_thread_path(&app, id, source_ref)?;
            if value["confirmed"] != true {
                return Err(
                    "Confirm restarting this thread runtime and its owned background work".into(),
                );
            }
            let current = bridge_for_path(&app, id, Some(&session_path))?;
            {
                let feed = current
                    .feed
                    .lock()
                    .map_err(|_| "Thread state unavailable")?;
                if feed.active || feed.interaction.is_some() {
                    return Err(
                        "Finish or cancel the active work before restarting its runtime".into(),
                    );
                }
                if feed.snapshot["can_write"] != true {
                    return Err("Take control before restarting the thread runtime".into());
                }
            }
            current.send(&json!({"t":"stop"}))?;
            let socket = shared_socket_path(id, &session_path);
            let lock = session_path.with_extension("writer.lock");
            let started = Instant::now();
            loop {
                if !socket.exists() {
                    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
                    if let Ok(file) = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(&lock)
                        && unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }
                            == 0
                    {
                        break;
                    }
                }
                if started.elapsed() > Duration::from_secs(5) {
                    return Err("The runtime is still finishing. No process was killed; reconnect after it settles.".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            app.bridges
                .lock()
                .map_err(|_| "Thread connections unavailable")?
                .remove(&session_path.to_string_lossy().into_owned());
            let next = bridge_for_path(&app, id, Some(&session_path))?;
            next.send(&json!({"t":"control","action":"claim"}))?;
            Ok(json!({"upgraded":true,"thread":id,"history_preserved":true}))
        }
        ("POST", "/api/command") => {
            let value: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            let id = value["id"].as_str().ok_or("Missing thread")?;
            let name = crate::actions::canonical(value["name"].as_str().ok_or("Missing command")?);
            let path = shared_thread_path(&app, id, value["sourceRef"].as_str().unwrap_or(""))?;
            if !crate::web_commands::readonly(name)
                && !(name == "todo" && crate::web_commands::inspect_only(name, &value["values"]))
            {
                return Err("This command requires the session control channel".into());
            }
            let session = crate::session::Session::open_readonly(
                &crate::config::data_dir(),
                path.to_str().ok_or("Invalid session path")?,
            )
            .map_err(|e| e.to_string())?;
            let mut cfg = app.cfg.clone();
            cfg.workspace = crate::polish::metadata(&session).workspace;
            crate::web_commands::inspect_request(name, &value["values"], &session, &cfg)
                .map(crate::web_commands::bounded_result)
        }
        ("POST", "/api/artifact") => create_artifact(
            &shared_thread_path(
                &app,
                query.get("id").ok_or("Missing thread")?,
                query.get("sourceRef").map(String::as_str).unwrap_or(""),
            )?,
            &r.body,
        ),
        ("GET", "/api/context") => context_attachments(&shared_thread_path(
            &app,
            query.get("id").ok_or("Missing thread")?,
            query.get("sourceRef").map(String::as_str).unwrap_or(""),
        )?),
        ("POST", "/api/upload") => upload(&app, &query, &r.body),
        ("GET", "/api/edit") => edit_file(
            &shared_thread_workspace(
                &app,
                &shared_thread_path(
                    &app,
                    query.get("id").ok_or("Missing thread")?,
                    query.get("sourceRef").map(String::as_str).unwrap_or(""),
                )?,
            )?,
            query.get("path").ok_or("Missing file path")?,
        ),
        ("GET", "/api/changes") => {
            let id = query.get("id").ok_or("Missing thread")?;
            let source_path = shared_thread_path(
                &app,
                id,
                query.get("sourceRef").map(String::as_str).unwrap_or(""),
            )?;
            let mut cfg = app.cfg.clone();
            cfg.workspace = shared_thread_workspace(&app, &source_path)?;
            crate::web_commands::changes(&cfg)
        }
        ("GET", "/api/browse") => browse(&app.settings, &query),
        ("GET", "/api/usage") => {
            disk_usage(&app.settings, query.get("path").ok_or("Missing directory")?)
        }
        ("GET", "/api/threads") => Ok(crate::navigation::inspect_web(
            &app.settings.workspace,
            query
                .get("offset")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0),
            query.get("q").map(String::as_str).unwrap_or(""),
            query.get("project").map(String::as_str).unwrap_or(""),
            query.get("id").map(String::as_str).unwrap_or(""),
            query.get("sourceRef").map(String::as_str).unwrap_or(""),
            query.get("archived").and_then(|value| value.parse().ok()),
        )),
        ("POST", "/api/thread-preferences") => {
            let request: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            let id = request["id"].as_str().ok_or("Missing thread")?;
            let path = readable_thread_path(&app, id, request["sourceRef"].as_str().unwrap_or(""))?;
            crate::navigation::update_thread(&path, &request)
        }
        ("GET", "/api/agents") => {
            let id = query.get("id").ok_or("Missing thread")?;
            agent_owner_path(
                &app,
                id,
                query.get("sourceRef").map(String::as_str).unwrap_or(""),
            )?;
            crate::team::client(id, &json!({"action":"list"}))
        }
        ("GET", "/api/agent") => {
            let id = query.get("id").ok_or("Missing thread")?;
            agent_owner_path(
                &app,
                id,
                query.get("sourceRef").map(String::as_str).unwrap_or(""),
            )?;
            crate::team::client(
                id,
                &json!({"action":"transcript","id":query.get("agent").ok_or("Missing agent")?,"before":query.get("before").and_then(|v|v.parse::<u64>().ok()),"view":query.get("view")}),
            )
        }
        ("POST", "/api/agent/stop" | "/api/agent/send") => agent_control(&app, path, &r.body),
        ("GET", "/api/activity-location") => activity_location(
            &readable_thread_path(
                &app,
                query.get("id").ok_or("Missing thread")?,
                query.get("sourceRef").map(String::as_str).unwrap_or(""),
            )?,
            query
                .get("recordOffset")
                .and_then(|v| v.parse().ok())
                .ok_or("Missing recordOffset")?,
        ),
        ("GET", "/api/activity-text") => activity_text(
            &readable_thread_path(
                &app,
                query.get("id").ok_or("Missing thread")?,
                query.get("sourceRef").map(String::as_str).unwrap_or(""),
            )?,
            query
                .get("recordOffset")
                .and_then(|v| v.parse().ok())
                .ok_or("Missing recordOffset")?,
            query
                .get("offset")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            query.get("expected").map(String::as_str).unwrap_or(""),
        ),
        ("GET", "/api/history-record") => history_record_path(
            &readable_thread_path(
                &app,
                query.get("id").ok_or("Missing thread")?,
                query.get("sourceRef").map(String::as_str).unwrap_or(""),
            )?,
            query
                .get("recordOffset")
                .and_then(|v| v.parse().ok())
                .ok_or("Missing recordOffset")?,
            query
                .get("offset")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        ),
        ("GET", "/api/history") => {
            let path = readable_thread_path(
                &app,
                query.get("id").ok_or("Missing thread")?,
                query.get("sourceRef").map(String::as_str).unwrap_or(""),
            )?;
            let before = query
                .get("before")
                .and_then(|s| s.parse().ok())
                .unwrap_or(usize::MAX);
            if query.get("view").is_some_and(|view| view == "chat") {
                chat_history(&path, before)
            } else {
                history_path(
                    &path,
                    before,
                    query.get("compact").is_some_and(|value| value == "1"),
                )
            }
        }
        ("GET", "/api/events") => {
            let id = query.get("id").ok_or("Missing thread")?;
            let source_ref = query.get("sourceRef").map(String::as_str).unwrap_or("");
            let session_path = shared_thread_path(&app, id, source_ref)?;
            let b = if source_ref.is_empty() {
                bridge(&app, id)?
            } else {
                bridge_for_path(&app, id, Some(&session_path))?
            };
            let since = r
                .headers
                .get("last-event-id")
                .and_then(|id| id.split_once(':'))
                .and_then(|(epoch, seq)| {
                    (epoch.parse::<u64>().ok() == Some(b.epoch))
                        .then(|| seq.parse::<u64>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            let cloned = stream.try_clone().map_err(|e| e.to_string())?;
            event_stream(cloned, b, since).map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
        ("POST", "/api/open") => {
            let v: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            let id = v["id"].as_str().ok_or("Missing thread")?;
            let source_ref = v["sourceRef"].as_str().unwrap_or("");
            let session_path = shared_thread_path(&app, id, source_ref)?;
            let b = if source_ref.is_empty() {
                bridge(&app, id)?
            } else {
                bridge_for_path(&app, id, Some(&session_path))?
            };
            let metadata = shared_metadata(&app, &session_path)?;
            let (origin, origin_label) = match metadata.origin {
                Some(crate::polish::SessionOrigin::Glass) => (Some("glass"), "Created in Glass"),
                Some(crate::polish::SessionOrigin::Gc) => (Some("gc"), "Created in GC"),
                None => (None, "Unknown origin"),
            };
            Ok(
                json!({"connected":true,"session":id,"sourceRef":session_path,
                "origin":origin,"originLabel":origin_label,
                "activeOwner":if b.feed.lock().unwrap().connected {"Connect"} else {"unknown"}}),
            )
        }
        ("POST", "/api/close") => {
            let v: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            let id = v["id"].as_str().ok_or("Missing thread")?;
            let source_ref = v["sourceRef"].as_str().unwrap_or("");
            let session_path = shared_thread_path(&app, id, source_ref)?;
            let b = if source_ref.is_empty() {
                bridge(&app, id)?
            } else {
                bridge_for_path(&app, id, Some(&session_path))?
            };
            b.release_idle()?;
            let start = Instant::now();
            loop {
                if !b.closing.load(Ordering::Acquire) {
                    return Err(format!(
                        "session_active_elsewhere: {}",
                        b.feed
                            .lock()
                            .map_err(|_| "Session state unavailable")?
                            .snapshot["releaseError"]
                            .as_str()
                            .unwrap_or("Conversation cannot be released yet")
                    ));
                }
                if !b
                    .feed
                    .lock()
                    .map_err(|_| "Session state unavailable")?
                    .connected
                {
                    break;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    return Err(
                        "Connect is still releasing the idle conversation; retry after it settles."
                            .into(),
                    );
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let key = session_path.to_string_lossy().into_owned();
            app.bridges
                .lock()
                .map_err(|_| "Thread connections unavailable")?
                .remove(&key);
            let metadata = shared_metadata(&app, &session_path)?;
            let (origin, origin_label) = match metadata.origin {
                Some(crate::polish::SessionOrigin::Glass) => (Some("glass"), "Created in Glass"),
                Some(crate::polish::SessionOrigin::Gc) => (Some("gc"), "Created in GC"),
                None => (None, "Unknown origin"),
            };
            Ok(json!({"closed":true,"session":id,"sourceRef":session_path,
                "origin":origin,"originLabel":origin_label}))
        }
        ("POST", "/api/new") => {
            let request: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            let workspace =
                browse_path(&app.settings, request["workspace"].as_str().unwrap_or(""))?;
            Directory::open(&workspace)?;
            let session = crate::session::Session::create(&crate::config::data_dir())
                .map_err(|e| e.to_string())?;
            crate::polish::bind(&session, &workspace)?;
            Ok(json!({"id":session.id}))
        }
        ("POST", "/api/send") => {
            let value: Value = serde_json::from_slice(&r.body).map_err(|e| e.to_string())?;
            let id = value["id"].as_str().ok_or("Missing thread")?;
            let message = &value["message"];
            if !matches!(
                message["t"].as_str(),
                Some(
                    "prompt"
                        | "steer"
                        | "cancel"
                        | "cancel_command"
                        | "control"
                        | "answer"
                        | "command"
                )
            ) {
                return Err("Unsupported command".into());
            }
            let source_ref = value["sourceRef"].as_str().unwrap_or("");
            let session_path = shared_thread_path(&app, id, source_ref)?;
            let b = if source_ref.is_empty() {
                bridge(&app, id)?
            } else {
                bridge_for_path(&app, id, Some(&session_path))?
            };
            b.send(message)?;
            Ok(json!({"sent":true,"note":"Session acknowledgment determines durable acceptance"}))
        }
        ("POST", "/api/secret") => {
            let raw_body = std::mem::take(&mut r.body);
            let mut value: Value =
                serde_json::from_slice(&raw_body).map_err(|_| "Invalid secret submission")?;
            // Move the submitted value out of serde_json's ordinary String
            // storage before any validation can return early. The request
            // bytes and this owned string are both zeroized on every path.
            let secret = match value
                .as_object_mut()
                .and_then(|object| object.remove("secret"))
            {
                Some(Value::String(secret)) => zeroize::Zeroizing::new(secret),
                _ => return Err("Secret must contain 1..=4096 bytes".into()),
            };
            if value.as_object().is_none_or(|object| {
                object
                    .keys()
                    .any(|key| !matches!(key.as_str(), "id" | "interactionId" | "sourceRef"))
            }) {
                return Err("Secret submission contains unsupported fields".into());
            }
            let id = value["id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or("Missing thread")?
                .to_owned();
            let interaction_id = value["interactionId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or("Missing secret request")?
                .to_owned();
            if secret.trim().is_empty()
                || secret.len() > 4096
                || secret.chars().any(char::is_control)
            {
                return Err("Secret must contain 1..=4096 bytes".into());
            }
            let source_ref = value["sourceRef"].as_str().unwrap_or("");
            let session_path = shared_thread_path(&app, &id, source_ref)?;
            let bridge = if source_ref.is_empty() {
                bridge(&app, &id)?
            } else {
                bridge_for_path(&app, &id, Some(&session_path))?
            };
            let mut feed = bridge
                .feed
                .lock()
                .map_err(|_| "Session state unavailable")?;
            if feed.snapshot["can_write"] != true {
                return Err("Take control before entering a secret".into());
            }
            let pending = feed
                .interaction
                .as_ref()
                .filter(|interaction| {
                    interaction["id"] == interaction_id
                        && interaction["request"]["kind"] == "secret"
                })
                .is_some();
            if !pending {
                return Err("That secret request is no longer active".into());
            }
            // Reserve the pending interaction while holding the feed lock.
            // Keep it visible until the worker acknowledges acceptance so a
            // failed or stale bridge write cannot silently discard the prompt.
            if feed.secret_submission.as_deref() == Some(&interaction_id) {
                return Err("Secret request submission is already being processed".into());
            }
            feed.secret_submission = Some(interaction_id.clone());
            drop(feed);
            if let Err(error) = bridge.send_secret_answer(&interaction_id, secret.as_str()) {
                if let Ok(mut feed) = bridge.feed.lock()
                    && feed.secret_submission.as_deref() == Some(&interaction_id)
                {
                    feed.secret_submission = None;
                }
                return Err(error);
            }
            Ok(json!({"sent":true}))
        }
        _ => Err("Not found".into()),
    })();
    if path == "/api/events" && result.is_ok() {
        return Ok(());
    }
    match result {
        Ok(v) => json_response(&mut stream, 200, v),
        Err(e) if e.starts_with("session_active_elsewhere:") => json_response(
            &mut stream,
            409,
            json!({"code":"session_active_elsewhere","error":e.trim_start_matches("session_active_elsewhere: ").to_owned()}),
        ),
        Err(e) => json_response(&mut stream, 400, json!({"error":e})),
    }
    .map_err(|e| e.to_string())
}

fn desktop_frame(stream: &mut TcpStream, desktop: &crate::desktop::Desktop) -> Result<(), String> {
    if desktop.status()["sessionId"].is_null() {
        return json_response(
            stream,
            409,
            json!({"error":"No managed desktop session is running"}),
        )
        .map_err(|e| e.to_string());
    }
    match desktop.frame_after(0, Duration::from_millis(250)) {
        Ok(Some((seq, time_ms, jpeg))) => response(
            stream,
            200,
            "image/jpeg",
            &jpeg,
            &format!("X-Frame-Seq: {seq}\r\nX-Frame-Time-Ms: {time_ms}\r\n"),
            "no-store",
        )
        .map_err(|e| e.to_string()),
        Ok(None) => json_response(
            stream,
            409,
            json!({"error":"No fresh desktop frame is available"}),
        )
        .map_err(|e| e.to_string()),
        Err(error) => json_response(stream, 503, json!({"error":error})).map_err(|e| e.to_string()),
    }
}

fn desktop_stream(
    stream: &mut TcpStream,
    desktop: &crate::desktop::Desktop,
    width: u32,
) -> Result<(), String> {
    if desktop.status()["sessionId"].is_null() {
        return json_response(
            stream,
            409,
            json!({"error":"No managed desktop session is running"}),
        )
        .map_err(|e| e.to_string());
    }
    let first_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut watermark = 0;
    let first = loop {
        let remaining = first_deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return json_response(
                stream,
                503,
                json!({"error":"Desktop frame source did not become ready"}),
            )
            .map_err(|e| e.to_string());
        }
        match stream_frame_after(desktop, &mut watermark, remaining, None) {
            Ok(Some(frame)) => break frame,
            Ok(None) => continue,
            Err(error) => {
                return json_response(stream, 503, json!({"error":error}))
                    .map_err(|e| e.to_string());
            }
        }
    };
    write_desktop_stream_headers(stream)?;
    write_desktop_stream_frames(stream, first, width, |after, timeout, unchanged| {
        stream_frame_after(desktop, after, timeout, unchanged)
    })
}

fn write_desktop_stream_headers<W: Write>(stream: &mut W) -> Result<(), String> {
    stream
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nX-Accel-Buffering: no\r\n\r\n",
        )
        .map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())
}

fn stream_frame_after(
    desktop: &crate::desktop::Desktop,
    after: &mut u64,
    timeout: Duration,
    unchanged: Option<u64>,
) -> Result<Option<crate::desktop::TimedFrame>, String> {
    match desktop.timed_frame_after_unless(*after, timeout, unchanged) {
        Err(error) if error == "Desktop frame source is stale" => {
            if let Some(current) = desktop.status()["frameSeq"].as_u64() {
                *after = (*after).max(current);
            }
            Ok(None)
        }
        result => result,
    }
}

fn write_desktop_stream_frames<W, F>(
    stream: &mut W,
    first: crate::desktop::TimedFrame,
    width: u32,
    mut frame_after: F,
) -> Result<(), String>
where
    W: Write,
    F: FnMut(&mut u64, Duration, Option<u64>) -> Result<Option<crate::desktop::TimedFrame>, String>,
{
    const HEARTBEAT: &[u8] =
        b"--glassframe\r\nX-Glass-Heartbeat: 1\r\nContent-Length: 0\r\n\r\n\r\n";
    let mut next = Some(first);
    let mut sequence = 0;
    let mut after = next.as_ref().map_or(0, |frame| frame.seq);
    // The picture last sent, when it was sent, and how long writing it took: a slow write means the
    // network is the bottleneck, which the viewer uses to pick a smaller stream.
    let mut last_content = None;
    let mut last_write = Instant::now();
    let mut send_ms = 0;
    loop {
        let crate::desktop::TimedFrame {
            seq,
            time_ms,
            jpeg,
            mut encode_ms,
            age_ms,
            content,
        } = match next.take() {
            Some(frame) => frame,
            None => match frame_after(&mut after, Duration::from_secs(2), last_content) {
                Ok(Some(frame)) => frame,
                // Capture can pause while a desktop is idle or the remote
                // transport is delayed. Keep the response open and wait for
                // the next frame instead of turning one quiet interval into
                // a reconnect loop in the viewer.
                Ok(None) => {
                    // Use a valid, explicitly marked empty multipart part so
                    // proxies keep the response alive without making the
                    // viewer treat a heartbeat as an image frame.
                    stream.write_all(HEARTBEAT).map_err(|e| e.to_string())?;
                    stream.flush().map_err(|e| e.to_string())?;
                    last_write = Instant::now();
                    continue;
                }
                Err(_) => return Ok(()),
            },
        };
        if seq <= sequence {
            return Ok(());
        }
        // An idle desktop repeats the same picture 30 times a second; send it once.
        if last_content == Some(content) {
            sequence = seq;
            after = seq;
            if last_write.elapsed() >= Duration::from_secs(2) {
                stream.write_all(HEARTBEAT).map_err(|e| e.to_string())?;
                stream.flush().map_err(|e| e.to_string())?;
                last_write = Instant::now();
            }
            continue;
        }
        let resizing = Instant::now();
        let jpeg = if width == 1280 {
            jpeg
        } else {
            let resized = resize_stream_frame(&jpeg, width)?;
            encode_ms += resizing.elapsed().as_millis() as u64;
            resized
        };
        let age_ms = age_ms + resizing.elapsed().as_millis() as u64;
        let writing = Instant::now();
        write!(
            stream,
            "--glassframe\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nX-Frame-Seq: {}\r\nX-Frame-Time-Ms: {}\r\nX-Frame-Age-Ms: {}\r\nX-Frame-Encode-Ms: {}\r\nX-Frame-Send-Ms: {}\r\n\r\n",
            jpeg.len(), seq, time_ms, age_ms, encode_ms, send_ms
        )
        .map_err(|e| e.to_string())?;
        stream.write_all(&jpeg).map_err(|e| e.to_string())?;
        stream.write_all(b"\r\n").map_err(|e| e.to_string())?;
        stream.flush().map_err(|e| e.to_string())?;
        send_ms = writing.elapsed().as_millis() as u64;
        last_write = Instant::now();
        last_content = Some(content);
        sequence = seq;
        after = seq;
    }
}

fn resize_stream_frame(jpeg: &[u8], width: u32) -> Result<Vec<u8>, String> {
    let height = width * 800 / 1280;
    let decoded =
        image::load_from_memory(jpeg).map_err(|e| format!("Decoding desktop frame: {e}"))?;
    let resized = decoded
        .resize_exact(width, height, image::imageops::FilterType::Triangle)
        .to_rgb8();
    let mut output = Vec::with_capacity(jpeg.len().min(64 * 1024));
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, 70)
        .encode(
            resized.as_raw(),
            width,
            height,
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("Encoding desktop frame: {e}"))?;
    Ok(output)
}

fn gateway(cfg: crate::config::Config, settings: Settings) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", settings.port)).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let https_listener = if settings.https_backend_port > 0 {
        let listener = TcpListener::bind(("127.0.0.1", settings.https_backend_port))
            .map_err(|e| format!("HTTPS ingress listener: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        Some(listener)
    } else {
        None
    };
    crate::desktop::arm_shutdown();
    let desktop = Arc::new(crate::desktop::Desktop::new(settings.workspace.clone()));
    let desktop_agent = desktop.clone();
    let desktop_agent_thread = std::thread::spawn(move || {
        if let Err(error) = desktop_agent.serve_agent_socket() {
            eprintln!("Connect desktop agent socket stopped: {error}");
        }
    });
    let app = Arc::new(App {
        settings,
        cfg,
        desktop,
        bridges: Mutex::new(HashMap::new()),
        clients: AtomicUsize::new(0),
    });
    while !crate::desktop::stopping() {
        let mut accepted = false;
        for (ingress, https_ingress) in std::iter::once((&listener, false))
            .chain(https_listener.iter().map(|listener| (listener, true)))
        {
            let stream = match ingress.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.to_string()),
            };
            // BSD sockets inherit O_NONBLOCK from the listener; handlers rely
            // on blocking reads bounded by their read timeouts.
            stream.set_nonblocking(false).map_err(|e| e.to_string())?;
            // Input acknowledgements and region headers must not wait for
            // Nagle batching behind a small preceding response write.
            stream.set_nodelay(true).map_err(|e| e.to_string())?;
            accepted = true;
            if app.clients.fetch_add(1, Ordering::SeqCst) >= 32 {
                app.clients.fetch_sub(1, Ordering::SeqCst);
                drop(stream);
                continue;
            }
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = handle(stream, app.clone(), https_ingress);
                app.clients.fetch_sub(1, Ordering::SeqCst);
            });
        }
        if !accepted {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    // HTTP and the private agent bridge retain Arc<App>/Arc<Desktop> while
    // their handlers unwind. Clear the owned processes before the gateway's
    // final references leave scope so Connect stop cannot orphan the desktop.
    app.desktop.gateway_shutdown();
    let _ = desktop_agent_thread.join();
    Ok(())
}
#[cfg(test)]
mod tests {
    #[test]
    fn allocation_block_bytes_are_nonnegative_and_saturating() {
        assert_eq!(super::allocation_bytes(-1), 0);
        assert_eq!(super::allocation_bytes(2), 1024);
        assert_eq!(super::allocation_bytes(libc::blkcnt_t::MAX), u64::MAX);
    }

    use super::*;

    fn attachment_get_request(app: Arc<App>, target: &str, authenticate: bool) -> Vec<u8> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handler = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_with_transport(stream, app, false, false, false).unwrap();
        });
        let mut stream = TcpStream::connect(address).unwrap();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:8765\r\nConnection: close\r\n"
        )
        .unwrap();
        if authenticate {
            write!(stream, "Authorization: Bearer {}\r\n", "a".repeat(64)).unwrap();
        }
        stream.write_all(b"\r\n").unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        handler.join().unwrap();
        response
    }

    #[test]
    fn authenticated_attachment_route_serves_only_thread_scoped_image_ids() {
        let root = std::env::temp_dir().join(format!(
            "gc-connect-attachments-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        // Attachment previews resolve against the thread's own session file;
        // shared sessions travel with a sourceRef and live in a project store.
        let store = root.join(".glass").join("agent-sessions");
        std::fs::create_dir_all(&store).unwrap();
        let session = store.join("thread-image.jsonl");
        std::fs::write(&session, b"{}\n").unwrap();
        let other_session = store.join("other-thread.jsonl");
        std::fs::write(&other_session, b"{}\n").unwrap();
        let bytes = {
            let mut output = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgba8(3, 2)
                .write_to(&mut output, image::ImageFormat::Png)
                .unwrap();
            output.into_inner()
        };
        let attachment = crate::shared_attachments::store(&store, &session, &bytes).unwrap();
        let mut settings = settings();
        settings.local = true;
        settings.workspace = root.clone();
        let app = Arc::new(App {
            settings,
            cfg: crate::config::Config::default(),
            desktop: Arc::new(crate::desktop::Desktop::new(PathBuf::from("/tmp"))),
            bridges: Mutex::new(HashMap::new()),
            clients: AtomicUsize::new(0),
        });

        let target = format!(
            "/api/attachment?id=thread-image&sourceRef={}&attachment={attachment}",
            store.join("thread-image.jsonl").display(),
        );
        let response = attachment_get_request(app.clone(), &target, true);
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap();
        let headers = String::from_utf8(response[..split].to_vec()).unwrap();
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(headers.contains("Content-Type: image/png"));
        assert_eq!(&response[split + 4..], bytes);

        let cross_thread = attachment_get_request(
            app.clone(),
            &format!(
                "/api/attachment?id=other-thread&sourceRef={}&attachment={attachment}",
                store.join("other-thread.jsonl").display(),
            ),
            true,
        );
        assert!(cross_thread.starts_with(b"HTTP/1.1 404"));
        assert!(String::from_utf8_lossy(&cross_thread).contains("Image attachment unavailable"));
        let unauthenticated = attachment_get_request(app, &target, false);
        assert!(unauthenticated.starts_with(b"HTTP/1.1 403"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn event_stream_cursor_maximum_does_not_overflow() {
        assert!(!event_stream_requires_reset(
            u64::MAX,
            u64::MAX,
            Some(u64::MAX)
        ));
        assert!(event_stream_requires_reset(3, 10, Some(5)));
        assert!(!event_stream_requires_reset(4, 10, Some(5)));
    }

    #[test]
    fn desktop_stream_stays_open_across_a_temporary_frame_gap() {
        let mut polls = 0;
        let mut body = Vec::new();
        write_desktop_stream_frames(
            &mut body,
            (1, 100, b"first".to_vec()).into(),
            1280,
            |after, _, _| {
                polls += 1;
                match polls {
                    1 => {
                        *after = 1;
                        Ok(None)
                    }
                    2 => {
                        assert_eq!(*after, 1, "the stale frame watermark must be skipped");
                        Ok(Some((2, 3_000, b"after-gap".to_vec()).into()))
                    }
                    _ => Err("test stream closed".into()),
                }
            },
        )
        .unwrap();

        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("X-Frame-Seq: 1"));
        assert!(body.contains("X-Frame-Seq: 2"));
        assert!(
            body.contains("--glassframe\r\nX-Glass-Heartbeat: 1\r\nContent-Length: 0\r\n\r\n\r\n")
        );
        assert!(body.contains("after-gap"));
        assert_eq!(polls, 3);
    }

    #[test]
    fn desktop_stream_sends_a_repeated_picture_once_and_reports_send_time() {
        let mut polls = 0;
        let mut body = Vec::new();
        let frame = |seq, jpeg: &[u8], content| crate::desktop::TimedFrame {
            seq,
            time_ms: seq * 33,
            jpeg: jpeg.to_vec(),
            encode_ms: 0,
            age_ms: 0,
            content,
        };
        write_desktop_stream_frames(&mut body, frame(1, b"first", 1), 1280, |_, _, unchanged| {
            polls += 1;
            match polls {
                1 => {
                    assert_eq!(
                        unchanged,
                        Some(1),
                        "the host is told which picture the viewer has"
                    );
                    Ok(Some(frame(2, b"", 1)))
                }
                2 => Ok(Some(frame(3, b"changed", 2))),
                _ => Err("test stream closed".into()),
            }
        })
        .unwrap();
        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("X-Frame-Seq: 1\r\n"));
        assert!(
            !body.contains("X-Frame-Seq: 2\r\n"),
            "an unchanged picture is not resent"
        );
        assert!(body.contains("X-Frame-Seq: 3\r\n"));
        assert!(body.contains("X-Frame-Send-Ms: "));
    }

    #[test]
    fn desktop_stream_frames_report_host_age_and_encode_time() {
        let mut body = Vec::new();
        let first = crate::desktop::TimedFrame {
            seq: 1,
            time_ms: 100,
            jpeg: b"jpeg".to_vec(),
            encode_ms: 7,
            age_ms: 12,
            content: 1,
        };
        write_desktop_stream_frames(&mut body, first, 1280, |_, _, _| {
            Err("test stream closed".into())
        })
        .unwrap();
        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("X-Frame-Encode-Ms: 7\r\n"));
        assert!(body.contains("X-Frame-Age-Ms: 12\r\n"));
    }

    #[test]
    fn desktop_stream_wire_headers_use_opaque_fetch_type_and_keep_custom_frame_protocol() {
        let mut wire = Vec::new();
        write_desktop_stream_headers(&mut wire).unwrap();
        write_desktop_stream_frames(
            &mut wire,
            (1, 100, b"jpeg".to_vec()).into(),
            1280,
            |_, _, _| Err("test stream closed".into()),
        )
        .unwrap();

        let header_end = wire
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap();
        let headers = std::str::from_utf8(&wire[..header_end]).unwrap();
        let body = &wire[header_end + 4..];
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(headers.contains("\r\nContent-Type: application/octet-stream\r\n"));
        assert!(headers.contains("\r\nX-Content-Type-Options: nosniff\r\n"));
        assert!(!headers.contains("multipart/x-mixed-replace"));
        assert!(body.starts_with(b"--glassframe\r\nContent-Type: image/jpeg\r\n"));
        assert!(
            body.windows(b"X-Frame-Seq: 1\r\n".len())
                .any(|part| part == b"X-Frame-Seq: 1\r\n")
        );
    }
    #[test]
    fn legacy_desktop_control_sends_origin_bound_owner_auth_without_public_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = settings();
        config.port = listener.local_addr().unwrap().port();
        config.http = 8082;
        config.http_host = "100.98.115.95".into();
        let expected = config.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let r = request(&mut stream).unwrap();
            assert_eq!(r.path, "/api/desktop/session");
            assert_eq!(r.headers["origin"], origin(&expected));
            assert!(authorized(&expected, &r));
            assert!(same_origin_desktop_mutation(&expected, &r));
            assert_eq!(
                serde_json::from_slice::<Value>(&r.body).unwrap()["action"],
                "start"
            );
            json_response(&mut stream, 200, json!({"started":true})).unwrap();
        });
        assert_eq!(
            legacy_tui_desktop_control(
                &config,
                &json!({"action":"start_selected","environment":"gnome","lifecycle":"reusable"})
            )
            .unwrap()["started"],
            true
        );
        server.join().unwrap();
    }

    #[test]
    fn shell_asset_cache_control_prefers_immutable_versioned_shell_assets() {
        assert_eq!(shell_asset_cache_control("/", false), "no-cache");
        assert_eq!(shell_asset_cache_control("/sw.js", false), "no-cache");
        assert_eq!(
            shell_asset_cache_control("/app.js", true),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            shell_asset_cache_control("/chunks/desktop-HASH.js", false),
            "public, max-age=31536000, immutable"
        );
    }

    fn settings() -> Settings {
        Settings {
            port: 8765,
            https_backend_port: 8766,
            https_active: true,
            https: 8443,
            http: 0,
            http_host: String::new(),
            host: "host.tail.ts.net".into(),
            login: "owner@example.test".into(),
            token: "a".repeat(64),
            pid: 0,
            stamp: String::new(),
            local: false,
            workspace: PathBuf::from("/tmp"),
            assets: PathBuf::from("/tmp"),
            security: Value::Null,
        }
    }

    static SECRET_FLOW_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// Fixture app for the secret flow. The bridge is registered under the
    /// canonical session-path key that shared-session lookups use, inside a
    /// unique per-app project store, so the verified handler flow resolves it
    /// exactly as production does for a shared session.
    fn secret_test_app(settings: Settings, can_write: bool) -> (Arc<App>, UnixStream, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "gc-secret-flow-{}-{}",
            std::process::id(),
            SECRET_FLOW_COUNTER.fetch_add(1, Ordering::SeqCst),
        ));
        let store = root.join(".glass").join("agent-sessions");
        std::fs::create_dir_all(&store).unwrap();
        let session_path = store.join("test-thread.jsonl");
        std::fs::write(&session_path, b"{}\n").unwrap();
        let session_path = session_path.canonicalize().unwrap();
        let mut settings = settings;
        settings.workspace = root;
        let (writer, reader) = UnixStream::pair().unwrap();
        let interaction_id = "human-secret-test";
        let bridge = Arc::new(Bridge {
            epoch: 1,
            writer: Mutex::new(writer),
            feed: Mutex::new(Feed {
                seq: 0,
                bytes: 0,
                events: VecDeque::new(),
                snapshot: json!({"security":settings.security.clone(),"can_write":can_write}),
                active: true,
                interaction: Some(json!({
                    "t":"interaction",
                    "id":interaction_id,
                    "request":{"kind":"secret"}
                })),
                secret_submission: None,
                connected: true,
                live: VecDeque::new(),
                live_bytes: 0,
                live_clipped: false,
            }),
            changed: Condvar::new(),
            closing: AtomicBool::new(false),
        });
        let app = Arc::new(App {
            settings,
            cfg: crate::config::Config::default(),
            desktop: Arc::new(crate::desktop::Desktop::new(PathBuf::from("/tmp"))),
            bridges: Mutex::new(HashMap::from([(
                session_path.to_string_lossy().into_owned(),
                bridge,
            )])),
            clients: AtomicUsize::new(0),
        });
        (app, reader, session_path)
    }

    fn post_agent(app: Arc<App>, path: &str, body: Value) -> String {
        std::fs::create_dir_all(crate::config::data_dir()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handler = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_with_transport(stream, app, false, false, false).unwrap();
        });
        let mut stream = TcpStream::connect(address).unwrap();
        let body = body.to_string();
        write!(stream, "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:8765\r\nOrigin: http://127.0.0.1:8765\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", "a".repeat(64), body.len()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        handler.join().unwrap();
        response
    }

    #[test]
    fn agent_stop_routes_root_cancel_and_does_not_fall_back_for_invalid_child() {
        let mut local = settings();
        local.local = true;
        let (app, reader, session) = secret_test_app(local, true);
        let mut body = json!({"id":"test-thread","sourceRef":session});
        body["agent"] = json!(42);
        assert!(post_agent(app.clone(), "/api/agent/stop", body.clone()).contains("Invalid agent"));
        body.as_object_mut().unwrap().remove("agent");
        assert!(post_agent(app.clone(), "/api/agent/stop", body).starts_with("HTTP/1.1 200"));
        let mut line = String::new();
        reader
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        BufReader::new(reader).read_line(&mut line).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            json!({"t":"cancel"})
        );
        std::fs::remove_dir_all(&app.settings.workspace).unwrap();
    }

    #[test]
    fn agent_send_requires_a_child_and_explicit_message() {
        let mut local = settings();
        local.local = true;
        let (app, _, session) = secret_test_app(local, true);
        let mut body = json!({"id":"test-thread","sourceRef":session,"text":"Continue"});
        assert!(post_agent(app.clone(), "/api/agent/send", body.clone()).contains("Missing agent"));
        body["agent"] = json!("worker");
        body.as_object_mut().unwrap().remove("text");
        assert!(post_agent(app.clone(), "/api/agent/send", body).contains("Missing message"));
        std::fs::remove_dir_all(&app.settings.workspace).unwrap();
    }

    #[test]
    fn agent_child_routes_stop_one_worker_and_deliver_human_followup() {
        let mut local = settings();
        local.local = true;
        let (app, _reader, path) = secret_test_app(local, false);
        let owner = app
            .settings
            .workspace
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        let session = path.with_file_name(format!("{owner}.jsonl"));
        std::fs::rename(&path, &session).unwrap();
        let bridge = {
            let mut bridges = app.bridges.lock().unwrap();
            let bridge = bridges.remove(path.to_str().unwrap()).unwrap();
            bridges.insert(session.to_str().unwrap().into(), bridge.clone());
            bridge
        };
        let factory: crate::warmer::ProviderFactory =
            Arc::new(|| Err("fixture provider unavailable".into()));
        let models: crate::warmer::ProviderForModel = Arc::new(move |_| factory.clone());
        let hub = crate::team::start(
            owner,
            &app.settings.workspace,
            models("test"),
            models,
            "test",
        )
        .unwrap();
        let child = |name| {
            let result = crate::team::client(
                owner,
                &json!({"action":"create","name":name,"text":"Please review."}),
            )
            .unwrap();
            result["id"].as_str().unwrap().to_string()
        };
        let first = child("first");
        let second = child("second");
        let wait_until_blocked = |agent: &str| {
            for _ in 0..100 {
                if crate::team::client(owner, &json!({"action":"inspect","id":agent})).unwrap()["agent"]
                    ["status"]
                    == "blocked"
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("fixture agent did not finish");
        };
        wait_until_blocked(&first);
        wait_until_blocked(&second);
        let body = json!({"id":owner,"sourceRef":session,"agent":first});
        assert!(post_agent(app.clone(), "/api/agent/stop", body.clone()).contains("Take control"));
        let mut followup = body.clone();
        followup["text"] = json!("Try again with the same scope.");
        assert!(
            post_agent(app.clone(), "/api/agent/send", followup.clone()).contains("Take control")
        );
        assert_eq!(
            crate::team::client(owner, &json!({"action":"inspect","id":first})).unwrap()["agent"]["status"],
            "blocked"
        );
        bridge.feed.lock().unwrap().snapshot["can_write"] = json!(true);
        let response = post_agent(app.clone(), "/api/agent/stop", body.clone());
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains(r#""status":"parked""#), "{response}");
        assert_eq!(
            crate::team::client(owner, &json!({"action":"inspect","id":second})).unwrap()["agent"]
                ["status"],
            "blocked"
        );
        let response = post_agent(app.clone(), "/api/agent/send", followup);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(
            response.contains(r#"["human","Try again with the same scope."]"#),
            "{response}"
        );
        wait_until_blocked(&first);
        drop(hub);
        std::fs::remove_dir_all(crate::config::data_dir().join("agents").join(owner)).unwrap();
        std::fs::remove_dir_all(&app.settings.workspace).unwrap();
    }

    fn post_secret(
        app: Arc<App>,
        https_ingress: bool,
        transport_active: bool,
        owner_capability_enabled: bool,
        extra_headers: &[(&str, &str)],
    ) -> String {
        let source_ref = app
            .bridges
            .lock()
            .unwrap()
            .keys()
            .next()
            .cloned()
            .unwrap_or_default();
        post_secret_body(
            app,
            https_ingress,
            transport_active,
            owner_capability_enabled,
            extra_headers,
            &format!(
                r#"{{"id":"test-thread","interactionId":"human-secret-test","secret":"sentinel-secret-value","sourceRef":"{source_ref}"}}"#
            ),
        )
    }

    fn post_secret_body(
        app: Arc<App>,
        https_ingress: bool,
        transport_active: bool,
        owner_capability_enabled: bool,
        extra_headers: &[(&str, &str)],
        body: &str,
    ) -> String {
        let owner_capability = secret_submission_capability(&app.settings);
        let access_capability = owner_access_capability(&app.settings, &https_url(&app.settings));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handler = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_with_transport(
                stream,
                app,
                https_ingress,
                transport_active,
                owner_capability_enabled,
            )
            .unwrap();
        });
        let mut stream = TcpStream::connect(address).unwrap();
        write!(
            stream,
            "POST /api/secret HTTP/1.1\r\nHost: host.tail.ts.net:8443\r\nOrigin: https://host.tail.ts.net:8443\r\nContent-Type: application/json\r\nTailscale-User-Login: owner@example.test\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        )
        .unwrap();
        if owner_capability_enabled {
            write!(stream, "X-Glass-Secret-Capability: {owner_capability}\r\nX-Glass-Owner-Capability: {access_capability}\r\n").unwrap();
        }
        for (name, value) in extra_headers {
            write!(stream, "{name}: {value}\r\n").unwrap();
        }
        stream.write_all(b"\r\n").unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        handler.join().unwrap();
        response
    }

    fn owner_unlock_request(
        app: Arc<App>,
        https_ingress: bool,
        token: &str,
        headers: &str,
    ) -> String {
        let origin = https_url(&app.settings);
        owner_unlock_request_at(app, https_ingress, token, headers, &origin)
    }

    fn owner_unlock_request_at(
        app: Arc<App>,
        https_ingress: bool,
        token: &str,
        headers: &str,
        origin: &str,
    ) -> String {
        let authority = origin_authority(origin).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handler = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_with_transport(stream, app, https_ingress, true, true).unwrap();
        });
        let mut stream = TcpStream::connect(address).unwrap();
        let body = json!({"token":token}).to_string();
        write!(stream, "POST /api/local HTTP/1.1\r\nHost: {authority}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        handler.join().unwrap();
        response
    }

    #[test]
    fn secret_owner_unlock_requires_token_https_and_tailnet_owner() {
        let settings = settings();
        let (app, _, _) = secret_test_app(settings.clone(), true);
        let owner = "Tailscale-User-Login: owner@example.test\r\n";
        let secret_token = bootstrap_token(&settings, "secret", &https_url(&settings));
        let accepted = owner_unlock_request(app.clone(), true, &secret_token, owner);
        assert!(accepted.starts_with("HTTP/1.1 200"));
        assert!(!accepted.contains("Set-Cookie"));
        let body: Value = serde_json::from_str(accepted.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(
            body["secretCapability"],
            secret_submission_capability(&settings)
        );
        assert!(
            !accepted
                .split("\r\n\r\n")
                .nth(1)
                .unwrap()
                .contains(&settings.token)
        );
        for (https, token, identity) in [
            (false, secret_token.clone(), owner),
            (true, "b".repeat(64), owner),
            (
                true,
                secret_token.clone(),
                "Tailscale-User-Login: stranger@example.test\r\n",
            ),
            (true, secret_token.clone(), ""),
            (true, settings.token.clone(), owner),
        ] {
            let rejected = owner_unlock_request(app.clone(), https, &token, identity);
            assert!(rejected.starts_with("HTTP/1.1 403"));
            assert!(!rejected.contains("Set-Cookie"));
            assert!(!rejected.contains(&settings.token));
        }
        let ordinary = owner_unlock_request(
            app.clone(),
            true,
            &bootstrap_token(&settings, "owner", &https_url(&settings)),
            owner,
        );
        let ordinary_body: Value =
            serde_json::from_str(ordinary.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert!(ordinary_body["secretCapability"].is_null());
        assert_eq!(
            ordinary_body["ownerCapability"],
            owner_access_capability(&settings, &https_url(&settings))
        );
        assert_eq!(
            secret_link(&settings).unwrap(),
            format!("https://host.tail.ts.net:8443#secret={}", secret_token)
        );
    }

    #[test]
    fn compact_owner_link_fits_mobile_terminal_and_stays_origin_scoped() {
        let mut settings = settings();
        settings.http = 8082;
        settings.http_host = "100.98.115.95".into();
        let https_origin = https_url(&settings);
        let token = compact_owner_token(&settings, &https_origin);
        assert_eq!(token.len(), 22);
        let link = access_link(&settings);
        assert!(link.starts_with(&https_origin));
        assert!(link.contains("#owner="));
        assert!(owner_bootstrap_matches(&settings, &https_origin, &token));
        assert!(!owner_bootstrap_matches(
            &settings,
            &format!("http://{}:{}", settings.http_host, settings.http),
            &token
        ));
        let (app, _, _) = secret_test_app(settings.clone(), true);
        let identity = "Tailscale-User-Login: owner@example.test\r\n";
        let response = owner_unlock_request_at(app.clone(), true, &token, identity, &https_origin);
        assert!(
            response.starts_with("HTTP/1.1 200"),
            "unexpected response: {response}"
        );
        let value: Value =
            serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(
            value["ownerCapability"],
            owner_access_capability(&settings, &https_origin)
        );
        assert!(value["secretCapability"].is_null());
        let anonymous = owner_unlock_request_at(app, false, &token, "", &https_origin);
        assert!(anonymous.starts_with("HTTP/1.1 403"));
    }

    #[test]
    fn secret_http_owner_unlock_cannot_mint_https_secret_capability() {
        let mut settings = settings();
        settings.http = 8080;
        settings.http_host = "100.64.0.1".into();
        let http_origin = origin(&settings);
        let http_token = bootstrap_token(&settings, "owner", &http_origin);
        let (app, _, _) = secret_test_app(settings.clone(), true);
        let identity = "Tailscale-User-Login: owner@example.test\r\n";
        let response =
            owner_unlock_request_at(app.clone(), false, &http_token, identity, &http_origin);
        assert!(response.starts_with("HTTP/1.1 200"));
        let value: Value =
            serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(
            value["ownerCapability"],
            owner_access_capability(&settings, &http_origin)
        );
        assert!(value["secretCapability"].is_null());
        let denied = owner_unlock_request(app, true, &http_token, identity);
        assert!(denied.starts_with("HTTP/1.1 403"));
        assert!(!denied.contains("secretCapability"));
    }

    #[test]
    fn secret_owner_capability_is_independent_of_spoofable_proxy_headers() {
        let settings = settings();
        let mut request = Request {
            method: "POST".into(),
            path: "/api/secret".into(),
            headers: HashMap::from([
                ("host".into(), "host.tail.ts.net:8443".into()),
                ("origin".into(), "https://host.tail.ts.net:8443".into()),
                ("tailscale-user-login".into(), "owner@example.test".into()),
                ("x-forwarded-proto".into(), "https".into()),
            ]),
            body: zeroize::Zeroizing::new(Vec::new()),
        };
        assert!(proxy_authorized(&settings, &request));
        assert!(!authorized(&settings, &request));
        assert!(!secret_owner_authenticated(&settings, &request));
        request
            .headers
            .insert("x-glass-secret-capability".into(), "b".repeat(64));
        assert!(!secret_owner_authenticated(&settings, &request));
        request.headers.insert(
            "x-glass-secret-capability".into(),
            secret_submission_capability(&settings),
        );
        assert!(secret_owner_authenticated(&settings, &request));
        request.headers.insert(
            "x-glass-owner-capability".into(),
            owner_access_capability(&settings, &https_url(&settings)),
        );
        assert!(authorized(&settings, &request));
        let mut other_origin = settings.clone();
        other_origin.https = 8444;
        request
            .headers
            .insert("host".into(), "host.tail.ts.net:8444".into());
        request
            .headers
            .insert("origin".into(), "https://host.tail.ts.net:8444".into());
        assert!(!authorized(&other_origin, &request));
        assert!(!secret_owner_authenticated(&other_origin, &request));
    }

    #[test]
    fn secret_rejection_does_not_echo_value_for_invalid_or_extra_fields() {
        let cases = [
            r#"{"id":"test-thread","interactionId":"human-secret-test","secret":"rejected-secret-sentinel","extra":true}"#,
            r#"{"id":"test-thread","interactionId":"human-secret-test","secret":"","extra":"rejected-secret-sentinel"}"#,
        ];
        for body in cases {
            let (app, mut bridge_reader, _) = secret_test_app(settings(), true);
            let _ = bridge_reader.set_read_timeout(Some(Duration::from_millis(50)));
            let response = post_secret_body(app, true, true, true, &[], body);
            assert!(response.starts_with("HTTP/1.1 400"));
            assert!(!response.contains("rejected-secret-sentinel"));
            let mut forwarded = [0; 1];
            assert_eq!(bridge_reader.read(&mut forwarded).unwrap(), 0);
        }
    }

    #[test]
    fn secret_submission_requires_the_current_control_lease_and_keeps_pending_request() {
        let (app, mut bridge_reader, session_path) = secret_test_app(settings(), false);
        let _ = bridge_reader.set_read_timeout(Some(Duration::from_millis(50)));
        let response = post_secret(app.clone(), true, true, true, &[]);
        assert!(response.starts_with("HTTP/1.1 400"));
        assert!(!response.contains("sentinel-secret-value"));
        let bridge = app.bridges.lock().unwrap()[session_path.to_string_lossy().as_ref()].clone();
        let feed = bridge.feed.lock().unwrap();
        assert_eq!(
            feed.interaction.as_ref().unwrap()["id"],
            "human-secret-test"
        );
        assert!(feed.secret_submission.is_none());
        drop(feed);
        let mut forwarded = [0; 1];
        let received = bridge_reader.read(&mut forwarded);
        assert!(
            matches!(
                &received,
                Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
            ),
            "unexpected bridge read: {received:?}"
        );
    }

    #[test]
    fn secret_http_handler_rejects_unverified_loopback_but_preserves_verified_handler_flow() {
        let settings = settings();
        let (http_app, mut http_bridge, _) = secret_test_app(settings.clone(), true);
        let _ = http_bridge.set_read_timeout(Some(Duration::from_millis(50)));
        let http_response = post_secret(
            http_app,
            false,
            true,
            false,
            &[("X-Forwarded-Proto", "https")],
        );
        assert!(http_response.starts_with("HTTP/1.1 403"));
        assert!(!http_response.contains("sentinel-secret-value"));
        let mut rejected = [0; 1];
        assert_eq!(http_bridge.read(&mut rejected).unwrap(), 0);

        let (unverified_app, mut unverified_bridge, _) = secret_test_app(settings.clone(), true);
        let _ = unverified_bridge.set_read_timeout(Some(Duration::from_millis(50)));
        let unverified_response = post_secret(unverified_app, true, true, false, &[]);
        assert!(unverified_response.starts_with("HTTP/1.1 403"));
        assert!(
            unverified_response.contains("requires HTTPS and the private owner secret-entry link")
        );
        assert!(!unverified_response.contains("sentinel-secret-value"));
        let mut rejected = [0; 1];
        assert_eq!(unverified_bridge.read(&mut rejected).unwrap(), 0);

        let (https_app, bridge_reader, https_session) = secret_test_app(settings, true);
        let https_response = post_secret(https_app.clone(), true, true, true, &[]);
        assert!(https_response.starts_with("HTTP/1.1 200"));
        assert!(!https_response.contains("sentinel-secret-value"));
        let bridge =
            https_app.bridges.lock().unwrap()[https_session.to_string_lossy().as_ref()].clone();
        {
            let feed = bridge.feed.lock().unwrap();
            assert_eq!(
                feed.interaction.as_ref().unwrap()["id"],
                "human-secret-test"
            );
            assert_eq!(feed.secret_submission.as_deref(), Some("human-secret-test"));
        }
        let mut forwarded_line = Vec::new();
        BufReader::new(bridge_reader)
            .read_until(b'\n', &mut forwarded_line)
            .unwrap();
        let forwarded: Value = serde_json::from_slice(&forwarded_line).unwrap();
        assert!(
            forwarded["t"] == "secret_answer"
                && forwarded["id"] == "human-secret-test"
                && forwarded["secret"] == "sentinel-secret-value",
            "accepted secret was not forwarded in the expected private bridge message"
        );
        let replay_response = post_secret(https_app, true, true, true, &[]);
        assert!(replay_response.starts_with("HTTP/1.1 400"));
        assert!(!replay_response.contains("sentinel-secret-value"));
        bridge.push(json!({"t":"error","message":"unrelated validation error"}));
        assert_eq!(
            bridge.feed.lock().unwrap().secret_submission.as_deref(),
            Some("human-secret-test")
        );
        bridge.push(json!({
            "t":"error",
            "message":"Secret request is no longer active",
            "secretRequestId":"human-secret-test"
        }));
        {
            let feed = bridge.feed.lock().unwrap();
            assert!(feed.interaction.is_some());
            assert!(feed.secret_submission.is_none());
        }
        bridge.push(json!({"t":"interaction_done","id":"human-secret-test"}));
        let feed = bridge.feed.lock().unwrap();
        assert!(feed.interaction.is_none());
        assert!(feed.secret_submission.is_none());
    }
    #[test]
    fn secret_submission_requires_owner_capability_and_exact_https_origin() {
        let settings = settings();
        assert_eq!(https_route(&settings), "http://127.0.0.1:8766");
        assert_eq!(route(&settings), "http://127.0.0.1:8765");
        assert!(settings.https_active);
        assert!(secret_transport_available_for(&settings));
        let mut request = Request {
            method: "POST".into(),
            path: "/api/secret".into(),
            headers: HashMap::from([
                ("host".into(), "host.tail.ts.net:8443".into()),
                ("origin".into(), "https://host.tail.ts.net:8443".into()),
                ("content-type".into(), "application/json".into()),
            ]),
            body: zeroize::Zeroizing::new(Vec::new()),
        };
        assert!(same_origin_https_mutation(&settings, &request));
        assert!(!same_origin_https_mutation(
            &settings,
            &Request {
                headers: HashMap::from([
                    ("host".into(), "100.64.0.1:8080".into()),
                    ("origin".into(), "http://100.64.0.1:8080".into()),
                    ("content-type".into(), "application/json".into()),
                ]),
                ..request.clone()
            }
        ));
        request
            .headers
            .insert("origin".into(), "https://attacker.test".into());
        assert!(!same_origin_https_mutation(&settings, &request));
        assert!(secret_submission_allowed(
            true,
            true,
            true,
            &settings,
            &Request {
                method: "POST".into(),
                path: "/api/secret".into(),
                headers: HashMap::from([
                    ("host".into(), "host.tail.ts.net:8443".into()),
                    ("origin".into(), "https://host.tail.ts.net:8443".into()),
                    ("content-type".into(), "application/json".into()),
                ]),
                body: zeroize::Zeroizing::new(Vec::new()),
            }
        ));
        assert!(!secret_submission_allowed(
            false,
            true,
            true,
            &settings,
            &Request {
                method: "POST".into(),
                path: "/api/secret".into(),
                headers: HashMap::from([
                    ("host".into(), "host.tail.ts.net:8443".into()),
                    ("origin".into(), "https://host.tail.ts.net:8443".into()),
                    ("content-type".into(), "application/json".into()),
                    ("x-forwarded-proto".into(), "https".into()),
                ]),
                body: zeroize::Zeroizing::new(Vec::new()),
            }
        ));
        assert!(!secret_submission_allowed(
            true,
            true,
            false,
            &settings,
            &Request {
                method: "POST".into(),
                path: "/api/secret".into(),
                headers: HashMap::from([
                    ("host".into(), "host.tail.ts.net:8443".into()),
                    ("origin".into(), "https://host.tail.ts.net:8443".into()),
                    ("content-type".into(), "application/json".into()),
                    ("tailscale-user-login".into(), "owner@example.test".into()),
                ]),
                body: zeroize::Zeroizing::new(Vec::new()),
            }
        ));
        let mut local = settings;
        local.local = true;
        assert!(!same_origin_https_mutation(
            &local,
            &Request {
                method: "POST".into(),
                path: "/api/secret".into(),
                headers: HashMap::from([
                    ("host".into(), "127.0.0.1:8765".into()),
                    ("origin".into(), "http://127.0.0.1:8765".into()),
                    ("content-type".into(), "application/json".into()),
                ]),
                body: zeroize::Zeroizing::new(Vec::new()),
            }
        ));
    }
    #[test]
    fn missing_connect_state_is_a_stopped_status_with_invocation_identity() {
        assert!(parse_status_settings(None).unwrap().is_none());
        assert_eq!(
            status_output(None, "Glass Connect"),
            "Glass Connect · stopped"
        );
        assert_eq!(
            status_output(None, "Glass Core Connect"),
            "Glass Core Connect · stopped"
        );
        assert_eq!(status_output(None, "GC Connect"), "GC Connect · stopped");
    }
    #[test]
    fn ready_output_keeps_the_action_hints_for_existing_sessions() {
        assert_eq!(
            ready_output("Glass Connect", "http://127.0.0.1:8083", "glass connect"),
            "Glass Connect · ready\nhttp://127.0.0.1:8083\n\nOpen in Safari → Share → Add to Home Screen.\nSame threads · tasks continue when you disconnect.\nglass connect status · glass connect qr · glass connect stop"
        );
        assert!(
            ready_output(
                "Glass Core Connect",
                "http://localhost",
                "glass core connect"
            )
            .ends_with(
                "glass core connect status · glass core connect qr · glass core connect stop"
            )
        );
        assert!(
            ready_output("GC Connect", "http://localhost", "gc connect")
                .ends_with("gc connect status · gc connect qr · gc connect stop")
        );
    }
    #[test]
    fn terminal_qr_encodes_owner_links_as_square_half_blocks() {
        let link = format!("https://host.tail.ts.net:8443#owner={}", "A".repeat(22));
        let plain = terminal_qr(&link, false).unwrap();
        let rows: Vec<&str> = plain.lines().collect();
        let width = rows[0].chars().count();
        assert!(
            (25..=45).contains(&width),
            "QR width {width} must fit a phone terminal"
        );
        assert_eq!(rows.len(), width.div_ceil(2));
        assert!(rows.iter().all(|row| row.chars().count() == width));
        assert!(rows[0].trim().is_empty(), "quiet zone");
        assert!(!plain.contains('\x1b'));
        let colored = terminal_qr(&link, true).unwrap();
        assert!(
            colored
                .lines()
                .all(|row| row.starts_with("\x1b[30;107m") && row.ends_with("\x1b[0m"))
        );
    }
    #[test]
    fn status_advertises_protocol_version_and_capabilities() {
        assert_eq!(CONNECT_PROTOCOL_VERSION, 1);
        assert!(CONNECT_CAPABILITIES.contains(&"events-resume"));
        let unique: std::collections::HashSet<_> = CONNECT_CAPABILITIES.iter().collect();
        assert_eq!(unique.len(), CONNECT_CAPABILITIES.len());
    }
    #[test]
    fn malformed_connect_status_state_remains_an_error() {
        assert!(parse_status_settings(Some(b"{".to_vec())).is_err());
    }
    #[test]
    fn identity_and_origin_are_both_required() {
        let s = settings();
        let mut r = Request {
            method: "POST".into(),
            path: "/api/send".into(),
            headers: HashMap::from([
                ("host".into(), "host.tail.ts.net:8443".into()),
                ("tailscale-user-login".into(), s.login.clone()),
            ]),
            body: zeroize::Zeroizing::new(Vec::new()),
        };
        assert!(!authorized(&s, &r));
        r.headers.insert(
            "x-glass-owner-capability".into(),
            owner_access_capability(&s, &https_url(&s)),
        );
        assert!(authorized(&s, &r));
        r.headers
            .insert("origin".into(), "https://evil.test".into());
        assert!(!authorized(&s, &r));
        r.headers.remove("origin");
        r.headers
            .insert("tailscale-user-login".into(), "other".into());
        assert!(!authorized(&s, &r));
    }
    #[test]
    fn desktop_mutations_require_exact_origin_and_host_for_http_and_https() {
        let mut s = settings();
        let mut r = Request {
            method: "POST".into(),
            path: "/api/desktop/input".into(),
            headers: HashMap::from([
                ("host".into(), "host.tail.ts.net:8443".into()),
                ("origin".into(), "https://host.tail.ts.net:8443".into()),
            ]),
            body: zeroize::Zeroizing::new(Vec::new()),
        };
        assert!(same_origin_desktop_mutation(&s, &r));
        r.headers.remove("origin");
        assert!(!same_origin_desktop_mutation(&s, &r));
        r.headers
            .insert("origin".into(), "https://evil.test".into());
        assert!(!same_origin_desktop_mutation(&s, &r));
        r.headers.insert("host".into(), "evil.test".into());
        assert!(!same_origin_desktop_mutation(&s, &r));

        s.http = 8083;
        s.http_host = "100.98.115.95".into();
        r.headers.insert("host".into(), "100.98.115.95:8083".into());
        r.headers
            .insert("origin".into(), "http://100.98.115.95:8083".into());
        assert!(same_origin_desktop_mutation(&s, &r));
        r.method = "GET".into();
        r.headers.remove("origin");
        assert!(same_origin_desktop_mutation(&s, &r));
    }
    #[test]
    fn origin_authority_rejects_malformed_values_without_panicking() {
        assert_eq!(
            origin_authority("https://example.test:8443"),
            Some("example.test:8443")
        );
        assert_eq!(origin_authority("https://"), None);
        assert_eq!(origin_authority("missing-scheme"), None);
    }
    #[test]
    fn directory_pages_policy_and_usage_are_bounded() {
        let root = std::env::temp_dir().join(format!(
            "gc-browser-{}-{}",
            std::process::id(),
            crate::loops::now()
        ));
        std::fs::create_dir_all(root.join("workspace/sub")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::write(root.join("outside/secret"), b"not part of the scan").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join("workspace/link")).unwrap();
        for i in 0..300 {
            std::fs::write(root.join(format!("workspace/file-{i}")), b"data").unwrap();
        }
        std::fs::hard_link(
            root.join("workspace/file-0"),
            root.join("workspace/sub/hardlink"),
        )
        .unwrap();
        let mut s = settings();
        s.workspace = root.join("workspace");
        s.security = json!({"profile":"workspace-edit","sandbox":"workspace"});
        assert!(browse_path(&s, &root.join("outside").to_string_lossy()).is_err());
        assert!(browse_path(&s, "link").is_err());
        assert!(Directory::open(&s.workspace.join("link")).is_err());
        let first = browse(&s, &HashMap::new()).unwrap();
        assert_eq!(first["entries"].as_array().unwrap().len(), 256);
        assert_eq!(first["next"], 256);
        let second = browse(&s, &HashMap::from([("offset".into(), "256".into())])).unwrap();
        assert_eq!(second["entries"].as_array().unwrap().len(), 46);
        let usage = disk_usage(&s, "").unwrap();
        assert!(!usage["partial"].as_bool().unwrap());
        assert_eq!(usage["entries"], 303);
        assert!(preview_path(&s.workspace, "link/secret").is_err());
        s.security = json!({"profile":"unrestricted","sandbox":"off"});
        let canonical_outside = root.join("outside").canonicalize().unwrap();
        assert_eq!(
            browse_path(&s, &root.join("outside").to_string_lossy()).unwrap(),
            canonical_outside
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn ids_never_form_paths() {
        for id in ["../x", "/tmp/file", "", "a.jsonl", "a/b"] {
            assert!(!valid_id(id));
        }
        assert!(valid_id("thread_123-456"));
    }
}
#[cfg(test)]
mod regression {
    use super::*;
    #[test]
    fn tail_history_pages_without_loading_the_whole_log() {
        let path = std::env::temp_dir().join(format!(
            "gc-connect-history-{}-{}.jsonl",
            std::process::id(),
            crate::loops::now()
        ));
        let mut file = std::fs::File::create(&path).unwrap();
        for i in 0..1000 {
            writeln!(file, "{}", json!({"k":"user","t":format!("message-{i}")})).unwrap();
        }
        drop(file);
        let mut before = usize::MAX;
        let mut seen = std::collections::HashSet::new();
        loop {
            let page = history_path(&path, before, false).unwrap();
            let next = page["before"].as_u64().unwrap() as usize;
            for r in page["records"].as_array().unwrap() {
                assert!(seen.insert(r["index"].as_u64().unwrap()));
            }
            if next == 0 {
                break;
            }
            assert!(next < before);
            before = next;
        }
        assert_eq!(seen.len(), 1000);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn chat_history_pages_complete_records_and_keeps_full_tool_outputs_addressable() {
        let path = std::env::temp_dir().join(format!(
            "gc-chat-pages-{}.jsonl",
            crate::auth::random(8).unwrap()
        ));
        let mut file = std::fs::File::create(&path).unwrap();
        for i in 0..125 {
            writeln!(file, "{}", json!({"k":"user","t":format!("message-{i}")})).unwrap();
            writeln!(
                file,
                "{}",
                json!({"k":"tool","name":"bash","id":format!("tool-{i}"),"t":"é".repeat(12000)})
            )
            .unwrap();
        }
        write!(file, "{{\"k\":\"user\",\"t\":\"incomplete").unwrap();
        drop(file);
        let mut before = usize::MAX;
        let mut offset_set = std::collections::HashSet::new();
        loop {
            let page = chat_history(&path, before).unwrap();
            let records = page["records"].as_array().unwrap();
            assert!(records.len() <= 40);
            for item in records {
                assert!(offset_set.insert(item["index"].as_u64().unwrap()));
                if item["record"]["k"] == "tool" {
                    assert_eq!(item["outputBytes"], 24_000);
                    assert_eq!(item["previewTruncated"], true);
                    assert_eq!(item["record"]["t"].as_str().unwrap().len(), 1024);
                }
            }
            let next = page["before"].as_u64().unwrap() as usize;
            if next == 0 {
                break;
            }
            assert!(next < before);
            before = next;
        }
        assert_eq!(offset_set.len(), 250);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn compact_history_loads_more_events_and_reads_full_results_on_demand() {
        let path = std::env::temp_dir().join(format!(
            "gc-compact-history-{}-{}.jsonl",
            std::process::id(),
            crate::loops::now()
        ));
        let mut file = std::fs::File::create(&path).unwrap();
        for i in 0..400 {
            writeln!(file, "{}", json!({"k":"user","t":format!("message-{i}")})).unwrap();
            writeln!(file, "{}", json!({"k":"state","items":["internal notes"]})).unwrap();
        }
        writeln!(
            file,
            "{}",
            json!({"k":"custom","c":"provider/chat-reasoning","d":"PRIVATE_HISTORY_SENTINEL"})
        )
        .unwrap();
        let full = history_path(&path, usize::MAX, false).unwrap();
        let compact = history_path(&path, usize::MAX, true).unwrap();
        assert_eq!(full["records"].as_array().unwrap().len(), 60);
        assert_eq!(compact["records"].as_array().unwrap().len(), 240);
        assert!(!compact.to_string().contains("PRIVATE_HISTORY_SENTINEL"));
        assert!(!compact.to_string().contains("internal notes"));
        let offset = file.stream_position().unwrap();
        let output = "é一".repeat(4000);
        writeln!(
            file,
            "{}",
            json!({"k":"tool","id":"large","name":"bash","t":output})
        )
        .unwrap();
        drop(file);
        let compact = history_path(&path, usize::MAX, true).unwrap();
        let item = compact["records"].as_array().unwrap().last().unwrap();
        assert_eq!(item["previewTruncated"], true);
        assert!(item["record"]["t"].as_str().unwrap().len() <= 4096);
        assert_eq!(item["index"], offset);
        let full = activity_text(&path, offset as usize, 0, "").unwrap();
        assert_eq!(full["text"], output);
        assert_eq!(full["eof"], true);
        let mut before = usize::MAX;
        let mut seen = std::collections::HashSet::new();
        loop {
            let page = history_path(&path, before, true).unwrap();
            for item in page["records"].as_array().unwrap() {
                assert!(seen.insert(item["index"].as_u64().unwrap()));
            }
            let next = page["before"].as_u64().unwrap() as usize;
            if next == 0 {
                break;
            }
            assert!(next < before);
            before = next;
        }
        assert_eq!(seen.len(), 401);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn live_feed_is_bounded_and_keeps_decision_until_answered() {
        let (writer, _reader) = UnixStream::pair().unwrap();
        let b = Bridge {
            epoch: 0,
            writer: Mutex::new(writer),
            feed: Mutex::new(Feed {
                seq: 0,
                bytes: 0,
                events: VecDeque::new(),
                snapshot: Value::Null,
                active: false,
                interaction: None,
                secret_submission: None,
                connected: true,
                live: VecDeque::new(),
                live_bytes: 0,
                live_clipped: false,
            }),
            changed: Condvar::new(),
            closing: AtomicBool::new(false),
        };
        b.push(json!({"t":"waiting"}));
        {
            let f = b.feed.lock().unwrap();
            assert!(f.active);
            assert_eq!(f.live.front().unwrap()["t"], "waiting");
        }
        b.push(json!({"t":"command_start","name":"review"}));
        {
            let f = b.feed.lock().unwrap();
            assert!(f.active);
            assert!(f.live.is_empty());
        }
        b.push(json!({"t":"command_done","name":"review"}));
        assert!(!b.feed.lock().unwrap().active);
        b.push(json!({"t":"interaction","id":"one","request":{"kind":"question"}}));
        for _ in 0..2000 {
            b.push(json!({"t":"text","delta":"x".repeat(1000)}));
        }
        {
            let f = b.feed.lock().unwrap();
            assert!(f.events.len() <= MAX_EVENTS);
            assert!(f.bytes <= MAX_EVENT_BYTES);
            assert_eq!(f.interaction.as_ref().unwrap()["id"], "one");
        }
        b.push(json!({"t":"interaction_done"}));
        assert!(b.feed.lock().unwrap().interaction.is_none());
    }
    #[test]
    fn parser_rejects_duplicate_lengths_and_chunked_frames() {
        for wire in [
            "POST / HTTP/1.1\r\nContent-Length: 0\r\nContent-Length: 1\r\n\r\n",
            "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 65537\r\n\r\n",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let wire = wire.to_string();
            let writer = std::thread::spawn(move || {
                let mut s = TcpStream::connect(address).unwrap();
                s.write_all(wire.as_bytes()).unwrap();
            });
            let (mut stream, _) = listener.accept().unwrap();
            assert!(request(&mut stream).is_err());
            writer.join().unwrap();
        }
    }
}
