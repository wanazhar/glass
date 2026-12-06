//! Repository-local signing configuration, reviewed release tags and verification.
use super::*;
use std::fs;
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Config {
    pub format: String,
    pub key: String,
    pub allowed: String,
    pub commits: bool,
    pub tags: bool,
}
#[derive(Clone)]
pub(crate) enum Action {
    Configure(Config),
    Tag {
        name: String,
        target: String,
        message: String,
        signed: bool,
    },
}
#[derive(Clone)]
pub(crate) struct Plan {
    pub action: Action,
    pub description: String,
    stamp: String,
}
pub(crate) struct Verification {
    pub id: String,
    pub label: String,
    pub detail: String,
}
struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}
fn invalid(s: impl Into<String>) -> GitError {
    GitError::InvalidInput(s.into())
}
impl GitService {
    fn signing_config_path(&self) -> GitResult<PathBuf> {
        let value = self
            .run(
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "config",
                ],
                "locate repository signing configuration",
            )?
            .stdout;
        let path = PathBuf::from(value.trim_end_matches(['\r', '\n']));
        if fs::symlink_metadata(&path)?.file_type().is_symlink() {
            return Err(invalid(
                "Signing configuration must be a regular repository config file",
            ));
        }
        Ok(path)
    }
    fn signing_stamp(&self) -> GitResult<String> {
        let config = self
            .run(
                &["config", "--local", "--null", "--list"],
                "read signing configuration",
            )?
            .stdout;
        let refs = self
            .run(
                &[
                    "for-each-ref",
                    "--format=%(refname):%(objectname)",
                    "refs/tags/",
                ],
                "read release tags",
            )?
            .stdout;
        Ok(diff_fingerprint(&format!("{config}\n{refs}")))
    }
    pub(crate) fn signing_config(&self) -> GitResult<Config> {
        let raw = self
            .run(
                &["config", "--local", "--null", "--list"],
                "inspect signing settings",
            )?
            .stdout;
        let get = |name: &str| -> GitResult<Option<String>> {
            let rows: Vec<_> = raw
                .split_terminator('\0')
                .map(|s| s.split_once('\n').unwrap_or((s, "")))
                .filter(|(key, _)| key.eq_ignore_ascii_case(name))
                .collect();
            if rows.len() > 1 {
                return Err(invalid(format!("Ambiguous signing setting {name}")));
            }
            Ok(rows.first().map(|(_, s)| s.to_string()))
        };
        let boolean = |name: &str| -> GitResult<bool> {
            let value = get(name)?.map(|s| s.to_ascii_lowercase());
            match value.as_deref() {
                None | Some("false" | "no" | "off" | "0") => Ok(false),
                Some("true" | "yes" | "on" | "1" | "") => Ok(true),
                _ => Err(invalid(format!("Invalid boolean {name}"))),
            }
        };
        Ok(Config {
            format: get("gpg.format")?.unwrap_or("openpgp".into()),
            key: get("user.signingkey")?.unwrap_or_default(),
            allowed: get("gpg.ssh.allowedsignersfile")?.unwrap_or_default(),
            commits: boolean("commit.gpgsign")?,
            tags: boolean("tag.gpgsign")?,
        })
    }
    pub(crate) fn prepare_signing(&self, mut action: Action) -> GitResult<Plan> {
        self.require_idle(false)?;
        let description = match &mut action {
            Action::Configure(c) => {
                if !matches!(c.format.as_str(), "ssh" | "openpgp")
                    || [&c.key, &c.allowed]
                        .iter()
                        .any(|s| s.len() > 4096 || s.chars().any(char::is_control))
                {
                    return Err(invalid(
                        "Choose ssh/openpgp and bounded key/signer file values",
                    ));
                }
                if (c.commits || c.tags) && c.key.trim().is_empty() {
                    return Err(invalid("Choose a signing key before enabling signing"));
                }
                format!(
                    "Update repository signing settings\nFormat: {}\nKey: {}\nSSH allowed signers file: {}\nSign commits: {}\nSign tags: {}",
                    c.format, c.key, c.allowed, c.commits, c.tags
                )
            }
            Action::Tag {
                name,
                target,
                message,
                signed,
            } => {
                validate_ref(name)?;
                self.run(
                    &["check-ref-format", &format!("refs/tags/{name}")],
                    "validate release tag",
                )?;
                if message.trim().is_empty() || message.len() > 65536 || message.contains('\0') {
                    return Err(invalid(
                        "An annotated tag requires a message of 1–65536 bytes",
                    ));
                }
                let tags = self
                    .run(
                        &["tag", "--list", "--format=%(refname:strip=2)"],
                        "check existing release tags",
                    )?
                    .stdout;
                if tags.lines().any(|n| n == name) {
                    return Err(invalid("Tag already exists; choose a new name"));
                }
                validate_ref(target)?;
                *target = self
                    .run(
                        &["rev-parse", "--verify", &format!("{target}^{{commit}}")],
                        "resolve release tag target",
                    )?
                    .stdout
                    .trim()
                    .to_owned();
                if !is_commit_id(target) {
                    return Err(invalid("Release target must resolve to a commit"));
                }
                if *signed && self.signing_config()?.key.trim().is_empty() {
                    return Err(invalid(
                        "Configure a repository signing key before creating a signed tag",
                    ));
                }
                format!(
                    "Create {} tag {name}\nExact commit: {target}\n{message}",
                    if *signed {
                        "signed"
                    } else {
                        "annotated unsigned"
                    }
                )
            }
        };
        Ok(Plan {
            stamp: self.signing_stamp()?,
            action,
            description,
        })
    }
    pub(crate) fn apply_signing(&self, plan: &Plan) -> GitResult<String> {
        if self.signing_stamp()? != plan.stamp {
            return Err(invalid(
                "Signing configuration or tags changed; review again",
            ));
        }
        let _ = self.prepare_signing(plan.action.clone())?;
        match &plan.action {
            Action::Configure(c) => {
                let path = self.signing_config_path()?;
                let original = crate::testing::read_bounded_file(&path, 512 * 1024)?;
                let parent = path
                    .parent()
                    .ok_or_else(|| invalid("Missing Git config directory"))?;
                let id = crate::thread_store::random_id("signing")
                    .map_err(|e| invalid(e.to_string()))?;
                let temp = Temporary(parent.join(format!("config.{id}")));
                crate::thread_store::write_private_document(&temp.0, parent, &original)
                    .map_err(|e| invalid(e.to_string()))?;
                for (key, value) in [
                    ("gpg.format", c.format.clone()),
                    ("user.signingkey", c.key.clone()),
                    ("gpg.ssh.allowedSignersFile", c.allowed.clone()),
                    ("commit.gpgsign", c.commits.to_string()),
                    ("tag.gpgsign", c.tags.to_string()),
                ] {
                    self.run(
                        &[
                            "config",
                            "--file",
                            &temp.0.to_string_lossy(),
                            "--replace-all",
                            key,
                            &value,
                        ],
                        "prepare repository signer settings",
                    )?;
                }
                let proposed = crate::testing::read_bounded_file(&temp.0, 512 * 1024)?;
                let backup_dir = parent.join("glass-signing-history");
                fs::create_dir_all(&backup_dir)?;
                crate::thread_store::write_private_document(
                    &backup_dir.join(format!("{id}.config")),
                    &backup_dir,
                    &original,
                )
                .map_err(|e| invalid(e.to_string()))?;
                let lock_path = path.with_extension("lock");
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut file = options.open(&lock_path)?;
                let mut lock = Temporary(lock_path);
                if crate::testing::read_bounded_file(&path, 512 * 1024)? != original {
                    return Err(invalid("Repository config changed before publication"));
                }
                file.write_all(&proposed)?;
                file.sync_all()?;
                drop(file);
                fs::rename(&lock.0, &path)?;
                lock.0.clear();
                Ok(
                    "Signing settings saved · previous config retained in Git signing history"
                        .into(),
                )
            }
            Action::Tag {
                name,
                target,
                message,
                signed,
            } => {
                let mut command = git_command(self.root());
                command.args(git_safety_overrides("tag"));
                if !*signed {
                    command.args(["-c", "tag.gpgSign=false"]);
                }
                run_git_command(
                    command,
                    &[
                        "tag",
                        if *signed { "-s" } else { "-a" },
                        "-m",
                        message,
                        name,
                        target,
                    ],
                    self.timeout,
                    "create reviewed release tag",
                )?;
                Ok(format!(
                    "Created {} tag {name}",
                    if *signed { "signed" } else { "annotated" }
                ))
            }
        }
    }
    pub(crate) fn verify_signature(&self, target: &str) -> GitResult<Verification> {
        validate_ref(target)?;
        let id = self
            .run(
                &["rev-parse", "--verify", target],
                "resolve signature target",
            )?
            .stdout
            .trim()
            .to_owned();
        if !is_commit_id(&id) {
            return Err(invalid("Choose a commit or annotated tag"));
        }
        let kind = self
            .run(&["cat-file", "-t", &id], "inspect signed object type")?
            .stdout
            .trim()
            .to_owned();
        if !matches!(kind.as_str(), "commit" | "tag") {
            return Err(invalid(
                "Signatures can be inspected on commits and annotated tags",
            ));
        }
        let contents = self
            .run(&["cat-file", "-p", &id], "inspect signature metadata")?
            .stdout;
        let signed = if kind == "commit" {
            contents
                .lines()
                .take_while(|l| !l.is_empty())
                .any(|l| l.starts_with("gpgsig "))
        } else {
            contents.contains("-----BEGIN PGP SIGNATURE-----")
                || contents.contains("-----BEGIN SSH SIGNATURE-----")
        };
        if !signed {
            return Ok(Verification {
                id,
                label: "Unsigned".into(),
                detail: "This object has no signature".into(),
            });
        }
        let result = self.run(
            &[
                if kind == "tag" {
                    "verify-tag"
                } else {
                    "verify-commit"
                },
                "--raw",
                &id,
            ],
            "verify Git signature",
        );
        match result {
            Ok(r) => Ok(Verification {
                id,
                label: "Verified signature".into(),
                detail: format!("{}{}", r.stdout, r.stderr),
            }),
            Err(e) => {
                let detail = e.to_string();
                let lower = detail.to_lowercase();
                let label = if lower.contains("badsig")
                    || lower.contains("bad signature")
                    || lower.contains("incorrect signature")
                {
                    "Invalid signature"
                } else {
                    "Unverified signature"
                };
                Ok(Verification {
                    id,
                    label: label.into(),
                    detail,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ssh_signing_verifies_commits_and_release_tags_and_preserves_foreign_config_locks() {
        if Command::new("ssh-keygen").arg("-V").output().is_err() {
            return;
        }
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("git-signing").unwrap());
        fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            let r = Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
            String::from_utf8_lossy(&r.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "signer@example.test"]);
        git(&["config", "user.name", "Signer"]);
        fs::write(root.join("a"), "base").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-qm", "base"]);
        let key = root.join(".test-signing-key");
        assert!(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&key)
                .status()
                .unwrap()
                .success()
        );
        let allowed = root.join(".test-allowed");
        fs::write(
            &allowed,
            format!(
                "signer@example.test {}",
                fs::read_to_string(key.with_extension("pub")).unwrap()
            ),
        )
        .unwrap();
        let service = GitService::open(&root).unwrap();
        assert_eq!(service.verify_signature("HEAD").unwrap().label, "Unsigned");
        let plan = service
            .prepare_signing(Action::Configure(Config {
                format: "ssh".into(),
                key: key.to_string_lossy().into(),
                allowed: allowed.to_string_lossy().into(),
                commits: true,
                tags: true,
            }))
            .unwrap();
        fs::write(root.join(".git/config.lock"), "foreign owner").unwrap();
        assert!(service.apply_signing(&plan).is_err());
        assert_eq!(
            fs::read_to_string(root.join(".git/config.lock")).unwrap(),
            "foreign owner"
        );
        fs::remove_file(root.join(".git/config.lock")).unwrap();
        service.apply_signing(&plan).unwrap();
        fs::write(root.join("a"), "signed").unwrap();
        git(&["add", "a"]);
        service.commit("feat: signed fixture").unwrap();
        assert_eq!(
            service.verify_signature("HEAD").unwrap().label,
            "Verified signature"
        );
        let tag = service
            .prepare_signing(Action::Tag {
                name: "v-signed".into(),
                target: "HEAD".into(),
                message: "signed release".into(),
                signed: true,
            })
            .unwrap();
        service.apply_signing(&tag).unwrap();
        assert_eq!(
            service
                .verify_signature("refs/tags/v-signed")
                .unwrap()
                .label,
            "Verified signature"
        );
        let tag = service
            .prepare_signing(Action::Tag {
                name: "v-annotated".into(),
                target: "HEAD".into(),
                message: "unsigned release".into(),
                signed: false,
            })
            .unwrap();
        service.apply_signing(&tag).unwrap();
        assert_eq!(
            service
                .verify_signature("refs/tags/v-annotated")
                .unwrap()
                .label,
            "Unsigned"
        );
        let stale = service
            .prepare_signing(Action::Tag {
                name: "v-stale".into(),
                target: "HEAD".into(),
                message: "stale".into(),
                signed: false,
            })
            .unwrap();
        git(&["config", "commit.gpgsign", "false"]);
        assert!(service.apply_signing(&stale).is_err());
        drop(service);
        fs::remove_dir_all(root).unwrap();
    }
}
