//! Remote tracking snapshots and explicitly targeted synchronization.
use super::{GitError, GitResult, GitService, diff_fingerprint};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub remote: String,
    pub branch: String,
    pub tip: Option<String>,
    pub incoming: u64,
    pub outgoing: u64,
}
#[derive(Clone)]
pub(crate) struct Snapshot {
    pub head: String,
    pub branch: String,
    pub upstream: Option<String>,
    pub targets: Vec<Target>,
    pub truncated: bool,
    configuration: String,
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Operation {
    Fetch,
    Pull,
    Push,
    Publish,
}
impl Operation {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fetch => "Fetch remote",
            Self::Pull => "Pull fetched tip (fast-forward only)",
            Self::Push => "Push current branch",
            Self::Publish => "Publish and set upstream",
        }
    }
}
impl GitService {
    fn sync_configuration(&self) -> GitResult<String> {
        // Keep URLs and credentials out of view state and terminal output.
        Ok(diff_fingerprint(
            &self
                .run(
                    &["config", "--null", "--local", "--list"],
                    "read remote configuration",
                )?
                .stdout,
        ))
    }
    pub(crate) fn sync_snapshot(&self) -> GitResult<Snapshot> {
        let status = self.status()?;
        let branch = status.branch.ok_or_else(|| {
            GitError::InvalidInput("Switch to a named branch before synchronizing".into())
        })?;
        let head = self.head_id()?;
        let remotes = self.run(&["remote"], "list remotes")?.stdout;
        let refs = self
            .run(
                &[
                    "for-each-ref",
                    "--format=%(refname:strip=2)%09%(objectname)%09%(symref)",
                    "refs/remotes/",
                ],
                "list remote branches",
            )?
            .stdout;
        let mut targets = Vec::new();
        let mut truncated = false;
        for remote in remotes.lines().take(32) {
            super::validate_ref(remote)?;
            let prefix = format!("{remote}/");
            let mut has_current = false;
            for line in refs.lines() {
                let fields: Vec<_> = line.split('\t').collect();
                if fields.len() != 3 || !fields[2].is_empty() {
                    continue;
                }
                let Some(name) = fields[0].strip_prefix(&prefix) else {
                    continue;
                };
                if targets.len() >= 128 {
                    truncated = true;
                    break;
                }
                if !super::is_commit_id(fields[1]) {
                    continue;
                }
                let range = format!("{head}...{}", fields[1]);
                let count = self
                    .run(
                        &["rev-list", "--left-right", "--count", &range],
                        "count incoming and outgoing commits",
                    )?
                    .stdout;
                let counts: Vec<u64> = count
                    .split_whitespace()
                    .filter_map(|v| v.parse().ok())
                    .collect();
                if counts.len() != 2 {
                    return Err(GitError::InvalidInput(
                        "Invalid remote commit counts".into(),
                    ));
                }
                has_current |= name == branch;
                targets.push(Target {
                    remote: remote.into(),
                    branch: name.into(),
                    tip: Some(fields[1].into()),
                    outgoing: counts[0],
                    incoming: counts[1],
                });
            }
            if !has_current && targets.len() < 128 {
                targets.push(Target {
                    remote: remote.into(),
                    branch: branch.clone(),
                    tip: None,
                    incoming: 0,
                    outgoing: 0,
                });
            }
        }
        truncated |= remotes.lines().count() > 32;
        Ok(Snapshot {
            head,
            branch,
            upstream: status.upstream,
            targets,
            truncated,
            configuration: self.sync_configuration()?,
        })
    }
    pub(crate) fn sync_apply(
        &self,
        snapshot: &Snapshot,
        target: &Target,
        operation: Operation,
    ) -> GitResult<()> {
        let invalid = || {
            GitError::InvalidInput(
                "Checkout or remote configuration changed. Refresh the remote workbench.".into(),
            )
        };
        let current = self.sync_snapshot()?;
        if current.head != snapshot.head
            || current.branch != snapshot.branch
            || current.configuration != snapshot.configuration
            || !current.targets.contains(target)
            || !snapshot.targets.contains(target)
        {
            return Err(invalid());
        }
        self.require_idle(matches!(operation, Operation::Pull))?;
        match operation {
            Operation::Fetch => self.fetch(Some(&target.remote)),
            Operation::Pull => {
                let tip = target.tip.as_deref().ok_or_else(|| {
                    GitError::InvalidInput("Fetch an existing remote branch first".into())
                })?;
                // Use the exact fetched commit that was reviewed. Never run an
                // implicit fetch/merge or honor pull.rebase/autostash settings.
                self.run(
                    &["merge", "--ff-only", "--no-edit", tip],
                    "pull fetched tip",
                )?;
                Ok(())
            }
            Operation::Push => self.push(Some(&target.remote), Some(&target.branch)),
            Operation::Publish => {
                if target.branch != snapshot.branch {
                    return Err(GitError::InvalidInput(
                        "Publish requires the matching current branch row".into(),
                    ));
                }
                self.push(Some(&target.remote), Some(&target.branch))?;
                let upstream = format!("refs/remotes/{}/{}", target.remote, target.branch);
                self.run(
                    &["branch", "--set-upstream-to", &upstream, &snapshot.branch],
                    "set upstream after successful push",
                )
                .map_err(|error| {
                    GitError::InvalidInput(format!(
                        "Push succeeded, but upstream was not set: {error}"
                    ))
                })?;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn git(root: &std::path::Path, args: &[&str]) {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    #[test]
    fn remote_workbench_fetches_reviews_pulls_and_rejects_stale_refs() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("remote-sync").unwrap());
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--bare", "remote"]);
        git(&root, &["clone", "remote", "local"]);
        let local = root.join("local");
        git(&local, &["config", "user.name", "Test"]);
        git(&local, &["config", "user.email", "test@example.com"]);
        std::fs::write(local.join("a"), "base\n").unwrap();
        git(&local, &["add", "a"]);
        git(&local, &["commit", "-m", "base"]);
        git(&local, &["push", "-u", "origin", "HEAD"]);
        git(&root, &["clone", "remote", "other"]);
        let other = root.join("other");
        git(&other, &["config", "user.name", "Test"]);
        git(&other, &["config", "user.email", "test@example.com"]);
        std::fs::write(other.join("a"), "incoming\n").unwrap();
        git(&other, &["commit", "-am", "incoming"]);
        git(&other, &["push"]);
        let service = GitService::open(&local).unwrap();
        let first = service.sync_snapshot().unwrap();
        let target = first.targets[0].clone();
        service
            .sync_apply(&first, &target, Operation::Fetch)
            .unwrap();
        assert!(
            service
                .sync_apply(&first, &target, Operation::Pull)
                .is_err()
        );
        let fetched = service.sync_snapshot().unwrap();
        assert_eq!(fetched.targets[0].incoming, 1);
        let review = service
            .branch_comparison(&fetched.head, fetched.targets[0].tip.as_deref().unwrap())
            .unwrap();
        assert_eq!(review.target_commits.len(), 1);
        assert_eq!(review.files[0].path, "a");
        service
            .sync_apply(&fetched, &fetched.targets[0], Operation::Pull)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(local.join("a")).unwrap(),
            "incoming\n"
        );
        let snapshot = service.sync_snapshot().unwrap();
        git(&local, &["config", "remote.origin.pushurl", "changed"]);
        assert!(
            service
                .sync_apply(&snapshot, &snapshot.targets[0], Operation::Fetch)
                .is_err()
        );
        git(&local, &["switch", "-c", "unpublished"]);
        let snapshot = service.sync_snapshot().unwrap();
        assert!(
            snapshot
                .targets
                .iter()
                .any(|t| t.branch == "unpublished" && t.tip.is_none())
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
