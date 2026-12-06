use std::path::Path;
use std::sync::mpsc::Receiver;

use crate::git::{GitService, GitWorktree};

pub(super) struct WorktreeRow {
    pub tree: GitWorktree,
    pub status: String,
}

pub(super) struct WorktreeList {
    pub rows: Vec<WorktreeRow>,
    pub truncated: bool,
    pub head: Option<String>,
}

pub(super) enum Request {
    List,
    Open(GitWorktree),
    Create {
        folder: String,
        branch: String,
        base: String,
        new_branch: bool,
    },
    Remove(GitWorktree),
}

pub(super) enum Response {
    Listed(WorktreeList),
    Changed(String),
    Open(GitWorktree),
}

#[derive(Default)]
pub(super) struct CreateForm {
    pub folder: String,
    pub branch: String,
    pub branch_field: bool,
    pub existing_branch: bool,
}

#[derive(Default)]
pub(super) struct WorktreeView {
    pub data: Option<WorktreeList>,
    pub selection: usize,
    pub pending: Option<Receiver<Result<Response, String>>>,
    pub notice: Option<String>,
    pub form: Option<CreateForm>,
    pub confirmation: Option<(Request, String)>,
    pub launch: Option<GitWorktree>,
}

pub(super) fn registered(git: &GitService, expected: &GitWorktree) -> Result<GitWorktree, String> {
    let trees = git.worktrees().map_err(|error| error.to_string())?;
    let tree = trees
        .into_iter()
        .find(|tree| tree.path == expected.path)
        .filter(|tree| tree == expected)
        .ok_or("Worktree changed since it was selected. Refresh the list.")?;
    if tree.bare || tree.prunable {
        return Err("Worktree is bare or unavailable".into());
    }
    let root = GitService::open(&tree.path).map_err(|error| error.to_string())?;
    if root
        .common_git_directory()
        .map_err(|error| error.to_string())?
        != git
            .common_git_directory()
            .map_err(|error| error.to_string())?
    {
        return Err("Worktree path no longer identifies the selected checkout".into());
    }
    Ok(tree)
}

pub(super) fn execute(git: &GitService, request: Request) -> Result<Response, String> {
    match request {
        Request::List => {
            let trees = git.worktrees().map_err(|error| error.to_string())?;
            let truncated = trees.len() > 64;
            let rows = trees
                .into_iter()
                .take(64)
                .map(|tree| {
                    let status = if tree.bare {
                        "Bare repository".into()
                    } else if tree.prunable {
                        "Unavailable · prunable registration".into()
                    } else {
                        GitService::open(&tree.path)
                            .and_then(|git| git.status())
                            .map(|status| {
                                if status.entries.is_empty() {
                                    "Clean".into()
                                } else {
                                    format!(
                                        "{} changed paths · {} conflicts",
                                        status.entries.len(),
                                        status.conflicts.len()
                                    )
                                }
                            })
                            .unwrap_or_else(|error| format!("Unavailable · {error}"))
                    };
                    WorktreeRow { tree, status }
                })
                .collect();
            let head = git.commit_info("HEAD").ok().map(|commit| commit.id);
            Ok(Response::Listed(WorktreeList {
                rows,
                truncated,
                head,
            }))
        }
        Request::Open(tree) => {
            let tree = registered(git, &tree)?;
            if tree
                .path
                .canonicalize()
                .map_err(|error| error.to_string())?
                == git.root()
            {
                return Err("This worktree is already open".into());
            }
            Ok(Response::Open(tree))
        }
        Request::Create {
            folder,
            branch,
            base,
            new_branch,
        } => {
            if folder.is_empty()
                || folder.len() > 120
                || !folder
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                || branch.starts_with("glass/task/")
                || branch.starts_with("glass/crew/")
                || branch.starts_with("glass/experiment/")
            {
                return Err("Use a folder name containing letters, digits, hyphens, or underscores, and an ordinary branch name".into());
            }
            let path = crate::tools::confined_worktree_path(git.root(), Path::new(&folder))
                .map_err(|error| error.to_string())?;
            if new_branch {
                git.create_worktree_from(&path, &branch, &base)
            } else {
                git.create_worktree(&path, &branch, false)
            }
            .map_err(|error| error.to_string())?;
            Ok(Response::Changed(format!("Created {}", path.display())))
        }
        Request::Remove(tree) => {
            let tree = registered(git, &tree)?;
            if tree
                .path
                .canonicalize()
                .map_err(|error| error.to_string())?
                == git.root()
                || tree.locked
            {
                return Err(
                    "The current worktree or a locked worktree cannot be removed here".into(),
                );
            }
            if tree.branch.as_deref().is_some_and(|branch| {
                ["glass/task/", "glass/crew/", "glass/experiment/"]
                    .iter()
                    .any(|prefix| branch.starts_with(prefix))
            }) {
                return Err(
                    "Use the owning task, crew, or experiment to release this worktree".into(),
                );
            }
            let target = GitService::open(&tree.path).map_err(|error| error.to_string())?;
            if !target
                .status()
                .map_err(|error| error.to_string())?
                .entries
                .is_empty()
            {
                return Err(
                    "Worktree has changes. Commit or stash them before removing it.".into(),
                );
            }
            if tree.path.join(".glass").symlink_metadata().is_ok() {
                return Err("Worktree contains Glass workspace state. Preserve its .glass directory before removing it.".into());
            }
            git.remove_worktree(&tree.path, false)
                .map_err(|error| error.to_string())?;
            Ok(Response::Changed(
                "Removed clean worktree · branch kept".into(),
            ))
        }
    }
}
