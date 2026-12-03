//! Reflog recovery uses immutable commits and preserves the original HEAD.
use super::{GitError, GitResult, GitService};
#[derive(Clone)]
pub(crate) struct Entry {
    pub id: String,
    pub selector: String,
    pub message: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetMode {
    Soft,
    Mixed,
    Hard,
}
impl ResetMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Mixed => "mixed",
            Self::Hard => "hard",
        }
    }
}
#[derive(Clone)]
pub(crate) struct Review {
    pub head: String,
    pub target: String,
    pub branch: String,
    pub patch: String,
    pub backup: String,
}
impl GitService {
    pub(crate) fn reflog_entries(&self) -> GitResult<Vec<Entry>> {
        let output = self
            .run(
                &[
                    "reflog",
                    "show",
                    "--max-count=200",
                    "--format=%H%x09%gD%x09%gs",
                    "HEAD",
                ],
                "read reflog",
            )?
            .stdout;
        Ok(output
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\t');
                let id = fields.next()?;
                if !super::is_commit_id(id) {
                    return None;
                }
                Some(Entry {
                    id: id.into(),
                    selector: fields.next()?.into(),
                    message: fields
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(512)
                        .collect(),
                })
            })
            .collect())
    }
    pub(crate) fn prepare_reset(&self, target: &str) -> GitResult<Review> {
        self.require_idle(true)?;
        let directory = self
            .run(&["rev-parse", "--absolute-git-dir"], "find Git directory")?
            .stdout;
        if std::path::Path::new(directory.trim())
            .join("BISECT_LOG")
            .exists()
        {
            return Err(GitError::InvalidInput(
                "Finish or reset bisect before changing HEAD".into(),
            ));
        }
        if !super::is_commit_id(target) {
            return Err(GitError::InvalidInput("Choose a recorded commit".into()));
        }
        self.commit_info(target)?;
        let head = self.head_id()?;
        let branch = self
            .status()?
            .branch
            .ok_or_else(|| GitError::InvalidInput("Reset requires a named branch".into()))?;
        let patch = self
            .run(
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    &head,
                    target,
                    "--",
                ],
                "review reset",
            )?
            .stdout;
        Ok(Review {
            backup: format!("refs/glass/undo/{head}"),
            head,
            target: target.into(),
            branch,
            patch,
        })
    }
    pub(crate) fn apply_reset(&self, review: &Review, mode: ResetMode) -> GitResult<()> {
        self.prepare_reset(&review.target)?;
        if self.head_id()? != review.head
            || self.status()?.branch.as_deref() != Some(&review.branch)
        {
            return Err(GitError::InvalidInput(
                "HEAD changed. Review the reset again.".into(),
            ));
        }
        if mode == ResetMode::Hard {
            let paths = self
                .run(
                    &["ls-tree", "-r", "--name-only", "-z", &review.target],
                    "check reset paths",
                )?
                .stdout;
            if self.root().join(".glass").exists()
                && paths
                    .split('\0')
                    .any(|path| path == ".glass" || path.starts_with(".glass/"))
            {
                return Err(GitError::InvalidInput(
                    "Reset target would replace Glass workspace state".into(),
                ));
            }
            let untracked = self
                .run(
                    &["ls-files", "--others", "--directory", "-z"],
                    "check untracked reset paths",
                )?
                .stdout;
            if paths.contains('\u{fffd}') || untracked.contains('\u{fffd}') {
                return Err(GitError::InvalidInput(
                    "Reset paths must be valid UTF-8".into(),
                ));
            }
            for entry in untracked.split('\0').filter(|p| !p.is_empty()) {
                let base = entry.trim_end_matches('/');
                if paths.split('\0').filter(|p| !p.is_empty()).any(|path| {
                    path == base
                        || path.starts_with(&format!("{base}/"))
                        || base.starts_with(&format!("{path}/"))
                }) {
                    return Err(GitError::InvalidInput(format!(
                        "Hard reset would collide with untracked path {entry}"
                    )));
                }
            }
        }
        // A private ref makes committed work recoverable even if the reflog expires.
        self.run(
            &["update-ref", &review.backup, &review.head],
            "preserve reset undo reference",
        )?;
        let flag = match mode {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
        };
        self.run(
            &["reset", "--no-recurse-submodules", flag, &review.target],
            "apply reviewed reset",
        )?;
        Ok(())
    }
    pub(crate) fn recover_reflog_branch(&self, target: &str, name: &str) -> GitResult<()> {
        if !super::is_commit_id(target) {
            return Err(GitError::InvalidInput(
                "Recovery requires a recorded commit".into(),
            ));
        }
        self.create_branch(name, Some(target))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reflog_recovery_preserves_head_and_checks_reset_collisions() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("reflog").unwrap());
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
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        let git = GitService::open(&root).unwrap();
        std::fs::write(root.join("a"), "one").unwrap();
        git.stage(&["a".into()]).unwrap();
        let first = git.commit("one").unwrap().id;
        std::fs::write(root.join("a"), "two").unwrap();
        git.stage(&["a".into()]).unwrap();
        let second = git.commit("two").unwrap().id;
        assert!(git.reflog_entries().unwrap().iter().any(|e| e.id == first));
        git.recover_reflog_branch(&first, "recovered").unwrap();
        let review = git.prepare_reset(&first).unwrap();
        git.apply_reset(&review, ResetMode::Soft).unwrap();
        assert_eq!(git.head_id().unwrap(), first);
        assert!(!git.diff(true, Some("a")).unwrap().is_empty());
        assert_eq!(git.commit_info(&review.backup).unwrap().id, second);
        assert!(git.apply_reset(&review, ResetMode::Mixed).is_err());
        git.run(&["reset", "--hard", &second], "reset fixture")
            .unwrap();
        std::fs::write(root.join("collision"), "tracked").unwrap();
        git.stage(&["collision".into()]).unwrap();
        let collision = git.commit("collision").unwrap().id;
        git.run(&["reset", "--hard", &second], "reset fixture")
            .unwrap();
        std::fs::write(root.join("collision"), "untracked").unwrap();
        let protected = git.prepare_reset(&collision).unwrap();
        assert!(git.apply_reset(&protected, ResetMode::Hard).is_err());
        assert_eq!(
            std::fs::read_to_string(root.join("collision")).unwrap(),
            "untracked"
        );
        std::fs::remove_file(root.join("collision")).unwrap();
        git.apply_reset(&protected, ResetMode::Hard).unwrap();
        assert_eq!(git.head_id().unwrap(), collision);
        std::fs::remove_dir_all(root).unwrap();
    }
}
