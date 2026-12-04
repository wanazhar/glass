//! Reviewed path/hunk stashes and object-pinned apply/pop/drop.
use super::*;
#[derive(Clone)]
pub(crate) enum Action {
    Create {
        paths: Vec<String>,
        hunks: Option<Vec<usize>>,
        message: String,
        keep_index: bool,
    },
    Restore {
        id: String,
        pop: bool,
    },
    Drop(String),
}
#[derive(Clone)]
pub(crate) struct Plan {
    pub action: Action,
    pub description: String,
    stamp: String,
    patch: Option<String>,
}
impl GitService {
    pub(crate) fn stash_hunk_diff(&self, path: &str) -> GitResult<String> {
        let path = validate_relative_path(path)?;
        let mut command = git_command(self.root());
        command
            .args(git_safety_overrides("diff"))
            .args(["-c", "diff.context=3", "-c", "diff.interHunkContext=0"])
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env_remove("GIT_EXTERNAL_DIFF")
            .env_remove("GIT_DIFF_OPTS");
        Ok(run_git_command(
            command,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--no-relative",
                "--",
                &path,
            ],
            self.timeout,
            "read stash hunks",
        )?
        .stdout)
    }
    pub(crate) fn stash_files(&self) -> GitResult<Vec<GitStatusEntry>> {
        let status = self.run(
            &["status", "--porcelain=v2", "--untracked-files=all", "-z"],
            "list stash files",
        )?;
        Ok(parse_status(&status.stdout)?
            .entries
            .into_iter()
            .filter(|e| !e.path.split('/').any(|p| matches!(p, ".git" | ".glass")))
            .take(512)
            .collect())
    }
    fn stash_stamp(&self, paths: &[String]) -> GitResult<String> {
        let index = self
            .run(&["ls-files", "--stage", "-z"], "snapshot stash index")?
            .stdout;
        let catalog = self
            .run(&["stash", "list", "--format=%gd:%H"], "snapshot stashes")?
            .stdout;
        let mut values = format!(
            "{}\n{index}\n{catalog}\n{}\n{}",
            self.head_id()?,
            self.diff(true, None)?,
            self.diff(false, None)?
        );
        for path in paths {
            let absolute = self.asset_path(path, false)?;
            if absolute.exists() {
                let bytes = crate::testing::read_bounded_file(&absolute, 8 * 1024 * 1024)?;
                use sha2::Digest;
                values.push_str(&format!("\n{path}:{:x}", sha2::Sha256::digest(bytes)));
            } else {
                values.push_str(&format!("\n{path}:deleted"));
            }
        }
        Ok(diff_fingerprint(&values))
    }
    pub(crate) fn prepare_selective_stash(&self, action: Action) -> GitResult<Plan> {
        self.require_idle(false)?;
        let error = |s: &str| GitError::InvalidInput(s.into());
        let (paths, patch, description) = match &action {
            Action::Create {
                paths,
                hunks,
                message,
                keep_index,
            } => {
                if paths.is_empty()
                    || paths.len() > 128
                    || message.len() > 1024
                    || message.contains('\0')
                {
                    return Err(error("Select 1–128 files and a message up to 1024 bytes"));
                }
                let available = self.stash_files()?;
                for path in paths {
                    self.asset_path(path, false)?;
                    if !available.iter().any(|e| &e.path == path) {
                        return Err(error("Selected stash file changed or is unavailable"));
                    }
                }
                if *keep_index
                    && available
                        .iter()
                        .any(|e| paths.contains(&e.path) && e.untracked)
                    && available
                        .iter()
                        .any(|e| paths.contains(&e.path) && !e.untracked && e.index_status != ' ')
                {
                    return Err(error(
                        "Stash new files separately when keeping selected staged changes, or turn off Keep staged changes",
                    ));
                }
                let patch = if let Some(indices) = hunks {
                    if paths.len() != 1
                        || !*keep_index
                        || !self.diff(true, Some(&paths[0]))?.is_empty()
                    {
                        return Err(error(
                            "Hunk stashes require one file without staged edits and keep-index enabled",
                        ));
                    }
                    let diff = self.stash_hunk_diff(&paths[0])?;
                    let ranges = git_hunks(&diff);
                    if ranges.len() > 256
                        || indices.is_empty()
                        || indices.iter().any(|i| *i >= ranges.len())
                    {
                        return Err(error("Select existing tracked text hunks (maximum 256)"));
                    }
                    Some(diff)
                } else {
                    None
                };
                let preview = if let (Some(diff), Some(indices)) = (&patch, hunks) {
                    let ranges = git_hunks(diff);
                    format!(
                        "Selected hunks: {}\n{}",
                        indices
                            .iter()
                            .map(|i| (i + 1).to_string())
                            .collect::<Vec<_>>()
                            .join(", "),
                        indices
                            .iter()
                            .map(|i| &diff[ranges[*i].clone()])
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                } else {
                    let mut args = vec![
                        "diff".to_owned(),
                        "HEAD".into(),
                        "--binary".into(),
                        "--no-ext-diff".into(),
                        "--no-textconv".into(),
                        "--no-color".into(),
                        "--".into(),
                    ];
                    args.extend(paths.iter().map(|p| format!(":(literal){p}")));
                    self.run(
                        &args.iter().map(String::as_str).collect::<Vec<_>>(),
                        "preview selected stash files",
                    )?
                    .stdout
                };
                let title = format!(
                    "Stash {}{}\nKeep staged changes: {}\nMessage: {}\n{}",
                    if hunks.is_some() {
                        "selected hunks in "
                    } else {
                        "selected files: "
                    },
                    paths.join(", "),
                    keep_index,
                    message,
                    preview
                );
                (paths.clone(), patch, title)
            }
            Action::Restore { id, pop } => {
                if !is_commit_id(id) || !self.stash_entries()?.iter().any(|e| e.id == *id) {
                    return Err(error("Stash changed; refresh the list"));
                }
                (
                    Vec::new(),
                    None,
                    format!(
                        "{} stash {id}\n{}\nConflicts retain the stash and open Git recovery.",
                        if *pop { "Apply and then drop" } else { "Apply" },
                        self.stash_diff(id)?
                    ),
                )
            }
            Action::Drop(id) => {
                if !is_commit_id(id) || !self.stash_entries()?.iter().any(|e| e.id == *id) {
                    return Err(error("Stash changed; refresh the list"));
                }
                (
                    Vec::new(),
                    None,
                    format!(
                        "Drop stash {id}\nRetain its object under refs/glass/dropped-stashes/{id}\n{}",
                        self.stash_diff(id)?
                    ),
                )
            }
        };
        Ok(Plan {
            stamp: self.stash_stamp(&paths)?,
            action,
            description,
            patch,
        })
    }
    fn drop_stash_object(&self, id: &str) -> GitResult<()> {
        let rows = self.stash_entries()?;
        let entry = rows
            .iter()
            .find(|e| e.id == id)
            .ok_or_else(|| GitError::InvalidInput("Stash no longer exists; refresh".into()))?;
        self.run(
            &[
                "update-ref",
                &format!("refs/glass/dropped-stashes/{id}"),
                id,
            ],
            "retain dropped stash object",
        )?;
        if self
            .stash_entries()?
            .iter()
            .any(|e| e.reference == entry.reference && e.id == id)
        {
            self.run(&["stash", "drop", &entry.reference], "drop reviewed stash")?;
        } else {
            return Err(GitError::InvalidInput(
                "Stash list changed before removal; object retained".into(),
            ));
        }
        Ok(())
    }
    pub(crate) fn apply_selective_stash(&self, plan: &Plan) -> GitResult<(String, bool)> {
        let paths = match &plan.action {
            Action::Create { paths, .. } => paths.clone(),
            _ => Vec::new(),
        };
        if self.stash_stamp(&paths)? != plan.stamp {
            return Err(GitError::InvalidInput(
                "Stash, index or working changes changed; review again".into(),
            ));
        }
        match &plan.action {
            Action::Create {
                paths,
                hunks,
                message,
                keep_index,
            } => {
                let before = self.stash_entries()?.first().map(|e| e.id.clone());
                // Git's keep-index checkout includes new paths, which can fail after
                // publishing the stash and clearing the index. No restoration is
                // needed unless the selected paths actually include staged edits.
                let keep_selected_index = *keep_index
                    && self
                        .stash_files()?
                        .iter()
                        .any(|e| paths.contains(&e.path) && !e.untracked && e.index_status != ' ');
                let mut command = git_command(self.root());
                command.args(git_safety_overrides("stash"));
                command.args([
                    "-c",
                    "diff.context=3",
                    "-c",
                    "diff.interHunkContext=0",
                    "-c",
                    "interactive.singleKey=false",
                    "-c",
                    "interactive.diffFilter=",
                    "-c",
                    "color.ui=never",
                ]);
                command
                    .env_remove("GIT_EXTERNAL_DIFF")
                    .env_remove("GIT_DIFF_OPTS");
                let mut args = vec![
                    "stash".to_owned(),
                    "push".into(),
                    if keep_selected_index || hunks.is_some() {
                        "--keep-index"
                    } else {
                        "--no-keep-index"
                    }
                    .into(),
                    "-m".into(),
                    if message.is_empty() {
                        "Glass selective stash".into()
                    } else {
                        message.clone()
                    },
                ];
                let input = if let Some(indices) = hunks {
                    args.push("--patch".into());
                    let count = git_hunks(plan.patch.as_deref().unwrap_or("")).len();
                    Some(
                        (0..count)
                            .map(|i| if indices.contains(&i) { "y\n" } else { "n\n" })
                            .collect::<String>()
                            + "q\n",
                    )
                } else {
                    args.push("--include-untracked".into());
                    None
                };
                args.push("--".into());
                args.extend(paths.iter().map(|p| format!(":(literal){p}")));
                let refs: Vec<_> = args.iter().map(String::as_str).collect();
                run_git_with_input(command, &refs, self.timeout, "create selected stash", input)?;
                let after = self.stash_entries()?.first().map(|e| e.id.clone());
                if after == before {
                    return Err(GitError::InvalidInput(
                        "No selected changes were stashed; refresh".into(),
                    ));
                }
                Ok((
                    format!("Selected changes stashed as {}", after.unwrap_or_default()),
                    false,
                ))
            }
            Action::Restore { id, pop } => {
                let result = self.apply_stash(id);
                if let Err(e) = result {
                    if !self.conflicts()?.is_empty() {
                        return Ok((format!("Stash conflicts · stash {id} retained · {e}"), true));
                    }
                    return Err(e);
                }
                if *pop {
                    self.drop_stash_object(id)?;
                }
                Ok((
                    if *pop {
                        "Stash applied and dropped; recovery ref retained"
                    } else {
                        "Stash applied; original retained"
                    }
                    .into(),
                    false,
                ))
            }
            Action::Drop(id) => {
                self.drop_stash_object(id)?;
                Ok(("Stash dropped; recovery ref retained".into(), false))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_hunks_keep_other_work_and_staged_changes_and_pop_retains_recovery_ref() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("selected-stash").unwrap());
        std::fs::create_dir(&root).unwrap();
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
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        let original = (0..60).map(|i| format!("line {i}\n")).collect::<String>();
        std::fs::write(root.join("a.txt"), &original).unwrap();
        std::fs::write(root.join("b.txt"), "old\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let changed = original
            .replace("line 1\n", "first changed\n")
            .replace("line 55\n", "last changed\n");
        std::fs::write(root.join("a.txt"), &changed).unwrap();
        std::fs::write(root.join("b.txt"), "staged\n").unwrap();
        git(&["add", "b.txt"]);
        let staged = git(&["diff", "--cached"]);
        let service = GitService::open(&root).unwrap();
        assert_eq!(
            git_hunks(&service.stash_hunk_diff("a.txt").unwrap()).len(),
            2
        );
        let plan = service
            .prepare_selective_stash(Action::Create {
                paths: vec!["a.txt".into()],
                hunks: Some(vec![0]),
                message: "one hunk".into(),
                keep_index: true,
            })
            .unwrap();
        service.apply_selective_stash(&plan).unwrap();
        let remaining = std::fs::read_to_string(root.join("a.txt")).unwrap();
        assert!(!remaining.contains("first changed"));
        assert!(remaining.contains("last changed"));
        assert_eq!(git(&["diff", "--cached"]), staged);
        let id = service.stash_entries().unwrap()[0].id.clone();
        git(&["reset", "--hard", "HEAD"]);
        let plan = service
            .prepare_selective_stash(Action::Restore {
                id: id.clone(),
                pop: true,
            })
            .unwrap();
        service.apply_selective_stash(&plan).unwrap();
        assert!(
            std::fs::read_to_string(root.join("a.txt"))
                .unwrap()
                .contains("first changed")
        );
        assert!(service.stash_entries().unwrap().is_empty());
        assert_eq!(
            git(&["rev-parse", &format!("refs/glass/dropped-stashes/{id}")]),
            id
        );
        std::fs::write(root.join("new.txt"), "new file\n").unwrap();
        std::fs::write(root.join("untouched.txt"), "keep me\n").unwrap();
        let plan = service
            .prepare_selective_stash(Action::Create {
                paths: vec!["new.txt".into()],
                hunks: None,
                message: "selected new".into(),
                keep_index: true,
            })
            .unwrap();
        service.apply_selective_stash(&plan).unwrap();
        assert!(!root.join("new.txt").exists());
        assert!(root.join("untouched.txt").exists());
        assert_eq!(
            git(&["diff", "--cached"]),
            staged,
            "Stashing a new file must preserve unrelated staged changes"
        );
        std::fs::write(root.join("another.txt"), "new\n").unwrap();
        assert!(
            service
                .prepare_selective_stash(Action::Create {
                    paths: vec!["b.txt".into(), "another.txt".into()],
                    hunks: None,
                    message: "mixed".into(),
                    keep_index: true,
                })
                .is_err()
        );
        assert!(root.join("another.txt").exists());
        assert_eq!(git(&["diff", "--cached"]), staged);
        drop(service);
        std::fs::remove_dir_all(root).unwrap();
    }
}
