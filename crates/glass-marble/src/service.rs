//! Keeping Marble running after the terminal closes.
//!
//! An assistant that only lives while a shell is open is not always on. This
//! module renders a login service for the host it runs on — a systemd user unit
//! on Linux, a LaunchAgent on macOS — with the same arguments the operator used
//! interactively. Rendering is separate from writing so `--print` is always a
//! safe, inspectable operation.

use std::path::{Path, PathBuf};

/// Login service flavour for one platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServicePlatform {
    Systemd,
    Launchd,
}

impl ServicePlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::Launchd => "launchd",
        }
    }

    /// Label used by launchd; also the systemd unit file name stem.
    pub const LABEL: &'static str = "dev.glass.marble";
}

/// The platform this binary was built for.
pub fn current_platform() -> ServicePlatform {
    if cfg!(target_os = "macos") {
        ServicePlatform::Launchd
    } else {
        ServicePlatform::Systemd
    }
}

/// Everything the service needs to reproduce one `serve` invocation.
#[derive(Debug, Clone)]
pub struct ServiceSpec {
    pub binary: PathBuf,
    pub cwd: PathBuf,
    pub data_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub profile: String,
    pub token_file: Option<PathBuf>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub log_file: PathBuf,
}

impl ServiceSpec {
    /// Arguments after the binary: global options, then `serve`.
    pub fn arguments(&self) -> Vec<String> {
        let mut arguments = vec![
            "--cwd".to_string(),
            self.cwd.display().to_string(),
            "--data-dir".to_string(),
            self.data_dir.display().to_string(),
            "serve".to_string(),
            "--port".to_string(),
            self.port.to_string(),
            "--host".to_string(),
            self.host.clone(),
            "--profile".to_string(),
            self.profile.clone(),
        ];
        if let Some(token_file) = &self.token_file {
            arguments.push("--token-file".to_string());
            arguments.push(token_file.display().to_string());
        }
        if let Some(tls_cert) = &self.tls_cert {
            arguments.push("--tls-cert".to_string());
            arguments.push(tls_cert.display().to_string());
        }
        if let Some(tls_key) = &self.tls_key {
            arguments.push("--tls-key".to_string());
            arguments.push(tls_key.display().to_string());
        }
        arguments
    }

    fn command_line(&self) -> String {
        let mut line = quote(&self.binary.display().to_string());
        for argument in self.arguments() {
            line.push(' ');
            line.push_str(&quote(&argument));
        }
        line
    }
}

/// Quote one argument so systemd parses it as a single word.
fn quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "/._-:@=+".contains(character))
    {
        return value.to_string();
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Where the unit file belongs for the current user.
pub fn target_path(platform: ServicePlatform) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set, so the service location is unknown".to_string())?;
    Ok(match platform {
        ServicePlatform::Systemd => {
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"));
            config
                .join("systemd/user")
                .join(format!("{}.service", ServicePlatform::LABEL))
        }
        ServicePlatform::Launchd => home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", ServicePlatform::LABEL)),
    })
}

/// PATH a login service needs so operator agent CLIs installed for the user
/// remain reachable after the interactive shell is gone. Existing PATH entries
/// are retained; common installation locations and the concrete directories of
/// the supported tools are added when missing.
pub fn service_path() -> String {
    let entries: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    service_path_entries(entries, home, |executable| {
        executable.is_file().then(|| {
            executable
                .canonicalize()
                .unwrap_or_else(|_| executable.to_path_buf())
        })
    })
    .iter()
    .map(|entry| entry.display().to_string())
    .collect::<Vec<_>>()
    .join(":")
}

/// Compose the service PATH from the inherited entries, the standard
/// installation locations, and the concrete directories of the supported
/// agent CLIs. `probe` answers a tool executable's canonical location when it
/// exists, so a symlinked install pulls in its real directory too.
fn service_path_entries(
    mut entries: Vec<PathBuf>,
    home: Option<PathBuf>,
    probe: impl Fn(&Path) -> Option<PathBuf>,
) -> Vec<PathBuf> {
    if entries.is_empty() {
        entries.push(PathBuf::from("/usr/local/bin"));
        entries.push(PathBuf::from("/usr/bin"));
        entries.push(PathBuf::from("/bin"));
    }
    let mut candidates = vec![
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
        PathBuf::from("/opt/homebrew/bin"),
    ];
    if let Some(home) = home {
        candidates.extend([
            home.join(".local/bin"),
            home.join("bin"),
            home.join(".cargo/bin"),
            home.join(".npm-global/bin"),
            home.join(".bun/bin"),
        ]);
    }
    let mut search = entries.clone();
    search.extend(candidates.iter().cloned());
    for tool in ["gh", "devin", "codex", "herdr"] {
        for directory in &search {
            let executable = directory.join(tool);
            if let Some(resolved) = probe(&executable) {
                candidates.push(directory.clone());
                if let Some(parent) = resolved.parent() {
                    candidates.push(parent.to_path_buf());
                }
            }
        }
    }
    for candidate in candidates {
        if !entries.iter().any(|entry| entry == &candidate) {
            entries.push(candidate);
        }
    }
    entries
}

/// Render the service definition for one platform.
pub fn render(platform: ServicePlatform, spec: &ServiceSpec) -> String {
    match platform {
        ServicePlatform::Systemd => {
            let service_path = service_path();
            let mut unit = format!(
                "# Glass Marble — the always-on personal assistant.\n\
                 [Unit]\n\
                 Description=Glass Marble personal assistant\n\
                 After=network-online.target\n\
                 Wants=network-online.target\n\
                 \n\
                 [Service]\n\
                 Type=simple\n\
                 WorkingDirectory={}\n\
                 ExecStart={}\n\
                 Environment=GLASS_MARBLE_DATA_DIR={}\n\
                 Environment=PATH={}\n\
                 Restart=always\n\
                 RestartSec=3\n\
                 StandardOutput=append:{}\n\
                 StandardError=append:{}\n",
                quote(&spec.cwd.display().to_string()),
                spec.command_line(),
                quote(&spec.data_dir.display().to_string()),
                quote(&service_path),
                spec.log_file.display(),
                spec.log_file.display(),
            );
            unit.push_str("\n[Install]\nWantedBy=default.target\n");
            unit
        }
        ServicePlatform::Launchd => {
            let mut arguments = String::new();
            arguments.push_str(&format!(
                "        <string>{}</string>\n",
                escape_xml(&spec.binary.display().to_string())
            ));
            for argument in spec.arguments() {
                arguments.push_str(&format!(
                    "        <string>{}</string>\n",
                    escape_xml(&argument)
                ));
            }
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
                 \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\">\n\
                 <dict>\n\
                 \x20   <key>Label</key>\n\
                 \x20   <string>{label}</string>\n\
                 \x20   <key>ProgramArguments</key>\n\
                 \x20   <array>\n{arguments}\x20   </array>\n\
                 \x20   <key>WorkingDirectory</key>\n\
                 \x20   <string>{cwd}</string>\n\
                 \x20   <key>EnvironmentVariables</key>\n\
                 \x20   <dict>\n\
                 \x20       <key>GLASS_MARBLE_DATA_DIR</key>\n\
                 \x20       <string>{data}</string>\n\
                 \x20       <key>PATH</key>\n\
                 \x20       <string>{path}</string>\n\
                 \x20   </dict>\n\
                 \x20   <key>RunAtLoad</key>\n\
                 \x20   <true/>\n\
                 \x20   <key>KeepAlive</key>\n\
                 \x20   <true/>\n\
                 \x20   <key>ProcessType</key>\n\
                 \x20   <string>Interactive</string>\n\
                 \x20   <key>StandardOutPath</key>\n\
                 \x20   <string>{log}</string>\n\
                 \x20   <key>StandardErrorPath</key>\n\
                 \x20   <string>{log}</string>\n\
                 </dict>\n\
                 </plist>\n",
                label = ServicePlatform::LABEL,
                arguments = arguments,
                cwd = escape_xml(&spec.cwd.display().to_string()),
                data = escape_xml(&spec.data_dir.display().to_string()),
                path = escape_xml(&service_path()),
                log = escape_xml(&spec.log_file.display().to_string()),
            )
        }
    }
}

/// Result of installing, or of rendering for review.
#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub platform: ServicePlatform,
    pub path: PathBuf,
    pub rendered: String,
    pub written: bool,
    pub instructions: Vec<String>,
}

/// Render the unit, and write it when `write` is set.
pub fn install(
    platform: ServicePlatform,
    spec: &ServiceSpec,
    write: bool,
) -> Result<InstallOutcome, String> {
    let path = target_path(platform)?;
    let rendered = render(platform, spec);
    let instructions = match platform {
        ServicePlatform::Systemd => vec![
            "systemctl --user daemon-reload".to_string(),
            format!("systemctl --user enable --now {}", ServicePlatform::LABEL),
            "loginctl enable-linger \"$USER\"   # keep it running without a login session"
                .to_string(),
            format!("journalctl --user -u {} -f", ServicePlatform::LABEL),
            // An always-on assistant writes a log forever; an unbounded file is
            // the one thing that fills a small host's disk without warning.
            format!(
                "rotate the log: add a logrotate rule for {} (daily, rotate 7, copytruncate)",
                spec.log_file.display()
            ),
        ],
        ServicePlatform::Launchd => vec![
            format!("launchctl unload -w {} 2>/dev/null || true", path.display()),
            format!("launchctl load -w {}", path.display()),
            format!("tail -f {}", spec.log_file.display()),
            format!(
                "rotate the log with newsyslog or a periodic trim: {}",
                spec.log_file.display()
            ),
        ],
    };
    if write {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        std::fs::write(&path, &rendered)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    Ok(InstallOutcome {
        platform,
        path,
        rendered,
        written: write,
        instructions,
    })
}

/// Default log location inside the data directory.
pub fn default_log_file(data_dir: &Path) -> PathBuf {
    data_dir.join("marble.log")
}

/// Bring the running process's PATH up to what the service render would
/// install, so upgraded or newly installed agent CLIs are reachable without
/// waiting for the unit file to be rewritten and the service restarted. The
/// merge only ever adds directories, so nothing the operator or the unit
/// already provided is lost.
pub fn refresh_process_path() {
    let refreshed = service_path();
    let current = std::env::var("PATH").unwrap_or_default();
    if refreshed == current {
        return;
    }
    // Safety: this runs at host startup before the server accepts work, in the
    // same window the rest of the process environment is configured. No other
    // thread reads PATH concurrently here.
    unsafe {
        std::env::set_var("PATH", refreshed);
    }
}

/// Rewrite the installed unit when this invocation is the service
/// configuration but the file on disk is stale — the upgrade path for hosts
/// whose unit was written by an older binary. The gate is the rendered command
/// line: an interactive run with different arguments must never overwrite the
/// service definition, while the service restarting into a new binary renders
/// the same command line and only ever updates the baked PATH and cosmetics.
/// Returns what happened, for the startup log.
pub fn refresh_installation(platform: ServicePlatform, spec: &ServiceSpec) -> Option<&'static str> {
    let path = target_path(platform).ok()?;
    refresh_installation_at(platform, spec, &path, true)
}

/// The testable core of [`refresh_installation`]: `reload` controls whether a
/// systemd daemon-reload is attempted, which tests leave off.
fn refresh_installation_at(
    platform: ServicePlatform,
    spec: &ServiceSpec,
    path: &Path,
    reload: bool,
) -> Option<&'static str> {
    let existing = std::fs::read_to_string(path).ok()?;
    let rendered = render(platform, spec);
    if existing == rendered {
        return None;
    }
    let same_invocation = match platform {
        ServicePlatform::Systemd => {
            existing.contains(&format!("ExecStart={}", spec.command_line()))
        }
        ServicePlatform::Launchd => {
            existing.contains(&spec.binary.display().to_string())
                && spec
                    .arguments()
                    .iter()
                    .all(|argument| existing.contains(argument.as_str()))
        }
    };
    if !same_invocation {
        return None;
    }
    std::fs::write(path, rendered).ok()?;
    // systemd caches unit files; the reload is best-effort because the next
    // restart rereads the file regardless. launchd rereads at every load.
    if reload && matches!(platform, ServicePlatform::Systemd) {
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    Some("rewrote the installed service definition with the current render")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> ServiceSpec {
        ServiceSpec {
            binary: PathBuf::from("/usr/local/bin/glass-marble"),
            cwd: PathBuf::from("/home/azhar/project"),
            data_dir: PathBuf::from("/home/azhar/.local/share/glass-marble"),
            host: "100.64.0.5".into(),
            port: 4783,
            profile: "workspace".into(),
            token_file: Some(PathBuf::from("/home/azhar/.marble-token")),
            tls_cert: None,
            tls_key: None,
            log_file: PathBuf::from("/home/azhar/.local/share/glass-marble/marble.log"),
        }
    }

    #[test]
    fn the_service_path_carries_agent_cli_directories() {
        // gh is a symlink in a searched directory pointing into a private
        // installation tree; the service needs both directories to reach it.
        let entries = service_path_entries(
            vec![PathBuf::from("/custom/inherited")],
            Some(PathBuf::from("/home/azhar")),
            |executable| {
                if executable == Path::new("/usr/bin/gh") {
                    Some(PathBuf::from("/opt/tools/bin/gh"))
                } else if executable == Path::new("/home/azhar/.local/bin/codex") {
                    Some(PathBuf::from("/home/azhar/.local/bin/codex"))
                } else {
                    None
                }
            },
        );
        assert!(
            entries.contains(&PathBuf::from("/custom/inherited")),
            "inherited PATH entries survive: {entries:?}"
        );
        assert!(
            entries.contains(&PathBuf::from("/opt/tools/bin")),
            "the real directory behind the gh symlink is added: {entries:?}"
        );
        assert!(entries.contains(&PathBuf::from("/home/azhar/.local/bin")));
        assert!(entries.contains(&PathBuf::from("/usr/local/bin")));
        let unique: std::collections::BTreeSet<_> = entries.iter().collect();
        assert_eq!(unique.len(), entries.len(), "no duplicate entries");
    }

    #[test]
    fn a_stale_unit_is_rewritten_only_for_the_same_invocation() {
        let root =
            std::env::temp_dir().join(format!("glass-marble-service-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let unit = root.join("dev.glass.marble.service");
        let service = spec();
        let fresh = render(ServicePlatform::Systemd, &service);

        // A unit written by an older binary: same command line, different PATH.
        let stale = fresh.replacen(
            "Environment=PATH=",
            "Environment=PATH=/usr/bin:/bin # stale marker removed by mismatch:",
            1,
        );
        assert_ne!(stale, fresh, "the stale render really differs");
        std::fs::write(&unit, &stale).unwrap();
        assert_eq!(
            refresh_installation_at(ServicePlatform::Systemd, &service, &unit, false),
            Some("rewrote the installed service definition with the current render")
        );
        assert_eq!(
            std::fs::read_to_string(&unit).unwrap(),
            fresh,
            "the unit now matches the current render"
        );

        // A fresh unit is left alone.
        assert_eq!(
            refresh_installation_at(ServicePlatform::Systemd, &service, &unit, false),
            None
        );

        // A different invocation — an interactive run on another port — must
        // never overwrite the service definition.
        let mut other = spec();
        other.port = 9999;
        std::fs::write(&unit, &stale).unwrap();
        assert_eq!(
            refresh_installation_at(ServicePlatform::Systemd, &other, &unit, false),
            None
        );
        assert_eq!(std::fs::read_to_string(&unit).unwrap(), stale);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_empty_inherited_path_falls_back_to_standard_directories() {
        let entries = service_path_entries(Vec::new(), None, |_| None);
        assert!(entries.contains(&PathBuf::from("/usr/local/bin")));
        assert!(entries.contains(&PathBuf::from("/usr/bin")));
        assert!(entries.contains(&PathBuf::from("/bin")));
    }

    #[test]
    fn a_systemd_unit_restarts_the_assistant_with_the_same_arguments() {
        let unit = render(ServicePlatform::Systemd, &spec());
        assert!(unit.contains("ExecStart=/usr/local/bin/glass-marble --cwd /home/azhar/project"));
        assert!(unit.contains("serve --port 4783 --host 100.64.0.5 --profile workspace"));
        assert!(unit.contains("--token-file /home/azhar/.marble-token"));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(unit.contains("Environment=GLASS_MARBLE_DATA_DIR="));
        assert!(unit.contains("Environment=PATH="));
    }

    #[test]
    fn a_launch_agent_is_a_plist_that_keeps_running() {
        let plist = render(ServicePlatform::Launchd, &spec());
        assert!(plist.starts_with("<?xml version=\"1.0\""));
        assert!(plist.contains("<key>Label</key>"));
        assert!(plist.contains(ServicePlatform::LABEL));
        assert!(plist.contains("<key>KeepAlive</key>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("/usr/local/bin/glass-marble"));
        assert!(plist.trim_end().ends_with("</plist>"));
    }

    #[test]
    fn rendering_is_safe_without_writing() {
        let outcome = install(ServicePlatform::Systemd, &spec(), false).unwrap();
        assert!(!outcome.written);
        assert!(outcome.rendered.contains("ExecStart="));
        assert!(
            outcome.path.ends_with("dev.glass.marble.service")
                || outcome.path.ends_with(".service")
        );
        assert!(
            outcome
                .instructions
                .iter()
                .any(|line| line.contains("systemctl --user enable"))
        );
    }

    #[test]
    fn paths_with_spaces_are_quoted_and_xml_escaped() {
        let mut spec = spec();
        spec.cwd = PathBuf::from("/home/azhar/My Project");
        let unit = render(ServicePlatform::Systemd, &spec);
        assert!(
            unit.contains("WorkingDirectory=\"/home/azhar/My Project\""),
            "{unit}"
        );
        spec.cwd = PathBuf::from("/home/azhar/a&b");
        let plist = render(ServicePlatform::Launchd, &spec);
        assert!(plist.contains("a&amp;b"), "{plist}");
    }

    #[test]
    fn the_default_log_lives_in_the_data_directory() {
        assert_eq!(
            default_log_file(Path::new("/tmp/marble")),
            PathBuf::from("/tmp/marble/marble.log")
        );
    }
}
