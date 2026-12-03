//! Bounded interactive rebase plans with an undo reference to the original HEAD.
use super::{GitError, GitResult, GitService};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RebaseAction {
    Pick,
    Squash,
    Fixup,
    Reword,
    Drop,
}
impl RebaseAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Squash => "squash",
            Self::Fixup => "fixup",
            Self::Reword => "reword",
            Self::Drop => "drop",
        }
    }
}
#[derive(Clone)]
pub(crate) struct RebaseEntry {
    pub id: String,
    pub subject: String,
    pub action: RebaseAction,
    pub message: String,
}
#[derive(Clone)]
pub(crate) struct RebasePlan {
    pub head: String,
    pub base: String,
    pub backup: String,
    pub entries: Vec<RebaseEntry>,
    original: Vec<String>,
}

fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

impl RebasePlan {
    fn todo(&self) -> GitResult<String> {
        use std::fmt::Write;
        let invalid = |detail: &str| GitError::InvalidInput(detail.into());
        let ids: std::collections::BTreeSet<_> =
            self.entries.iter().map(|entry| &entry.id).collect();
        if ids.len() != self.original.len() || ids != self.original.iter().collect() {
            return Err(invalid(
                "The plan must contain each reviewed commit exactly once",
            ));
        }
        let mut todo = String::new();
        let mut kept = false;
        for entry in &self.entries {
            if matches!(entry.action, RebaseAction::Squash | RebaseAction::Fixup) && !kept {
                return Err(invalid("Squash and fixup require a preceding kept commit"));
            }
            let action = if entry.action == RebaseAction::Reword {
                "pick"
            } else {
                entry.action.label()
            };
            let _ = writeln!(todo, "{action} {}", entry.id);
            if entry.action == RebaseAction::Reword {
                if entry.message.trim().is_empty()
                    || entry.message.len() > 512
                    || entry.message.chars().any(char::is_control)
                {
                    return Err(invalid(
                        "Reword requires a single-line message of 1–512 bytes",
                    ));
                }
                // The generated exec contains only fixed Git arguments and one
                // shell-quoted literal message. It survives conflict recovery.
                let args = super::git_safety_overrides("commit")
                    .iter()
                    .map(|arg| quoted(arg))
                    .collect::<Vec<_>>()
                    .join(" ");
                let _ = writeln!(
                    todo,
                    "exec git {args} -c commit.gpgSign=false commit --amend -m {}",
                    quoted(&entry.message)
                );
            }
            kept |= entry.action != RebaseAction::Drop;
        }
        if todo.len() > 24 * 1024 {
            return Err(invalid("Rebase plan exceeds 24 KiB"));
        }
        Ok(todo)
    }
}
impl GitService {
    pub(crate) fn prepare_rebase_plan(&self, base: &str) -> GitResult<RebasePlan> {
        self.require_idle(true)?;
        if !super::is_commit_id(base) {
            return Err(GitError::InvalidInput(
                "Select a recorded base commit".into(),
            ));
        }
        let head = self.head_id()?;
        self.run(
            &["merge-base", "--is-ancestor", base, &head],
            "verify rebase base",
        )?;
        let range = format!("{base}..{head}");
        if !self
            .run(&["rev-list", "--merges", &range], "check linear history")?
            .stdout
            .trim()
            .is_empty()
        {
            return Err(GitError::InvalidInput("This planner supports linear history. Merge commits require a merge-preserving rebase.".into()));
        }
        let result = self.run(
            &["rev-list", "--reverse", "--max-count=33", &range],
            "read rebase commits",
        )?;
        let original = result.stdout.lines().map(str::to_owned).collect::<Vec<_>>();
        if original.is_empty() || original.len() > 32 {
            return Err(GitError::InvalidInput(
                "Select a base with 1–32 later commits".into(),
            ));
        }
        let entries = original
            .iter()
            .map(|id| {
                let commit = self.commit_info(id)?;
                Ok(RebaseEntry {
                    id: id.clone(),
                    message: commit.subject.clone(),
                    subject: commit.subject,
                    action: RebaseAction::Pick,
                })
            })
            .collect::<GitResult<Vec<_>>>()?;
        Ok(RebasePlan {
            backup: format!("refs/glass/undo/{head}"),
            head,
            base: base.into(),
            entries,
            original,
        })
    }
    pub(crate) fn apply_rebase_plan(&self, plan: &RebasePlan) -> GitResult<()> {
        self.require_idle(true)?;
        if self.head_id()? != plan.head {
            return Err(GitError::InvalidInput(
                "HEAD changed. Build a new rebase plan.".into(),
            ));
        }
        let todo = plan.todo()?;
        self.run(
            &["update-ref", &plan.backup, &plan.head],
            "preserve pre-rebase HEAD",
        )?;
        let mut command = super::git_command(&self.root);
        command.args(super::git_safety_overrides("rebase"));
        command.env("GIT_EDITOR", "true").env(
            "GIT_SEQUENCE_EDITOR",
            format!("printf '%s' {} >", quoted(&todo)),
        );
        super::run_git_command(
            command,
            &[
                "rebase",
                "--interactive",
                "--no-autosquash",
                "--no-update-refs",
                "--no-autostash",
                &plan.base,
            ],
            self.timeout,
            "apply reviewed rebase plan",
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rebase_plans_reorder_squash_fixup_reword_drop_and_preserve_undo_ref() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("rebase-plan").unwrap());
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
        std::fs::write(root.join("base"), "base\n").unwrap();
        git.stage(&["base".into()]).unwrap();
        let base = git.commit("base").unwrap();
        for name in ["one", "two", "three", "four", "five"] {
            std::fs::write(root.join(name), name).unwrap();
            git.stage(&[name.into()]).unwrap();
            git.commit(name).unwrap();
        }
        let mut plan = git.prepare_rebase_plan(&base.id).unwrap();
        let old = plan.head.clone();
        plan.entries.swap(0, 1);
        plan.entries[0].action = RebaseAction::Reword;
        plan.entries[0].message = "literal ' quote $(touch INJECTED)".into();
        plan.entries[1].action = RebaseAction::Squash;
        plan.entries[2].action = RebaseAction::Fixup;
        plan.entries[4].action = RebaseAction::Drop;
        git.apply_rebase_plan(&plan).unwrap();
        assert!(!root.join("INJECTED").exists());
        assert!(!root.join("five").exists());
        assert!(root.join("one").exists() && root.join("three").exists());
        assert_eq!(
            git.run(
                &["rev-list", "--count", &format!("{}..HEAD", base.id)],
                "count rewritten commits"
            )
            .unwrap()
            .stdout
            .trim(),
            "2"
        );
        assert_eq!(
            git.run(&["rev-parse", &plan.backup], "inspect undo ref")
                .unwrap()
                .stdout
                .trim(),
            old
        );
        assert!(
            git.run(
                &["log", "--format=%B", &format!("{}..HEAD", base.id)],
                "read new messages"
            )
            .unwrap()
            .stdout
            .contains("literal ' quote $(touch INJECTED)")
        );
        assert!(git.apply_rebase_plan(&plan).is_err());
        let mut invalid = git.prepare_rebase_plan(&base.id).unwrap();
        invalid.entries[0].action = RebaseAction::Squash;
        assert!(invalid.todo().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn reordered_conflicts_keep_the_original_head_and_can_be_aborted() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("rebase-conflict").unwrap());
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
        let mut ids = Vec::new();
        for name in ["base", "one", "two"] {
            std::fs::write(root.join("file"), format!("{name}\n")).unwrap();
            git.stage(&["file".into()]).unwrap();
            ids.push(git.commit(name).unwrap().id);
        }
        let mut plan = git.prepare_rebase_plan(&ids[0]).unwrap();
        plan.entries.swap(0, 1);
        assert!(git.apply_rebase_plan(&plan).is_err());
        assert_eq!(
            git.recovery(None).unwrap().operation,
            Some(super::super::GitOperation::Rebase)
        );
        git.finish_recovery(super::super::GitOperation::Rebase, true)
            .unwrap();
        assert_eq!(git.head_id().unwrap(), ids[2]);
        assert_eq!(std::fs::read_to_string(root.join("file")).unwrap(), "two\n");
        std::fs::remove_dir_all(root).unwrap();
    }
}
