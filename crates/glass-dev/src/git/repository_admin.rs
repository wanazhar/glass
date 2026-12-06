//! Local repository administration with pinned previews and explicit targets.
use super::{GitError, GitResult, GitService, diff_fingerprint};
#[derive(Clone, Debug)]
pub(crate) enum Action {
    CreateBranch { name: String, target: String },
    RenameBranch { from: String, to: String },
    DeleteBranch(String),
    CreateTag { name: String, target: String },
    DeleteTag(String),
    AddRemote { name: String, url: String },
    SetRemote { name: String, url: String },
    RemoveRemote(String),
    BisectStart { bad: String, good: String },
    BisectMark(&'static str),
    BisectReset,
}
#[derive(Clone)]
pub(crate) struct RepositoryBranch {
    pub name: String,
    pub id: String,
    pub current: bool,
    pub worktree: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub branches: Vec<RepositoryBranch>,
    pub tags: Vec<(String, String)>,
    pub remotes: Vec<String>,
    pub bisect: String,
    pub stamp: String,
}
#[derive(Clone)]
pub(crate) struct Plan {
    pub action: Action,
    pub description: String,
    stamp: String,
}
impl GitService {
    fn admin_stamp(&self) -> GitResult<String> {
        let refs = self
            .run(
                &[
                    "for-each-ref",
                    "--format=%(refname)%09%(objectname)",
                    "refs/heads/",
                    "refs/tags/",
                    "refs/remotes/",
                    "refs/bisect/",
                ],
                "snapshot repository refs",
            )?
            .stdout;
        let configuration = self
            .run(
                &["config", "--null", "--local", "--list"],
                "snapshot repository configuration",
            )?
            .stdout;
        let log = self.bisect_log()?;
        Ok(diff_fingerprint(&format!(
            "{}:{:?}\n{refs}\n{configuration}\n{log}",
            self.head_id()?,
            self.status()?.branch
        )))
    }
    fn bisect_log(&self) -> GitResult<String> {
        let dir = self
            .run(&["rev-parse", "--absolute-git-dir"], "find Git directory")?
            .stdout;
        let path = std::path::Path::new(dir.trim()).join("BISECT_LOG");
        if path.exists() {
            Ok(self.run(&["bisect", "log"], "read bisect progress")?.stdout)
        } else {
            Ok(String::new())
        }
    }
    pub(crate) fn admin_snapshot(&self) -> GitResult<Snapshot> {
        fn refs(text: &str) -> Vec<(String, String)> {
            text.lines()
                .take(256)
                .filter_map(|l| l.split_once('\t').map(|(a, b)| (a.into(), b.into())))
                .collect()
        }
        let stamp = self.admin_stamp()?;
        let branches = self
            .run(
                &[
                    "for-each-ref",
                    "--format=%(refname:strip=2)%09%(objectname)%09%(HEAD)%09%(worktreepath)",
                    "refs/heads/",
                ],
                "list local branches",
            )?
            .stdout
            .lines()
            .take(256)
            .filter_map(|line| {
                let fields: Vec<_> = line.split('\t').collect();
                let (name, id, head, worktree) = (
                    fields.first()?,
                    fields.get(1)?,
                    fields.get(2)?,
                    fields.get(3)?,
                );
                Some(RepositoryBranch {
                    name: (*name).into(),
                    id: (*id).into(),
                    current: *head == "*",
                    worktree: (!worktree.is_empty()).then(|| (*worktree).into()),
                })
            })
            .collect();
        let tags = refs(
            &self
                .run(
                    &[
                        "for-each-ref",
                        "--format=%(refname:strip=2)%09%(objectname)",
                        "refs/tags/",
                    ],
                    "list tags",
                )?
                .stdout,
        );
        let remotes = self
            .run(&["remote"], "list remotes")?
            .stdout
            .lines()
            .take(64)
            .map(str::to_owned)
            .collect();
        if self.admin_stamp()? != stamp {
            return Err(GitError::InvalidInput(
                "Repository changed while loading. Refresh.".into(),
            ));
        }
        Ok(Snapshot {
            branches,
            tags,
            remotes,
            bisect: self.bisect_log()?,
            stamp,
        })
    }
    fn admin_commit(&self, value: &str) -> GitResult<String> {
        super::validate_ref(value)?;
        let spec = format!("{value}^{{commit}}");
        let id = self
            .run(
                &["rev-parse", "--verify", &spec],
                "resolve repository target",
            )?
            .stdout
            .trim()
            .to_owned();
        if !super::is_commit_id(&id) {
            return Err(GitError::InvalidInput("Target is not a commit".into()));
        }
        Ok(id)
    }
    pub(crate) fn prepare_admin(&self, action: Action) -> GitResult<Plan> {
        self.require_idle(false)?;
        let snapshot = self.admin_snapshot()?;
        if !snapshot.bisect.is_empty()
            && matches!(
                &action,
                Action::RenameBranch { .. } | Action::DeleteBranch(_) | Action::CreateBranch { .. }
            )
        {
            return Err(GitError::InvalidInput(
                "Finish bisect before changing branches".into(),
            ));
        }
        let error = |s: &str| GitError::InvalidInput(s.into());
        let branch = |name: &str| snapshot.branches.iter().any(|branch| branch.name == name);
        let tag = |name: &str| snapshot.tags.iter().any(|(n, _)| n == name);
        let remote = |name: &str| snapshot.remotes.iter().any(|n| n == name);
        let valid_name = |name: &str| -> GitResult<()> {
            super::validate_ref(name)?;
            self.run(
                &["check-ref-format", &format!("refs/heads/{name}")],
                "validate repository name",
            )?;
            Ok(())
        };
        let valid_url = |url: &str| -> GitResult<()> {
            if url.is_empty()
                || url.len() > 4096
                || url.starts_with('-')
                || url.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(error("Remote URL must be one bounded URL or path"));
            }
            Ok(())
        };
        let action = match action {
            Action::CreateBranch { name, target } => {
                valid_name(&name)?;
                if branch(&name) {
                    return Err(error("Branch already exists"));
                }
                Action::CreateBranch {
                    name,
                    target: self.admin_commit(&target)?,
                }
            }
            Action::CreateTag { name, target } => {
                valid_name(&name)?;
                if tag(&name) {
                    return Err(error("Tag already exists"));
                }
                Action::CreateTag {
                    name,
                    target: self.admin_commit(&target)?,
                }
            }
            Action::BisectStart { bad, good } => {
                if !snapshot.bisect.is_empty() {
                    return Err(error("Finish or reset the active bisect first"));
                }
                self.require_idle(true)?;
                Action::BisectStart {
                    bad: self.admin_commit(&bad)?,
                    good: self.admin_commit(&good)?,
                }
            }
            Action::RenameBranch { from, to } => {
                valid_name(&from)?;
                valid_name(&to)?;
                if !branch(&from) || branch(&to) {
                    return Err(error("Choose an existing branch and an unused destination"));
                }
                Action::RenameBranch { from, to }
            }
            Action::DeleteBranch(name) => {
                if !branch(&name) {
                    return Err(error("Local branch not found"));
                }
                Action::DeleteBranch(name)
            }
            Action::DeleteTag(name) => {
                if !tag(&name) {
                    return Err(error("Local tag not found"));
                }
                Action::DeleteTag(name)
            }
            Action::AddRemote { name, url } => {
                valid_name(&name)?;
                valid_url(&url)?;
                if remote(&name) {
                    return Err(error("Remote already exists"));
                }
                Action::AddRemote { name, url }
            }
            Action::SetRemote { name, url } => {
                valid_url(&url)?;
                if !remote(&name) {
                    return Err(error("Remote not found"));
                }
                Action::SetRemote { name, url }
            }
            Action::RemoveRemote(name) => {
                if !remote(&name) {
                    return Err(error("Remote not found"));
                }
                Action::RemoveRemote(name)
            }
            Action::BisectMark(mark) => {
                if !matches!(mark, "good" | "bad" | "skip") || snapshot.bisect.is_empty() {
                    return Err(error("No active bisect or invalid mark"));
                }
                self.require_idle(true)?;
                Action::BisectMark(mark)
            }
            Action::BisectReset => {
                if snapshot.bisect.is_empty() {
                    return Err(error("No active bisect"));
                }
                self.require_idle(true)?;
                Action::BisectReset
            }
        };
        let description = match &action {
            Action::CreateBranch { name, target } => {
                format!("Create local branch {name} at {target}")
            }
            Action::RenameBranch { from, to } => format!("Rename local branch {from} → {to}"),
            Action::DeleteBranch(n) => format!(
                "Delete merged local branch {n} · preserve its tip under refs/glass/deleted-branches · Git refuses unmerged or checked-out branches"
            ),
            Action::CreateTag { name, target } => {
                format!("Create local lightweight tag {name} at {target}")
            }
            Action::DeleteTag(n) => {
                format!(
                    "Delete local tag {n} · preserve its object under refs/glass/deleted-tags/{n}"
                )
            }
            Action::AddRemote { name, url } => format!("Add remote {name}: {}", display_url(url)),
            Action::SetRemote { name, url } => {
                format!(
                    "Change fetch URL for remote {name}: {} · push URL overrides remain unchanged",
                    display_url(url)
                )
            }
            Action::RemoveRemote(n) => format!(
                "Remove remote {n}, its tracking refs, and upstream configuration · local branches remain"
            ),
            Action::BisectStart { bad, good } => {
                format!("Start bisect: bad {bad} · good {good} · Git will check out a test commit")
            }
            Action::BisectMark(m) => format!(
                "Mark current HEAD {} as {m} and advance bisect",
                self.head_id()?
            ),
            Action::BisectReset => "Finish bisect and restore its original branch/HEAD".into(),
        };
        Ok(Plan {
            action,
            description,
            stamp: snapshot.stamp,
        })
    }
    pub(crate) fn apply_admin(&self, plan: &Plan) -> GitResult<String> {
        if self.admin_stamp()? != plan.stamp {
            return Err(GitError::InvalidInput(
                "Repository refs, HEAD or configuration changed. Review the action again.".into(),
            ));
        }
        self.require_idle(false)?;
        let stdout = match &plan.action {
            Action::CreateBranch { name, target } => {
                self.run(&["branch", "--", name, target], "create local branch")?
                    .stdout
            }
            Action::RenameBranch { from, to } => {
                self.run(&["branch", "-m", from, to], "rename branch")?
                    .stdout
            }
            Action::DeleteBranch(n) => {
                let id = self
                    .run(
                        &["rev-parse", "--verify", &format!("refs/heads/{n}")],
                        "read branch tip",
                    )?
                    .stdout;
                self.run(
                    &[
                        "update-ref",
                        &format!("refs/glass/deleted-branches/{n}/{}", id.trim()),
                        id.trim(),
                    ],
                    "preserve deleted branch",
                )?;
                self.run(&["branch", "-d", "--", n], "delete merged branch")?
                    .stdout
            }
            Action::CreateTag { name, target } => {
                self.run(&["tag", "--", name, target], "create local tag")?
                    .stdout
            }
            Action::DeleteTag(n) => {
                let target = format!("refs/tags/{n}");
                let id = self
                    .run(&["rev-parse", "--verify", &target], "read tag object")?
                    .stdout;
                self.run(
                    &[
                        "update-ref",
                        &format!("refs/glass/deleted-tags/{n}/{}", id.trim()),
                        id.trim(),
                    ],
                    "preserve deleted tag",
                )?;
                self.run(&["tag", "-d", "--", n], "delete local tag")?
                    .stdout
            }
            Action::AddRemote { name, url } => {
                self.run(&["remote", "add", "--", name, url], "add remote")?
                    .stdout
            }
            Action::SetRemote { name, url } => {
                self.run(&["remote", "set-url", "--", name, url], "change remote URL")?
                    .stdout
            }
            Action::RemoveRemote(n) => self.run(&["remote", "remove", n], "remove remote")?.stdout,
            Action::BisectStart { bad, good } => {
                self.require_idle(true)?;
                self.run(&["bisect", "start", bad, good, "--"], "start bisect")?
                    .stdout
            }
            Action::BisectMark(mark) => {
                self.require_idle(true)?;
                self.run(&["bisect", mark], "advance bisect")?.stdout
            }
            Action::BisectReset => {
                self.require_idle(true)?;
                self.run(&["bisect", "reset"], "reset bisect")?.stdout
            }
        };
        Ok(if stdout.trim().is_empty() {
            "Repository action completed".into()
        } else {
            stdout
        })
    }
}

/// Render a URL without user information, query credentials or fragments.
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
impl GitService {
    pub(crate) fn inspect_admin(&self, kind: &str, name: &str) -> GitResult<String> {
        let snapshot = self.admin_snapshot()?;
        if kind == "remote" {
            if !snapshot.remotes.iter().any(|n| n == name) {
                return Err(GitError::InvalidInput("Remote disappeared".into()));
            }
            let fetch = self
                .run(&["remote", "get-url", "--all", name], "read fetch URLs")?
                .stdout;
            let push = self
                .run(
                    &["remote", "get-url", "--push", "--all", name],
                    "read push URLs",
                )?
                .stdout;
            return Ok(format!(
                "Remote {name}\nFetch: {}\nPush: {}",
                fetch
                    .lines()
                    .map(display_url)
                    .collect::<Vec<_>>()
                    .join("\n"),
                push.lines().map(display_url).collect::<Vec<_>>().join("\n")
            ));
        }
        let prefix = match kind {
            "branch" => "heads",
            "tag" => "tags",
            _ => {
                return Err(GitError::InvalidInput(
                    "Choose a branch, tag or remote".into(),
                ));
            }
        };
        let id = self.admin_commit(&format!("refs/{prefix}/{name}"))?;
        Ok(self
            .run(
                &[
                    "show",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--format=fuller",
                    "--stat",
                    "--patch",
                    &id,
                    "--",
                ],
                "inspect repository ref",
            )?
            .stdout)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repository_admin_pins_changes_and_manages_refs_remotes_and_bisect() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("admin").unwrap());
        std::fs::create_dir(&root).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.invalid"],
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
        let mut ids = Vec::new();
        for i in 0..4 {
            std::fs::write(root.join("a"), i.to_string()).unwrap();
            git.stage(&["a".into()]).unwrap();
            ids.push(git.commit(&format!("commit {i}")).unwrap().id);
        }
        let apply = |action| {
            let plan = git.prepare_admin(action).unwrap();
            git.apply_admin(&plan).unwrap()
        };
        apply(Action::CreateBranch {
            name: "topic".into(),
            target: ids[0].clone(),
        });
        apply(Action::RenameBranch {
            from: "topic".into(),
            to: "renamed".into(),
        });
        assert!(
            git.inspect_admin("branch", "renamed")
                .unwrap()
                .contains("commit 0")
        );
        apply(Action::DeleteBranch("renamed".into()));
        apply(Action::CreateTag {
            name: "v-test".into(),
            target: ids[1].clone(),
        });
        assert!(
            git.inspect_admin("tag", "v-test")
                .unwrap()
                .contains("commit 1")
        );
        apply(Action::DeleteTag("v-test".into()));
        assert_eq!(
            git.commit_info(&format!("refs/glass/deleted-tags/v-test/{}", ids[1]))
                .unwrap()
                .id,
            ids[1]
        );
        let stale = git
            .prepare_admin(Action::CreateTag {
                name: "stale".into(),
                target: "HEAD".into(),
            })
            .unwrap();
        apply(Action::AddRemote {
            name: "test".into(),
            url: "https://user:secret@example.invalid/repo?token=secret".into(),
        });
        assert!(
            !git.inspect_admin("remote", "test")
                .unwrap()
                .contains("secret")
        );
        assert!(git.apply_admin(&stale).is_err());
        apply(Action::SetRemote {
            name: "test".into(),
            url: "/tmp/local-repo".into(),
        });
        apply(Action::RemoveRemote("test".into()));
        let branch = git.status().unwrap().branch;
        apply(Action::BisectStart {
            bad: ids[3].clone(),
            good: ids[0].clone(),
        });
        assert!(!git.admin_snapshot().unwrap().bisect.is_empty());
        assert!(
            git.prepare_admin(Action::RenameBranch {
                from: branch.clone().unwrap(),
                to: "oops".into()
            })
            .is_err()
        );
        std::fs::write(root.join("a"), "dirty").unwrap();
        assert!(git.prepare_admin(Action::BisectMark("good")).is_err());
        git.run(&["restore", "a"], "restore fixture").unwrap();
        apply(Action::BisectMark("good"));
        apply(Action::BisectReset);
        assert_eq!(git.head_id().unwrap(), ids[3]);
        assert_eq!(git.status().unwrap().branch, branch);
        std::fs::remove_dir_all(root).unwrap();
    }
}
