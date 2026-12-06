//! Reviewed commit operations pinned to the checkout and index shown to the user.
use super::{GitError, GitResult, GitService};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommitAction {
    CherryPick,
    Revert,
    Amend,
}
impl CommitAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::CherryPick => "Cherry-pick",
            Self::Revert => "Revert",
            Self::Amend => "Amend",
        }
    }
}

pub(crate) struct ActionReview {
    pub action: CommitAction,
    pub commit: String,
    pub head: String,
    pub patch: String,
    pub message: String,
    index: String,
    worktree: String,
}

impl GitService {
    pub(crate) fn head_id(&self) -> GitResult<String> {
        Ok(self
            .run(&["rev-parse", "--verify", "HEAD^{commit}"], "read HEAD")?
            .stdout
            .trim()
            .to_owned())
    }

    pub(crate) fn require_idle(&self, clean: bool) -> GitResult<()> {
        if self.recovery_operation()?.is_some() || !self.conflicts()?.is_empty() {
            return Err(GitError::InvalidInput(
                "Finish or abort the active Git operation first".into(),
            ));
        }
        if clean && self.status()?.entries.iter().any(|entry| !entry.untracked) {
            return Err(GitError::InvalidInput(
                "Save or stash tracked changes before this operation".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn prepare_commit_action(
        &self,
        action: CommitAction,
        commit: &str,
    ) -> GitResult<ActionReview> {
        self.require_idle(action != CommitAction::Amend)?;
        if !super::is_commit_id(commit) {
            return Err(GitError::InvalidInput("Select a recorded commit".into()));
        }
        let head = self.head_id()?;
        if action == CommitAction::Amend && commit != head {
            return Err(GitError::InvalidInput(
                "Amend applies only to the current HEAD commit".into(),
            ));
        }
        let parents = self.run(
            &["rev-list", "--parents", "-n", "1", commit],
            "inspect commit parents",
        )?;
        if action != CommitAction::Amend && parents.stdout.split_whitespace().count() > 2 {
            return Err(GitError::InvalidInput(
                "Merge commits require an explicit mainline and cannot be picked or reverted here"
                    .into(),
            ));
        }
        let patch = if action == CommitAction::Amend {
            self.diff(true, None)?
        } else {
            self.commit_review(commit)?.diff
        };
        let message = self
            .run(&["log", "-1", "--format=%B", commit], "read commit message")?
            .stdout
            .trim_end()
            .to_owned();
        Ok(ActionReview {
            action,
            commit: commit.into(),
            head,
            patch,
            message,
            index: self.run(&["write-tree"], "capture index")?.stdout,
            worktree: super::diff_fingerprint(&self.diff(false, None)?),
        })
    }

    pub(crate) fn apply_commit_action(
        &self,
        review: &ActionReview,
        message: &str,
    ) -> GitResult<()> {
        self.require_idle(review.action != CommitAction::Amend)?;
        if self.head_id()? != review.head
            || self.run(&["write-tree"], "verify index")?.stdout != review.index
            || super::diff_fingerprint(&self.diff(false, None)?) != review.worktree
        {
            return Err(GitError::InvalidInput(
                "Checkout or index changed. Build a new operation review.".into(),
            ));
        }
        let mut command = super::git_command(&self.root);
        let verb = match review.action {
            CommitAction::CherryPick => "cherry-pick",
            CommitAction::Revert => "revert",
            CommitAction::Amend => "commit",
        };
        command.args(super::git_safety_overrides(verb));
        command.env("GIT_EDITOR", "true");
        if review.action == CommitAction::Amend {
            if message.trim().is_empty() || message.len() > 64 * 1024 || message.contains('\0') {
                return Err(GitError::InvalidInput(
                    "Commit message must contain 1–65536 bytes of text".into(),
                ));
            }
            super::run_git_command(
                command,
                &[verb, "--amend", "-m", message],
                self.timeout,
                "amend reviewed commit",
            )?;
        } else {
            super::run_git_command(
                command,
                &[verb, "--no-edit", &review.commit],
                self.timeout,
                "apply reviewed commit",
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn repository() -> (std::path::PathBuf, GitService) {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("commit-actions").unwrap());
        std::fs::create_dir(&root).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Glass Test"],
            vec!["config", "user.email", "glass@example.invalid"],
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
        (root, git)
    }
    #[test]
    fn commit_actions_conflicts_expose_cherry_pick_and_revert_recovery() {
        let (root, git) = repository();
        std::fs::write(root.join("a"), "base\n").unwrap();
        git.stage(&["a".into()]).unwrap();
        git.commit("base").unwrap();
        let branch = git.status().unwrap().branch.unwrap();
        git.create_branch("topic", None).unwrap();
        std::fs::write(root.join("a"), "ours\n").unwrap();
        git.stage(&["a".into()]).unwrap();
        let ours = git.commit("ours").unwrap();
        git.switch_branch("topic", false).unwrap();
        std::fs::write(root.join("a"), "theirs\n").unwrap();
        git.stage(&["a".into()]).unwrap();
        let theirs = git.commit("theirs").unwrap();
        git.switch_branch(&branch, false).unwrap();
        let review = git
            .prepare_commit_action(CommitAction::CherryPick, &theirs.id)
            .unwrap();
        assert!(git.apply_commit_action(&review, "").is_err());
        assert_eq!(
            git.recovery(None).unwrap().operation,
            Some(super::super::GitOperation::CherryPick)
        );
        git.finish_recovery(super::super::GitOperation::CherryPick, true)
            .unwrap();
        std::fs::write(root.join("a"), "later\n").unwrap();
        git.stage(&["a".into()]).unwrap();
        git.commit("later").unwrap();
        let review = git
            .prepare_commit_action(CommitAction::Revert, &ours.id)
            .unwrap();
        assert!(git.apply_commit_action(&review, "").is_err());
        assert_eq!(
            git.recovery(None).unwrap().operation,
            Some(super::super::GitOperation::Revert)
        );
        git.finish_recovery(super::super::GitOperation::Revert, true)
            .unwrap();
        assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "later\n");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn commit_actions_pick_revert_amend_and_reject_changed_index() {
        let (root, git) = repository();
        std::fs::write(root.join("a"), "base\n").unwrap();
        git.stage(&["a".into()]).unwrap();
        git.commit("base").unwrap();
        let branch = git.status().unwrap().branch.unwrap();
        git.switch_branch("topic", true).unwrap();
        std::fs::write(root.join("b"), "topic\n").unwrap();
        git.stage(&["b".into()]).unwrap();
        let topic = git.commit("topic").unwrap();
        git.switch_branch(&branch, false).unwrap();
        let review = git
            .prepare_commit_action(CommitAction::CherryPick, &topic.id)
            .unwrap();
        git.apply_commit_action(&review, "").unwrap();
        assert_eq!(std::fs::read_to_string(root.join("b")).unwrap(), "topic\n");
        let review = git
            .prepare_commit_action(CommitAction::Revert, &git.head_id().unwrap())
            .unwrap();
        git.apply_commit_action(&review, "").unwrap();
        assert!(!root.join("b").exists());
        let head = git.head_id().unwrap();
        let review = git
            .prepare_commit_action(CommitAction::Amend, &head)
            .unwrap();
        std::fs::write(root.join("a"), "amended\n").unwrap();
        git.stage(&["a".into()]).unwrap();
        assert!(git.apply_commit_action(&review, "new message").is_err());
        let review = git
            .prepare_commit_action(CommitAction::Amend, &head)
            .unwrap();
        assert!(review.patch.contains("+amended"));
        git.apply_commit_action(&review, "new message").unwrap();
        assert_eq!(git.commit_info("HEAD").unwrap().subject, "new message");
        assert!(git.commit_info(&head).is_ok());
        assert!(
            git.prepare_commit_action(CommitAction::Amend, &topic.id)
                .is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
