//! Whole-file conflict choices retain binary bytes and an original-file backup.
use super::*;
use base64::Engine;
use std::fs;
#[derive(Clone)]
pub(crate) struct Plan {
    pub path: String,
    pub destination: String,
    pub description: String,
    choice: u8,
    index: String,
    head: String,
    before: Option<Vec<u8>>,
    before_mode: u32,
    result: Option<Vec<u8>>,
    mode: u32,
}
fn invalid(s: impl Into<String>) -> GitError {
    GitError::InvalidInput(s.into())
}
fn bytes(path: &Path) -> GitResult<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(m) if !m.is_file() => Err(invalid(
            "Whole-file resolution requires regular files or deletions",
        )),
        Ok(_) => crate::testing::read_bounded_file(path, 8 * 1024 * 1024)
            .map(Some)
            .map_err(GitError::Io),
    }
}
struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
impl GitService {
    fn conflict_index(&self) -> GitResult<String> {
        Ok(self
            .run(&["ls-files", "--stage", "-z"], "snapshot conflict index")?
            .stdout)
    }
    fn conflict_blob(&self, id: &str) -> GitResult<Vec<u8>> {
        if !is_commit_id(id) {
            return Err(invalid("Invalid conflict blob"));
        }
        let size = self
            .run(&["cat-file", "-s", id], "size conflict blob")?
            .stdout
            .trim()
            .parse::<usize>()
            .map_err(|_| invalid("Invalid blob size"))?;
        if size > 8 * 1024 * 1024 {
            return Err(invalid("Conflict blob exceeds 8 MiB"));
        }
        let path = std::env::temp_dir().join(
            crate::thread_store::random_id("glass-conflict-blob")
                .map_err(|e| invalid(e.to_string()))?,
        );
        let temp = Temporary(path);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let output = options.open(&temp.0)?;
        let mut child = git_command(self.root())
            .args(["cat-file", "blob", id])
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + self.timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(invalid("Could not read conflict blob"));
                }
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GitError::Timeout("read conflict blob".into()));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let result = bytes(&temp.0)?.ok_or_else(|| invalid("Conflict blob disappeared"))?;
        if result.len() != size {
            return Err(invalid("Conflict blob size changed"));
        }
        Ok(result)
    }
    pub(crate) fn prepare_whole_conflict(
        &self,
        path: &str,
        choice: u8,
        destination: &str,
    ) -> GitResult<Plan> {
        if !matches!(choice, 0 | 2 | 3) {
            return Err(invalid("Choose ours, theirs or deletion"));
        }
        let absolute = self.asset_path(path, false)?;
        let destination = if destination.is_empty() {
            path
        } else {
            destination
        };
        let target = self.asset_path(destination, false)?;
        if destination != path && bytes(&target)?.is_some() {
            return Err(invalid(
                "Rename destination already exists; choose an unused path",
            ));
        }
        let index = self.conflict_index()?;
        let entries: Vec<_> = index
            .split_terminator('\0')
            .filter_map(|e| e.split_once('\t'))
            .filter(|(_, p)| *p == path)
            .collect();
        if !entries.iter().any(|(m, _)| !m.ends_with(" 0")) {
            return Err(invalid("Selected path is no longer conflicted"));
        }
        let entry = entries.iter().find(|(m, _)| {
            m.split_whitespace()
                .nth(2)
                .and_then(|n| n.parse::<u8>().ok())
                == Some(choice)
        });
        let (result, mode) = if choice == 0 {
            (None, 0o644)
        } else if let Some((metadata, _)) = entry {
            let fields: Vec<_> = metadata.split_whitespace().collect();
            let mode = match fields[0] {
                "100644" => 0o644,
                "100755" => 0o755,
                _ => {
                    return Err(invalid(
                        "Choose a regular-file conflict side; symbolic links and gitlinks need their own resolver",
                    ));
                }
            };
            (Some(self.conflict_blob(fields[1])?), mode)
        } else {
            (None, 0o644)
        };
        let before = bytes(&absolute)?;
        #[cfg(unix)]
        let before_mode = {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(&absolute)
                .map(|m| m.permissions().mode() & 0o7777)
                .unwrap_or(0o644)
        };
        #[cfg(not(unix))]
        let before_mode = 0o644;

        let description = match &result {
            Some(data) => format!(
                "Replace and stage the whole file: {path} → {destination}\n{} · {} bytes · original worktree bytes will be retained in a private backup",
                if choice == 2 {
                    "Ours (stage 2)"
                } else {
                    "Theirs (stage 3)"
                },
                data.len()
            ),
            None => format!(
                "Resolve and stage deletion of {path}\nThe selected side has no file. Original worktree bytes will be retained in a private backup."
            ),
        };
        Ok(Plan {
            path: path.into(),
            destination: destination.into(),
            description,
            choice,
            index,
            head: self.head_id()?,
            before,
            before_mode,
            result,
            mode,
        })
    }
    pub(crate) fn apply_whole_conflict(&self, plan: &Plan) -> GitResult<String> {
        let current = self.prepare_whole_conflict(&plan.path, plan.choice, &plan.destination)?;
        if current.index != plan.index
            || current.head != plan.head
            || current.before != plan.before
            || current.before_mode != plan.before_mode
            || current.result != plan.result
        {
            return Err(invalid(
                "Conflict index, source or working file changed; review again",
            ));
        }
        let git_dir = self
            .run(
                &["rev-parse", "--absolute-git-dir"],
                "find conflict backup directory",
            )?
            .stdout;
        let directory = Path::new(git_dir.trim()).join("glass-conflict-backups");
        fs::create_dir_all(&directory)?;
        let backup = directory.join(format!(
            "{}.json",
            crate::thread_store::random_id("resolution").map_err(|e| invalid(e.to_string()))?
        ));
        let body=serde_json::to_vec(&serde_json::json!({"version":1,"path":plan.path,"destination":plan.destination,"index":plan.index,"mode":plan.before_mode,"original":plan.before.as_ref().map(|b|base64::engine::general_purpose::STANDARD.encode(b))})).map_err(|e|invalid(e.to_string()))?;
        crate::thread_store::write_private_document(&backup, &directory, &body)
            .map_err(|e| invalid(e.to_string()))?;
        let source = self.asset_path(&plan.path, false)?;
        let target = self.asset_path(&plan.destination, false)?;
        let install = |path: &Path, data: &[u8], mode: u32| -> GitResult<()> {
            fs::create_dir_all(
                path.parent()
                    .ok_or_else(|| invalid("Missing file parent"))?,
            )?;
            crate::thread_store::write_private_document(path, path.parent().unwrap(), data)
                .map_err(|e| invalid(e.to_string()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
            }
            #[cfg(not(unix))]
            let _ = mode;
            Ok(())
        };
        if let Some(data) = &plan.result {
            install(&target, data, plan.mode)?;
        }
        if (plan.result.is_none() || plan.destination != plan.path) && source.exists() {
            fs::remove_file(&source)?;
        }
        let paths = [
            format!(":(literal){}", plan.path),
            format!(":(literal){}", plan.destination),
        ];
        let result = self.run(
            &["add", "--all", "--", &paths[0], &paths[1]],
            "stage whole-file resolution",
        );
        if let Err(e) = result {
            // Git publishes its index atomically. Restore only files still matching our write.
            if plan.destination == plan.path && bytes(&source)? == plan.result {
                if let Some(data) = &plan.before {
                    install(&source, data, plan.before_mode)?;
                } else if source.exists() {
                    fs::remove_file(&source)?;
                }
            } else if plan.destination != plan.path
                && bytes(&target)? == plan.result
                && bytes(&source)?.is_none()
            {
                if let Some(data) = &plan.before {
                    install(&source, data, plan.before_mode)?;
                }
                if target.exists() {
                    fs::remove_file(&target)?;
                }
            }
            return Err(invalid(format!(
                "Resolution could not be staged: {e}. Original retained at {}",
                backup.display()
            )));
        }
        Ok(format!(
            "Whole-file resolution staged · original backup {}",
            backup.display()
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binary_and_deleted_conflict_choices_preserve_bytes_and_reject_stale_work() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("whole-conflict").unwrap());
        fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            let result = Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8_lossy(&result.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        fs::write(root.join("a.bin"), b"base\0").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        git(&["branch", "other"]);
        let base_branch = git(&["branch", "--show-current"]);
        fs::write(root.join("a.bin"), b"ours\0\xff").unwrap();
        git(&["commit", "-qam", "ours"]);
        git(&["checkout", "-q", "other"]);
        fs::write(root.join("a.bin"), b"theirs\0\xfe").unwrap();
        git(&["commit", "-qam", "theirs"]);
        assert!(
            !Command::new("git")
                .current_dir(&root)
                .args(["merge", "--no-edit", base_branch.as_str()])
                .status()
                .unwrap()
                .success()
        );
        let service = GitService::open(&root).unwrap();
        let plan = service
            .prepare_whole_conflict("a.bin", 3, "renamed.bin")
            .unwrap();
        fs::write(root.join("a.bin"), b"new edits").unwrap();
        assert!(service.apply_whole_conflict(&plan).is_err());
        assert_eq!(fs::read(root.join("a.bin")).unwrap(), b"new edits");
        let plan = service
            .prepare_whole_conflict("a.bin", 3, "renamed.bin")
            .unwrap();
        service.apply_whole_conflict(&plan).unwrap();
        assert_eq!(fs::read(root.join("renamed.bin")).unwrap(), b"ours\0\xff");
        assert!(!root.join("a.bin").exists());
        assert!(service.conflicts().unwrap().is_empty());
        git(&["merge", "--abort"]);
        git(&["rm", "a.bin"]);
        git(&["commit", "-qm", "delete"]);
        git(&["checkout", "-q", &base_branch]);
        fs::write(root.join("a.bin"), b"modified ours").unwrap();
        git(&["commit", "-qam", "modify"]);
        assert!(
            !Command::new("git")
                .current_dir(&root)
                .args(["merge", "--no-edit", "other"])
                .status()
                .unwrap()
                .success()
        );
        let plan = service.prepare_whole_conflict("a.bin", 3, "").unwrap();
        service.apply_whole_conflict(&plan).unwrap();
        assert!(!root.join("a.bin").exists());
        assert!(service.conflicts().unwrap().is_empty());
        drop(service);
        fs::remove_dir_all(root).unwrap();
    }
}
