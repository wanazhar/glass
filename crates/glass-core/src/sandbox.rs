//! Optional OS-level confinement for shell commands.
//!
//! glass-core ships no permission system on purpose: `bash` runs what the
//! model asks for, and the README says to run it somewhere you are willing to
//! lose. That is the right default for a single-user tool, but it leaves
//! unattended runs and prompt-injection scenarios unbounded. This module is
//! the opt-in middle ground: kernel-enforced confinement that needs no
//! prompts, ported from Codex's sandbox modes.
//!
//! Three policies:
//!
//! - `off` (default): exactly the old behavior.
//! - `workspace`: writes only under the workspace, the temp dir, the glass
//!   data directory, the user's cache/toolchain dirs (`~/.cache`, `~/.cargo`),
//!   and `/dev/null`. Reads are unrestricted.
//! - `strict`: the write-jail plus a read/execute allowlist (system dirs, the
//!   toolchain, the workspace). Anything outside it fails — deliberately
//!   breakage-tolerant, documented as such.
//!
//! Linux uses Landlock (kernel 5.13+; raw syscalls, no dependency beyond the
//! `libc` the crate already uses). macOS wraps commands with `sandbox-exec`.
//!
//! With confinement on, two more boundaries apply: outbound TCP is limited to
//! an allowlist of ports (Landlock ABI 4, Linux 6.7+; per-port is all the
//! kernel offers — no host filtering, no localhost-only), and credential-ish
//! environment variables are removed from shell children so the model cannot
//! read the harness's own API keys out of `env`. A platform that cannot
//! deliver the requested policy warns once; `strict` refuses to run commands
//! at all rather than silently downgrading.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

use crate::config;

/// What shell commands may touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Policy {
    /// No confinement. The shipped default.
    #[default]
    Off,
    /// Writes only under the workspace, temp, caches, and the glass data dir.
    Workspace,
    /// Write-jail plus a read/execute allowlist.
    Strict,
}

impl Policy {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Policy::Off),
            "workspace" => Some(Policy::Workspace),
            "strict" => Some(Policy::Strict),
            _ => None,
        }
    }
}

/// Model shell permission profile. It is separate from extension confinement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PermissionProfile {
    #[default]
    Unrestricted,
    WorkspaceEdit,
    ReadOnly,
}

impl PermissionProfile {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "unrestricted" => Some(Self::Unrestricted),
            "restricted" | "workspace-edit" | "workspace_edit" => Some(Self::WorkspaceEdit),
            "read-only" | "read_only" => Some(Self::ReadOnly),
            _ => None,
        }
    }
}

/// Exact command approvals held only for the lifetime of one session.
#[derive(Debug, Default)]
pub struct SessionApprovals(std::collections::BTreeSet<String>);

impl SessionApprovals {
    pub fn approve_exact(&mut self, command: &str) {
        self.0.insert(command.to_owned());
    }
    pub fn permits_exact(&self, command: &str) -> bool {
        self.0.contains(command)
    }

    /// Check an exception request. A caller may show an interactive prompt
    /// only for `NeedsInteractiveApproval`; headless callers must surface the
    /// refusal and must not launch the command with a wider policy.
    pub fn decision(&self, command: &str, headless: bool) -> ApprovalDecision {
        if self.permits_exact(command) {
            ApprovalDecision::Approved
        } else if headless {
            ApprovalDecision::RefusedHeadless
        } else {
            ApprovalDecision::NeedsInteractiveApproval
        }
    }
}

/// Outbound host allow/deny policy for the egress CONNECT proxy.
///
/// Match semantics: an exact host always matches; a `*.suffix` pattern
/// matches the suffix at a dot boundary (`*.github.com` matches
/// `api.github.com` and `github.com`'s subdomains but not
/// `evil-github.com`). Deny entries are checked first, so a deny always
/// wins over an allow; when the allowlist is non-empty, every host not on
/// it is denied (default-deny), and an empty allowlist with a deny-only
/// list denies exactly the listed hosts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostPolicy {
    allow: Vec<String>,
    deny: Vec<String>,
}

impl HostPolicy {
    pub fn new(allow: Vec<String>, deny: Vec<String>) -> Self {
        let norm = |mut v: Vec<String>| {
            v.retain(|h| !h.trim().is_empty());
            v.sort();
            v
        };
        Self {
            allow: norm(allow),
            deny: norm(deny),
        }
    }

    pub fn allow_len(&self) -> usize {
        self.allow.len()
    }

    pub fn deny_len(&self) -> usize {
        self.deny.len()
    }

    /// `Ok(())` when the connect is allowed, `Err(reason)` naming the host
    /// when refused. The reason is the refusal body the client sees.
    pub fn check(&self, host: &str) -> Result<(), String> {
        let host = host.trim().to_ascii_lowercase();
        if Self::matches(&host, &self.deny) {
            return Err(format!("egress denied by policy: {host}"));
        }
        if self.allow.is_empty() {
            // Empty allowlist with denials = deny-list mode; without them
            // it denies everything (a pure policy proxy).
            if self.deny.is_empty() {
                return Err(format!(
                    "egress denied by policy (no hosts allowed): {host}"
                ));
            }
            return Ok(());
        }
        if Self::matches(&host, &self.allow) {
            return Ok(());
        }
        Err(format!(
            "egress denied by policy: {host} is not in sandbox.egress_allow; ask for the exact command exception to reach it"
        ))
    }

    pub fn allows_ip(&self, ip: std::net::IpAddr) -> bool {
        if self
            .deny
            .iter()
            .any(|entry| Self::ip_entry_matches(entry, ip))
        {
            return false;
        }
        self.allow
            .iter()
            .any(|entry| Self::ip_entry_matches(entry, ip))
    }

    pub fn valid_entry(entry: &str) -> bool {
        let entry = entry.trim();
        if entry.is_empty() {
            return false;
        }
        if let Some(suffix) = entry.strip_prefix("*.") {
            return Self::valid_host_entry(suffix);
        }
        Self::parse_ip_entry(entry).is_some() || Self::valid_host_entry(entry)
    }

    fn valid_host_entry(entry: &str) -> bool {
        !entry.is_empty()
            && !entry.contains('/')
            && !entry.contains(':')
            && !entry.chars().any(|c| c.is_control() || c.is_whitespace())
    }

    fn matches(host: &str, list: &[String]) -> bool {
        let literal_ip = host.parse::<std::net::IpAddr>().ok();
        list.iter().any(|entry| {
            if let Some(suffix) = entry.strip_prefix("*.") {
                host == suffix || host.ends_with(&format!(".{suffix}"))
            } else if host == entry.as_str() {
                true
            } else {
                literal_ip.is_some_and(|ip| Self::ip_entry_matches(entry, ip))
            }
        })
    }

    fn ip_entry_matches(entry: &str, ip: std::net::IpAddr) -> bool {
        let Some((network, prefix)) = Self::parse_ip_entry(entry) else {
            return false;
        };
        match (network, ip) {
            (std::net::IpAddr::V4(network), std::net::IpAddr::V4(ip)) if prefix <= 32 => {
                let mask = if prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - prefix)
                };
                (u32::from(network) & mask) == (u32::from(ip) & mask)
            }
            (std::net::IpAddr::V6(network), std::net::IpAddr::V6(ip)) if prefix <= 128 => {
                let mask = if prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - prefix)
                };
                (u128::from(network) & mask) == (u128::from(ip) & mask)
            }
            _ => false,
        }
    }

    fn parse_ip_entry(entry: &str) -> Option<(std::net::IpAddr, u8)> {
        let entry = entry.trim();
        let (address, explicit_prefix) = if let Some((address, prefix)) = entry.split_once('/') {
            (address, Some(prefix.trim().parse::<u8>().ok()?))
        } else {
            (entry, None)
        };
        let address = address
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .ok()?;
        let max_prefix = match address {
            std::net::IpAddr::V4(_) => 32,
            std::net::IpAddr::V6(_) => 128,
        };
        let prefix = explicit_prefix.unwrap_or(max_prefix);
        (prefix <= max_prefix).then_some((address, prefix))
    }
}

/// Apply the configured jail or a previously approved exact-command
/// exception to this one child. Approval bypasses only this child's jail; it
/// never mutates the process-wide profile or approves another command.
pub fn harden_command(
    cmd: &mut Command,
    command: &str,
    approvals: &SessionApprovals,
    exception_requested: bool,
    headless: bool,
) -> Result<(), String> {
    crate::policy::shell(command)?;
    if !exception_requested {
        harden(cmd);
        return Ok(());
    }
    match approvals.decision(command, headless) {
        ApprovalDecision::Approved => Ok(()),
        ApprovalDecision::NeedsInteractiveApproval => Err(
            "this exact command needs an interactive permission decision before execution".into(),
        ),
        ApprovalDecision::RefusedHeadless => Err(
            "headless mode cannot approve this exact-command exception; retry in an interactive session".into(),
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approved,
    NeedsInteractiveApproval,
    RefusedHeadless,
}

struct State {
    policy: Policy,
    permission_profile: PermissionProfile,
    extension_strict: bool,
    /// Linux: prepared Landlock ruleset, applied in each child before exec.
    #[cfg(target_os = "linux")]
    jail: Option<std::os::fd::RawFd>,
    /// macOS: the SBPL profile handed to sandbox-exec.
    #[cfg(target_os = "macos")]
    profile: Option<String>,
    /// Set when `strict` was requested and the platform cannot deliver it:
    /// commands must be refused rather than run bare.
    refusal: Option<String>,
    /// Remove credential-ish variables from shell children.
    scrub_env: bool,
    /// Credential variables exempted from the scrub because the operator
    /// explicitly allowed the CLI that needs them.
    cli_env: Vec<String>,
}

static STATE: OnceLock<State> = OnceLock::new();

/// The egress CONNECT proxy, spawned only when `sandbox_egress = "policy"`
/// *and* the sandbox is on. Holding the box keeps the listener thread alive;
/// dropping it (process exit) closes the port.
static EGRESS: OnceLock<Option<crate::egress::Proxy>> = OnceLock::new();
static INIT_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();

impl State {
    fn off() -> Self {
        Self {
            policy: Policy::Off,
            permission_profile: PermissionProfile::Unrestricted,
            extension_strict: false,
            #[cfg(target_os = "linux")]
            jail: None,
            #[cfg(target_os = "macos")]
            profile: None,
            refusal: None,
            scrub_env: false,
            cli_env: Vec::new(),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
fn own_test_ruleset_fd(fd: std::os::fd::RawFd) -> std::os::fd::OwnedFd {
    use std::os::fd::FromRawFd;

    // SAFETY: successful Landlock builders return one newly owned ruleset fd.
    unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) }
}

/// macOS keeps each user's compiler and module caches in a private cache
/// directory (`/var/folders/../C`); swift and clang write there even when
/// `TMPDIR` points elsewhere.
#[cfg(target_os = "macos")]
fn user_cache_dir() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut buf = vec![0u8; 1024];
    // SAFETY: confstr writes at most `buf.len()` bytes into the buffer it is given.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if len == 0 || len > buf.len() {
        return None;
    }
    buf.truncate(len - 1);
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

#[cfg(not(target_os = "macos"))]
fn user_cache_dir() -> Option<PathBuf> {
    None
}

/// Paths a confined command may write beneath.
fn writable_paths(workspace: &std::path::Path) -> Vec<PathBuf> {
    let mut out = vec![
        workspace.to_path_buf(),
        std::env::temp_dir(),
        PathBuf::from("/var/tmp"),
        config::data_dir(),
        config::config_dir(),
    ];
    out.extend(user_cache_dir());
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        // Build tools write caches here; jailing these away would make the
        // sandbox useless for the work it exists to make safe.
        out.push(home.join(".cache"));
        out.push(home.join(".cargo"));
        out.push(home.join(".rustup"));
    }
    out
}

fn workspace_edit_paths(workspace: &std::path::Path) -> Vec<PathBuf> {
    let mut out = vec![
        workspace.to_path_buf(),
        std::env::temp_dir(),
        PathBuf::from("/var/tmp"),
    ];
    out.extend(user_cache_dir());
    out
}

/// A `sandbox_cli` entry names one operator CLI: lowercase letters, digits,
/// and dashes, bounded so config mistakes surface instead of silently never
/// matching an environment variable.
pub fn valid_cli_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The configuration directories an allowed CLI reads its credentials from,
/// read-only inside the jail. Scoped to the tool's conventional locations —
/// never the whole home directory — so a confined command cannot browse
/// unrelated dotfiles.
fn cli_config_dirs(name: &str) -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let home = PathBuf::from(home);
    // Only directories that exist are pinned: a missing one carries no
    // credentials, and a pin that cannot be resolved would weaken the whole
    // ruleset build instead of simply protecting nothing.
    [
        home.join(".config").join(name),
        home.join(format!(".{name}")),
    ]
    .into_iter()
    .filter(|dir| dir.is_dir())
    .collect()
}

/// The credential variables an allowed CLI needs, exempted from the
/// environment scrub. Conventional `<CLI>_TOKEN` shapes cover most tools;
/// idiosyncratic names are listed explicitly.
fn cli_env_names(name: &str) -> Vec<String> {
    let upper = name.to_ascii_uppercase().replace('-', "_");
    let mut out = vec![
        format!("{upper}_TOKEN"),
        format!("{upper}_API_KEY"),
        format!("{upper}_API_TOKEN"),
    ];
    if name == "gh" {
        out.push("GITHUB_TOKEN".into());
        out.push("GH_ENTERPRISE_TOKEN".into());
    }
    out
}

/// Paths a `strict` command may read and execute beneath.
fn readable_paths(workspace: &std::path::Path, cli: &[String]) -> Vec<PathBuf> {
    let mut out = vec![
        workspace.to_path_buf(),
        PathBuf::from("/usr"),
        PathBuf::from("/bin"),
        PathBuf::from("/sbin"),
        PathBuf::from("/lib"),
        PathBuf::from("/lib64"),
        PathBuf::from("/etc"),
        PathBuf::from("/opt"),
        PathBuf::from("/run"),
        PathBuf::from("/dev"),
        std::env::temp_dir(),
        PathBuf::from("/var/tmp"),
        config::data_dir(),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        out.push(home.join(".cargo"));
        out.push(home.join(".rustup"));
        out.push(home.join(".cache"));
    }
    // The service contract makes the operator's agent CLIs part of PATH even
    // when their launcher is installed beneath a user directory. Grant exactly
    // the directories needed to execute those declared tools, including the
    // target of a symlinked launcher, rather than every directory in PATH.
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            for tool in ["gh", "devin", "codex", "herdr"] {
                let executable = directory.join(tool);
                if executable.is_file() {
                    // The strict jail pins paths without following symlinks,
                    // so the pinned directory must be the resolved one: a
                    // launcher directory reached through a symlinked parent
                    // (packaged installs do this) would otherwise fail to pin
                    // and drag the whole ruleset down with it.
                    if let Ok(resolved) = executable.canonicalize()
                        && let Some(parent) = resolved.parent()
                    {
                        out.push(parent.to_path_buf());
                    }
                }
            }
        }
    }
    for name in cli {
        out.extend(cli_config_dirs(name));
    }
    out.sort();
    out.dedup();
    out
}

/// Initialise the process-wide sandbox state. Returns warnings to print.
pub fn init(cfg: &config::Config) -> Vec<String> {
    let _guard = INIT_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut warnings = Vec::new();
    if STATE.get().is_some() || EGRESS.get().is_some() {
        warnings
            .push("sandbox is already initialized; the first process policy remains active".into());
        return warnings;
    }
    let effective = match cfg.permission_profile {
        PermissionProfile::ReadOnly => Policy::Strict,
        PermissionProfile::WorkspaceEdit if cfg.sandbox == Policy::Off => Policy::Workspace,
        _ => cfg.sandbox,
    };
    // Egress policy proxy only exists under a sandbox; without one the
    // child can reach the network anyway and a policy proxy would be
    // decoration, not enforcement.
    let egress_proxy_started;
    if cfg.sandbox_egress == "policy" {
        if effective == Policy::Off {
            warnings.push(
                "sandbox_egress = policy needs sandbox = workspace or strict; commands are refused until confinement is enabled".into(),
            );
            let _ = EGRESS.set(None);
            egress_proxy_started = false;
        } else {
            let policy = HostPolicy::new(
                cfg.egress_allow.clone(),
                // The deny list is empty for now: the allowlist is the
                // policy. A `egress_deny` key arrives when a workspace needs
                // both lists.
                Vec::new(),
            );
            match crate::egress::Proxy::spawn(policy) {
                Ok(proxy) => {
                    warnings.push(format!(
                        "egress policy proxy on {} (allow {} hosts) · denied CONNECT names the host",
                        proxy.url(),
                        proxy.policy_shape().0
                    ));
                    let _ = EGRESS.set(Some(proxy));
                    egress_proxy_started = true;
                }
                Err(e) => {
                    // Fail closed: no proxy means no policy enforcement, so
                    // refusing commands is safer than pretending.
                    warnings.push(format!(
                        "egress proxy failed to start ({e}); commands are refused because the requested egress policy is unavailable"
                    ));
                    let _ = EGRESS.set(None);
                    egress_proxy_started = false;
                }
            }
        }
    } else {
        let _ = EGRESS.set(None);
        egress_proxy_started = false;
    }
    let scrub = match cfg.sandbox_env.as_str() {
        "inherit" => false,
        "scrub" => true,
        // Default follows the sandbox: confinement on means the model should
        // not be able to read the harness's own credentials out of `env`.
        _ => effective != Policy::Off,
    };
    let state = if effective == Policy::Off {
        State {
            permission_profile: cfg.permission_profile,
            scrub_env: scrub,
            cli_env: Vec::new(),
            ..State::off()
        }
    } else {
        let mut state = build_state(cfg, effective, &mut warnings);
        state.permission_profile = cfg.permission_profile;
        state.scrub_env = scrub;
        state
    };
    let mut state = state;
    if let Some(reason) = egress_policy_refusal(
        cfg.sandbox_egress == "policy",
        effective,
        confinement_active(&state),
        egress_proxy_started,
    ) {
        state.refusal.get_or_insert_with(|| reason.into());
    }
    state.extension_strict = cfg.extension_isolation == "strict";
    state.cli_env = cfg
        .sandbox_cli
        .iter()
        .flat_map(|name| cli_env_names(name))
        .collect();
    let _ = STATE.set(state);
    warnings
}

fn egress_policy_refusal(
    requested: bool,
    effective_sandbox: Policy,
    confinement_active: bool,
    proxy_started: bool,
) -> Option<&'static str> {
    if !requested {
        None
    } else if effective_sandbox == Policy::Off {
        Some("sandbox egress policy requires workspace or strict confinement")
    } else if !confinement_active {
        Some("the requested egress policy requires active sandbox confinement")
    } else if !proxy_started {
        Some("the requested egress policy proxy could not start")
    } else {
        None
    }
}

fn confinement_active(state: &State) -> bool {
    #[cfg(target_os = "linux")]
    {
        state.jail.is_some()
    }
    #[cfg(target_os = "macos")]
    {
        state.profile.is_some()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = state;
        false
    }
}

#[cfg(target_os = "linux")]
fn build_state(cfg: &config::Config, policy: Policy, warnings: &mut Vec<String>) -> State {
    let strict = policy == Policy::Strict;
    let ports = cfg.sandbox_ports.as_slice();
    let writable = if cfg.permission_profile == PermissionProfile::ReadOnly {
        Vec::new()
    } else if cfg.permission_profile == PermissionProfile::WorkspaceEdit {
        workspace_edit_paths(&cfg.workspace)
    } else {
        writable_paths(&cfg.workspace)
    };
    match landlock::build(
        &cfg.workspace,
        &writable,
        &readable_paths(&cfg.workspace, &cfg.sandbox_cli),
        strict,
        Some(ports),
    ) {
        Ok((fd, notes)) => {
            warnings.extend(notes);
            State {
                policy,
                permission_profile: PermissionProfile::Unrestricted,
                jail: Some(fd),
                refusal: None,
                scrub_env: false,
                cli_env: Vec::new(),
                extension_strict: false,
            }
        }
        Err(e) => {
            if strict || cfg.permission_profile != PermissionProfile::Unrestricted {
                warnings.push(format!(
                    "sandbox = strict could not be set up ({e}); shell commands will be refused"
                ));
                State {
                    policy,
                    permission_profile: PermissionProfile::Unrestricted,
                    jail: None,
                    refusal: Some("the Landlock ruleset could not be created".into()),
                    scrub_env: false,
                    cli_env: Vec::new(),
                    extension_strict: false,
                }
            } else {
                warnings.push(format!(
                    "sandbox = workspace unavailable ({e}); commands run unsandboxed"
                ));
                State::off()
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn build_state(cfg: &config::Config, policy: Policy, warnings: &mut Vec<String>) -> State {
    if !std::path::Path::new("/usr/bin/sandbox-exec").exists() {
        if policy == Policy::Strict || cfg.permission_profile != PermissionProfile::Unrestricted {
            warnings.push(
                "sandbox = strict needs /usr/bin/sandbox-exec; shell commands will be refused"
                    .into(),
            );
            return State {
                policy,
                permission_profile: PermissionProfile::Unrestricted,
                profile: None,
                refusal: Some("sandbox-exec is not available".into()),
                scrub_env: false,
                cli_env: Vec::new(),
                extension_strict: false,
            };
        }
        warnings.push("sandbox unavailable (no sandbox-exec); commands run unsandboxed".into());
        return State::off();
    }
    let profile = mac::profile(
        &cfg.workspace,
        &if cfg.permission_profile == PermissionProfile::ReadOnly {
            Vec::new()
        } else if cfg.permission_profile == PermissionProfile::WorkspaceEdit {
            workspace_edit_paths(&cfg.workspace)
        } else {
            writable_paths(&cfg.workspace)
        },
        &readable_paths(&cfg.workspace, &cfg.sandbox_cli),
        policy == Policy::Strict,
        cfg.permission_profile == PermissionProfile::ReadOnly,
    );
    warnings.push(
        "sandbox: outbound network is not restricted on macOS in this version; \
         credential environment scrubbing still applies"
            .into(),
    );
    State {
        policy,
        permission_profile: PermissionProfile::Unrestricted,
        profile: Some(profile),
        refusal: None,
        scrub_env: false,
        cli_env: Vec::new(),
        extension_strict: false,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn build_state(_cfg: &config::Config, policy: Policy, warnings: &mut Vec<String>) -> State {
    if policy == Policy::Strict || _cfg.permission_profile != PermissionProfile::Unrestricted {
        warnings.push(
            "sandbox = strict is not supported on this platform; commands will be refused".into(),
        );
        State {
            policy,
            permission_profile: PermissionProfile::Unrestricted,
            refusal: Some("unsupported platform".into()),
            scrub_env: false,
            cli_env: Vec::new(),
            extension_strict: false,
        }
    } else {
        warnings.push("sandbox is not supported on this platform; running unsandboxed".into());
        State::off()
    }
}

/// Build the shell command for one line, wrapped if the platform demands it.
pub fn shell(command: &str) -> Command {
    let mut cmd = shell_inner(command);
    // Egress policy: point the child at the CONNECT proxy when it exists.
    // curl, npm, cargo, and pip all honor these variables; a tool that
    // ignores them is exactly what the CONNECT refusal diagnostic is for.
    if let Some(Some(proxy)) = EGRESS.get() {
        let url = proxy.url();
        cmd.env("http_proxy", &url)
            .env("https_proxy", &url)
            .env("HTTP_PROXY", &url)
            .env("HTTPS_PROXY", &url)
            // ALL_PROXY covers tools like git+ssh wrappers that look only
            // at the generic variable.
            .env("ALL_PROXY", &url)
            // 127.0.0.1 is the proxy itself; a local service the command
            // probes should not be sent through it.
            .env("NO_PROXY", "127.0.0.1,localhost");
    }
    cmd
}

/// A directly spawned program confined like a shell command. macOS wraps the
/// executable in sandbox-exec under the active profile; Linux relies on the
/// caller applying [`harden`] so the Landlock jail enters pre-exec. Without
/// active confinement this is a plain command — callers that promised
/// confinement must check [`refusal`] first and fail closed.
pub fn program(program: &str, args: &[String]) -> Command {
    #[cfg(target_os = "macos")]
    if let Some(state) = STATE.get()
        && state.policy != Policy::Off
        && let Some(profile) = &state.profile
    {
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.args(["-p", profile, program]);
        cmd.args(args);
        return cmd;
    }
    let mut cmd = Command::new(program);
    cmd.args(args);
    cmd
}

fn shell_inner(command: &str) -> Command {
    #[cfg(target_os = "macos")]
    if let Some(state) = STATE.get()
        && state.policy != Policy::Off
        && let Some(profile) = &state.profile
    {
        return mac::shell(profile, command);
    }
    let mut cmd = Command::new("/bin/bash");
    cmd.arg("-c").arg(command);
    cmd
}

/// Apply the kernel-side confinement to a child before it execs.
pub fn harden(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let Some(fd) = STATE.get().and_then(|s| s.jail) else {
            return;
        };
        // Runs after fork, before exec: syscalls only, no allocation on the
        // happy path, so it is safe in a pre-exec context.
        unsafe {
            cmd.pre_exec(move || landlock::enter(fd));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
}

/// Why commands must be refused, when `strict` could not be delivered.
pub fn refusal() -> Option<&'static str> {
    STATE.get().and_then(|s| s.refusal.as_deref())
}

/// Variable names that hand a shell child ambient credentials.
///
/// Reading the harness's own API key out of `env` is the cheapest possible
/// exfiltration path for a prompt-injected command, and shared build hosts
/// leak CI tokens the same way. The list errs toward stripping: a build that
/// needs a secret can be given one explicitly in the command.
pub(crate) fn is_sensitive(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "SSH_AUTH_SOCK",
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "NPM_TOKEN",
        "NODE_AUTH_TOKEN",
        "CARGO_REGISTRY_TOKEN",
        "DOCKER_AUTH_CONFIG",
        "NETRC",
    ];
    let upper = name.to_ascii_uppercase();
    if EXACT.contains(&upper.as_str()) {
        return true;
    }
    if upper.starts_with("AWS_")
        || upper.starts_with("GH_")
        || upper.starts_with("GITHUB_")
        || upper.starts_with("DOCKER_")
    {
        return true;
    }
    [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "API_KEY",
        "APIKEY",
        "ACCESS_KEY",
        "PRIVATE_KEY",
        "CREDENTIAL",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

/// Always remove placeholder credentials; optionally scrub other sensitive variables.
pub fn scrub_env(cmd: &mut Command) {
    let scrub_all = STATE.get().is_some_and(|s| s.scrub_env);
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        let exempted = STATE.get().is_some_and(|s| {
            s.cli_env
                .iter()
                .any(|exempt| exempt == &name.to_ascii_uppercase())
        });
        if key.as_encoded_bytes().starts_with(b"GLASS_SECRET_")
            || (scrub_all && is_sensitive(&name) && !exempted)
        {
            cmd.env_remove(key);
        }
    }
}

/// Remove credential-like variables unconditionally, for extension children.
/// Their grandchildren inherit this scrubbed environment.
pub fn scrub_sensitive_env(cmd: &mut Command) {
    let safe = std::env::vars_os()
        .filter(|(key, _)| !is_sensitive(&key.to_string_lossy()))
        .collect::<Vec<_>>();
    cmd.env_clear().envs(safe);
}

/// The effective policy, for diagnostics.
pub fn policy() -> Policy {
    STATE.get().map(|s| s.policy).unwrap_or(Policy::Off)
}

/// Whether strict extension declarations must be inspected before launch.
pub fn extension_isolation_strict() -> bool {
    STATE.get().is_some_and(|state| state.extension_strict)
}

/// Permission profile label for status and doctor surfaces.
pub fn permission_profile_label() -> &'static str {
    match STATE
        .get()
        .map(|state| state.permission_profile)
        .unwrap_or_default()
    {
        PermissionProfile::Unrestricted => "unrestricted",
        PermissionProfile::WorkspaceEdit => "workspace-edit",
        PermissionProfile::ReadOnly => "read-only",
    }
}

/// Extension confinement label for status and doctor surfaces.
pub fn extension_isolation_label() -> &'static str {
    if extension_isolation_strict() {
        "strict"
    } else {
        "off"
    }
}

/// A value-free summary suitable for diagnostic display.
pub fn security_summary() -> String {
    let refusal = refusal()
        .map(|reason| format!("; refused: {reason}"))
        .unwrap_or_default();
    format!(
        "permission_profile={}; extension_isolation={}{}",
        permission_profile_label(),
        extension_isolation_label(),
        refusal
    )
}

/// Filesystem and network access declared before an extension process starts.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionCapabilities {
    pub filesystem: ExtensionFilesystem,
    pub network: Vec<u16>,
    pub subprocess: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionFilesystem {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
}

/// Read `<script-or-binary>.capabilities.json` before startup. Strict mode
/// refuses missing, invalid, or unresolvable declarations.
#[allow(dead_code)] // state-aware launch-readiness helper for the host integration
pub fn extension_capabilities(
    spec: &str,
    workspace: &std::path::Path,
) -> Result<Option<ExtensionCapabilities>, String> {
    if !extension_isolation_strict() {
        return Ok(None);
    }
    inspect_extension_capabilities(spec, workspace).map(Some)
}

/// Inspect and validate the pre-execution capability sidecar without launching
/// the extension. Status/enable flows can use this even while isolation is off.
pub fn inspect_extension_capabilities(
    _spec: &str,
    _workspace: &std::path::Path,
) -> Result<ExtensionCapabilities, String> {
    #[cfg(target_os = "linux")]
    {
        let roots = landlock::PathRoots::new(_workspace)?;
        let (caps, _sidecar, _entrypoint) = load_extension_capabilities(_spec, &roots)?;
        let (_writes, _reads) = landlock::pin_capability_paths(&caps, &roots)?;
        Ok(caps)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("safe capability path inspection requires Linux openat2".into())
    }
}

#[cfg(target_os = "linux")]
fn load_extension_capabilities(
    spec: &str,
    roots: &landlock::PathRoots,
) -> Result<(ExtensionCapabilities, PathBuf, std::fs::File), String> {
    let parts = crate::ext::host::arguments(spec)?;
    let target = parts.last().ok_or("extension command is empty")?;
    let raw = PathBuf::from(target);
    let relative_with_path = !raw.is_absolute() && (target.contains('/') || target.contains('\\'));
    // A trailing argument is interpreted from the extension's configured
    // current directory (the workspace), even when it has no slash. Only a
    // bare one-token command is resolved through PATH.
    let path_is_executable = parts.len() == 1;
    let candidates = if raw.is_absolute() || relative_with_path || !path_is_executable {
        vec![raw.clone()]
    } else {
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join(&raw))
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    #[cfg(target_os = "linux")]
    {
        let mut last_error = None;
        for candidate in candidates {
            match roots.open(&candidate, libc::O_PATH | libc::O_CLOEXEC) {
                Ok(entrypoint) => {
                    if entrypoint
                        .metadata()
                        .map_err(|error| error.to_string())?
                        .file_type()
                        .is_symlink()
                    {
                        last_error =
                            Some(format!("entrypoint {} is a symlink", candidate.display()));
                        continue;
                    }
                    let mut sidecar_name = candidate.as_os_str().to_os_string();
                    sidecar_name.push(".capabilities.json");
                    let sidecar = PathBuf::from(sidecar_name);
                    let descriptor = roots.open(&sidecar, libc::O_RDONLY | libc::O_CLOEXEC)
                        .map_err(|error| format!("strict extension isolation requires capability declaration {} as a regular no-symlink file: {error}", sidecar.display()))?;
                    let caps = parse_pinned_sidecar(descriptor, &sidecar)?;
                    return Ok((caps, sidecar, entrypoint));
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(format!(
            "strict extension isolation cannot safely resolve entrypoint `{target}` or its sidecar: {}",
            last_error.unwrap_or_else(|| "no candidate path".into())
        ))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = candidates;
        Err("strict extension capability inspection requires Linux openat2".into())
    }
}

#[cfg(target_os = "linux")]
fn parse_pinned_sidecar(
    mut descriptor: std::fs::File,
    sidecar: &std::path::Path,
) -> Result<ExtensionCapabilities, String> {
    let metadata = descriptor.metadata().map_err(|error| {
        format!(
            "cannot inspect extension capability declaration {}: {error}",
            sidecar.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "extension capability declaration {} is not a regular file",
            sidecar.display()
        ));
    }
    if metadata.len() > 32 * 1024 {
        return Err(format!(
            "extension capability declaration {} exceeds 32 KiB",
            sidecar.display()
        ));
    }
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    descriptor
        .by_ref()
        .take(32 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            format!(
                "cannot read pinned extension capability declaration {}: {error}",
                sidecar.display()
            )
        })?;
    if bytes.len() > 32 * 1024 {
        return Err(format!(
            "extension capability declaration {} exceeds 32 KiB",
            sidecar.display()
        ));
    }
    let after = descriptor
        .metadata()
        .map_err(|error| format!("cannot recheck capability declaration: {error}"))?;
    if bytes.len() as u64 != metadata.len()
        || metadata.dev() != after.dev()
        || metadata.ino() != after.ino()
        || metadata.len() != after.len()
        || metadata.mtime() != after.mtime()
        || metadata.mtime_nsec() != after.mtime_nsec()
        || metadata.ctime() != after.ctime()
        || metadata.ctime_nsec() != after.ctime_nsec()
    {
        return Err(format!(
            "extension capability declaration {} changed while it was read",
            sidecar.display()
        ));
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "invalid extension capability declaration {}: {error}",
            sidecar.display()
        )
    })
}

/// Apply a per-extension jail in the child process. MCP subprocesses inherit
/// Landlock restrictions. Landlock cannot deny subprocess creation itself.
#[cfg(target_os = "linux")]
pub fn harden_extension(
    cmd: &mut Command,
    spec: &str,
    workspace: &std::path::Path,
) -> Result<Vec<String>, String> {
    use std::os::unix::process::CommandExt;
    if !extension_isolation_strict() {
        return Ok(Vec::new());
    }
    let roots = landlock::PathRoots::new(workspace)?;
    let (caps, _sidecar, entrypoint) = load_extension_capabilities(spec, &roots)?;
    if landlock::abi().is_none_or(|version| version < 4) {
        return Err("strict extension network capabilities require Landlock ABI 4 (Linux 6.7+); refusing downgrade".into());
    }
    let (fd, notes) = landlock::build_extension(&caps, &roots, entrypoint)?;
    use std::os::fd::{AsRawFd, FromRawFd};
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    unsafe {
        cmd.pre_exec(move || landlock::enter(fd.as_raw_fd()));
    }
    let process_note = if caps.subprocess {
        "extension subprocesses are allowed and inherit the same Landlock jail"
    } else {
        "Landlock cannot deny subprocess creation; any child inherits the same jail"
    };
    let mut notes = notes;
    notes.push(format!(
        "declared capabilities: read {:?}; write {:?}; TCP destination ports {:?}",
        caps.filesystem.read, caps.filesystem.write, caps.network
    ));
    notes.push("Landlock network rules constrain destination ports only; they do not filter destination hosts or local bind addresses".into());
    notes.push(process_note.into());
    let _ = workspace;
    Ok(notes)
}

#[cfg(not(target_os = "linux"))]
pub fn harden_extension(
    _cmd: &mut Command,
    spec: &str,
    workspace: &std::path::Path,
) -> Result<Vec<String>, String> {
    if extension_capabilities(spec, workspace)?.is_some() {
        return Err(
            "strict extension isolation requires Linux Landlock; refusing downgrade".into(),
        );
    }
    Ok(Vec::new())
}

#[cfg(target_os = "linux")]
mod landlock {
    //! Landlock via raw syscalls: enough of ABI 1–3 for a filesystem jail.

    use super::*;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, RawFd};

    // Landlock uses the same syscall numbers on x86_64 and aarch64.
    const SYS_CREATE_RULESET: libc::c_long = 444;
    const SYS_ADD_RULE: libc::c_long = 445;
    const SYS_RESTRICT_SELF: libc::c_long = 446;
    const SYS_OPENAT2: libc::c_long = 437;
    const CREATE_VERSION: u32 = 1 << 0;
    const RULE_PATH_BENEATH: u32 = 1;
    const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const RESOLVE_BENEATH: u64 = 0x08;

    const EXECUTE: u64 = 1 << 0;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    const REMOVE_FILE: u64 = 1 << 4;
    const REMOVE_DIR: u64 = 1 << 5;
    const MAKE_CHAR: u64 = 1 << 6;
    const MAKE_DIR: u64 = 1 << 7;
    const MAKE_REG: u64 = 1 << 8;
    const MAKE_SOCK: u64 = 1 << 9;
    const MAKE_FIFO: u64 = 1 << 10;
    const MAKE_BLOCK: u64 = 1 << 11;
    const MAKE_SYM: u64 = 1 << 12;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;

    // Network rights live in a separate `handled_access_net` field of the
    // ruleset attribute (ABI 4, Linux 6.7+). The bit values collide with the
    // filesystem rights numerically; the kernel disambiguates by rule type.
    const NET_CONNECT_TCP: u64 = 1 << 1;
    const RULE_NET_PORT: u32 = 2;

    const READ_RIGHTS: u64 = READ_FILE | READ_DIR;

    /// ABI version, if Landlock exists on this kernel.
    pub fn abi() -> Option<u32> {
        let v = unsafe {
            libc::syscall(
                SYS_CREATE_RULESET,
                std::ptr::null::<u8>(),
                0usize,
                CREATE_VERSION,
            )
        };
        landlock_abi_version(v)
    }

    fn landlock_abi_version(value: libc::c_long) -> Option<u32> {
        if value < 1 {
            return None;
        }
        u32::try_from(value).ok()
    }

    /// Stable roots shared by sidecar reading, capability resolution and
    /// Landlock rule installation. Relative paths always remain beneath the
    /// same pinned workspace inode, even if its pathname is renamed.
    pub struct PathRoots {
        filesystem: std::fs::File,
        workspace: std::fs::File,
        workspace_path: PathBuf,
    }

    impl PathRoots {
        pub fn new(workspace: &std::path::Path) -> Result<Self, String> {
            use std::os::fd::FromRawFd;
            let workspace_path = workspace.to_path_buf();
            let filesystem = unsafe {
                libc::open(
                    c"/".as_ptr(),
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if filesystem < 0 {
                return Err(format!(
                    "cannot pin filesystem root: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let filesystem = unsafe { std::fs::File::from_raw_fd(filesystem) };
            let workspace_relative = workspace.strip_prefix("/").map_err(|_| {
                format!(
                    "workspace {} must be absolute under strict extension isolation",
                    workspace.display()
                )
            })?;
            if workspace_relative.as_os_str().is_empty() {
                return Err(
                    "strict extension isolation cannot use filesystem root as workspace".into(),
                );
            }
            let workspace = openat2_file(
                filesystem.as_raw_fd(),
                workspace_relative,
                libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
            .map_err(|error| {
                format!(
                    "cannot safely pin workspace {}: {error}",
                    workspace.display()
                )
            })?;
            Ok(Self {
                filesystem,
                workspace,
                workspace_path,
            })
        }

        pub fn open(
            &self,
            path: &std::path::Path,
            flags: libc::c_int,
        ) -> Result<std::fs::File, String> {
            let (root, relative) = if path.is_absolute() {
                (
                    self.filesystem.as_raw_fd(),
                    path.strip_prefix("/")
                        .map_err(|_| "invalid absolute path")?,
                )
            } else {
                (self.workspace.as_raw_fd(), path)
            };
            if relative.as_os_str().is_empty() || relative == std::path::Path::new(".") {
                if !path.is_absolute() {
                    return self
                        .workspace
                        .try_clone()
                        .map_err(|error| error.to_string());
                }
                return Err("strict extension capabilities cannot name filesystem root".into());
            }
            openat2_file(root, relative, flags | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .map_err(|error| format!("openat2 refused {}: {error}", path.display()))
        }

        fn workspace_fd(&self) -> Result<std::fs::File, String> {
            self.workspace
                .try_clone()
                .map_err(|error| format!("cannot clone pinned workspace descriptor: {error}"))
        }

        fn capability_relative(&self, path: &std::path::Path) -> Result<PathBuf, String> {
            if path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
            {
                return Err(format!(
                    "invalid workspace capability path {}",
                    path.display()
                ));
            }
            if path.as_os_str().is_empty() {
                return Ok(PathBuf::from("."));
            }
            Ok(path.to_path_buf())
        }
    }

    fn openat2_file(
        root: RawFd,
        path: &std::path::Path,
        flags: libc::c_int,
    ) -> Result<std::fs::File, String> {
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;
        if path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(format!("path {} contains `..`", path.display()));
        }
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| format!("path {} contains NUL", path.display()))?;
        let how = OpenHow {
            flags: flags as u64,
            mode: 0,
            resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS,
        };
        let fd = unsafe {
            libc::syscall(
                SYS_OPENAT2,
                root,
                c.as_ptr(),
                &how,
                std::mem::size_of::<OpenHow>(),
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(unsafe { std::fs::File::from_raw_fd(fd as i32) })
    }

    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }

    pub fn pin_capability_paths(
        caps: &ExtensionCapabilities,
        roots: &PathRoots,
    ) -> Result<(Vec<std::fs::File>, Vec<std::fs::File>), String> {
        let mut writes = Vec::new();
        let mut reads = Vec::new();
        for path in &caps.filesystem.write {
            writes.push(pin_declared_path(roots, path)?);
        }
        for path in &caps.filesystem.read {
            reads.push(pin_declared_path(roots, path)?);
        }
        for path in [
            "/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/opt", "/run", "/dev", "/proc",
            "/sys",
        ] {
            let path = PathBuf::from(path);
            let path = match path.canonicalize() {
                Ok(path) => path,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!(
                        "cannot resolve runtime path {}: {error}",
                        path.display()
                    ));
                }
            };
            reads.push(roots.open(&path, libc::O_PATH)?);
        }
        Ok((writes, reads))
    }

    pub(super) fn pin_profile_paths(
        roots: &PathRoots,
        paths: &[PathBuf],
        notes: &mut Vec<String>,
    ) -> Result<Vec<std::fs::File>, String> {
        let mut pinned = Vec::with_capacity(paths.len());
        for path in paths {
            if path == &roots.workspace_path {
                pinned.push(roots.workspace_fd()?);
                continue;
            }
            let resolved = if matches!(
                path.as_path(),
                p if p == std::path::Path::new("/bin")
                    || p == std::path::Path::new("/sbin")
                    || p == std::path::Path::new("/lib")
                    || p == std::path::Path::new("/lib64")
            ) {
                match path.canonicalize() {
                    Ok(resolved) => resolved,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(format!(
                            "cannot resolve runtime directory {}: {error}",
                            path.display()
                        ));
                    }
                }
            } else {
                path.clone()
            };
            match std::fs::symlink_metadata(&resolved) {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!(
                        "cannot inspect permission path {}: {error}",
                        path.display()
                    ));
                }
            }
            match roots.open(&resolved, libc::O_PATH) {
                Ok(file) => pinned.push(file),
                // A path that cannot be pinned is skipped, not fatal: the
                // ruleset only ever shrinks, so confinement itself is never
                // weakened, while one unreachable optional directory (a
                // symlinked tool launcher, a dangling cache path) must not
                // refuse every shell command the way a failed build would.
                Err(error) => {
                    notes.push(format!(
                        "sandbox: permission path {} is unreachable ({error}); commands cannot use it",
                        path.display()
                    ));
                    continue;
                }
            }
        }
        Ok(pinned)
    }

    fn pin_dev_null(roots: &PathRoots) -> Result<std::fs::File, String> {
        roots
            .open(std::path::Path::new("/dev/null"), libc::O_PATH)
            .map_err(|error| format!("cannot safely pin /dev/null: {error}"))
    }

    fn pin_declared_path(
        roots: &PathRoots,
        path: &std::path::Path,
    ) -> Result<std::fs::File, String> {
        let file = if path.is_absolute() {
            roots.open(path, libc::O_PATH)?
        } else {
            let relative = roots.capability_relative(path)?;
            roots.open(&relative, libc::O_PATH)?
        };
        if file
            .metadata()
            .map_err(|error| error.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err(format!(
                "declared capability {} escapes the workspace through a symlink",
                path.display()
            ));
        }
        Ok(file)
    }

    pub fn build_extension(
        caps: &ExtensionCapabilities,
        roots: &PathRoots,
        entrypoint: std::fs::File,
    ) -> Result<(RawFd, Vec<String>), String> {
        let abi = abi().ok_or("Landlock is not available on this kernel")?;
        if abi < 4 {
            return Err("strict extension isolation requires Landlock ABI 4 (Linux 6.7+) for network default-deny; refusing downgrade".into());
        }
        let (writes, mut reads) = pin_capability_paths(caps, roots)?;
        reads.push(entrypoint);
        build_extension_pinned(caps, abi, writes, reads)
    }

    pub(super) fn build_extension_pinned(
        caps: &ExtensionCapabilities,
        abi: u32,
        writes: Vec<std::fs::File>,
        reads: Vec<std::fs::File>,
    ) -> Result<(RawFd, Vec<String>), String> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        let mut grants = std::collections::BTreeMap::<(u64, u64), (RawFd, u64)>::new();
        for file in &reads {
            let meta = file.metadata().map_err(|e| e.to_string())?;
            let read_access = if meta.is_dir() {
                READ_RIGHTS
            } else {
                READ_FILE
            };
            grants
                .entry((meta.dev(), meta.ino()))
                .and_modify(|grant| grant.1 |= read_access | EXECUTE)
                .or_insert((file.as_raw_fd(), read_access | EXECUTE));
        }
        for file in &writes {
            let meta = file.metadata().map_err(|e| e.to_string())?;
            let read_access = if meta.is_dir() {
                READ_RIGHTS
            } else {
                READ_FILE
            };
            grants
                .entry((meta.dev(), meta.ino()))
                .and_modify(|grant| grant.1 |= write_rights(abi) | read_access | EXECUTE)
                .or_insert((file.as_raw_fd(), write_rights(abi) | read_access | EXECUTE));
        }
        let fs_handled = write_rights(abi) | READ_RIGHTS | EXECUTE;
        let net_handled = NET_CONNECT_TCP;
        #[repr(C)]
        struct RulesetAttr {
            fs: u64,
            net: u64,
        }
        let attr = RulesetAttr {
            fs: fs_handled,
            net: net_handled,
        };
        let fd = unsafe {
            libc::syscall(
                SYS_CREATE_RULESET,
                &attr as *const RulesetAttr,
                std::mem::size_of::<RulesetAttr>(),
                0u32,
            )
        };
        if fd < 0 {
            return Err(format!(
                "landlock_create_ruleset: {}",
                std::io::Error::last_os_error()
            ));
        }
        let fd = fd as RawFd;
        for (path_fd, rights) in grants.values() {
            if let Err(error) = add_fd(fd, *path_fd, *rights) {
                unsafe { libc::close(fd) };
                return Err(error);
            }
        }
        for port in &caps.network {
            if let Err(error) = add_port(fd, *port, NET_CONNECT_TCP) {
                unsafe { libc::close(fd) };
                return Err(error);
            }
        }
        let _ = (writes, reads); // keep pinned objects alive until every rule is installed
        Ok((fd, Vec::new()))
    }

    /// Write-ish rights this ABI knows about.
    ///
    /// REFER arrived in ABI 2 and TRUNCATE in ABI 3; handling a right the
    /// kernel does not know would make ruleset creation fail outright.
    fn write_rights(abi: u32) -> u64 {
        let mut r = WRITE_FILE
            | REMOVE_FILE
            | REMOVE_DIR
            | MAKE_CHAR
            | MAKE_DIR
            | MAKE_REG
            | MAKE_SOCK
            | MAKE_FIFO
            | MAKE_BLOCK
            | MAKE_SYM;
        if abi >= 2 {
            r |= REFER;
        }
        if abi >= 3 {
            r |= TRUNCATE;
        }
        r
    }

    /// Create a ruleset fd: writes under `writable`; when `strict`, reads and
    /// execs only under `writable` and `readable`; and, when `ports` is given
    /// and the kernel is ABI 4+, outbound TCP limited to those ports.
    ///
    /// Returns the fd plus notes about anything requested but unavailable
    /// (network rules on an older kernel), which the caller surfaces as
    /// warnings rather than silence.
    pub fn build(
        workspace: &std::path::Path,
        writable: &[PathBuf],
        readable: &[PathBuf],
        strict: bool,
        ports: Option<&[u16]>,
    ) -> Result<(RawFd, Vec<String>), String> {
        let mut notes = Vec::new();
        let abi = abi().ok_or("Landlock is not available on this kernel")?;
        let roots = PathRoots::new(workspace)?;
        let writable = pin_profile_paths(&roots, writable, &mut notes)?;
        let readable = if strict {
            pin_profile_paths(&roots, readable, &mut notes)?
        } else {
            Vec::new()
        };
        // The null device is not persistent workspace state. Read-only
        // commands such as git status open it with read/write access.
        let dev_null = Some(pin_dev_null(&roots)?);
        build_pinned(writable, readable, dev_null, strict, ports, abi, &mut notes)
    }

    pub(super) fn build_pinned(
        writable: Vec<std::fs::File>,
        readable: Vec<std::fs::File>,
        dev_null: Option<std::fs::File>,
        strict: bool,
        ports: Option<&[u16]>,
        abi: u32,
        notes: &mut Vec<String>,
    ) -> Result<(RawFd, Vec<String>), String> {
        use std::os::fd::AsRawFd;
        let writes = write_rights(abi);
        let mut handled = writes;
        if strict {
            handled |= READ_RIGHTS | EXECUTE;
        }
        let mut handled_net: u64 = 0;
        if let Some(ports) = ports {
            if abi >= 4 {
                handled_net = NET_CONNECT_TCP;
                let _ = ports;
            } else {
                notes.push(
                    "sandbox: outbound network is unrestricted (network rules need \
                     Landlock ABI 4 / Linux 6.7+)"
                        .into(),
                );
            }
        }
        #[repr(C)]
        struct RulesetAttr {
            fs: u64,
            net: u64,
        }
        let attr = RulesetAttr {
            fs: handled,
            net: handled_net,
        };
        // Older kernels reject an attribute larger than they know, so the
        // size argument must stop at the fields actually in use.
        let (ptr, size): (*const std::ffi::c_void, usize) = if handled_net != 0 {
            (
                (&attr as *const RulesetAttr).cast(),
                std::mem::size_of::<RulesetAttr>(),
            )
        } else {
            ((&attr.fs as *const u64).cast(), std::mem::size_of::<u64>())
        };
        let fd = unsafe { libc::syscall(SYS_CREATE_RULESET, ptr, size, 0u32) };
        if fd < 0 {
            return Err(format!(
                "landlock_create_ruleset: {}",
                std::io::Error::last_os_error()
            ));
        }
        let fd = fd as RawFd;
        let extra = if strict { READ_RIGHTS | EXECUTE } else { 0 };
        let mut failure = None;
        for path in &writable {
            if let Err(e) = add_fd(fd, path.as_raw_fd(), writes | extra) {
                failure = Some(e);
                break;
            }
        }
        if failure.is_none()
            && let Some(null) = &dev_null
        {
            // /dev/null is a file: only file rights are valid there, and a
            // rule may only grant rights the ruleset handles — hence READ_FILE
            // only under strict, where reads are handled.
            let null_rights = WRITE_FILE | if strict { READ_FILE } else { 0 };
            if let Err(e) = add_fd(fd, null.as_raw_fd(), null_rights) {
                failure = Some(e);
            }
        }
        if failure.is_none() && strict {
            for path in readable {
                if let Err(e) = add_fd(fd, path.as_raw_fd(), READ_RIGHTS | EXECUTE) {
                    failure = Some(e);
                    break;
                }
            }
        }
        if failure.is_none() && handled_net != 0 {
            // No rule for a port means it is denied: the handled set is the
            // boundary and the rules are the exceptions to it. Binds are left
            // unrestricted so local test servers keep working.
            for port in ports.unwrap_or(&[]) {
                if let Err(e) = add_port(fd, *port, NET_CONNECT_TCP) {
                    failure = Some(e);
                    break;
                }
            }
        }
        match failure {
            None => Ok((fd, notes.clone())),
            Some(e) => {
                unsafe { libc::close(fd) };
                Err(e)
            }
        }
    }

    fn add_port(fd: RawFd, port: u16, rights: u64) -> Result<(), String> {
        #[repr(C)]
        struct NetPort {
            allowed: u64,
            port: u64,
        }
        let rule = NetPort {
            allowed: rights,
            port: port as u64,
        };
        let rc = unsafe {
            libc::syscall(
                SYS_ADD_RULE,
                fd,
                RULE_NET_PORT,
                &rule as *const NetPort,
                0u32,
            )
        };
        if rc < 0 {
            return Err(format!(
                "landlock_add_rule net port {port}: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    fn add_fd(fd: RawFd, path_fd: RawFd, rights: u64) -> Result<(), String> {
        #[repr(C)]
        struct PathBeneath {
            allowed: u64,
            parent: RawFd,
        }
        let rule = PathBeneath {
            allowed: rights,
            parent: path_fd,
        };
        let rc = unsafe {
            libc::syscall(
                SYS_ADD_RULE,
                fd,
                RULE_PATH_BENEATH,
                &rule as *const PathBeneath,
                0u32,
            )
        };
        if rc < 0 {
            return Err(format!(
                "landlock_add_rule pinned fd {path_fd}: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    /// Restrict the calling (child) process. Call after fork, before exec.
    pub fn enter(fd: RawFd) -> std::io::Result<()> {
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::syscall(SYS_RESTRICT_SELF, fd as libc::c_long, 0u32) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::fd::AsRawFd;
        use std::process::Command;

        #[test]
        fn landlock_abi_version_rejects_values_outside_u32() {
            assert_eq!(landlock_abi_version(0), None);
            assert_eq!(landlock_abi_version(1), Some(1));
            assert_eq!(
                landlock_abi_version(u32::MAX as libc::c_long),
                Some(u32::MAX)
            );
            assert_eq!(landlock_abi_version(u32::MAX as libc::c_long + 1), None);
        }

        fn scratch(tag: &str) -> PathBuf {
            static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!("gc-jail-{}-{tag}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        #[test]
        fn a_workspace_jail_allows_inside_writes_and_unrestricted_reads() {
            if abi().is_none() {
                return; // kernel without Landlock: nothing to test
            }
            let dir = scratch("ws");
            let ws = dir.join("ws");
            std::fs::create_dir_all(&ws).unwrap();
            std::fs::write(dir.join("secret.txt"), "SECRET-READABLE").unwrap();
            let fd = super::super::own_test_ruleset_fd(
                build(
                    &ws,
                    std::slice::from_ref(&ws),
                    std::slice::from_ref(&ws),
                    false,
                    None,
                )
                .expect("ruleset")
                .0,
            );
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg(format!(
                "echo ok > '{ws}/in.txt'; echo no > '{dir}/out.txt' 2>/dev/null || echo WRITE-DENIED; cat '{dir}/secret.txt'",
                ws = ws.display(),
                dir = dir.display()
            ));
            unsafe {
                use std::os::unix::process::CommandExt;
                cmd.pre_exec(move || enter(fd.as_raw_fd()));
            }
            let out = cmd.output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(ws.join("in.txt").exists(), "inside write must succeed");
            assert!(
                !dir.join("out.txt").exists(),
                "outside write must be denied"
            );
            assert!(stdout.contains("WRITE-DENIED"), "{stdout}");
            assert!(
                stdout.contains("SECRET-READABLE"),
                "workspace policy does not restrict reads: {stdout}"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_strict_jail_also_restricts_reads() {
            if abi().is_none() {
                return;
            }
            let dir = scratch("strict");
            let ws = dir.join("ws");
            std::fs::create_dir_all(&ws).unwrap();
            std::fs::write(ws.join("inside.txt"), "INSIDE").unwrap();
            std::fs::write(dir.join("secret.txt"), "SECRET").unwrap();
            // A strict ruleset must be able to exec /bin/sh at all: system
            // dirs are readable in the production allowlist for the same
            // reason.
            let readable: Vec<PathBuf> = [
                ws.clone(),
                PathBuf::from("/usr"),
                PathBuf::from("/bin"),
                PathBuf::from("/lib"),
                PathBuf::from("/lib64"),
                PathBuf::from("/etc"),
            ]
            .to_vec();
            let fd = super::super::own_test_ruleset_fd(
                build(&ws, std::slice::from_ref(&ws), &readable, true, None)
                    .expect("ruleset")
                    .0,
            );
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg(format!(
                "cat '{ws}/inside.txt'; cat '{dir}/secret.txt' 2>/dev/null || echo READ-DENIED",
                ws = ws.display(),
                dir = dir.display()
            ));
            unsafe {
                use std::os::unix::process::CommandExt;
                cmd.pre_exec(move || enter(fd.as_raw_fd()));
            }
            let out = cmd.output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(stdout.contains("INSIDE"), "{stdout}");
            assert!(stdout.contains("READ-DENIED"), "{stdout}");
            assert!(!stdout.contains("SECRET"), "{stdout}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// /proc and /sys stay out of the strict readable set on purpose:
        /// /proc/<pid>/environ and cmdline expose the environment of every
        /// host process — exactly the tokens and credentials the scrubbed
        /// jail exists to keep away from the command — and /sys describes
        /// host hardware state. A strict command that needs /proc/self
        /// therefore fails, and that is the intended behavior; ordinary
        /// commands that do not reach for host internals run unaffected.
        #[test]
        fn a_strict_jail_denies_proc_and_sys_but_runs_ordinary_commands() {
            if abi().is_none() {
                return;
            }
            let dir = scratch("proc");
            let ws = dir.join("ws");
            std::fs::create_dir_all(&ws).unwrap();
            let readable = readable_paths(&ws, &[]);
            assert!(
                !readable
                    .iter()
                    .any(|path| path.as_path() == std::path::Path::new("/proc")),
                "the production readable set must not include /proc"
            );
            assert!(
                !readable
                    .iter()
                    .any(|path| path.as_path() == std::path::Path::new("/sys")),
                "the production readable set must not include /sys"
            );
            let fd = super::super::own_test_ruleset_fd(
                build(&ws, std::slice::from_ref(&ws), &readable, true, None)
                    .expect("ruleset")
                    .0,
            );
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg(
                "echo ordinary-works; cat /proc/self/status 2>/dev/null || echo PROC-DENIED; ls /sys/kernel 2>/dev/null || echo SYS-DENIED",
            );
            unsafe {
                use std::os::unix::process::CommandExt;
                cmd.pre_exec(move || enter(fd.as_raw_fd()));
            }
            let out = cmd.output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                stdout.contains("ordinary-works"),
                "ordinary commands run unaffected: {stdout}"
            );
            assert!(
                stdout.contains("PROC-DENIED"),
                "/proc/self must be unreadable in the strict jail: {stdout}"
            );
            assert!(
                !stdout.contains("Name:"),
                "no process status leaks through: {stdout}"
            );
            assert!(stdout.contains("SYS-DENIED"), "sys stays out: {stdout}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_missing_allowlist_entry_is_not_fatal() {
            if abi().is_none() {
                return;
            }
            let dir = scratch("missing");
            let ws = dir.join("ws");
            std::fs::create_dir_all(&ws).unwrap();
            let ghost = dir.join("does-not-exist");
            let fd = build(&ws, &[ws.clone(), ghost], &[], false, None)
                .expect("a missing dir must be skipped");
            drop(super::super::own_test_ruleset_fd(fd.0));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn network_egress_is_limited_to_the_allowed_ports() {
            if abi().unwrap_or(0) < 4 {
                return; // per-port network rules arrived in ABI 4
            }
            if Command::new("python3").arg("--version").output().is_err() {
                return;
            }
            let dir = scratch("net");
            let allowed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let denied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let (fd, notes) = build(
                &dir,
                std::slice::from_ref(&dir),
                std::slice::from_ref(&dir),
                false,
                Some(&[allowed.local_addr().unwrap().port()]),
            )
            .expect("ruleset");
            let fd = super::super::own_test_ruleset_fd(fd);
            assert!(notes.is_empty(), "{notes:?}");
            let script = format!(
                "import socket\n\
                 for name, port in (('allowed', {a}), ('denied', {d})):\n\
                 \x20   try:\n\
                 \x20       socket.create_connection(('127.0.0.1', port), timeout=3).close()\n\
                 \x20       print(name, 'CONNECTED')\n\
                 \x20   except OSError:\n\
                 \x20       print(name, 'DENIED')\n",
                a = allowed.local_addr().unwrap().port(),
                d = denied.local_addr().unwrap().port()
            );
            let mut cmd = Command::new("python3");
            cmd.arg("-c").arg(script);
            unsafe {
                use std::os::unix::process::CommandExt;
                cmd.pre_exec(move || enter(fd.as_raw_fd()));
            }
            let out = cmd.output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(stdout.contains("allowed CONNECTED"), "{stdout}");
            assert!(stdout.contains("denied DENIED"), "{stdout}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    //! SBPL profile for sandbox-exec. macOS is a courtesy port: the profile
    //! grants `workspace` semantics (writes under the allowlist, reads as
    //! usual) and, for `strict`, narrows reads to the same allowlist.

    use super::*;
    use std::path::Path;

    pub(super) fn shell(profile: &str, command: &str) -> Command {
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.args(["-p", profile, "/bin/bash", "-c", command]);
        cmd
    }

    fn canonical_path(path: &Path) -> PathBuf {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    }

    fn quote_path(path: &Path) -> String {
        path.to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    }

    fn allow_subpath(profile: &mut String, access: &str, path: &Path) {
        let resolved = quote_path(&canonical_path(path));
        profile.push_str(&format!("(allow {access} (subpath \"{resolved}\"))\n"));
    }

    fn allow_read_subpath(profile: &mut String, path: &Path) {
        allow_subpath(profile, "file-read*", path);
        for ancestor in path.ancestors() {
            if ancestor
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_symlink())
                && let Some((parent, name)) = ancestor.parent().zip(ancestor.file_name())
            {
                let link = quote_path(&canonical_path(parent).join(name));
                profile.push_str(&format!(
                    "(allow file-read-metadata (literal \"{link}\"))\n"
                ));
            }
        }
    }

    pub fn profile(
        workspace: &Path,
        writable: &[PathBuf],
        readable: &[PathBuf],
        strict: bool,
        read_only: bool,
    ) -> String {
        let mut p = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
        if !read_only {
            allow_subpath(&mut p, "file-write*", workspace);
        }
        for dir in writable {
            allow_subpath(&mut p, "file-write*", dir);
        }
        p.push_str("(allow file-write* (literal \"/dev/null\"))\n");
        if strict {
            p.push_str("(deny file-read*)\n");
            // dyld probes the root directory before the child starts.
            p.push_str("(allow file-read* (literal \"/\"))\n");
            allow_read_subpath(&mut p, workspace);
            for dir in readable {
                allow_read_subpath(&mut p, dir);
            }
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;

    #[test]
    fn requested_egress_policy_refuses_unavailable_confinement_or_proxy() {
        assert_eq!(
            egress_policy_refusal(false, Policy::Off, false, false),
            None
        );
        assert_eq!(
            egress_policy_refusal(true, Policy::Off, false, false),
            Some("sandbox egress policy requires workspace or strict confinement")
        );
        assert_eq!(
            egress_policy_refusal(true, Policy::Workspace, true, false),
            Some("the requested egress policy proxy could not start")
        );
        assert_eq!(
            egress_policy_refusal(true, Policy::Workspace, false, true),
            Some("the requested egress policy requires active sandbox confinement")
        );
        assert_eq!(
            egress_policy_refusal(true, Policy::Workspace, true, true),
            None
        );
    }

    #[test]
    fn credential_names_are_recognised_by_shape_and_by_list() {
        for sensitive in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "NPM_TOKEN",
            "MY_SERVICE_PASSWORD",
            "SSH_AUTH_SOCK",
            "DOCKER_AUTH_CONFIG",
            "some_credential",
        ] {
            assert!(is_sensitive(sensitive), "{sensitive}");
        }
        for safe in ["PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME", "EDITOR", "PWD"] {
            assert!(!is_sensitive(safe), "{safe}");
        }
    }

    #[test]
    fn permission_profiles_keep_unrestricted_as_default_and_parse_opt_ins() {
        assert_eq!(
            PermissionProfile::default(),
            PermissionProfile::Unrestricted
        );
        assert_eq!(
            PermissionProfile::parse("workspace-edit"),
            Some(PermissionProfile::WorkspaceEdit)
        );
        assert_eq!(
            PermissionProfile::parse("read-only"),
            Some(PermissionProfile::ReadOnly)
        );
        assert_eq!(PermissionProfile::parse("surprise"), None);
    }

    #[test]
    fn command_approval_is_exact_and_session_scoped() {
        let mut approvals = SessionApprovals::default();
        approvals.approve_exact("printf ok > /tmp/x");
        assert!(approvals.permits_exact("printf ok > /tmp/x"));
        assert_eq!(
            approvals.decision("printf ok > /tmp/x", true),
            ApprovalDecision::Approved
        );
        assert!(!approvals.permits_exact("printf other > /tmp/x"));
        assert_eq!(
            approvals.decision("printf other > /tmp/x", true),
            ApprovalDecision::RefusedHeadless
        );
        assert_eq!(
            approvals.decision("printf other > /tmp/x", false),
            ApprovalDecision::NeedsInteractiveApproval
        );
        assert!(!SessionApprovals::default().permits_exact("printf ok > /tmp/x"));
    }

    #[cfg(target_os = "macos")]
    struct SeatbeltFixture(PathBuf);

    #[cfg(target_os = "macos")]
    impl SeatbeltFixture {
        fn new(label: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("gc-seatbelt-{label}-{}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn workspace(&self, name: &str) -> PathBuf {
            let workspace = self.0.join(name);
            std::fs::create_dir(&workspace).unwrap();
            workspace
        }

        fn run(
            &self,
            workspace: &std::path::Path,
            profile: &str,
            script: &str,
            argument: &std::path::Path,
        ) -> String {
            let output = mac::shell(profile, script)
                .arg("glass-seatbelt-test")
                .arg(self.0.join("outside"))
                .arg(argument)
                .current_dir(workspace)
                .env_clear()
                .env("HOME", workspace)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "Seatbelt shell failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for SeatbeltFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn read_only_seatbelt_sandbox_denies_writes_and_runs_git_status() {
        let fixture = SeatbeltFixture::new("read-only");
        let workspace = fixture.workspace("workspace");
        let git = Command::new("/usr/bin/xcrun")
            .args(["--find", "git"])
            .output()
            .unwrap();
        assert!(git.status.success(), "xcrun must locate the Git executable");
        let git = PathBuf::from(String::from_utf8(git.stdout).unwrap().trim());
        assert!(
            Command::new(&git)
                .args(["init", "--quiet"])
                .current_dir(&workspace)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(workspace.join("inside"), "original").unwrap();
        let cfg = config::Config {
            workspace: workspace.clone(),
            permission_profile: PermissionProfile::ReadOnly,
            ..Default::default()
        };
        let state = build_state(&cfg, Policy::Strict, &mut Vec::new());
        let stdout = fixture.run(
            &workspace,
            state
                .profile
                .as_deref()
                .expect("read-only Seatbelt profile"),
            r#"printf ok > /dev/null || exit 91
                "$2" --no-optional-locks status --porcelain || exit 92
                if printf no > inside; then exit 93; fi
                if printf no > "$1"; then exit 94; fi"#,
            &git,
        );
        assert_eq!(stdout, "?? inside\n");
        assert_eq!(
            std::fs::read_to_string(workspace.join("inside")).unwrap(),
            "original"
        );
        assert!(!fixture.0.join("outside").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn workspace_seatbelt_sandbox_allows_only_allowlisted_writes() {
        let fixture = SeatbeltFixture::new("workspace");
        let workspace = fixture.workspace("workspace");
        let alias = fixture.0.join("alias");
        std::os::unix::fs::symlink(&workspace, &alias).unwrap();
        let extra = fixture.workspace("extra");
        let profile = mac::profile(&alias, std::slice::from_ref(&extra), &[], false, false);
        fixture.run(
            &alias,
            &profile,
            r#"printf ok > inside || exit 91
                printf ok > "$2/output" || exit 92
                if printf no > "$1"; then exit 93; fi"#,
            &extra,
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("inside")).unwrap(),
            "ok"
        );
        assert_eq!(std::fs::read_to_string(extra.join("output")).unwrap(), "ok");
        assert!(!fixture.0.join("outside").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn strict_seatbelt_sandbox_denies_reads_outside_allowlist() {
        let fixture = SeatbeltFixture::new("strict");
        let workspace = fixture.workspace("workspace");
        let extra = fixture.workspace("extra");
        let alias = fixture.0.join("alias");
        std::os::unix::fs::symlink(&extra, &alias).unwrap();
        std::fs::write(workspace.join("inside"), "inside\n").unwrap();
        std::fs::write(extra.join("allowed"), "allowed\n").unwrap();
        std::fs::write(fixture.0.join("outside"), "outside\n").unwrap();
        let readable = [PathBuf::from("/bin"), alias.clone()];
        let profile = mac::profile(&workspace, &[], &readable, true, false);
        let stdout = fixture.run(
            &workspace,
            &profile,
            r#"read -r inside < inside || exit 91
                read -r allowed < "$2/allowed" || exit 92
                if read -r outside < "$1"; then exit 93; fi
                printf '%s %s\n' "$inside" "$allowed""#,
            &alias,
        );
        assert_eq!(stdout, "inside allowed\n");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_sandbox_escapes_quotes_and_backslashes_in_paths() {
        let fixture = SeatbeltFixture::new("escaped-path");
        let workspace = fixture.workspace("workspace\"quoted");
        let extra = fixture.workspace("extra\\backslash");
        let profile = mac::profile(&workspace, std::slice::from_ref(&extra), &[], false, false);
        fixture.run(
            &workspace,
            &profile,
            r#"printf ok > inside || exit 91
                printf ok > "$2/output" || exit 92"#,
            &extra,
        );
        assert!(workspace.join("inside").is_file());
        assert!(extra.join("output").is_file());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn read_only_landlock_denies_workspace_and_outside_writes() {
        if landlock::abi().is_none() {
            return;
        }
        use std::os::unix::process::CommandExt;
        let dir = std::env::temp_dir().join(format!("gc-readonly-{}", std::process::id()));
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let inside = workspace.join("no.txt");
        let outside = dir.join("outside.txt");
        let readable = vec![
            workspace.clone(),
            PathBuf::from("/usr"),
            PathBuf::from("/bin"),
            PathBuf::from("/lib"),
            PathBuf::from("/lib64"),
            PathBuf::from("/etc"),
        ];
        assert!(
            Command::new("git")
                .args(["init", "--quiet"])
                .arg(&workspace)
                .status()
                .unwrap()
                .success()
        );
        let (fd, _) = landlock::build(&workspace, &[], &readable, true, Some(&[])).unwrap();
        let fd = own_test_ruleset_fd(fd);
        let mut child = Command::new("/bin/sh");
        // Keep the fixture independent of intentionally unreadable user config.
        child
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("XDG_CONFIG_HOME", &workspace);
        child.arg("-c").arg(format!(
            "printf ok > /dev/null || exit 91; git -C '{}' status --short > /dev/null || exit 92; (printf no > '{}') && exit 93; (printf no > '{}') && exit 94; exit 0",
            workspace.display(), inside.display(), outside.display()
        ));
        unsafe {
            child.pre_exec(move || landlock::enter(fd.as_raw_fd()));
        }
        assert!(
            child.status().unwrap().success(),
            "read-only git and /dev/null must work while persistent writes stay denied"
        );
        assert!(!inside.exists(), "read-only must deny workspace writes");
        assert!(!outside.exists(), "read-only must deny outside writes");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn base_workspace_profile_keeps_pinned_inode_when_path_becomes_symlink() {
        if landlock::abi().is_none() {
            return;
        }
        use std::os::unix::process::CommandExt;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("gc-base-race-{}", std::process::id()));
        let workspace = dir.join("workspace");
        let outside = PathBuf::from(std::env::var_os("HOME").expect("HOME is set"))
            .join(format!(".gc-base-race-outside-{nonce}"));
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let roots = landlock::PathRoots::new(&workspace).unwrap();
        let writable =
            landlock::pin_profile_paths(&roots, std::slice::from_ref(&workspace), &mut Vec::new())
                .unwrap();

        let pinned_path = dir.join("workspace-pinned");
        std::fs::rename(&workspace, &pinned_path).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &workspace).unwrap();
        let mut notes = Vec::new();
        let (fd, _) = landlock::build_pinned(
            writable,
            Vec::new(),
            None,
            false,
            None,
            landlock::abi().unwrap(),
            &mut notes,
        )
        .unwrap();
        let fd = own_test_ruleset_fd(fd);
        let mut child = Command::new("/bin/sh");
        child.arg("-c").arg(format!(
            "printf ok > '{}/allowed'; printf no > '{}/denied' 2>/dev/null || true",
            pinned_path.display(),
            workspace.display()
        ));
        unsafe {
            child.pre_exec(move || landlock::enter(fd.as_raw_fd()));
        }
        assert!(child.status().unwrap().success());
        assert!(pinned_path.join("allowed").exists());
        assert!(!outside.join("denied").exists());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn base_read_only_profile_does_not_follow_replaced_workspace_path() {
        if landlock::abi().is_none() {
            return;
        }
        use std::os::unix::process::CommandExt;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("gc-base-read-race-{}", std::process::id()));
        let workspace = dir.join("workspace");
        let outside = PathBuf::from(std::env::var_os("HOME").expect("HOME is set"))
            .join(format!(".gc-base-read-race-outside-{nonce}"));
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(workspace.join("inside.txt"), "PINNED-READABLE").unwrap();
        std::fs::write(outside.join("secret.txt"), "OUTSIDE-SECRET").unwrap();
        let roots = landlock::PathRoots::new(&workspace).unwrap();
        let mut notes = Vec::new();
        let readable = landlock::pin_profile_paths(
            &roots,
            &[
                workspace.clone(),
                PathBuf::from("/usr"),
                PathBuf::from("/bin"),
                PathBuf::from("/sbin"),
                PathBuf::from("/lib"),
                PathBuf::from("/lib64"),
                PathBuf::from("/etc"),
            ],
            &mut notes,
        )
        .unwrap();

        let pinned_path = dir.join("workspace-pinned");
        std::fs::rename(&workspace, &pinned_path).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &workspace).unwrap();
        let (fd, _) = landlock::build_pinned(
            Vec::new(),
            readable,
            None,
            true,
            None,
            landlock::abi().unwrap(),
            &mut notes,
        )
        .unwrap();
        let fd = own_test_ruleset_fd(fd);
        let mut child = Command::new("/bin/sh");
        child.arg("-c").arg(format!(
            "cat '{}/inside.txt'; cat '{}/secret.txt' 2>/dev/null || echo READ-DENIED",
            pinned_path.display(),
            workspace.display()
        ));
        unsafe {
            child.pre_exec(move || landlock::enter(fd.as_raw_fd()));
        }
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("PINNED-READABLE"), "{stdout}");
        assert!(stdout.contains("READ-DENIED"), "{stdout}");
        assert!(!stdout.contains("OUTSIDE-SECRET"), "{stdout}");
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn strict_extension_requires_a_complete_sidecar_and_rejects_symlink_sidecars() {
        let dir = std::env::temp_dir().join(format!("gc-ext-caps-{}", std::process::id()));
        let ws = dir.join("workspace");
        std::fs::create_dir_all(&ws).unwrap();
        let script = ws.join("ext.py");
        std::fs::write(&script, "pass\n").unwrap();
        let spec = format!("python3 {}", script.display());
        assert!(
            inspect_extension_capabilities(&spec, &ws).is_err(),
            "missing declaration refuses"
        );
        let sidecar = PathBuf::from(format!("{}.capabilities.json", script.display()));
        std::fs::write(
            &sidecar,
            r#"{"filesystem":{"read":[],"write":[]},"network":[],"subprocess":false}"#,
        )
        .unwrap();
        assert!(inspect_extension_capabilities(&spec, &ws).is_ok());
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let link = ws.join("escape");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        std::fs::write(
            &sidecar,
            r#"{"filesystem":{"read":["escape"],"write":[]},"network":[],"subprocess":false}"#,
        )
        .unwrap();
        #[cfg(unix)]
        assert!(
            inspect_extension_capabilities(&spec, &ws)
                .unwrap_err()
                .contains("escapes the workspace")
        );
        std::fs::write(
            &sidecar,
            r#"{"filesystem":{"read":[],"write":[]},"network":[],"subprocess":false}"#,
        )
        .unwrap();
        let real = dir.join("real.json");
        std::fs::rename(&sidecar, &real).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &sidecar).unwrap();
        #[cfg(unix)]
        assert!(
            inspect_extension_capabilities(&spec, &ws)
                .unwrap_err()
                .contains("openat2 refused")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn capability_inspection_reports_its_linux_requirement() {
        let error = inspect_extension_capabilities("", std::path::Path::new(".")).unwrap_err();
        assert_eq!(
            error,
            "safe capability path inspection requires Linux openat2"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pinned_sidecar_fd_cannot_be_redirected_after_open() {
        let dir = std::env::temp_dir().join(format!("gc-sidecar-race-{}", std::process::id()));
        let ws = dir.join("workspace");
        std::fs::create_dir_all(&ws).unwrap();
        let sidecar = ws.join("extension.py.capabilities.json");
        let safe = r#"{"filesystem":{"read":[],"write":[]},"network":[],"subprocess":false}"#;
        let outside = dir.join("outside.json");
        std::fs::write(&sidecar, safe).unwrap();
        std::fs::write(&outside, "not valid capabilities").unwrap();
        let roots = landlock::PathRoots::new(&ws).unwrap();
        let descriptor = roots.open(&sidecar, libc::O_RDONLY).unwrap();
        std::fs::rename(&sidecar, ws.join("pinned.json")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &sidecar).unwrap();
        let parsed = parse_pinned_sidecar(descriptor, &sidecar).unwrap();
        assert!(parsed.filesystem.read.is_empty());
        assert!(roots.open(&sidecar, libc::O_RDONLY).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn relative_extension_entrypoint_uses_workspace_cwd_not_host_cwd() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("gc-security-cwd-{suffix}.py");
        let host_script = std::env::current_dir().unwrap().join(&name);
        let host_sidecar = PathBuf::from(format!("{}.capabilities.json", host_script.display()));
        let dir = std::env::temp_dir().join(format!("gc-workspace-cwd-{suffix}"));
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join(&name), "pass\n").unwrap();
        std::fs::write(
            format!("{}.capabilities.json", workspace.join(&name).display()),
            r#"{"filesystem":{"read":[],"write":[]},"network":[12345],"subprocess":false}"#,
        )
        .unwrap();
        std::fs::write(&host_script, "pass\n").unwrap();
        std::fs::write(
            &host_sidecar,
            r#"{"filesystem":{"read":[],"write":[]},"network":[23456],"subprocess":false}"#,
        )
        .unwrap();

        let inspected = inspect_extension_capabilities(&format!("python3 {name}"), &workspace);
        let _ = std::fs::remove_file(host_sidecar);
        let _ = std::fs::remove_file(host_script);
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(inspected.unwrap().network, vec![12345]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pinned_capability_fd_survives_path_replacement_before_rule_install() {
        if landlock::abi().is_none_or(|abi| abi < 4) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("gc-cap-race-{}", std::process::id()));
        let ws = dir.join("workspace");
        let allowed = ws.join("allowed");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let roots = landlock::PathRoots::new(&ws).unwrap();
        let caps = ExtensionCapabilities {
            filesystem: ExtensionFilesystem {
                read: vec![],
                write: vec![PathBuf::from("allowed")],
            },
            network: vec![],
            subprocess: false,
        };
        let (writes, reads) = landlock::pin_capability_paths(&caps, &roots).unwrap();
        std::fs::rename(&allowed, ws.join("pinned")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &allowed).unwrap();
        let (fd, _) =
            landlock::build_extension_pinned(&caps, landlock::abi().unwrap(), writes, reads)
                .unwrap();
        let fd = own_test_ruleset_fd(fd);
        let descriptor_flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
        assert!(
            descriptor_flags >= 0 && descriptor_flags & libc::FD_CLOEXEC != 0,
            "kernel ruleset descriptors must not leak through exec"
        );
        use std::os::unix::process::CommandExt;
        let mut child = Command::new("/bin/sh");
        child.arg("-c").arg(format!(
            "printf ok > '{}/ok'; printf no > '{}/escape' 2>/dev/null || true",
            ws.join("pinned").display(),
            outside.display()
        ));
        unsafe {
            child.pre_exec(move || landlock::enter(fd.as_raw_fd()));
        }
        let status = child.status().unwrap();
        assert!(status.success());
        assert!(
            ws.join("pinned/ok").exists(),
            "pinned directory remains writable"
        );
        assert!(
            !outside.join("escape").exists(),
            "replacement symlink target remains denied"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn declared_extension_jail_denies_undeclared_writes_in_child_processes() {
        const CHILD: &str = "GC_EXTENSION_JAIL_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "sandbox::tests::declared_extension_jail_denies_undeclared_writes_in_child_processes",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        if landlock::abi().is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("gc-ext-jail-{}", std::process::id()));
        let workspace = dir.join("workspace");
        let allowed = workspace.join("allowed");
        let denied = workspace.join("denied");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&denied).unwrap();
        let script = workspace.join("ext.py");
        std::fs::write(&script, "pass\n").unwrap();
        let sidecar = PathBuf::from(format!("{}.capabilities.json", script.display()));
        std::fs::write(&sidecar, format!(
            "{{\"filesystem\":{{\"read\":[\"{}\"],\"write\":[\"{}\"]}},\"network\":[],\"subprocess\":true}}",
            workspace.display(), allowed.display()
        )).unwrap();
        let mut test_state = State::off();
        test_state.extension_strict = true;
        let shell_jail = landlock::build(
            &workspace,
            std::slice::from_ref(&allowed),
            &[
                PathBuf::from("/usr"),
                PathBuf::from("/bin"),
                PathBuf::from("/lib"),
                PathBuf::from("/lib64"),
                PathBuf::from("/etc"),
                workspace.clone(),
            ],
            true,
            Some(&[]),
        )
        .unwrap()
        .0;
        test_state.policy = Policy::Workspace;
        test_state.permission_profile = PermissionProfile::WorkspaceEdit;
        test_state.jail = Some(shell_jail);
        let _ = STATE.set(test_state);
        let missing_script = workspace.join("missing-capability.py");
        std::fs::write(&missing_script, "pass\n").unwrap();
        let mut blocked_extension = Command::new("/bin/sh");
        blocked_extension.arg("-c").arg(format!(
            "touch '{}'",
            denied.join("preflight-ran").display()
        ));
        let missing_error = harden_extension(
            &mut blocked_extension,
            &format!("python3 {}", missing_script.display()),
            &workspace,
        )
        .unwrap_err();
        assert!(missing_error.contains("requires capability declaration"));
        assert!(
            !denied.join("preflight-ran").exists(),
            "missing strict declaration refuses before spawn"
        );
        let spec = format!("python3 {}", script.display());
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(format!(
            "printf ok > '{}/parent'; /bin/sh -c \"printf ok > '{}/child'; printf no > '{}/denied' 2>/dev/null\"",
            allowed.display(), allowed.display(), denied.display()
        ));
        let notes = harden_extension(&mut command, &spec, &workspace).unwrap();
        assert!(
            notes
                .iter()
                .any(|line| line.contains("inherit the same Landlock jail"))
        );
        let result = command.output().unwrap();
        assert!(
            allowed.join("parent").exists(),
            "declared write path must be allowed"
        );
        assert!(
            allowed.join("child").exists(),
            "grandchild must inherit the allowed path"
        );
        assert!(
            !denied.join("denied").exists(),
            "undeclared path must be denied in a grandchild"
        );
        assert!(String::from_utf8_lossy(&result.stderr).contains("Permission denied"));

        // The production background-job runner uses the shared shell hardener
        // too; verify its child inherits the same deny boundary.
        let jobs_dir = dir.join("job-logs");
        let mut jobs = crate::jobs::Jobs::default();
        jobs.start(
            &format!(
                "printf ok > '{}/background'; printf no > '{}/background' 2>/dev/null",
                allowed.display(),
                denied.display()
            ),
            &workspace,
            &jobs_dir,
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while jobs.list().contains("running") {
            assert!(
                std::time::Instant::now() < deadline,
                "background permission probe must finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            allowed.join("background").exists(),
            "background write inside declared workspace succeeds"
        );
        assert!(
            !denied.join("background").exists(),
            "background write outside declared root is denied"
        );

        let approved_path = dir.join("exact-approved.txt");
        let exact = format!("printf ok > '{}'", approved_path.display());
        let mut exception_command = Command::new("/bin/sh");
        exception_command.arg("-c").arg(&exact);
        let approvals = SessionApprovals::default();
        assert!(
            harden_command(&mut exception_command, &exact, &approvals, true, true)
                .unwrap_err()
                .contains("headless mode cannot approve")
        );
        assert!(
            harden_command(
                &mut Command::new("/bin/true"),
                &exact,
                &approvals,
                true,
                false
            )
            .unwrap_err()
            .contains("interactive permission decision")
        );
        let mut approvals = approvals;
        approvals.approve_exact(&exact);
        let mut exception_command = Command::new("/bin/sh");
        exception_command.arg("-c").arg(&exact);
        harden_command(&mut exception_command, &exact, &approvals, true, true).unwrap();
        assert!(exception_command.status().unwrap().success());
        assert!(
            approved_path.exists(),
            "approved exception applies to this child"
        );

        let next_path = dir.join("next-command.txt");
        let next = format!("printf no > '{}'", next_path.display());
        let mut next_command = Command::new("/bin/sh");
        next_command.arg("-c").arg(&next);
        harden_command(&mut next_command, &next, &approvals, false, true).unwrap();
        let _ = next_command.status().unwrap();
        assert!(
            !next_path.exists(),
            "approval does not widen the next child"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn extension_scrub_removes_explicitly_set_secret_environment() {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg("test -z \"${GLASS_TEST_API_KEY:-}\"");
        command.env("GLASS_TEST_API_KEY", "never-inherited");
        scrub_sensitive_env(&mut command);
        assert!(command.status().unwrap().success());
    }
}
