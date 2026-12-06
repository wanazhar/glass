//! Durable ownership and recovery for worktrees provisioned by ordinary tasks.

use crate::development::{DevelopmentError, DevelopmentResult};
use crate::git::{GitError, GitService, GitWorktree, is_commit_id};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const DIRECTORY: &str = ".glass/worktrees/managed-tasks";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskWorktreeState {
    Pending,
    Ready,
    Releasing,
    Released,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskWorktree {
    pub key: String,
    pub base_commit: String,
    pub state: TaskWorktreeState,
    pub(super) infer_verification: bool,
}

impl TaskWorktreeState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "setup pending",
            Self::Ready => "ready",
            Self::Releasing => "release pending",
            Self::Released => "released",
        }
    }
}

impl TaskWorktree {
    pub(super) fn plan(root: &Path, infer_verification: bool) -> DevelopmentResult<Self> {
        let git = GitService::open(root).map_err(git_error)?;
        let base = git.commit_info("HEAD").map_err(git_error)?;
        Ok(Self {
            key: crate::thread_store::random_id("worktree")?,
            base_commit: base.id,
            state: TaskWorktreeState::Pending,
            infer_verification,
        })
    }

    pub fn branch(&self) -> String {
        format!("glass/task/{}", self.key)
    }

    pub(super) fn path(&self, root: &Path) -> PathBuf {
        root.join(DIRECTORY).join(&self.key)
    }

    pub(super) fn validate(&self, root: &Path, path: &Path) -> DevelopmentResult<()> {
        if path != self.path(root) || !valid_key(&self.key) || !is_commit_id(&self.base_commit) {
            return Err(DevelopmentError::InvalidInput(
                "invalid task worktree receipt".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn provision(&self, root: &Path) -> DevelopmentResult<()> {
        let path = self.path(root);
        ensure_parent(root)?;
        let git = GitService::open(root).map_err(git_error)?;
        let branch = self.branch();
        if let Some(registered) = registration(&git, &path, &branch)? {
            if registered.head.as_deref() != Some(&self.base_commit) {
                return Err(DevelopmentError::Conflict(
                    "pending task worktree no longer points at its recorded base".into(),
                ));
            }
            return Ok(());
        }
        if path.try_exists()? {
            return Err(DevelopmentError::Conflict(
                "task worktree path exists without an owned Git registration".into(),
            ));
        }

        let existing = git
            .branches()
            .map_err(git_error)?
            .into_iter()
            .find(|item| item.name == branch);
        match existing {
            Some(item) if item.commit == self.base_commit => {
                git.create_worktree(&path, &branch, false)
            }
            Some(_) => {
                return Err(DevelopmentError::Conflict(
                    "task branch no longer points at its recorded base".into(),
                ));
            }
            None => git.create_worktree_from(&path, &branch, &self.base_commit),
        }
        .map_err(git_error)?;
        if registration(&git, &path, &branch)?
            .and_then(|entry| entry.head)
            .as_deref()
            != Some(&self.base_commit)
        {
            return Err(DevelopmentError::Conflict(
                "Git did not register the planned task worktree and base".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn verify_ready(&self, root: &Path) -> DevelopmentResult<()> {
        let git = GitService::open(root).map_err(git_error)?;
        registration(&git, &self.path(root), &self.branch())?.ok_or_else(|| {
            DevelopmentError::Conflict(
                "task worktree is missing; restore it before resuming".into(),
            )
        })?;
        Ok(())
    }

    pub(super) fn release(&self, root: &Path) -> DevelopmentResult<()> {
        let path = self.path(root);
        let git = GitService::open(root).map_err(git_error)?;
        match registration(&git, &path, &self.branch())? {
            Some(_) => {
                let worktree = GitService::open(&path).map_err(git_error)?;
                if worktree.worktree_has_local_files().map_err(git_error)? {
                    return Err(DevelopmentError::Conflict(
                        "the task worktree has local files or changes; preserve them before releasing it".into(),
                    ));
                }
                git.remove_worktree(&path, false).map_err(git_error)
            }
            None if !path.try_exists()? => Ok(()),
            None => Err(DevelopmentError::Conflict(
                "task worktree path exists without an owned Git registration".into(),
            )),
        }
    }
}

fn registration(
    git: &GitService,
    path: &Path,
    branch: &str,
) -> DevelopmentResult<Option<GitWorktree>> {
    if let Ok(metadata) = std::fs::symlink_metadata(path)
        && (metadata.file_type().is_symlink() || path.canonicalize()? != path)
    {
        return Err(DevelopmentError::PathOutsideWorkspace(path.to_path_buf()));
    }
    let registration = git
        .worktrees()
        .map_err(git_error)?
        .into_iter()
        .find(|item| item.path == path);
    if let Some(item) = &registration
        && (item.branch.as_deref() != Some(branch)
            || item.prunable
            || item.bare
            || !path.join(".git").is_file())
    {
        return Err(DevelopmentError::Conflict("task worktree registration differs from its receipt; inspect it with git worktree list".into()));
    }
    Ok(registration)
}
fn ensure_parent(root: &Path) -> DevelopmentResult<()> {
    let mut path = root.to_owned();
    for name in DIRECTORY.split('/') {
        path.push(name);
        match std::fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        if !path.is_dir() || path.canonicalize()? != path {
            return Err(DevelopmentError::PathOutsideWorkspace(path));
        }
    }
    Ok(())
}

pub(crate) fn is_managed_path(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root.join(DIRECTORY))
        .ok()
        .and_then(Path::to_str)
        .is_some_and(valid_key)
}

pub(crate) fn verify_agent_path(root: &Path, path: &Path) -> DevelopmentResult<()> {
    let key = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|_| is_managed_path(root, path))
        .ok_or_else(|| DevelopmentError::PathOutsideWorkspace(path.to_path_buf()))?;
    let git = GitService::open(root).map_err(git_error)?;
    let branch = format!("glass/task/{key}");
    if registration(&git, path, &branch)?.is_none() {
        return Err(DevelopmentError::Conflict(
            "managed agent worktree is missing".into(),
        ));
    }
    Ok(())
}

fn valid_key(key: &str) -> bool {
    key.strip_prefix("worktree-")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn git_error(error: GitError) -> DevelopmentError {
    DevelopmentError::Process(error.to_string())
}
