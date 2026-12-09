use super::error::{NativeEngineError, NativeWorkerFailureKind};
use std::path::Path;
use std::path::PathBuf;
use tokio::process::{Child, Command};

#[cfg(any(target_os = "linux", windows))]
pub(crate) const MAX_NATIVE_CONTENT_ADDRESS_SPACE_BYTES: u64 = 1024 * 1024 * 1024;

pub(crate) struct NativeContentSandbox {
    #[cfg(windows)]
    job: Option<WindowsJob>,
}

impl NativeContentSandbox {
    pub(crate) fn attach(&mut self, child: &Child) -> Result<(), NativeEngineError> {
        #[cfg(windows)]
        {
            let Some(job) = self.job.as_ref() else {
                return Err(sandbox_error("Windows content job was not created"));
            };
            let Some(process) = child.raw_handle() else {
                return Err(sandbox_error(
                    "Windows content process handle is unavailable",
                ));
            };
            let assigned = unsafe {
                windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(
                    job.handle as _,
                    process,
                )
            };
            if assigned == 0 {
                return Err(sandbox_error(
                    "Windows content process could not join its job",
                ));
            }
        }
        #[cfg(not(windows))]
        let _ = child;
        Ok(())
    }
}

pub(crate) fn prepare_worker_command(
    worker_path: &Path,
    storage_path: Option<&Path>,
    allowed_file_roots: &[PathBuf],
) -> Result<(Command, NativeContentSandbox), NativeEngineError> {
    #[cfg(target_os = "linux")]
    {
        if let Some(bwrap) = find_executable("bwrap")
            && !bwrap_locks_user_namespaces(&bwrap)
        {
            return Err(sandbox_error(format!(
                "bubblewrap at {} does not support --disable-userns (bubblewrap 0.8 or newer is required); upgrade bubblewrap, or start glass-browser with --browser-runtime chromium",
                bwrap.display()
            )));
        }
        prepare_linux(
            worker_path,
            storage_path,
            allowed_file_roots,
            std::env::var_os("GLASS_RUNTIME_DIAGNOSTIC_TRACE"),
        )
    }
    #[cfg(target_os = "macos")]
    {
        prepare_macos(worker_path, storage_path, allowed_file_roots)
    }
    #[cfg(windows)]
    {
        let _ = (storage_path, allowed_file_roots);
        prepare_windows(worker_path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (worker_path, storage_path, allowed_file_roots);
        Err(sandbox_error(
            "native content sandbox is not implemented for this operating system",
        ))
    }
}

#[cfg(target_os = "linux")]
fn prepare_linux(
    worker_path: &Path,
    storage_path: Option<&Path>,
    allowed_file_roots: &[PathBuf],
    diagnostic_trace_base: Option<std::ffi::OsString>,
) -> Result<(Command, NativeContentSandbox), NativeEngineError> {
    let Some(bwrap) = find_executable("bwrap") else {
        return Err(sandbox_error(
            "Linux native content requires bubblewrap; refusing to run the worker unsandboxed",
        ));
    };

    let sandbox_worker = Path::new("/glass-native-content-worker");
    let mut command = Command::new(bwrap);
    command
        .args([
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--unshare-pid",
            "--unshare-uts",
            "--unshare-ipc",
            "--disable-userns",
            "--assert-userns-disabled",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--share-net",
            "--dir",
            "/etc",
            "--dir",
            "/etc/ssl",
            "--dir",
            "/glass-native-content-worker-parent",
        ])
        .arg("--ro-bind")
        .arg(worker_path)
        .arg(sandbox_worker)
        .args([
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind",
            "/bin",
            "/bin",
            "--ro-bind",
            "/lib",
            "/lib",
        ]);
    if Path::new("/lib64").is_dir() {
        command.args(["--ro-bind", "/lib64", "/lib64"]);
    }
    for path in [
        "/etc/hosts",
        "/etc/resolv.conf",
        "/etc/nsswitch.conf",
        "/etc/services",
        "/etc/localtime",
    ] {
        if Path::new(path).is_file() {
            command.args(["--ro-bind", path, path]);
        }
    }
    if Path::new("/etc/ssl/certs").is_dir() {
        command.args(["--ro-bind", "/etc/ssl/certs", "/etc/ssl/certs"]);
    }
    if let Some(storage_path) = storage_path {
        command.arg("--bind").arg(storage_path).arg(storage_path);
        let storage_lock_path = storage_path.with_extension("lock");
        if storage_lock_path.is_file() {
            command
                .arg("--bind")
                .arg(&storage_lock_path)
                .arg(&storage_lock_path);
        }
    }
    if let Some(trace_path) = diagnostic_trace_path(storage_path, diagnostic_trace_base)? {
        // Opt-in diagnostics grant the worker write access only to this
        // private append-only file, never to its containing host directory.
        // Incognito sessions have no storage path but still need the same
        // explicitly authorized trace sink for isolated worker stages.
        command.arg("--bind").arg(&trace_path).arg(&trace_path);
    }
    for root in allowed_file_roots {
        command.arg("--ro-bind").arg(root).arg(root);
    }
    command
        .arg("--")
        .arg(sandbox_worker)
        .arg("--native-content-worker");
    unsafe {
        command.pre_exec(|| {
            apply_linux_address_space_limit()?;
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((command, NativeContentSandbox {}))
}

#[cfg(target_os = "linux")]
fn diagnostic_trace_path(
    storage_path: Option<&Path>,
    base: Option<std::ffi::OsString>,
) -> Result<Option<PathBuf>, NativeEngineError> {
    let Some(base) = base else {
        return Ok(None);
    };
    let trace_path = PathBuf::from(base).with_extension("native_load.jsonl");
    let trace_parent = trace_path
        .parent()
        .ok_or_else(|| sandbox_error("diagnostic trace requires a parent directory"))?
        .canonicalize()
        .map_err(|_| sandbox_error("diagnostic trace parent directory is unavailable"))?;
    if let Some(storage_path) = storage_path {
        let profile_parent = storage_path
            .parent()
            .ok_or_else(|| sandbox_error("diagnostic trace requires a profile directory"))?
            .canonicalize()
            .map_err(|_| sandbox_error("diagnostic trace profile directory is unavailable"))?;
        if profile_parent != trace_parent {
            return Err(sandbox_error(
                "diagnostic trace must be stored beside the native profile",
            ));
        }
    }
    let file = match std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&trace_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(&trace_path)
                .map_err(|_| sandbox_error("diagnostic trace file could not be inspected"))?;
            if !metadata.file_type().is_file() {
                return Err(sandbox_error(
                    "diagnostic trace destination must be a regular file",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o777 != 0o600 {
                    return Err(sandbox_error(
                        "existing diagnostic trace file must be private",
                    ));
                }
            }
            let mut options = std::fs::OpenOptions::new();
            options.append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
            }
            options
                .open(&trace_path)
                .map_err(|_| sandbox_error("diagnostic trace file could not be opened"))?
        }
        Err(_) => return Err(sandbox_error("diagnostic trace file could not be opened")),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = file
            .metadata()
            .map_err(|_| sandbox_error("diagnostic trace permissions are unavailable"))?
            .permissions();
        permissions.set_mode(0o600);
        file.set_permissions(permissions)
            .map_err(|_| sandbox_error("diagnostic trace permissions could not be restricted"))?;
    }
    Ok(Some(trace_path))
}

#[cfg(target_os = "macos")]
fn prepare_macos(
    worker_path: &Path,
    storage_path: Option<&Path>,
    allowed_file_roots: &[PathBuf],
) -> Result<(Command, NativeContentSandbox), NativeEngineError> {
    let seatbelt = Path::new("/usr/bin/sandbox-exec");
    if !seatbelt.is_file() {
        return Err(sandbox_error(
            "macOS native content requires /usr/bin/sandbox-exec; refusing to run the worker unsandboxed",
        ));
    }
    let profile = macos_sandbox_profile(worker_path, storage_path, allowed_file_roots);
    let mut command = Command::new(seatbelt);
    command
        .arg("-p")
        .arg(profile)
        .arg(worker_path)
        .arg("--native-content-worker");
    Ok((command, NativeContentSandbox {}))
}

#[cfg(any(target_os = "macos", test))]
fn macos_sandbox_profile(
    worker_path: &Path,
    storage_path: Option<&Path>,
    allowed_file_roots: &[PathBuf],
) -> String {
    let worker = quote_profile_path(worker_path);
    let storage_rules = storage_path
        .and_then(Path::parent)
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| {
            let parent = quote_profile_path(parent);
            format!(
                " (allow file-read* (subpath \"{parent}\")) (allow file-write* (subpath \"{parent}\"))"
            )
        })
        .unwrap_or_default();
    let file_root_rules = allowed_file_roots
        .iter()
        .map(|root| {
            let root = quote_profile_path(root);
            format!(" (allow file-read* (subpath \"{root}\"))")
        })
        .collect::<String>();
    let profile = format!(
        "(version 1) (deny default) (allow process-exec (literal \"{worker}\")) (allow file-read* (subpath \"/System\") (subpath \"/usr\") (subpath \"/Library\") (literal \"{worker}\")) (allow file-read-data (literal \"/\")) (allow network-outbound) (allow sysctl-read) (allow mach-lookup){storage_rules}{file_root_rules}"
    );
    profile
}

#[cfg(windows)]
fn prepare_windows(
    worker_path: &Path,
) -> Result<(Command, NativeContentSandbox), NativeEngineError> {
    let job = WindowsJob::new()?;
    let mut command = Command::new(worker_path);
    command.arg("--native-content-worker");
    Ok((command, NativeContentSandbox { job: Some(job) }))
}

#[cfg(windows)]
struct WindowsJob {
    handle: usize,
}

#[cfg(windows)]
impl WindowsJob {
    fn new() -> Result<Self, NativeEngineError> {
        use std::mem::size_of;
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        let handle = unsafe { CreateJobObjectW(null_mut(), std::ptr::null()) };
        if handle.is_null() {
            return Err(sandbox_error("Windows content job could not be created"));
        }
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.ProcessMemoryLimit = MAX_NATIVE_CONTENT_ADDRESS_SPACE_BYTES as usize;
        let configured = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            unsafe {
                CloseHandle(handle);
            }
            return Err(sandbox_error(
                "Windows content job limits could not be applied",
            ));
        }
        Ok(Self {
            handle: handle as usize,
        })
    }
}

#[cfg(windows)]
impl Drop for WindowsJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle as _);
        }
    }
}

fn sandbox_error(reason: impl Into<String>) -> NativeEngineError {
    NativeEngineError::worker_failure(
        "content sandbox",
        NativeWorkerFailureKind::SandboxUnavailable,
        reason,
    )
}

#[cfg(target_os = "linux")]
fn apply_linux_address_space_limit() -> std::io::Result<()> {
    let mut inherited = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut inherited) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let ceiling = MAX_NATIVE_CONTENT_ADDRESS_SPACE_BYTES as libc::rlim_t;
    let limit = libc::rlimit {
        rlim_cur: inherited.rlim_cur.min(ceiling),
        rlim_max: inherited.rlim_max.min(ceiling),
    };
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Older bubblewrap releases (Ubuntu 22.04 ships 0.6) reject the
/// user-namespace lock the content sandbox depends on, and the worker would
/// otherwise die with an opaque spawn failure.
#[cfg(target_os = "linux")]
fn bwrap_locks_user_namespaces(bwrap: &Path) -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        std::process::Command::new(bwrap)
            .arg("--help")
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|output| {
                let help = [output.stdout, output.stderr].concat();
                help_lists_userns_lock(&String::from_utf8_lossy(&help))
            })
    })
}

#[cfg(target_os = "linux")]
fn help_lists_userns_lock(help: &str) -> bool {
    help.contains("--disable-userns") && help.contains("--assert-userns-disabled")
}

#[cfg(target_os = "linux")]
fn find_executable(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::Command as StdCommand;

    fn sandbox_command(disable_userns: bool, executable: &Path, arguments: &[&str]) -> StdCommand {
        let bwrap = find_executable("bwrap").expect("Linux tests require Bubblewrap");
        let mut command = StdCommand::new(bwrap);
        command.args([
            "--unshare-user",
            "--unshare-pid",
            "--proc",
            "/proc",
            "--ro-bind",
            "/usr",
            "/usr",
        ]);
        command.args(["--ro-bind", "/bin", "/bin", "--ro-bind", "/lib", "/lib"]);
        if Path::new("/lib64").is_dir() {
            command.args(["--ro-bind", "/lib64", "/lib64"]);
        }
        if disable_userns {
            command.args(["--disable-userns", "--assert-userns-disabled"]);
        }
        command.arg("--").arg(executable).args(arguments);
        command
    }

    #[test]
    fn bubblewrap_help_must_list_the_user_namespace_lock() {
        assert!(!help_lists_userns_lock(
            "usage: bwrap [OPTIONS...]\n    --unshare-user Create new user namespace"
        ));
        assert!(help_lists_userns_lock(
            "    --disable-userns  Disable further use of user namespaces\n    --assert-userns-disabled  Fail unless further use of user namespace inside sandbox is disabled"
        ));
    }

    #[test]
    fn linux_content_sandbox_blocks_nested_user_namespaces() {
        let unshare = Path::new("/usr/bin/unshare");
        assert!(unshare.is_file(), "Linux tests require /usr/bin/unshare");

        let true_program = Path::new("/usr/bin/true");
        assert!(true_program.is_file(), "Linux tests require /usr/bin/true");

        let mut restricted_control = sandbox_command(true, true_program, &[]);
        let restricted_control = restricted_control
            .output()
            .expect("Bubblewrap deny-and-assert options should start");
        assert!(
            restricted_control.status.success(),
            "the hardened sandbox control must launch: {}",
            String::from_utf8_lossy(&restricted_control.stderr)
        );

        let mut unrestricted = sandbox_command(false, unshare, &["--user", "true"]);
        let unrestricted = unrestricted
            .output()
            .expect("baseline nested-userns check should start");
        assert!(
            unrestricted.status.success(),
            "the control must create a nested user namespace: {}",
            String::from_utf8_lossy(&unrestricted.stderr)
        );

        let mut restricted = sandbox_command(true, unshare, &["--user", "true"]);
        let restricted = restricted
            .output()
            .expect("restricted nested-userns check should start");
        assert!(
            !restricted.status.success(),
            "Bubblewrap must deny nested user namespace creation"
        );

        let (worker_command, _) =
            prepare_linux(Path::new("/usr/bin/true"), None, &[], None).expect("sandbox args");
        let worker_args = worker_command
            .as_std()
            .get_args()
            .filter_map(|argument| argument.to_str())
            .collect::<Vec<_>>();
        assert!(worker_args.contains(&"--disable-userns"));
        assert!(worker_args.contains(&"--assert-userns-disabled"));
    }

    #[test]
    fn linux_content_worker_inherits_a_bounded_address_space() {
        let limit_kib = address_space_limit_kib(None);
        assert!(
            limit_kib > 0 && limit_kib <= MAX_NATIVE_CONTENT_ADDRESS_SPACE_BYTES / 1024,
            "address-space limit exceeded the Glass worker ceiling: {limit_kib} KiB"
        );

        const STRICTER_PARENT_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
        assert_eq!(
            address_space_limit_kib(Some(STRICTER_PARENT_LIMIT_BYTES)),
            STRICTER_PARENT_LIMIT_BYTES / 1024,
            "the worker must retain a stricter inherited limit"
        );
    }

    #[test]
    fn incognito_diagnostic_trace_is_a_private_single_file_mount() {
        let trace_dir = std::env::temp_dir().join(format!(
            "glass-native-trace-test-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("worker")
        ));
        std::fs::create_dir_all(&trace_dir).expect("create isolated trace directory");
        let trace_base = trace_dir.join("diagnostic.jsonl");
        let trace_path = diagnostic_trace_path(None, Some(trace_base.clone().into_os_string()))
            .expect("prepare incognito diagnostic trace")
            .expect("trace path exists");
        assert_eq!(trace_path, trace_dir.join("diagnostic.native_load.jsonl"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&trace_path)
                    .expect("trace metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let (command, _) = prepare_linux(
            Path::new("/usr/bin/true"),
            None,
            &[],
            Some(trace_base.into_os_string()),
        )
        .expect("prepare private sandbox with trace");
        let arguments = command
            .as_std()
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let bind_index = arguments.iter().enumerate().find_map(|(index, argument)| {
            (argument == "--bind"
                && arguments.get(index + 1) == Some(&trace_path.display().to_string())
                && arguments.get(index + 2) == Some(&trace_path.display().to_string()))
            .then_some(index)
        });
        assert!(bind_index.is_some(), "only the exact trace file is mounted");
        let _ = std::fs::remove_dir_all(trace_dir);
    }

    fn address_space_limit_kib(parent_limit: Option<u64>) -> u64 {
        let mut command = StdCommand::new("/bin/sh");
        command.args(["-c", "ulimit -v"]);
        unsafe {
            command.pre_exec(move || {
                if let Some(bytes) = parent_limit {
                    let limit = libc::rlimit {
                        rlim_cur: bytes as libc::rlim_t,
                        rlim_max: bytes as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_AS, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                apply_linux_address_space_limit()
            });
        }
        let output = command.output().expect("limited shell should start");
        assert!(
            output.status.success(),
            "limited shell failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<u64>()
            .expect("ulimit should report a finite KiB limit")
    }
}

#[cfg(any(target_os = "macos", test))]
fn quote_profile_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

#[cfg(test)]
mod macos_profile_tests {
    use super::*;

    #[test]
    fn macos_content_profile_allows_only_root_directory_data_for_dyld() {
        let profile = macos_sandbox_profile(Path::new("/tmp/glass-native-worker"), None, &[]);

        assert!(profile.contains("(allow file-read-data (literal \"/\"))"));
        assert!(!profile.contains("(subpath \"/\")"));
    }
}
