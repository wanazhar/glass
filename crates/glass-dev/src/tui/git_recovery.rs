use std::sync::mpsc::{Receiver, TryRecvError};

use crate::git::GitRecovery;
use crate::git::conflict::conflict_regions;

pub(super) struct ConflictEdit {
    pub path: String,
    pub index: String,
    pub disk: String,
    pub original: String,
    pub proposed: String,
}

pub(super) fn read_recovery(
    workspace: &crate::workspace::DevelopmentWorkspace,
    path: Option<&str>,
) -> Result<GitRecovery, String> {
    let git = workspace.git().ok_or("Git repository unavailable")?;
    let mut data = git.recovery(path).map_err(|error| error.to_string())?;
    data.project_revision = workspace.project().revision();
    if let Some(path) = data.path.as_ref().filter(|_| data.editable)
        && let Ok(disk) = workspace.project().read_file_snapshot(path)
        && !disk.contains('\0')
    {
        data.disk_fingerprint = Some(crate::git::diff_fingerprint(&disk));
        data.result_dirty = workspace
            .project()
            .buffer(path)
            .is_some_and(|buffer| buffer.dirty);
        data.result = Some(
            workspace
                .project()
                .buffer(path)
                .map_or(disk, |buffer| buffer.content.clone()),
        );
    }
    Ok(data)
}

pub(super) fn apply_choice(
    workspace: &mut crate::workspace::DevelopmentWorkspace,
    edit: ConflictEdit,
) -> Result<GitRecovery, String> {
    let git = workspace.git().ok_or("Git repository unavailable")?;
    let current = git
        .recovery(Some(&edit.path))
        .map_err(|error| error.to_string())?;
    if current.path.as_deref() != Some(&edit.path)
        || current.index_fingerprint.as_deref() != Some(&edit.index)
        || !current.editable
    {
        return Err("Conflict index changed. Refresh the recovery view.".into());
    }
    let project = workspace.project_mut();
    let disk = project
        .read_file_snapshot(&edit.path)
        .map_err(|error| error.to_string())?;
    if crate::git::diff_fingerprint(&disk) != edit.disk
        || project
            .buffer(&edit.path)
            .is_some_and(|buffer| buffer.original_hash != crate::git::diff_fingerprint(&disk))
        || project
            .buffer_or_file_content(&edit.path)
            .map_err(|error| error.to_string())?
            != edit.original
    {
        return Err("Merged result changed. Refresh before selecting a side.".into());
    }
    let actor = crate::development::Actor::local();
    let buffer = project
        .open_buffer(&edit.path, actor.clone())
        .map_err(|error| error.to_string())?;
    if buffer.content != edit.original {
        return Err("Merged result changed before it could be opened".into());
    }
    project
        .edit_buffer(&edit.path, edit.proposed, actor)
        .map_err(|error| error.to_string())?;
    read_recovery(workspace, Some(&edit.path))
}

#[derive(Default)]
pub(super) struct RecoveryView {
    pub open: bool,
    pub data: Option<GitRecovery>,
    pub pending: Option<Receiver<Result<GitRecovery, String>>>,
    pub error: Option<String>,
    pub stage: usize,
    pub scroll: u16,
    pub refresh: bool,
    pub region: usize,
    pub editing_path: Option<String>,
    pub open_editor: bool,
}

impl RecoveryView {
    pub fn poll(&mut self) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("Git recovery worker stopped".into()),
        };
        self.pending = None;
        match result {
            Ok(data) => {
                let regions = data
                    .result
                    .as_deref()
                    .and_then(|text| conflict_regions(text).ok())
                    .unwrap_or_default();
                self.region = self.region.min(regions.len().saturating_sub(1));
                if self.stage == 3 {
                    self.scroll = regions.get(self.region).map_or(0, |region| {
                        region.line.saturating_sub(1).min(u16::MAX as usize) as u16
                    });
                }
                self.data = Some(data);
            }
            Err(error) => {
                self.data = None;
                self.error = Some(error);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::development::Actor;
    use crate::git::GitService;
    use crate::workspace::DevelopmentWorkspace;
    use std::process::Command;

    #[test]
    fn conflict_choices_preserve_newer_disk_buffer_and_index_changes() {
        let root = std::env::temp_dir().join(format!(
            "glass-conflict-choices-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Glass Test"],
            vec!["config", "user.email", "glass@example.invalid"],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        let git = GitService::open(&root).unwrap();
        let path = "conflict.txt";
        let write_commit = |content: &str| {
            std::fs::write(root.join(path), content).unwrap();
            git.stage(&[path.into()]).unwrap();
            git.commit(content.trim()).unwrap();
        };
        write_commit("base\n");
        let branch = git.status().unwrap().branch.unwrap();
        git.create_branch("topic", None).unwrap();
        write_commit("ours\n");
        git.switch_branch("topic", false).unwrap();
        write_commit("theirs\n");
        git.switch_branch(&branch, false).unwrap();
        assert!(git.merge("topic").is_err());
        let mut workspace = DevelopmentWorkspace::open(&root).unwrap();
        let original = read_recovery(&workspace, None).unwrap();
        let make_edit = || ConflictEdit {
            path: path.into(),
            index: original.index_fingerprint.clone().unwrap(),
            disk: original.disk_fingerprint.clone().unwrap(),
            original: original.result.clone().unwrap(),
            proposed: crate::git::conflict::choose_region(
                original.result.as_deref().unwrap(),
                0,
                '2',
            )
            .unwrap(),
        };
        std::fs::write(root.join(path), "newer disk\n").unwrap();
        assert!(
            apply_choice(&mut workspace, make_edit())
                .err()
                .expect("reject a newer disk file")
                .contains("Merged result changed")
        );
        assert!(workspace.project().buffer(path).is_none());
        assert_eq!(
            std::fs::read_to_string(root.join(path)).unwrap(),
            "newer disk\n"
        );

        std::fs::write(root.join(path), original.result.as_ref().unwrap()).unwrap();
        workspace
            .project_mut()
            .open_buffer(path, Actor::local())
            .unwrap();
        workspace
            .project_mut()
            .edit_buffer(path, "newer draft\n".into(), Actor::local())
            .unwrap();
        assert!(
            apply_choice(&mut workspace, make_edit())
                .err()
                .expect("reject a newer buffer")
                .contains("Merged result changed")
        );
        assert_eq!(
            workspace.project().buffer(path).unwrap().content,
            "newer draft\n"
        );

        workspace
            .project_mut()
            .reload_buffer_from_disk(path, Actor::local())
            .unwrap();
        let chosen = apply_choice(&mut workspace, make_edit()).unwrap();
        assert_eq!(chosen.result.as_deref(), Some("ours\n"));
        assert!(chosen.result_dirty);
        assert_eq!(
            std::fs::read_to_string(root.join(path)).unwrap(),
            original.result.as_ref().unwrap().as_str()
        );

        git.stage(&[path.into()]).unwrap();
        assert!(
            apply_choice(&mut workspace, make_edit())
                .err()
                .expect("reject a newer index")
                .contains("Conflict index changed")
        );
        assert_eq!(workspace.project().buffer(path).unwrap().content, "ours\n");
        drop(workspace);
        std::fs::remove_dir_all(root).unwrap();
    }
}
