//! Explicit submodule checkouts and Git LFS objects/patterns with pinned plans.
use super::{GitError, GitResult, GitService, diff_fingerprint};
use serde_json::Value;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
#[derive(Clone)]
pub(crate) struct Module {
    pub path: String,
    pub index: String,
    pub head: Option<String>,
    pub dirty: bool,
    pub url: String,
}
#[derive(Clone)]
pub(crate) struct LfsFile {
    pub path: String,
    pub oid: String,
    pub downloaded: bool,
    pub checkout: bool,
}
#[derive(Clone)]
pub(crate) struct Snapshot {
    pub modules: Vec<Module>,
    pub files: Vec<LfsFile>,
    pub patterns: String,
    pub lfs_error: Option<String>,
    pub stamp: String,
}
#[derive(Clone)]
pub(crate) enum Action {
    Initialize(String),
    Checkout(String),
    FetchModule(String),
    Track(String, bool),
    Download(String),
    CheckoutLfs(String),
}
#[derive(Clone)]
pub(crate) struct Plan {
    pub action: Action,
    pub description: String,
    stamp: String,
    attributes: Option<Option<String>>,
}
fn invalid(message: impl Into<String>) -> GitError {
    GitError::InvalidInput(message.into())
}
fn text(path: &Path) -> GitResult<Option<String>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !f.metadata()?.is_file() {
        return Err(invalid("Repository metadata must be a regular file"));
    }
    let mut bytes = Vec::new();
    f.take(256 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 256 * 1024 {
        return Err(invalid("Repository metadata exceeds 256 KiB"));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| invalid("Repository metadata must be UTF-8"))
}
fn display_url(value: &str) -> String {
    if let Ok(mut url) = url::Url::parse(value) {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_query(None);
        url.set_fragment(None);
        url.to_string()
    } else {
        value
            .rsplit_once('@')
            .map_or(value, |(_, host)| host)
            .chars()
            .filter(|c| !c.is_control())
            .take(512)
            .collect()
    }
}
fn literal_pattern(path: &str) -> String {
    let mut pattern = String::from("/");
    for c in path.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\' | ' ') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}
impl GitService {
    pub(super) fn asset_path(&self, path: &str, exists: bool) -> GitResult<PathBuf> {
        let path = super::validate_relative_path(path)?;
        if path.split('/').any(|p| matches!(p, ".git" | ".glass")) {
            return Err(invalid("Choose a repository file outside Git/Glass state"));
        }
        let absolute = self.root().join(path);
        let mut at = self.root().to_path_buf();
        for part in absolute
            .strip_prefix(self.root())
            .map_err(|_| invalid("Path leaves repository"))?
            .components()
        {
            at.push(part);
            match fs::symlink_metadata(&at) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(invalid("Repository asset paths cannot traverse symlinks"));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !exists => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(absolute)
    }
    fn module_service(&self, path: &str) -> GitResult<GitService> {
        let absolute = self.asset_path(path, true)?;
        let git = GitService::open(&absolute)?;
        if git.root() != absolute {
            return Err(invalid(
                "Submodule is not initialized as its own repository",
            ));
        }
        Ok(git)
    }
    fn module_url(&self, path: &str) -> GitResult<String> {
        if text(&self.root().join(".gitmodules"))?.is_none() {
            return Ok(String::new());
        }
        let command = self
            .run(
                &[
                    "config",
                    "--no-includes",
                    "--null",
                    "--file",
                    ".gitmodules",
                    "--list",
                ],
                "read submodule registration",
            )?
            .stdout;
        let fields: Vec<_> = command
            .split('\0')
            .filter_map(|v| v.split_once('\n'))
            .collect();
        let Some((key, _)) = fields.iter().find(|(key, value)| {
            key.starts_with("submodule.") && key.ends_with(".path") && *value == path
        }) else {
            return Ok(String::new());
        };
        let key = format!("{}.url", key.trim_end_matches(".path"));
        if let Ok(value) = self.run(
            &["config", "--local", "--get", &key],
            "read effective submodule URL",
        ) {
            return Ok(value.stdout.trim().into());
        }
        Ok(fields
            .iter()
            .find(|(k, _)| *k == key)
            .map_or(String::new(), |(_, v)| (*v).into()))
    }
    fn asset_modules(&self) -> GitResult<Vec<Module>> {
        let index = self
            .run(&["ls-files", "--stage", "-z"], "list submodule gitlinks")?
            .stdout;
        if index.contains('\u{fffd}') {
            return Err(invalid("Submodule paths require valid UTF-8"));
        }
        let mut modules = Vec::new();
        for row in index.split('\0').filter(|r| r.starts_with("160000 ")) {
            if modules.len() >= 128 {
                return Err(invalid("Submodule list exceeds 128 entries"));
            }
            let Some((meta, path)) = row.split_once('\t') else {
                continue;
            };
            let parts: Vec<_> = meta.split_whitespace().collect();
            if parts.len() != 3 || parts[2] != "0" {
                return Err(invalid(
                    "Resolve submodule index conflicts before managing them",
                ));
            }
            self.asset_path(path, false)?;
            let child = self.module_service(path).ok();
            let (head, dirty) = if let Some(child) = &child {
                (Some(child.head_id()?), !child.status()?.entries.is_empty())
            } else {
                (None, false)
            };
            modules.push(Module {
                path: path.into(),
                index: parts[1].into(),
                head,
                dirty,
                url: self.module_url(path)?,
            });
        }
        Ok(modules)
    }
    fn asset_stamp(&self, modules: &[Module]) -> GitResult<String> {
        let mut state = format!(
            "{}\n{:?}\n{:?}",
            self.head_id()?,
            text(&self.root().join(".gitattributes"))?,
            text(&self.root().join(".gitmodules"))?
        );
        state.push_str(&format!("{:?}", text(&self.root().join(".lfsconfig"))?));
        state.push_str(
            &self
                .run(&["ls-files", "--stage", "-z"], "snapshot asset index")?
                .stdout,
        );
        state.push_str(
            &self
                .run(
                    &["config", "--null", "--local", "--list"],
                    "snapshot asset configuration",
                )?
                .stdout,
        );
        for m in modules {
            state.push_str(&format!(
                "{}:{}:{:?}:{}:{}",
                m.path, m.index, m.head, m.dirty, m.url
            ));
            if let Ok(child) = self.module_service(&m.path) {
                state.push_str(
                    &child
                        .run(
                            &["config", "--null", "--local", "--list"],
                            "snapshot submodule configuration",
                        )?
                        .stdout,
                );
            }
        }
        Ok(diff_fingerprint(&state))
    }
    pub(crate) fn assets_snapshot(&self) -> GitResult<Snapshot> {
        let modules = self.asset_modules()?;
        let mut stamp = self.asset_stamp(&modules)?;
        let lfs = self.run(&["lfs", "ls-files", "--json"], "list Git LFS objects");
        let (mut files, mut error) = (Vec::new(), None);
        match lfs {
            Ok(output) => {
                let value: Value =
                    serde_json::from_str(&output.stdout).map_err(|e| invalid(e.to_string()))?;
                for row in value["files"].as_array().into_iter().flatten().take(256) {
                    if let (Some(path), Some(oid)) = (row["name"].as_str(), row["oid"].as_str()) {
                        files.push(LfsFile {
                            path: path.into(),
                            oid: oid.into(),
                            downloaded: row["downloaded"].as_bool() == Some(true),
                            checkout: row["checkout"].as_bool() == Some(true),
                        });
                    }
                }
            }
            Err(e) => error = Some(e.to_string()),
        };
        let patterns = if error.is_none() {
            match self.run(&["lfs", "track", "--json"], "read Git LFS patterns") {
                Ok(output) => output.stdout,
                Err(e) => {
                    error = Some(e.to_string());
                    String::new()
                }
            }
        } else {
            String::new()
        };
        let files_stamp = files
            .iter()
            .map(|f| format!("{}:{}:{}:{}", f.path, f.oid, f.downloaded, f.checkout))
            .collect::<Vec<_>>()
            .join("\n");
        stamp = diff_fingerprint(&format!("{stamp}\n{files_stamp}\n{patterns}"));
        Ok(Snapshot {
            modules,
            files,
            patterns,
            lfs_error: error,
            stamp,
        })
    }
    pub(crate) fn inspect_asset(&self, kind: &str, path: &str) -> GitResult<String> {
        if kind == "module" {
            let child = self.module_service(path)?;
            let status = child
                .run(&["status", "--short", "--branch"], "inspect submodule")?
                .stdout;
            let diff = child
                .run(
                    &[
                        "diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-color",
                        "HEAD",
                        "--",
                    ],
                    "inspect nested repository changes",
                )?
                .stdout;
            return Ok(format!("{path}\n{status}\n{diff}"));
        }
        let path = self.asset_path(path, true)?;
        let data = text(&path)?.unwrap_or_default();
        Ok(format!("{}\n{data}", path.display()))
    }
    pub(crate) fn prepare_asset(&self, action: Action) -> GitResult<Plan> {
        self.require_idle(false)?;
        let snapshot = self.assets_snapshot()?;
        let mut attributes = None;
        let description = match &action {
            Action::Initialize(path) | Action::Checkout(path) | Action::FetchModule(path) => {
                let module = snapshot
                    .modules
                    .iter()
                    .find(|m| &m.path == path)
                    .ok_or_else(|| invalid("Submodule disappeared"))?;
                if module.url.is_empty() {
                    return Err(invalid(
                        "Submodule has no matching .gitmodules registration",
                    ));
                }
                if module.dirty && !matches!(action, Action::FetchModule(_)) {
                    return Err(invalid(
                        "Save/commit or stash nested repository changes before changing its checkout",
                    ));
                }
                match &action {
                    Action::Initialize(_) => {
                        if module.head.is_some() {
                            return Err(invalid("Submodule is already initialized"));
                        }
                        let p = self.asset_path(path, false)?;
                        if p.exists() && fs::read_dir(&p)?.next().is_some() {
                            return Err(invalid(
                                "Initialize requires a missing or empty submodule directory",
                            ));
                        }
                    }
                    Action::Checkout(_) => {
                        let child = self.module_service(path)?;
                        child.commit_info(&module.index).map_err(|_| {
                            invalid("Fetch submodule objects before reviewing this checkout")
                        })?;
                    }
                    Action::FetchModule(_) => {
                        let child = self.module_service(path)?;
                        let origin = child
                            .run(&["remote", "get-url", "origin"], "read submodule origin")?
                            .stdout;
                        return Ok(Plan {
                            action: action.clone(),
                            description: format!(
                                "Fetch submodule {path} from origin {}\nObjects and tracking refs update; the checkout stays unchanged.",
                                display_url(origin.trim())
                            ),
                            stamp: snapshot.stamp,
                            attributes: None,
                        });
                    }
                    _ => {}
                }
                format!(
                    "{} submodule {path}\nRecorded commit {}\nCurrent {}\nConfigured URL {}\n{}",
                    match action {
                        Action::Initialize(_) => "Initialize",
                        Action::Checkout(_) => "Check out recorded commit for",
                        _ => "Fetch origin objects for",
                    },
                    module.index,
                    module.head.as_deref().unwrap_or("not initialized"),
                    display_url(&module.url),
                    if matches!(action, Action::FetchModule(_)) {
                        "Fetch updates objects/tracking refs; the checkout stays on its current commit."
                    } else {
                        "The parent gitlink/index stays unchanged. Checkout requires a clean nested worktree."
                    }
                )
            }
            Action::Track(pattern, remove) => {
                if pattern.is_empty()
                    || pattern.len() > 512
                    || pattern.starts_with('-')
                    || pattern.chars().any(char::is_control)
                {
                    return Err(invalid("Enter one LFS pattern of 1–512 bytes"));
                }
                if let Some(e) = &snapshot.lfs_error {
                    return Err(invalid(format!("Git LFS unavailable: {e}")));
                }
                let original = text(&self.root().join(".gitattributes"))?;
                let updated = self.preview_lfs_pattern(pattern, *remove, original.as_deref())?;
                let description = format!(
                    "{} LFS pattern {pattern}\n.gitattributes before:\n{}\n.gitattributes after:\n{}\nThis changes future attributes; existing Git history is not migrated.",
                    if *remove { "Untrack" } else { "Track" },
                    original.as_deref().unwrap_or("(absent)"),
                    updated.as_deref().unwrap_or("(absent)")
                );
                attributes = Some(updated);
                description
            }
            Action::Download(path) | Action::CheckoutLfs(path) => {
                let file = snapshot
                    .files
                    .iter()
                    .find(|f| &f.path == path)
                    .ok_or_else(|| invalid("LFS file disappeared"))?;
                self.asset_path(path, true)?;
                if file.oid.len() != 64 || !file.oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(invalid("Invalid LFS object ID"));
                }
                if matches!(action, Action::Download(_)) {
                    self.run(&["remote", "get-url", "origin"], "read LFS origin")?;
                    self.lfs_fetch_arguments(file)?;
                } else {
                    if !file.downloaded {
                        return Err(invalid(
                            "Download this LFS object before checking out its content",
                        ));
                    }
                    self.require_lfs_checkout_content(file)?;
                }
                format!(
                    "{} LFS object {} for {path}\nCheckout never replaces modified file contents.",
                    if matches!(action, Action::Download(_)) {
                        "Download from origin"
                    } else {
                        "Check out downloaded"
                    },
                    file.oid
                )
            }
        };
        Ok(Plan {
            action,
            description,
            stamp: snapshot.stamp,
            attributes,
        })
    }
    pub(crate) fn apply_asset(&self, plan: &Plan) -> GitResult<String> {
        self.require_idle(false)?;
        let snapshot = self.assets_snapshot()?;
        if snapshot.stamp != plan.stamp {
            return Err(invalid(
                "Repository configuration, attributes or submodule state changed. Review again.",
            ));
        }
        match &plan.action {
            Action::Initialize(path) => {
                self.prepare_asset(plan.action.clone())?;
                self.asset_network(
                    &["submodule", "update", "--init", "--checkout", "--", path],
                    "initialize reviewed submodule",
                )?;
            }
            Action::FetchModule(path) => {
                let child = self.module_service(path)?;
                child.asset_network(
                    &["fetch", "--no-tags", "--", "origin"],
                    "fetch submodule objects",
                )?;
            }
            Action::Checkout(path) => {
                let module = snapshot
                    .modules
                    .iter()
                    .find(|m| &m.path == path)
                    .ok_or_else(|| invalid("Submodule disappeared"))?;
                let child = self.module_service(path)?;
                child.require_idle(true)?;
                if !child.status()?.entries.is_empty() {
                    return Err(invalid("Nested repository contains changes"));
                }
                let head = child.head_id()?;
                child.run(
                    &[
                        "update-ref",
                        &format!("refs/glass/submodule-undo/{head}"),
                        &head,
                    ],
                    "preserve submodule HEAD",
                )?;
                child.run(
                    &[
                        "checkout",
                        "--detach",
                        "--no-recurse-submodules",
                        "--no-overwrite-ignore",
                        &module.index,
                    ],
                    "check out reviewed submodule commit",
                )?;
            }
            Action::Track(_, _) => {
                let content = plan
                    .attributes
                    .as_ref()
                    .ok_or_else(|| invalid("Missing attribute preview"))?;
                let target = self.root().join(".gitattributes");
                match content {
                    Some(content) => {
                        let permissions = fs::metadata(&target).ok().map(|m| m.permissions());
                        crate::thread_store::write_private_document(
                            &target,
                            self.root(),
                            content.as_bytes(),
                        )
                        .map_err(|e| invalid(e.to_string()))?;
                        if let Some(permissions) = permissions {
                            fs::set_permissions(target, permissions)?;
                        }
                    }
                    None => {
                        if target.exists() {
                            fs::remove_file(target)?;
                        }
                    }
                }
            }
            Action::Download(path) => {
                let file = snapshot
                    .files
                    .iter()
                    .find(|f| &f.path == path)
                    .ok_or_else(|| invalid("LFS file disappeared"))?;
                let args = self.lfs_fetch_arguments(file)?;
                let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
                let mut command = super::git_command(self.root());
                command.args(super::git_safety_overrides("lfs"));
                command.args(["-c", "lfs.fetchrecentalways=false"]);
                super::run_git_command(
                    command,
                    &refs,
                    self.timeout,
                    "download reviewed LFS object",
                )?;
            }
            Action::CheckoutLfs(path) => {
                self.asset_path(path, true)?;
                let file = snapshot
                    .files
                    .iter()
                    .find(|f| &f.path == path)
                    .ok_or_else(|| invalid("LFS file disappeared"))?;
                self.require_lfs_checkout_content(file)?;
                // Enable only the installed LFS filter commands for this explicit operation.
                let mut command = super::git_command(self.root());
                command.args(super::git_safety_overrides("lfs"));
                command.args([
                    "-c",
                    "filter.lfs.process=git-lfs filter-process",
                    "-c",
                    "filter.lfs.smudge=git-lfs smudge -- %f",
                    "-c",
                    "filter.lfs.clean=git-lfs clean -- %f",
                ]);
                let output = super::run_git_command(
                    command,
                    &["lfs", "checkout", "--", &literal_pattern(path)],
                    self.timeout,
                    "check out downloaded LFS object",
                )?;
                if self
                    .assets_snapshot()?
                    .files
                    .iter()
                    .find(|f| &f.path == path)
                    .is_none_or(|f| !f.checkout)
                {
                    return Err(invalid(format!(
                        "LFS checkout left this file as a pointer: {}",
                        output.stdout.chars().take(1024).collect::<String>()
                    )));
                }
            }
        }
        Ok("Repository asset action completed".into())
    }
    fn require_lfs_checkout_content(&self, file: &LfsFile) -> GitResult<()> {
        if !file.checkout {
            let path = self.asset_path(&file.path, true)?;
            let pointer = self.run(
                &["show", &format!(":{}", file.path)],
                "read indexed LFS pointer",
            )?;
            if fs::metadata(&path)?.len() > 1024 || fs::read(path)? != pointer.stdout.as_bytes() {
                return Err(invalid(
                    "LFS checkout refused: preserve or restore locally modified contents first",
                ));
            }
        }
        Ok(())
    }
    fn lfs_fetch_arguments(&self, file: &LfsFile) -> GitResult<Vec<String>> {
        if file.path.contains(',') {
            return Err(invalid(
                "This LFS path contains a comma; fetch it using the Git LFS CLI's path selection.",
            ));
        }
        let head = self.head_id()?;
        let spec = format!("{head}:{}", file.path);
        let pointer = self
            .run(&["show", &spec], "validate pinned LFS pointer")?
            .stdout;
        if !pointer
            .lines()
            .any(|line| line == format!("oid sha256:{}", file.oid))
        {
            return Err(invalid(
                "Commit the current LFS pointer before downloading it through this view",
            ));
        }
        let pattern = literal_pattern(&file.path);
        Ok(vec![
            "lfs".into(),
            "fetch".into(),
            format!("--include={pattern}"),
            "--exclude=".into(),
            "origin".into(),
            head,
        ])
    }
    fn asset_network(&self, args: &[&str], operation: &str) -> GitResult<super::GitCommandResult> {
        let mut command = super::git_command(self.root());
        if let Some(verb) = args.first() {
            command.args(super::git_safety_overrides(verb));
        }
        command.args([
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "protocol.file.allow=never",
        ]);
        super::run_git_command(command, args, self.timeout, operation)
    }
    fn preview_lfs_pattern(
        &self,
        pattern: &str,
        remove: bool,
        original: Option<&str>,
    ) -> GitResult<Option<String>> {
        struct Temporary(PathBuf);
        impl Drop for Temporary {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(
            crate::thread_store::random_id("glass-lfs-preview")
                .map_err(|e| invalid(e.to_string()))?,
        );
        fs::create_dir(&root)?;
        let _guard = Temporary(root.clone());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        }
        super::run_git_at(
            &root,
            &["init", "-q"],
            self.timeout,
            "prepare LFS attribute preview",
        )?;
        if let Some(original) = original {
            fs::write(root.join(".gitattributes"), original)?;
        }
        let git = GitService::open(&root)?;
        git.run(
            &[
                "lfs",
                if remove { "untrack" } else { "track" },
                "--",
                pattern,
            ],
            "prepare LFS pattern change",
        )?;
        text(&root.join(".gitattributes"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lfs_patterns_are_previewed_and_stale_apply_is_refused() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("lfs-assets").unwrap());
        fs::create_dir(&root).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.invalid"],
            vec!["commit", "--allow-empty", "-qm", "initial"],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let git = GitService::open(&root).unwrap();
        if git.run(&["lfs", "version"], "check LFS fixture").is_err() {
            fs::remove_dir_all(root).unwrap();
            return;
        }
        let plan = git
            .prepare_asset(Action::Track("*.bin".into(), false))
            .unwrap();
        assert!(!root.join(".gitattributes").exists());
        assert!(plan.description.contains("filter=lfs"));
        fs::write(root.join(".gitattributes"), "*.txt text\n").unwrap();
        assert!(git.apply_asset(&plan).is_err());
        let plan = git
            .prepare_asset(Action::Track("*.bin".into(), false))
            .unwrap();
        git.apply_asset(&plan).unwrap();
        let attrs = fs::read_to_string(root.join(".gitattributes")).unwrap();
        assert!(attrs.contains("*.txt text"));
        assert!(attrs.contains("*.bin filter=lfs"));
        let plan = git
            .prepare_asset(Action::Track("*.bin".into(), true))
            .unwrap();
        git.apply_asset(&plan).unwrap();
        assert!(
            !fs::read_to_string(root.join(".gitattributes"))
                .unwrap()
                .contains("*.bin")
        );
        fs::remove_dir_all(root).unwrap();
    }
}
#[cfg(test)]
mod submodule_tests {
    use super::*;
    #[test]
    fn submodule_checkout_pins_parent_gitlink_and_preserves_previous_tip() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("module-assets").unwrap());
        fs::create_dir(&root).unwrap();
        let source = root.join("source");
        let parent = root.join("parent");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&parent).unwrap();
        let run = |directory: &Path, args: &[&str]| {
            let r = std::process::Command::new("git")
                .current_dir(directory)
                .args(args)
                .output()
                .unwrap();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
            String::from_utf8(r.stdout).unwrap()
        };
        for directory in [&source, &parent] {
            run(directory, &["init", "-q"]);
            run(directory, &["config", "user.name", "Test"]);
            run(directory, &["config", "user.email", "test@example.invalid"]);
        }
        fs::write(source.join("a"), "one").unwrap();
        run(&source, &["add", "a"]);
        run(&source, &["commit", "-qm", "one"]);
        let first = run(&source, &["rev-parse", "HEAD"]);
        fs::write(source.join("a"), "two").unwrap();
        run(&source, &["commit", "-qam", "two"]);
        let second = run(&source, &["rev-parse", "HEAD"]);
        run(
            &parent,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--",
                source.to_str().unwrap(),
                "deps/lib",
            ],
        );
        run(&parent, &["commit", "-qm", "add module"]);
        let child = parent.join("deps/lib");
        run(&child, &["checkout", "--detach", first.trim()]);
        let git = GitService::open(&parent).unwrap();
        let snapshot = git.assets_snapshot().unwrap();
        assert_eq!(snapshot.modules[0].index, second.trim());
        assert_eq!(snapshot.modules[0].head.as_deref(), Some(first.trim()));
        let plan = git
            .prepare_asset(Action::Checkout("deps/lib".into()))
            .unwrap();
        run(&child, &["checkout", "--detach", second.trim()]);
        assert!(git.apply_asset(&plan).is_err());
        run(&child, &["checkout", "--detach", first.trim()]);
        let plan = git
            .prepare_asset(Action::Checkout("deps/lib".into()))
            .unwrap();
        git.apply_asset(&plan).unwrap();
        assert_eq!(fs::read_to_string(child.join("a")).unwrap(), "two");
        assert_eq!(
            run(
                &child,
                &[
                    "rev-parse",
                    &format!("refs/glass/submodule-undo/{}", first.trim())
                ]
            ),
            first
        );
        fs::write(child.join("a"), "dirty").unwrap();
        assert!(
            git.prepare_asset(Action::Checkout("deps/lib".into()))
                .is_err()
        );
        assert!(
            git.inspect_asset("module", "deps/lib")
                .unwrap()
                .contains("dirty")
        );
        fs::remove_dir_all(root).unwrap();
    }
}
#[cfg(test)]
mod lfs_download_tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::{Duration, Instant},
    };
    #[test]
    fn lfs_download_fetches_only_the_reviewed_object_and_checks_out_its_literal_path() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("lfs-download").unwrap());
        fs::create_dir(&root).unwrap();
        let run = |args: &[&str]| {
            let r = std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        };
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.invalid"],
        ] {
            run(&args);
        }
        let git = GitService::open(&root).unwrap();
        if git.run(&["lfs", "version"], "check LFS").is_err() {
            fs::remove_dir_all(root).unwrap();
            return;
        }
        let content = "exact selected LFS object\n";
        let oid = diff_fingerprint(content);
        let pointer = format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n",
            content.len()
        );
        fs::write(root.join("data[1].bin"), &pointer).unwrap();
        fs::write(
            root.join("data1.bin"),
            format!(
                "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 1\n",
                "b".repeat(64)
            ),
        )
        .unwrap();
        fs::write(
            root.join(".gitattributes"),
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        )
        .unwrap();
        run(&[
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.clean=",
            "-c",
            "filter.lfs.required=false",
            "add",
            ".",
        ]);
        run(&["commit", "-qm", "pointer fixtures"]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let endpoint = format!("http://{address}/lfs");
        run(&[
            "remote",
            "add",
            "origin",
            &format!("http://{address}/repo.git"),
        ]);
        run(&["config", "lfs.url", &endpoint]);
        let expected_oid = oid.clone();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut handled = 0;
            while handled < 2 && Instant::now() < deadline {
                let (mut stream, _) = match listener.accept() {
                    Ok(s) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(e) => panic!("{e}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let header_end = loop {
                    let mut chunk = [0u8; 4096];
                    let n = stream.read(&mut chunk).unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&chunk[..n]);
                    assert!(request.len() < 65536);
                    if let Some(end) = request.windows(4).position(|s| s == b"\r\n\r\n") {
                        break end + 4;
                    }
                };
                let header = String::from_utf8_lossy(&request[..header_end]).to_string();
                let length = header
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|n| n.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                while request.len() < header_end + length {
                    let mut chunk = [0u8; 4096];
                    let n = stream.read(&mut chunk).unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&chunk[..n]);
                }
                let (body, kind) = if header.starts_with("POST ") {
                    let value: Value =
                        serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
                    assert_eq!(value["objects"].as_array().unwrap().len(), 1);
                    assert_eq!(value["objects"][0]["oid"], expected_oid);
                    (serde_json::to_vec(&serde_json::json!({"objects":[{"oid":expected_oid,"size":content.len(),"actions":{"download":{"href":format!("http://{address}/object")}}}]})).unwrap(),"application/vnd.git-lfs+json")
                } else {
                    assert!(header.starts_with("GET /object "));
                    (content.as_bytes().to_vec(), "application/octet-stream")
                };
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
                stream.write_all(&body).unwrap();
                handled += 1;
            }
            assert_eq!(handled, 2);
        });
        let plan = git
            .prepare_asset(Action::Download("data[1].bin".into()))
            .unwrap();
        git.apply_asset(&plan).unwrap();
        server.join().unwrap();
        let plan = git
            .prepare_asset(Action::CheckoutLfs("data[1].bin".into()))
            .unwrap();
        git.apply_asset(&plan).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("data[1].bin")).unwrap(),
            content
        );
        fs::write(root.join("data[1].bin"), "local modified file").unwrap();
        assert!(
            git.prepare_asset(Action::CheckoutLfs("data[1].bin".into()))
                .err()
                .unwrap()
                .to_string()
                .contains("locally modified contents")
        );
        assert_eq!(
            fs::read_to_string(root.join("data[1].bin")).unwrap(),
            "local modified file"
        );
        assert!(
            fs::read_to_string(root.join("data1.bin"))
                .unwrap()
                .starts_with("version https://git-lfs")
        );
        fs::remove_dir_all(root).unwrap();
    }
}
