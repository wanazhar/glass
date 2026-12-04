//! Ordered LSP file operations, simulated before any filesystem mutation.
use super::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone)]
struct Snapshot {
    disk: Option<String>,
    buffer: Option<EditorBuffer>,
}
#[derive(Clone)]
pub(crate) struct Node {
    pub path: String,
    pub content: Option<String>,
    pub origin: Option<String>,
}
pub(crate) struct Plan {
    pub nodes: Vec<Node>,
    original: BTreeMap<String, Snapshot>,
    pub receipt: String,
    #[cfg(test)]
    fail_after_move: bool,
}
impl Plan {
    fn path(project: &ProjectWorkspace, uri: &Value) -> Result<String, String> {
        let uri = url::Url::parse(uri.as_str().ok_or("Missing file operation URI")?)
            .map_err(|e| e.to_string())?;
        if uri.scheme() != "file"
            || uri
                .host_str()
                .is_some_and(|h| !h.is_empty() && h != "localhost")
        {
            return Err("File operations require local file URIs".into());
        }
        let absolute = uri.to_file_path().map_err(|_| "Invalid file URI")?;
        let relative = absolute
            .strip_prefix(project.root())
            .map_err(|_| "File operation escapes the workspace")?;
        if relative
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
            || relative.as_os_str().is_empty()
        {
            return Err("Invalid resource path".into());
        }
        let path = relative
            .to_str()
            .ok_or("Resource path is not UTF-8")?
            .replace(std::path::MAIN_SEPARATOR, "/");
        if path.split('/').any(|p| p == ".git" || p == ".glass") {
            return Err("Resource edits cannot change Git or Glass state".into());
        }
        let mut checked = project.root().to_path_buf();
        for part in relative.components() {
            checked.push(part);
            if fs::symlink_metadata(&checked).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err("Resource edits cannot traverse symlinks".into());
            }
        }
        project
            .resolve_path(&path, true)
            .map_err(|e| e.to_string())?;
        Ok(path)
    }
    fn load(
        project: &ProjectWorkspace,
        path: &str,
        original: &mut BTreeMap<String, Snapshot>,
        nodes: &mut BTreeMap<String, Node>,
    ) -> Result<(), String> {
        if nodes.contains_key(path) {
            return Ok(());
        }
        let disk = match fs::symlink_metadata(project.root.join(path)) {
            Ok(m) if m.is_file() => Some(
                project
                    .read_file_snapshot(path)
                    .map_err(|e| e.to_string())?,
            ),
            Ok(_) => return Err("Resource edits support regular files, not directories".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.to_string()),
        };
        let buffer = project.buffer(path).cloned();
        if let Some(b) = &buffer
            && disk.as_ref().map(|text| hash(text))
                != b.original_exists.then(|| b.original_hash.clone())
        {
            return Err(format!(
                "{path} changed on disk. Reconcile it before refactoring."
            ));
        }
        let content = buffer
            .as_ref()
            .map(|b| b.content.clone())
            .or_else(|| disk.clone());
        nodes.insert(
            path.into(),
            Node {
                path: path.into(),
                origin: content.as_ref().map(|_| path.into()),
                content,
            },
        );
        original.insert(path.into(), Snapshot { disk, buffer });
        Ok(())
    }
    pub fn prepare(project: &ProjectWorkspace, value: &Value) -> Result<Self, String> {
        let value = value.get("result").unwrap_or(value);
        if value.get("changes").is_some() {
            return Err("Resource operations require ordered documentChanges".into());
        }
        let changes = value["documentChanges"]
            .as_array()
            .ok_or("Missing documentChanges")?;
        if changes.len() > 64 {
            return Err("Resource edit exceeds 64 operations".into());
        }
        let mut original = BTreeMap::new();
        let mut nodes = BTreeMap::new();
        for change in changes {
            if let Some(kind) = change["kind"].as_str() {
                match kind {
                    "create" => {
                        let path = Self::path(project, &change["uri"])?;
                        Self::load(project, &path, &mut original, &mut nodes)?;
                        if nodes[&path].content.is_some() {
                            if change
                                .pointer("/options/ignoreIfExists")
                                .and_then(Value::as_bool)
                                == Some(true)
                            {
                                continue;
                            }
                            return Err(format!("Create destination exists: {path}"));
                        }
                        nodes.insert(
                            path.clone(),
                            Node {
                                path,
                                content: Some(String::new()),
                                origin: None,
                            },
                        );
                    }
                    "rename" => {
                        let from = Self::path(project, &change["oldUri"])?;
                        let to = Self::path(project, &change["newUri"])?;
                        Self::load(project, &from, &mut original, &mut nodes)?;
                        Self::load(project, &to, &mut original, &mut nodes)?;
                        if nodes[&to].content.is_some() {
                            if change
                                .pointer("/options/ignoreIfExists")
                                .and_then(Value::as_bool)
                                == Some(true)
                            {
                                continue;
                            }
                            return Err(format!("Rename destination exists: {to}"));
                        }
                        let mut node = nodes.get(&from).cloned().ok_or("Missing rename source")?;
                        if node.content.is_none() {
                            return Err("Rename source does not exist".into());
                        }
                        node.path = to.clone();
                        nodes.insert(to, node);
                        nodes.insert(
                            from.clone(),
                            Node {
                                path: from,
                                content: None,
                                origin: None,
                            },
                        );
                    }
                    "delete" => {
                        let path = Self::path(project, &change["uri"])?;
                        Self::load(project, &path, &mut original, &mut nodes)?;
                        if nodes[&path].content.is_none()
                            && change
                                .pointer("/options/ignoreIfNotExists")
                                .and_then(Value::as_bool)
                                != Some(true)
                        {
                            return Err("Delete source does not exist".into());
                        }
                        nodes.insert(
                            path.clone(),
                            Node {
                                path,
                                content: None,
                                origin: None,
                            },
                        );
                    }
                    _ => return Err("Unsupported resource operation".into()),
                }
            } else {
                let path = Self::path(project, &change["textDocument"]["uri"])?;
                Self::load(project, &path, &mut original, &mut nodes)?;
                let node = nodes.get_mut(&path).unwrap();
                let text = node
                    .content
                    .as_ref()
                    .ok_or("Text edit targets an absent file")?;
                let edits = change["edits"]
                    .as_array()
                    .ok_or("Missing resource text edits")?;
                node.content = Some(crate::development::editor::apply_lsp_text_edits(
                    text, edits,
                )?);
            }
            if nodes.len() > 32
                || nodes
                    .values()
                    .filter_map(|n| n.content.as_ref())
                    .map(String::len)
                    .sum::<usize>()
                    .saturating_add(
                        original
                            .values()
                            .map(|snapshot| {
                                snapshot.disk.as_ref().map_or(0, String::len)
                                    + snapshot
                                        .buffer
                                        .as_ref()
                                        .map_or(0, |buffer| buffer.content.len())
                            })
                            .sum::<usize>(),
                    )
                    > 16 * 1024 * 1024
            {
                return Err("Resource edit exceeds 32 paths or 16 MiB".into());
            }
        }
        for node in nodes.values() {
            if node
                .content
                .as_ref()
                .is_some_and(|s| s.contains('\0') || s.len() > MAX_BUFFER_BYTES)
            {
                return Err("Resource edits require bounded text files".into());
            }
        }
        Ok(Self {
            nodes: nodes.into_values().collect(),
            original,
            receipt: crate::thread_store::random_id("refactor").map_err(|e| e.to_string())?,
            #[cfg(test)]
            fail_after_move: false,
        })
    }
    pub fn original_text(&self, path: &str) -> Option<&str> {
        self.original.get(path).and_then(|s| {
            s.buffer
                .as_ref()
                .map(|b| b.content.as_str())
                .or(s.disk.as_deref())
        })
    }
    pub fn validate(&self, project: &ProjectWorkspace) -> Result<(), String> {
        for (path, snapshot) in &self.original {
            Self::path(
                project,
                &Value::String(
                    url::Url::from_file_path(project.root.join(path))
                        .map_err(|_| "Invalid resource path")?
                        .to_string(),
                ),
            )?;
            let disk = match fs::symlink_metadata(project.root.join(path)) {
                Ok(metadata) if metadata.is_file() => Some(
                    project
                        .read_file_snapshot(path)
                        .map_err(|e| e.to_string())?,
                ),
                Ok(_) => return Err("Resource path is no longer a regular file".into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.to_string()),
            };
            if disk != snapshot.disk
                || project
                    .buffer(path)
                    .map(|b| (&b.content, &b.original_hash, b.original_exists))
                    != snapshot
                        .buffer
                        .as_ref()
                        .map(|b| (&b.content, &b.original_hash, b.original_exists))
            {
                return Err(format!("{path} changed. Request a new resource preview."));
            }
        }
        Ok(())
    }
}
impl ProjectWorkspace {
    pub(crate) fn apply_resource_plan(&mut self, plan: &Plan) -> Result<usize, String> {
        plan.validate(self)?;
        let state = self.root.join(".glass");
        let recovery = state.join("resource-recovery");
        for parent in [&state, &recovery] {
            if fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err("Recovery directory cannot be a symlink".into());
            }
        }
        let directory = recovery.join(&plan.receipt);
        fs::create_dir_all(directory.parent().ok_or("Invalid recovery directory")?)
            .map_err(|e| e.to_string())?;
        fs::create_dir(&directory).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let manifest = serde_json::json!({"version":1,"files":plan.original.iter().map(|(path,s)|serde_json::json!({"path":path,"disk":s.disk,"buffer":s.buffer})).collect::<Vec<_>>()});
        crate::thread_store::write_private_document(
            &directory.join("manifest.json"),
            &directory,
            &serde_json::to_vec(&manifest).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        // Stage every replacement before removing any source. Originals stay in
        // the receipt directory on success and on an interrupted transaction.
        for (i, node) in plan.nodes.iter().enumerate() {
            if let Some(content) = &node.content {
                crate::thread_store::write_private_document(
                    &directory.join(format!("new-{i}")),
                    &directory,
                    content.as_bytes(),
                )
                .map_err(|e| e.to_string())?;
                if let Some(origin) = &node.origin
                    && let Ok(meta) = fs::metadata(self.root.join(origin))
                {
                    fs::set_permissions(directory.join(format!("new-{i}")), meta.permissions())
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        plan.validate(self)?;
        let mut moved = Vec::new();
        let mut installed = BTreeSet::new();
        let result = (|| -> Result<(), String> {
            for (i, node) in plan.nodes.iter().enumerate() {
                if plan.original[&node.path].disk.is_some() {
                    fs::rename(
                        self.root.join(&node.path),
                        directory.join(format!("old-{i}")),
                    )
                    .map_err(|e| e.to_string())?;
                    moved.push(i);
                }
            }
            #[cfg(test)]
            if plan.fail_after_move {
                return Err("Injected installation failure".into());
            }
            for (i, node) in plan.nodes.iter().enumerate() {
                if node.content.is_some() {
                    let target = self.root.join(&node.path);
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    fs::hard_link(directory.join(format!("new-{i}")), &target)
                        .map_err(|e| e.to_string())?;
                    installed.insert(i);
                    fs::remove_file(directory.join(format!("new-{i}")))
                        .map_err(|e| e.to_string())?;
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            for i in installed {
                let node = &plan.nodes[i];
                if fs::read_to_string(self.root.join(&node.path)).ok().as_ref()
                    == node.content.as_ref()
                {
                    let _ = fs::remove_file(self.root.join(&node.path));
                }
            }
            for i in moved.into_iter().rev() {
                let node = &plan.nodes[i];
                if fs::hard_link(
                    directory.join(format!("old-{i}")),
                    self.root.join(&node.path),
                )
                .is_ok()
                {
                    let _ = fs::remove_file(directory.join(format!("old-{i}")));
                }
            }
            return Err(format!(
                "Resource apply failed: {error}. Recovery receipt: {}",
                directory.display()
            ));
        }
        let old_buffers = self.buffers.clone();
        for node in &plan.nodes {
            self.buffers.remove(&node.path);
            self.undo.remove(&node.path);
            self.redo.remove(&node.path);
        }
        for node in &plan.nodes {
            if let Some(text) = &node.content
                && let Some(origin) = &node.origin
                && let Some(mut buffer) = old_buffers.get(origin).cloned()
            {
                buffer.path = node.path.clone();
                buffer.content = text.clone();
                buffer.original_hash = hash(text);
                buffer.original_exists = true;
                buffer.external_change = None;
                buffer.dirty = false;
                buffer.selection = None;
                clamp_editor_position(&mut buffer);
                self.buffers.insert(node.path.clone(), buffer);
            }
        }
        self.revision = self.revision.saturating_add(1);
        self.invalidate_tree_cache();
        self.queue_editor_recovery();
        self.record_as(Actor::local(),DevelopmentEventKind::FileSaved,serde_json::json!({"operation":"resource-refactor","receipt":plan.receipt,"paths":plan.nodes.iter().map(|n|&n.path).collect::<Vec<_>>()})).map_err(|e|e.to_string())?;
        Ok(plan.nodes.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (PathBuf, ProjectWorkspace, Value) {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("resource-edit").unwrap());
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.rs"), "old\n").unwrap();
        fs::write(root.join("b.rs"), "delete me\n").unwrap();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("a.rs", Actor::local()).unwrap();
        project
            .edit_buffer("a.rs", "unsaved\n".into(), Actor::local())
            .unwrap();
        let uri = |path: &str| {
            url::Url::from_file_path(root.join(path))
                .unwrap()
                .to_string()
        };
        let edit = serde_json::json!({"documentChanges":[
            {"kind":"rename","oldUri":uri("a.rs"),"newUri":uri("nested/new.rs")},
            {"textDocument":{"uri":uri("nested/new.rs"),"version":null},"edits":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"newText":"// moved\n"}]},
            {"kind":"create","uri":uri("created.rs")},
            {"textDocument":{"uri":uri("created.rs"),"version":null},"edits":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"newText":"created\n"}]},
            {"kind":"delete","uri":uri("b.rs")}
        ]});
        (root, project, edit)
    }
    #[test]
    fn ordered_resource_edits_move_dirty_buffers_and_keep_recovery_receipts() {
        let (root, mut project, edit) = fixture();
        let plan = Plan::prepare(&project, &edit).unwrap();
        assert!(!root.join("nested/new.rs").exists());
        fs::write(root.join("b.rs"), "external").unwrap();
        assert!(project.apply_resource_plan(&plan).is_err());
        assert!(root.join("a.rs").exists());
        fs::write(root.join("b.rs"), "delete me\n").unwrap();
        project.apply_resource_plan(&plan).unwrap();
        assert!(!root.join("a.rs").exists());
        assert!(!root.join("b.rs").exists());
        assert_eq!(
            fs::read_to_string(root.join("created.rs")).unwrap(),
            "created\n"
        );
        assert_eq!(
            project.buffer("nested/new.rs").unwrap().content,
            "// moved\nunsaved\n"
        );
        assert!(!project.buffer("nested/new.rs").unwrap().dirty);
        let recovery = root.join(".glass/resource-recovery").join(&plan.receipt);
        assert!(recovery.join("manifest.json").exists());
        assert!(
            fs::read_to_string(recovery.join("manifest.json"))
                .unwrap()
                .contains("unsaved")
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn failed_resource_installation_restores_original_files_and_buffers() {
        let (root, mut project, edit) = fixture();
        let mut plan = Plan::prepare(&project, &edit).unwrap();
        plan.fail_after_move = true;
        assert!(
            project
                .apply_resource_plan(&plan)
                .unwrap_err()
                .contains("Recovery receipt")
        );
        assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "old\n");
        assert_eq!(
            fs::read_to_string(root.join("b.rs")).unwrap(),
            "delete me\n"
        );
        assert!(!root.join("created.rs").exists());
        assert_eq!(project.buffer("a.rs").unwrap().content, "unsaved\n");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn resource_paths_reject_escape_and_existing_destinations() {
        let (root, project, _) = fixture();
        let uri = |path: &str| {
            url::Url::from_file_path(root.join(path))
                .unwrap()
                .to_string()
        };
        assert!(
            Plan::prepare(
                &project,
                &serde_json::json!({"documentChanges":[{"kind":"create","uri":uri("../outside") }]})
            )
            .is_err()
        );
        assert!(Plan::prepare(&project,&serde_json::json!({"documentChanges":[{"kind":"rename","oldUri":uri("a.rs"),"newUri":uri("b.rs")}]})).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
