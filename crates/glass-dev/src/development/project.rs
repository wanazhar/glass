mod recovery;
pub(crate) mod resource_edits;
use super::editor::{selection_offsets, text_position_at_offset, text_position_offset};
use super::{
    Actor, DevelopmentError, DevelopmentEventKind, DevelopmentGraph, DevelopmentResult,
    FileListingCoverage, LanguageDiagnostic, LspClient, MAX_BUFFER_BYTES, MAX_FILE_BYTES,
    MAX_FILE_ENTRIES, ProcessManager, ProjectSearchResult, ReplayWindow, SearchHit, SearchKind,
    SemanticBreakpoint, SemanticBreakpointHit, SemanticSnapshot, SourceLocation, Timeline,
    read_bounded_utf8,
};
use crate::development::diff::{ProjectDiff, build_diff};
use crate::development::graph::{LinkEvidence, LinkProvenance, RuntimeLink};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GlassProjectConfig {
    #[serde(default)]
    pub project: ProjectConfig,
    #[serde(default)]
    pub commands: CommandConfig,
    #[serde(default)]
    pub browser: BrowserConfig,
    #[serde(default)]
    pub editor: EditorConfig,
    #[serde(default)]
    pub agent: AgentConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectConfig {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandConfig {
    #[serde(default)]
    pub dev: Option<String>,
    #[serde(default)]
    pub test: Option<String>,
    #[serde(default)]
    pub lint: Option<String>,
    #[serde(default)]
    pub build: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserConfig {
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EditorConfig {
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub save_actions: SaveActionConfig,
    #[serde(default)]
    pub languages: BTreeMap<String, SaveActionConfig>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SaveActionConfig {
    pub format: Option<bool>,
    pub organize_imports: Option<bool>,
    pub server: Option<String>,
    pub tab_size: Option<u8>,
    pub insert_spaces: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentConfig {
    #[serde(default)]
    pub harness: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDetection {
    pub root: PathBuf,
    pub languages: Vec<String>,
    pub package_manager: Option<String>,
    pub framework: Option<String>,
    pub build_system: Option<String>,
    pub formatter: Option<String>,
    /// Installed server names discovered from the project language; this is
    /// informational and never starts an LSP process without explicit config.
    pub lsp_servers: Vec<String>,
    pub git_branch: Option<String>,
    pub dev_command: Option<String>,
    pub test_command: Option<String>,
    pub lint_command: Option<String>,
    pub build_command: Option<String>,
    pub browser_url: Option<String>,
    /// Configured browser URL hints. Detection currently exposes the single
    /// configured URL; it does not infer or launch additional local servers.
    pub local_development_urls: Vec<String>,
    pub editor_engine: Option<String>,
    pub agent_harness: Option<String>,
    pub config_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum FileKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub path: String,
    pub kind: FileKind,
    pub bytes: Option<u64>,
    /// Whether `glass.file.read` can return the file within its bounded read size.
    #[serde(default)]
    pub readable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_status: Option<String>,
    #[serde(default)]
    pub dirty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Actor>,
}

/// Explicit result envelope for a bounded project-tree traversal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTreeResult {
    pub entries: Vec<FileEntry>,
    pub truncated: bool,
    pub limit: usize,
    pub ignored_directories: Vec<String>,
    pub skipped_symlinks: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EditorBuffer {
    pub path: String,
    pub content: String,
    pub original_hash: String,
    #[serde(default = "default_existing_file")]
    pub original_exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_change: Option<ExternalFileSnapshot>,
    pub dirty: bool,
    pub cursor_line: u32,
    pub cursor_column: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<super::TextSelection>,
    pub actor: Actor,
}

fn default_existing_file() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalFileSnapshot {
    pub exists: bool,
    pub content_hash: Option<String>,
    /// Filesystem state has no trustworthy actor record.
    #[serde(default)]
    pub actor: Option<super::Actor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

pub struct ProjectWorkspace {
    root: PathBuf,
    recovery: recovery::Journal,
    detection: ProjectDetection,
    config: GlassProjectConfig,
    buffers: BTreeMap<String, EditorBuffer>,
    undo: BTreeMap<String, Vec<String>>,
    redo: BTreeMap<String, Vec<String>>,
    processes: ProcessManager,
    timeline: Timeline,
    graph: DevelopmentGraph,
    graph_path: PathBuf,
    diagnostics: BTreeMap<String, Vec<LanguageDiagnostic>>,
    language: Option<LspClient>,
    tree_cache: Mutex<Option<(Instant, ProjectTreeResult)>>,
    actors: BTreeMap<String, Actor>,
    actor: Actor,
    revision: u64,
    comments: BTreeMap<String, Vec<super::EditorComment>>,
    proposals: BTreeMap<String, super::EditorProposal>,
    checkpoints: BTreeMap<String, super::EditorCheckpoint>,
    checkpoints_path: PathBuf,
    breakpoints: crate::debug_breakpoints::BreakpointStore,
    next_editor_id: u64,
}

fn clamp_editor_position(buffer: &mut EditorBuffer) {
    let lines = buffer.content.split('\n').collect::<Vec<_>>();
    buffer.cursor_line = buffer.cursor_line.clamp(1, lines.len() as u32);
    let line = lines[(buffer.cursor_line - 1) as usize];
    buffer.cursor_column = buffer
        .cursor_column
        .clamp(1, line.chars().count() as u32 + 1);
    if buffer
        .selection
        .as_ref()
        .is_some_and(|selection| selection_offsets(&buffer.content, selection).is_none())
    {
        buffer.selection = None;
    }
}

impl std::fmt::Debug for ProjectWorkspace {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProjectWorkspace")
            .field("root", &self.root)
            .field("detection", &self.detection)
            .field("buffers", &self.buffers.keys().collect::<Vec<_>>())
            .field("revision", &self.revision)
            .finish()
    }
}

impl ProjectWorkspace {
    /// Read the persisted event feed without opening a workspace or recording
    /// a synthetic `workspaceOpened` event. This keeps monitoring read-only.
    pub fn event_page(
        root: impl AsRef<Path>,
        after_id: Option<&str>,
        limit: usize,
    ) -> DevelopmentResult<super::DevelopmentEventPage> {
        let root = canonical_root(root.as_ref())?;
        Ok(Timeline::for_project(&root)?.events_after(after_id, limit))
    }

    pub fn timeline_snapshot(
        root: impl AsRef<Path>,
    ) -> DevelopmentResult<Vec<super::DevelopmentEvent>> {
        let root = canonical_root(root.as_ref())?;
        Ok(Timeline::for_project(&root)?.events().cloned().collect())
    }

    pub fn open(root: impl AsRef<Path>) -> DevelopmentResult<Self> {
        let root = canonical_root(root.as_ref())?;
        let detection = detect_project(&root)?;
        let config = load_project_config(detection.config_path.as_deref())?;
        let timeline = Timeline::for_project(&root)?;
        let graph_path = timeline.path().with_file_name("graph.json");
        let checkpoints_path = timeline.path().with_file_name("editor-checkpoints.json");
        let breakpoints = crate::debug_breakpoints::BreakpointStore::new(
            timeline.path().parent().expect("project state directory"),
        );
        let graph = DevelopmentGraph::load(&graph_path)?;
        let checkpoints = load_editor_checkpoints(&checkpoints_path)?;
        let comments = comments_from_timeline(&timeline);
        let proposals = proposals_from_timeline(&timeline);
        let next_editor_id = timeline.events().count() as u64 + 1;
        let actor = Actor::local();
        let mut actors = BTreeMap::new();
        actors.insert(actor.id.clone(), actor.clone());
        let embedded = Actor::embedded();
        actors.insert(embedded.id.clone(), embedded);
        for event in timeline.events() {
            if matches!(event.kind, DevelopmentEventKind::ActorJoined) {
                actors.insert(event.actor.id.clone(), event.actor.clone());
            }
        }
        let mut workspace = Self {
            root: root.clone(),
            recovery: recovery::Journal::new(
                timeline.path().parent().unwrap().to_path_buf(),
                root.clone(),
            ),
            detection,
            config,
            buffers: BTreeMap::new(),
            undo: BTreeMap::new(),
            redo: BTreeMap::new(),
            processes: ProcessManager::new(&root),
            timeline,
            graph,
            graph_path,
            diagnostics: BTreeMap::new(),
            language: None,
            tree_cache: Mutex::new(None),
            actors,
            actor,
            revision: 0,
            comments,
            proposals,
            checkpoints,
            checkpoints_path,
            breakpoints,
            next_editor_id,
        };
        let _ = workspace.record(
            DevelopmentEventKind::WorkspaceOpened,
            serde_json::json!({"root": root}),
        );
        workspace.recover_unsaved_buffers();
        Ok(workspace)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn detection(&self) -> &ProjectDetection {
        &self.detection
    }

    pub fn config(&self) -> &GlassProjectConfig {
        &self.config
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    pub fn graph(&self) -> &DevelopmentGraph {
        &self.graph
    }

    pub fn diagnostics(&self) -> &BTreeMap<String, Vec<LanguageDiagnostic>> {
        &self.diagnostics
    }

    fn invalidate_tree_cache(&self) {
        if let Ok(mut cache) = self.tree_cache.lock() {
            *cache = None;
        }
    }

    pub fn actors(&self) -> impl Iterator<Item = &Actor> {
        self.actors.values()
    }

    pub(crate) fn set_buffer_selection(
        &mut self,
        path: &str,
        selection: Option<super::TextSelection>,
        actor: Actor,
    ) -> DevelopmentResult<EditorBuffer> {
        let content = self
            .buffers
            .get(path)
            .map(|buffer| buffer.content.clone())
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        if let Some(selection) = selection.as_ref()
            && (text_position_offset(&content, selection.anchor).is_none()
                || text_position_offset(&content, selection.active).is_none())
        {
            return Err(DevelopmentError::InvalidInput(
                "editor selection positions must be one-based and within the buffer".into(),
            ));
        }
        let buffer = self
            .buffers
            .get_mut(path)
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        buffer.selection = selection;
        buffer.actor = actor;
        Ok(buffer.clone())
    }

    /// Return the selected text from a shared buffer, if the selection is non-empty.
    pub fn selected_editor_text(&self, path: &str) -> DevelopmentResult<Option<String>> {
        let buffer = self
            .buffers
            .get(path)
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        let Some(selection) = buffer.selection.as_ref() else {
            return Ok(None);
        };
        let Some((start, end)) = selection_offsets(&buffer.content, selection) else {
            return Err(DevelopmentError::InvalidInput(
                "editor selection positions must be one-based and within the buffer".into(),
            ));
        };
        if start == end {
            return Ok(None);
        }
        Ok(Some(buffer.content[start..end].to_string()))
    }

    /// Replace the human's current selection and leave the cursor after the replacement.
    pub(crate) fn replace_buffer_selection(
        &mut self,
        path: &str,
        replacement: String,
        actor: Actor,
    ) -> DevelopmentResult<EditorBuffer> {
        let buffer = self
            .buffers
            .get(path)
            .cloned()
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        let selection = buffer.selection.as_ref().ok_or_else(|| {
            DevelopmentError::InvalidInput(format!("editor buffer {path} has no selection"))
        })?;
        let Some((start, end)) = selection_offsets(&buffer.content, selection) else {
            return Err(DevelopmentError::InvalidInput(
                "editor selection positions must be one-based and within the buffer".into(),
            ));
        };
        if start == end {
            return Err(DevelopmentError::InvalidInput(format!(
                "editor buffer {path} has an empty selection"
            )));
        }
        let mut content = buffer.content.clone();
        content.replace_range(start..end, &replacement);
        if content.len() > MAX_BUFFER_BYTES {
            return Err(DevelopmentError::InvalidInput(format!(
                "buffer exceeds the {} byte limit",
                MAX_BUFFER_BYTES
            )));
        }
        let cursor =
            text_position_at_offset(&content, start + replacement.len()).ok_or_else(|| {
                DevelopmentError::InvalidInput(
                    "replacement ended at an invalid UTF-8 boundary".into(),
                )
            })?;
        let revision = self.revision.saturating_add(1);
        let mut updated = buffer.clone();
        updated.content = content;
        updated.dirty = hash(&updated.content) != updated.original_hash;
        updated.cursor_line = cursor.line;
        updated.cursor_column = cursor.column;
        updated.selection = None;
        updated.actor = actor.clone();
        self.record_as(
            actor,
            DevelopmentEventKind::EditorSelectionReplaced,
            serde_json::json!({
                "path": updated.path,
                "revision": revision,
                "contentHash": hash(&updated.content),
                "originalHash": updated.original_hash,
                "dirty": updated.dirty,
                "cursorLine": updated.cursor_line,
                "cursorColumn": updated.cursor_column,
                "selection": updated.selection,
            }),
        )?;

        let mut undo = self.undo.get(path).cloned().unwrap_or_default();
        if undo.len() >= 256 {
            undo.remove(0);
        }
        undo.push(buffer.content);
        self.undo.insert(path.to_string(), undo);
        self.redo.remove(path);
        self.buffers.insert(path.to_string(), updated.clone());
        self.revision = revision;
        self.invalidate_tree_cache();
        self.queue_editor_recovery();
        Ok(updated)
    }

    pub fn editor_comments(&self, path: Option<&str>) -> Vec<super::EditorComment> {
        self.comments
            .values()
            .flat_map(|comments| comments.iter())
            .filter(|comment| path.is_none_or(|path| path == comment.path))
            .cloned()
            .collect()
    }

    pub(crate) fn add_editor_comment(
        &mut self,
        path: &str,
        start_line: u32,
        end_line: u32,
        text: String,
        actor: Actor,
    ) -> DevelopmentResult<super::EditorComment> {
        self.validate_editor_range(path, start_line, end_line)?;
        if text.trim().is_empty() || text.len() > 16 * 1024 {
            return Err(DevelopmentError::InvalidInput(
                "editor comment must contain 1-16384 bytes".into(),
            ));
        }
        let revision = self.bump_editor_revision();
        let comment = super::EditorComment {
            id: self.next_editor_id("comment"),
            path: path.into(),
            start_line,
            end_line,
            text,
            actor: actor.clone(),
            state: super::EditorCommentState::Open,
            created_revision: revision,
            updated_revision: revision,
        };
        self.record_as(
            actor,
            DevelopmentEventKind::EditorCommentAdded,
            serde_json::to_value(&comment)?,
        )?;
        self.comments
            .entry(path.into())
            .or_default()
            .push(comment.clone());
        Ok(comment)
    }

    pub(crate) fn resolve_editor_comment(
        &mut self,
        id: &str,
        actor: Actor,
    ) -> DevelopmentResult<super::EditorComment> {
        let (path, index) = self.find_comment(id)?;
        let current = self
            .comments
            .get(&path)
            .and_then(|comments| comments.get(index))
            .cloned()
            .ok_or_else(|| DevelopmentError::NotFound(format!("comment {id}")))?;
        if current.state == super::EditorCommentState::Resolved {
            return Ok(current);
        }
        let revision = self.bump_editor_revision();
        let comment = self
            .comments
            .get_mut(&path)
            .and_then(|comments| comments.get_mut(index))
            .ok_or_else(|| DevelopmentError::NotFound(format!("comment {id}")))?;
        comment.state = super::EditorCommentState::Resolved;
        comment.updated_revision = revision;
        let result = comment.clone();
        self.record_as(
            actor,
            DevelopmentEventKind::EditorCommentResolved,
            serde_json::to_value(&result)?,
        )?;
        Ok(result)
    }

    pub fn editor_proposals(&self) -> Vec<super::EditorProposal> {
        self.proposals.values().cloned().collect()
    }

    pub(crate) fn propose_editor_change(
        &mut self,
        path: &str,
        original: String,
        proposed: String,
        summary: String,
        actor: Actor,
    ) -> DevelopmentResult<super::EditorProposal> {
        self.validate_editor_path(path)?;
        if original.len() > MAX_BUFFER_BYTES || proposed.len() > MAX_BUFFER_BYTES {
            return Err(DevelopmentError::InvalidInput(format!(
                "editor proposal exceeds the {} byte buffer limit",
                MAX_BUFFER_BYTES
            )));
        }
        if summary.trim().is_empty() || summary.len() > 1024 {
            return Err(DevelopmentError::InvalidInput(
                "editor proposal summary must contain 1-1024 bytes".into(),
            ));
        }
        let current = self.current_editor_content(path)?;
        if current != original {
            return Err(DevelopmentError::Conflict(format!(
                "editor buffer {path} changed before the proposal was created"
            )));
        }
        let revision = self.bump_editor_revision();
        let proposal = super::EditorProposal {
            id: self.next_editor_id("proposal"),
            path: path.into(),
            summary,
            actor: actor.clone(),
            base_hash: hash(&original),
            base_revision: revision,
            original,
            proposed,
            state: super::EditorProposalState::Pending,
            created_revision: revision,
            updated_revision: revision,
        };
        self.record_as(
            actor,
            DevelopmentEventKind::EditorProposalCreated,
            serde_json::to_value(&proposal)?,
        )?;
        self.proposals.insert(proposal.id.clone(), proposal.clone());
        Ok(proposal)
    }

    pub(crate) fn accept_editor_proposal(
        &mut self,
        id: &str,
        actor: Actor,
    ) -> DevelopmentResult<EditorBuffer> {
        let proposal = self
            .proposals
            .get(id)
            .cloned()
            .ok_or_else(|| DevelopmentError::NotFound(format!("proposal {id}")))?;
        if proposal.state != super::EditorProposalState::Pending {
            return Err(DevelopmentError::Conflict(format!(
                "proposal {id} is already {:?}",
                proposal.state
            )));
        }
        let current = self.current_editor_content(&proposal.path)?;
        let already_applied = current == proposal.proposed;
        if hash(&proposal.original) != proposal.base_hash
            || (!already_applied && current != proposal.original)
        {
            let revision = self.bump_editor_revision();
            if let Some(stale) = self.proposals.get_mut(id) {
                stale.state = super::EditorProposalState::Stale;
                stale.updated_revision = revision;
            }
            self.record_as(
                actor,
                DevelopmentEventKind::EditorProposalRejected,
                serde_json::json!({"id": id, "reason": "stale: base content changed"}),
            )?;
            return Err(DevelopmentError::Conflict(format!(
                "proposal {id} is stale because {} changed",
                proposal.path
            )));
        }
        let buffer = if already_applied {
            self.buffer(&proposal.path)
                .cloned()
                .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {}", proposal.path)))?
        } else {
            self.edit_buffer(&proposal.path, proposal.proposed.clone(), actor.clone())
                .map(|_| self.buffer(&proposal.path).cloned())?
                .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {}", proposal.path)))?
        };
        let revision = self.bump_editor_revision();
        if let Some(accepted) = self.proposals.get_mut(id) {
            accepted.state = super::EditorProposalState::Accepted;
            accepted.updated_revision = revision;
        }
        self.record_as(
            actor,
            DevelopmentEventKind::EditorProposalAccepted,
            serde_json::json!({"id": id, "path": proposal.path}),
        )?;
        Ok(buffer)
    }

    pub(crate) fn accept_pending_editor_proposals(
        &mut self,
        actor: Actor,
    ) -> DevelopmentResult<Vec<super::EditorBuffer>> {
        let ids = self
            .proposals
            .values()
            .filter(|proposal| proposal.state == super::EditorProposalState::Pending)
            .map(|proposal| proposal.id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Err(DevelopmentError::NotFound(
                "no pending editor proposals".into(),
            ));
        }
        let mut buffers = Vec::new();
        for id in ids {
            buffers.push(self.accept_editor_proposal(&id, actor.clone())?);
        }
        Ok(buffers)
    }

    pub(crate) fn reject_editor_proposal(
        &mut self,
        id: &str,
        actor: Actor,
    ) -> DevelopmentResult<super::EditorProposal> {
        let current = self
            .proposals
            .get(id)
            .cloned()
            .ok_or_else(|| DevelopmentError::NotFound(format!("proposal {id}")))?;
        if current.state != super::EditorProposalState::Pending {
            return Err(DevelopmentError::Conflict(format!(
                "proposal {id} is already {:?}",
                current.state
            )));
        }
        let revision = self.bump_editor_revision();
        {
            let proposal = self
                .proposals
                .get_mut(id)
                .ok_or_else(|| DevelopmentError::NotFound(format!("proposal {id}")))?;
            proposal.state = super::EditorProposalState::Rejected;
            proposal.updated_revision = revision;
        }
        let result = self
            .proposals
            .get(id)
            .cloned()
            .ok_or_else(|| DevelopmentError::NotFound(format!("proposal {id}")))?;
        if let Ok(current) = self.current_editor_content(&result.path)
            && current != result.original
        {
            let _ = self.edit_buffer(&result.path, result.original.clone(), actor.clone());
        }
        self.record_as(
            actor,
            DevelopmentEventKind::EditorProposalRejected,
            serde_json::to_value(&result)?,
        )?;
        Ok(result)
    }

    pub fn editor_checkpoints(&self) -> Vec<super::EditorCheckpoint> {
        self.checkpoints.values().cloned().collect()
    }

    pub(crate) fn create_editor_checkpoint(
        &mut self,
        name: String,
        actor: Actor,
    ) -> DevelopmentResult<super::EditorCheckpoint> {
        if name.trim().is_empty() || name.len() > 256 {
            return Err(DevelopmentError::InvalidInput(
                "checkpoint name must contain 1-256 bytes".into(),
            ));
        }
        let revision = self.bump_editor_revision();
        let checkpoint = super::EditorCheckpoint {
            id: self.next_editor_id("checkpoint"),
            name,
            actor: actor.clone(),
            revision,
            buffers: self.buffers.values().cloned().collect(),
        };
        self.checkpoints
            .insert(checkpoint.id.clone(), checkpoint.clone());
        self.persist_checkpoints()?;
        self.record_as(
            actor,
            DevelopmentEventKind::EditorCheckpointCreated,
            serde_json::to_value(&checkpoint)?,
        )?;
        Ok(checkpoint)
    }

    pub(crate) fn restore_editor_checkpoint(
        &mut self,
        id: &str,
        actor: Actor,
    ) -> DevelopmentResult<Vec<EditorBuffer>> {
        let checkpoint = self
            .checkpoints
            .get(id)
            .cloned()
            .ok_or_else(|| DevelopmentError::NotFound(format!("checkpoint {id}")))?;
        let mut paths = BTreeSet::new();
        let mut restored_buffers = Vec::with_capacity(checkpoint.buffers.len());
        for mut restored in checkpoint.buffers.iter().cloned() {
            let (_, relative) = self.resolve_path(&restored.path, true)?;
            if relative != restored.path || !paths.insert(relative.clone()) {
                return Err(DevelopmentError::InvalidInput(
                    "checkpoint contains a non-canonical or duplicate buffer path".into(),
                ));
            }
            if restored.content.len() > MAX_BUFFER_BYTES {
                return Err(DevelopmentError::InvalidInput(format!(
                    "checkpoint buffer {} exceeds the {} byte limit",
                    restored.path, MAX_BUFFER_BYTES
                )));
            }
            if restored.original_hash.len() != 64
                || !restored
                    .original_hash
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(DevelopmentError::InvalidInput(format!(
                    "checkpoint buffer {} has an invalid original hash",
                    restored.path
                )));
            }
            restored.original_hash.make_ascii_lowercase();
            let end = text_position_at_offset(&restored.content, restored.content.len())
                .expect("the end of a UTF-8 string is a valid editor position");
            let normalize_position = |position| {
                text_position_offset(&restored.content, position)
                    .and_then(|offset| text_position_at_offset(&restored.content, offset))
                    .unwrap_or(end)
            };
            let cursor = normalize_position(super::TextPosition {
                line: restored.cursor_line,
                column: restored.cursor_column,
            });
            restored.cursor_line = cursor.line;
            restored.cursor_column = cursor.column;
            restored.selection = restored.selection.and_then(|selection| {
                let anchor = text_position_offset(&restored.content, selection.anchor)?;
                let active = text_position_offset(&restored.content, selection.active)?;
                Some(super::TextSelection {
                    anchor: text_position_at_offset(&restored.content, anchor)?,
                    active: text_position_at_offset(&restored.content, active)?,
                })
            });
            restored.dirty = hash(&restored.content) != restored.original_hash;
            restored_buffers.push(restored);
        }

        let revision = self.revision.saturating_add(1);
        let mut undo = self.undo.clone();
        let mut redo = self.redo.clone();
        for restored in &restored_buffers {
            if let Some(current) = self.buffers.get(&restored.path) {
                let history = undo.entry(restored.path.clone()).or_default();
                if history.len() >= 256 {
                    history.remove(0);
                }
                history.push(current.content.clone());
            }
            redo.remove(&restored.path);
        }
        self.record_as(
            actor,
            DevelopmentEventKind::EditorCheckpointRestored,
            serde_json::json!({
                "id": id,
                "revision": revision,
                "buffers": restored_buffers.iter().map(|buffer| serde_json::json!({
                    "path": buffer.path,
                    "contentHash": hash(&buffer.content),
                    "originalHash": buffer.original_hash,
                    "dirty": buffer.dirty,
                    "cursorLine": buffer.cursor_line,
                    "cursorColumn": buffer.cursor_column,
                    "selection": buffer.selection,
                })).collect::<Vec<_>>(),
            }),
        )?;
        for restored in &restored_buffers {
            self.buffers.insert(restored.path.clone(), restored.clone());
        }
        self.undo = undo;
        self.redo = redo;
        self.revision = revision;
        self.invalidate_tree_cache();
        self.queue_editor_recovery();
        Ok(restored_buffers)
    }

    fn validate_editor_path(&self, path: &str) -> DevelopmentResult<()> {
        if self.buffers.contains_key(path) {
            return Ok(());
        }
        self.resolve_path(path, false).map(|_| ())
    }

    fn validate_editor_range(
        &self,
        path: &str,
        start_line: u32,
        end_line: u32,
    ) -> DevelopmentResult<()> {
        self.validate_editor_path(path)?;
        if start_line == 0 || end_line < start_line {
            return Err(DevelopmentError::InvalidInput(
                "editor comment range must be one-based and ordered".into(),
            ));
        }
        let content = self
            .buffers
            .get(path)
            .map(|buffer| buffer.content.clone())
            .map(Ok)
            .unwrap_or_else(|| self.read_file_snapshot(path))?;
        let line_count = content.split('\n').count().max(1) as u32;
        if end_line > line_count {
            return Err(DevelopmentError::InvalidInput(format!(
                "editor comment range ends at line {end_line}, but {path} has {line_count} lines"
            )));
        }
        Ok(())
    }

    fn current_editor_content(&self, path: &str) -> DevelopmentResult<String> {
        self.buffer_or_file_content(path)
    }

    pub(crate) fn buffer_or_file_content(&self, path: &str) -> DevelopmentResult<String> {
        if let Some(buffer) = self.buffers.get(path) {
            return Ok(buffer.content.clone());
        }
        match self.read_file_snapshot(path) {
            Ok(content) => Ok(content),
            Err(DevelopmentError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(String::new())
            }
            Err(error) => Err(error),
        }
    }

    fn find_comment(&self, id: &str) -> DevelopmentResult<(String, usize)> {
        self.comments
            .iter()
            .find_map(|(path, comments)| {
                comments
                    .iter()
                    .position(|comment| comment.id == id)
                    .map(|index| (path.clone(), index))
            })
            .ok_or_else(|| DevelopmentError::NotFound(format!("comment {id}")))
    }

    fn bump_editor_revision(&mut self) -> u64 {
        self.revision = self.revision.saturating_add(1);
        self.revision
    }

    fn next_editor_id(&mut self, kind: &str) -> String {
        let id = format!("{kind}-{}-{}", self.revision, self.next_editor_id);
        self.next_editor_id = self.next_editor_id.saturating_add(1);
        id
    }

    fn persist_checkpoints(&self) -> DevelopmentResult<()> {
        let data = serde_json::to_vec_pretty(&self.checkpoints)?;
        fs::write(&self.checkpoints_path, data)?;
        Ok(())
    }

    pub(crate) fn attach_actor(&mut self, actor: Actor) -> DevelopmentResult<()> {
        if self.actors.len() >= 64 && !self.actors.contains_key(&actor.id) {
            return Err(DevelopmentError::InvalidInput(
                "workspace cannot contain more than 64 actors".into(),
            ));
        }
        self.record_as(
            actor.clone(),
            DevelopmentEventKind::ActorJoined,
            serde_json::json!({"actorId": actor.id.clone()}),
        )?;
        self.actors.insert(actor.id.clone(), actor);
        Ok(())
    }

    pub(crate) fn processes(&mut self) -> &mut ProcessManager {
        &mut self.processes
    }

    pub fn list_files(&self) -> DevelopmentResult<Vec<FileEntry>> {
        Ok(self.list_files_result()?.entries)
    }

    /// Traverse the project with explicit bounds and skip evidence.
    pub fn list_files_result(&self) -> DevelopmentResult<ProjectTreeResult> {
        {
            let cache = self.tree_cache.lock().map_err(|_| {
                DevelopmentError::Conflict("project tree cache is unavailable".into())
            })?;
            if let Some((created, result)) = cache.as_ref()
                && created.elapsed() <= Duration::from_millis(250)
            {
                return Ok(result.clone());
            }
        }
        let mut result = ProjectTreeResult {
            entries: Vec::new(),
            truncated: false,
            limit: MAX_FILE_ENTRIES,
            ignored_directories: Vec::new(),
            skipped_symlinks: 0,
        };
        let (mut file_count, mut tree_entry_count) = (0, 0);
        visit_files(
            &self.root,
            &self.root,
            &mut result,
            &mut file_count,
            &mut tree_entry_count,
        )?;
        let git = git_statuses(&self.root);
        for entry in &mut result.entries {
            entry.git_status = git.get(&entry.path).cloned();
            if let Some(buffer) = self.buffers.get(&entry.path) {
                entry.dirty = buffer.dirty;
                entry.actor = Some(buffer.actor.clone());
            }
        }
        result
            .entries
            .sort_by(|left, right| left.path.cmp(&right.path));
        result.ignored_directories.sort();
        result.ignored_directories.dedup();
        *self.tree_cache.lock().map_err(|_| {
            DevelopmentError::Conflict("project tree cache is unavailable".into())
        })? = Some((Instant::now(), result.clone()));
        Ok(result)
    }

    pub(crate) fn read_file(&mut self, path: &str) -> DevelopmentResult<String> {
        let (_, relative) = self.resolve_path(path, false)?;
        let content = self.read_file_snapshot(path)?;
        self.record(
            DevelopmentEventKind::FileOpened,
            serde_json::json!({"path": relative}),
        )?;
        Ok(content)
    }

    /// Read a confined file without producing one timeline event per file in a
    /// bounded aggregate operation such as project grep.
    pub(crate) fn read_file_snapshot(&self, path: &str) -> DevelopmentResult<String> {
        let (absolute, _) = self.resolve_path(path, false)?;
        read_bounded_utf8(&absolute, MAX_FILE_BYTES, "project file")
    }

    pub(crate) fn open_buffer(
        &mut self,
        path: &str,
        actor: Actor,
    ) -> DevelopmentResult<EditorBuffer> {
        let (_, relative) = self.resolve_path(path, true)?;
        if let Some(existing) = self.buffers.get(&relative) {
            return Ok(existing.clone());
        }
        let content = self.read_file(path)?;
        let buffer = EditorBuffer {
            path: relative.clone(),
            original_hash: hash(&content),
            original_exists: true,
            external_change: None,
            content,
            dirty: false,
            cursor_line: 1,
            cursor_column: 1,
            selection: None,
            actor,
        };
        self.buffers.insert(relative, buffer.clone());
        Ok(buffer)
    }

    pub(crate) fn reload_buffer_from_disk(
        &mut self,
        path: &str,
        actor: Actor,
    ) -> DevelopmentResult<EditorBuffer> {
        let content = self.read_file(path)?;
        let (_, relative) = self.resolve_path(path, false)?;
        let identity = hash(&content);
        let actor = self.buffers.get(&relative).map_or(actor, |buffer| {
            if buffer.original_exists && buffer.original_hash == identity {
                buffer.actor.clone()
            } else {
                super::Actor::unknown_external()
            }
        });
        let buffer = EditorBuffer {
            path: relative.clone(),
            original_hash: identity,
            original_exists: true,
            external_change: None,
            content,
            dirty: false,
            cursor_line: 1,
            cursor_column: 1,
            selection: None,
            actor,
        };
        self.buffers.insert(relative.clone(), buffer.clone());
        self.undo.remove(&relative);
        self.redo.remove(&relative);
        self.queue_editor_recovery();
        Ok(buffer)
    }

    pub fn buffers(&self) -> impl Iterator<Item = &EditorBuffer> {
        self.buffers.values()
    }

    pub(crate) fn close_buffer(&mut self, path: &str) -> DevelopmentResult<EditorBuffer> {
        let (_, relative) = self.resolve_path(path, true)?;
        let buffer = self
            .buffers
            .remove(&relative)
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {relative}")))?;
        self.undo.remove(&relative);
        self.redo.remove(&relative);
        self.revision = self.revision.saturating_add(1);
        self.invalidate_tree_cache();
        self.queue_editor_recovery();
        Ok(buffer)
    }

    /// Reconcile only currently open buffers against their confined paths.
    /// Filesystem observations carry no actor attribution.
    pub(crate) fn reconcile_open_buffers(&mut self) -> DevelopmentResult<bool> {
        let paths = self.buffers.keys().cloned().collect::<Vec<_>>();
        let mut changed = false;
        for path in paths {
            let observed = self.external_snapshot(&path)?;
            let buffer = self.buffers.get_mut(&path).expect("listed buffer exists");
            let same = observed.exists == buffer.original_exists
                && (!observed.exists
                    || observed.content_hash.as_deref() == Some(buffer.original_hash.as_str()));
            if same {
                if buffer.external_change.take().is_some() {
                    changed = true;
                }
            } else if !buffer.dirty {
                if let Some(content) = observed.content.clone() {
                    buffer.content = content;
                    buffer.original_hash = observed.content_hash.clone().unwrap_or_default();
                    buffer.original_exists = true;
                    buffer.dirty = false;
                    buffer.external_change = None;
                    buffer.actor = super::Actor::unknown_external();
                    clamp_editor_position(buffer);
                    changed = true;
                } else {
                    buffer.external_change = Some(observed);
                    changed = true;
                }
            } else if buffer.external_change.as_ref() != Some(&observed) {
                buffer.external_change = Some(observed);
                changed = true;
            }
        }
        Ok(changed)
    }

    fn external_snapshot(&self, path: &str) -> DevelopmentResult<ExternalFileSnapshot> {
        let (absolute, _) = self.resolve_path(path, true)?;
        match read_bounded_utf8(&absolute, MAX_FILE_BYTES, "project file") {
            Ok(content) => Ok(ExternalFileSnapshot {
                exists: true,
                content_hash: Some(hash(&content)),
                actor: None,
                content: Some(content),
            }),
            Err(DevelopmentError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(ExternalFileSnapshot {
                    exists: false,
                    content_hash: None,
                    actor: None,
                    content: None,
                })
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn compare_buffer(&mut self, path: &str) -> DevelopmentResult<ExternalFileSnapshot> {
        self.reconcile_open_buffers()?;
        self.buffers
            .get(path)
            .and_then(|buffer| buffer.external_change.clone())
            .ok_or_else(|| DevelopmentError::NotFound(format!("external change for {path}")))
    }

    pub(crate) fn keep_local_buffer(&mut self, path: &str) -> DevelopmentResult<EditorBuffer> {
        let observed = self.external_snapshot(path)?;
        let buffer = self
            .buffers
            .get_mut(path)
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        buffer.original_exists = observed.exists;
        buffer.original_hash = observed.content_hash.unwrap_or_default();
        buffer.external_change = None;
        buffer.dirty = !observed.exists || hash(&buffer.content) != buffer.original_hash;
        Ok(buffer.clone())
    }

    pub fn buffer(&self, path: &str) -> Option<&EditorBuffer> {
        self.buffers.get(path)
    }

    pub(crate) fn normalize_existing_file_path(&self, path: &str) -> DevelopmentResult<String> {
        self.resolve_path(path, false).map(|(_, relative)| relative)
    }

    fn debug_options_store(&self) -> crate::debug_options::Store {
        crate::debug_options::Store::new(
            self.timeline
                .path()
                .parent()
                .expect("project state directory"),
        )
    }
    pub(crate) fn debug_options(&self) -> DevelopmentResult<crate::debug_options::Options> {
        self.debug_options_store().load()
    }
    pub(crate) fn set_debug_watches(
        &self,
        watches: Vec<String>,
    ) -> DevelopmentResult<crate::debug_options::Options> {
        self.debug_options_store().watches(watches)
    }
    pub(crate) fn set_advanced_debug_settings(
        &self,
        settings: crate::debugger::advanced::Settings,
    ) -> DevelopmentResult<crate::debug_options::Options> {
        self.debug_options_store().advanced(settings)
    }
    pub(crate) fn set_breakpoint_conditions(
        &self,
        path: &str,
        line: u32,
        conditions: crate::debug_options::Conditions,
    ) -> DevelopmentResult<crate::debug_options::Options> {
        let path = self.normalize_existing_file_path(path)?;
        let buffer = self
            .buffer(&path)
            .filter(|buffer| !buffer.dirty)
            .ok_or_else(|| {
                DevelopmentError::InvalidInput(
                    "Save the source buffer before configuring a breakpoint".into(),
                )
            })?;
        if buffer.cursor_line != line {
            return Err(DevelopmentError::Conflict(
                "Cursor moved. Open breakpoint conditions again.".into(),
            ));
        }
        let options = self
            .debug_options_store()
            .condition(path.clone(), line, conditions)?;
        self.breakpoints.ensure(path, line).map_err(|error| {
            DevelopmentError::Config(format!(
                "Conditions saved, but enabling the breakpoint failed: {error}"
            ))
        })?;
        Ok(options)
    }

    pub(crate) fn saved_breakpoints(
        &self,
    ) -> DevelopmentResult<crate::debug_breakpoints::SavedBreakpoints> {
        self.breakpoints.load()
    }

    pub(crate) fn toggle_saved_breakpoint(
        &self,
        path: &str,
        expected_line: Option<u32>,
    ) -> DevelopmentResult<(crate::debug_breakpoints::SavedBreakpoints, bool, u32)> {
        let path = self.normalize_existing_file_path(path)?;
        let buffer = self
            .buffer(&path)
            .filter(|buffer| !buffer.dirty)
            .ok_or_else(|| {
                DevelopmentError::InvalidInput(
                    "open a saved source file to toggle a breakpoint".into(),
                )
            })?;
        let line = buffer.cursor_line;
        if expected_line.is_some_and(|expected| expected != line) {
            return Err(DevelopmentError::Conflict(
                "cursor moved while waiting to toggle the breakpoint".into(),
            ));
        }
        let (saved, added) = self.breakpoints.toggle(path, line)?;
        Ok((saved, added, line))
    }

    pub(crate) fn edit_buffer(
        &mut self,
        path: &str,
        content: String,
        actor: Actor,
    ) -> DevelopmentResult<()> {
        if content.len() > MAX_BUFFER_BYTES {
            return Err(DevelopmentError::InvalidInput(format!(
                "buffer exceeds the {} byte limit",
                MAX_BUFFER_BYTES
            )));
        }
        if !self.buffers.contains_key(path) {
            if self.resolve_path(path, false).is_ok() {
                self.open_buffer(path, actor.clone())?;
            } else {
                let (_, relative) = self.resolve_path(path, true)?;
                self.buffers.insert(
                    relative.clone(),
                    EditorBuffer {
                        path: relative,
                        content: String::new(),
                        original_hash: hash(""),
                        original_exists: false,
                        external_change: None,
                        dirty: false,
                        cursor_line: 1,
                        cursor_column: 1,
                        selection: None,
                        actor: actor.clone(),
                    },
                );
            }
        }
        let buffer = self
            .buffers
            .get_mut(path)
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        let history = self.undo.entry(path.to_string()).or_default();
        if history.len() == 256 {
            history.remove(0);
        }
        history.push(buffer.content.clone());
        self.redo.remove(path);
        buffer.content = content;
        buffer.dirty = hash(&buffer.content) != buffer.original_hash;
        buffer.actor = actor;
        self.revision = self.revision.saturating_add(1);
        self.invalidate_tree_cache();
        self.queue_editor_recovery();
        Ok(())
    }

    pub(crate) fn save_buffer(&mut self, path: &str) -> DevelopmentResult<EditorBuffer> {
        let buffer = self
            .buffers
            .get(path)
            .cloned()
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        self.write_file_expected(
            path,
            &buffer.content,
            buffer.actor.clone(),
            buffer.original_exists,
            &buffer.original_hash,
        )?;
        let mut saved = buffer;
        saved.original_hash = hash(&saved.content);
        saved.original_exists = true;
        saved.external_change = None;
        saved.dirty = false;
        self.buffers.insert(path.into(), saved.clone());
        self.queue_editor_recovery();
        Ok(saved)
    }

    pub(crate) fn undo_buffer(&mut self, path: &str) -> DevelopmentResult<EditorBuffer> {
        let previous = self
            .undo
            .get_mut(path)
            .and_then(Vec::pop)
            .ok_or_else(|| DevelopmentError::NotFound(format!("undo history for {path}")))?;
        let buffer = self
            .buffers
            .get_mut(path)
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        self.redo
            .entry(path.to_string())
            .or_default()
            .push(std::mem::replace(&mut buffer.content, previous));
        buffer.dirty = hash(&buffer.content) != buffer.original_hash;
        self.revision = self.revision.saturating_add(1);
        let result = buffer.clone();
        self.invalidate_tree_cache();
        self.queue_editor_recovery();
        Ok(result)
    }

    pub(crate) fn redo_buffer(&mut self, path: &str) -> DevelopmentResult<EditorBuffer> {
        let next = self
            .redo
            .get_mut(path)
            .and_then(Vec::pop)
            .ok_or_else(|| DevelopmentError::NotFound(format!("redo history for {path}")))?;
        let buffer = self
            .buffers
            .get_mut(path)
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        self.undo
            .entry(path.to_string())
            .or_default()
            .push(std::mem::replace(&mut buffer.content, next));
        buffer.dirty = hash(&buffer.content) != buffer.original_hash;
        self.revision = self.revision.saturating_add(1);
        let result = buffer.clone();
        self.invalidate_tree_cache();
        self.queue_editor_recovery();
        Ok(result)
    }

    pub(crate) fn replace_in_buffer(
        &mut self,
        path: &str,
        needle: &str,
        replacement: &str,
        actor: Actor,
    ) -> DevelopmentResult<usize> {
        if needle.is_empty() {
            return Err(DevelopmentError::InvalidInput(
                "search text must not be empty".into(),
            ));
        }
        if !self.buffers.contains_key(path) {
            self.open_buffer(path, actor.clone())?;
        }
        let current = self
            .buffers
            .get(path)
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?
            .content
            .clone();
        let matches = current.matches(needle).count();
        if matches > 0 {
            self.edit_buffer(path, current.replace(needle, replacement), actor)?;
        }
        Ok(matches)
    }

    pub(crate) fn set_buffer_cursor(
        &mut self,
        path: &str,
        line: u32,
        column: u32,
    ) -> DevelopmentResult<()> {
        if line == 0 || column == 0 {
            return Err(DevelopmentError::InvalidInput(
                "editor cursor positions are one-based".into(),
            ));
        }
        let buffer = self
            .buffers
            .get_mut(path)
            .ok_or_else(|| DevelopmentError::NotFound(format!("buffer {path}")))?;
        buffer.cursor_line = line;
        buffer.cursor_column = column;
        Ok(())
    }

    pub(crate) fn rename_path(
        &mut self,
        from: &str,
        to: &str,
        actor: Actor,
    ) -> DevelopmentResult<()> {
        self.invalidate_tree_cache();
        let (source, source_relative) = self.resolve_path(from, false)?;
        let (destination, destination_relative) = self.resolve_path(to, true)?;
        if destination.exists() {
            return Err(DevelopmentError::Conflict(format!(
                "destination already exists: {to}"
            )));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(source, destination)?;
        if let Some(mut buffer) = self.buffers.remove(&source_relative) {
            buffer.path = destination_relative.clone();
            self.buffers.insert(destination_relative.clone(), buffer);
        }
        if let Some(history) = self.undo.remove(&source_relative) {
            self.undo.insert(destination_relative.clone(), history);
        }
        if let Some(history) = self.redo.remove(&source_relative) {
            self.redo.insert(destination_relative.clone(), history);
        }
        self.revision = self.revision.saturating_add(1);
        self.queue_editor_recovery();
        self.record_as(
            actor,
            DevelopmentEventKind::FileSaved,
            serde_json::json!({"operation": "rename", "from": source_relative, "to": destination_relative}),
        )
    }

    pub(crate) fn create_directory(&mut self, path: &str, actor: Actor) -> DevelopmentResult<()> {
        self.invalidate_tree_cache();
        let (absolute, relative) = self.resolve_path(path, true)?;
        if absolute.exists() {
            return Err(DevelopmentError::Conflict(format!(
                "path already exists: {path}"
            )));
        }
        fs::create_dir_all(&absolute)?;
        self.revision = self.revision.saturating_add(1);
        self.record_as(
            actor,
            DevelopmentEventKind::FileSaved,
            serde_json::json!({"operation": "mkdir", "path": relative}),
        )
    }

    pub(crate) fn delete_path(&mut self, path: &str, actor: Actor) -> DevelopmentResult<()> {
        self.invalidate_tree_cache();
        let (absolute, relative) = self.resolve_path(path, false)?;
        let metadata = fs::symlink_metadata(&absolute)?;
        if metadata.is_dir() {
            if fs::read_dir(&absolute)?.next().is_some() {
                return Err(DevelopmentError::Conflict(format!(
                    "refusing to delete non-empty directory: {path}"
                )));
            }
            fs::remove_dir(&absolute)?;
        } else {
            fs::remove_file(&absolute)?;
        }
        self.buffers.remove(&relative);
        self.undo.remove(&relative);
        self.redo.remove(&relative);
        self.revision = self.revision.saturating_add(1);
        self.queue_editor_recovery();
        self.record_as(
            actor,
            DevelopmentEventKind::FileSaved,
            serde_json::json!({"operation": "delete", "path": relative}),
        )
    }

    pub(crate) fn write_file(
        &mut self,
        path: &str,
        content: &str,
        actor: Actor,
    ) -> DevelopmentResult<()> {
        self.write_file_inner(path, content, actor, None)
    }

    fn write_file_expected(
        &mut self,
        path: &str,
        content: &str,
        actor: Actor,
        expected_exists: bool,
        expected_hash: &str,
    ) -> DevelopmentResult<()> {
        self.write_file_inner(path, content, actor, Some((expected_exists, expected_hash)))
    }

    fn write_file_inner(
        &mut self,
        path: &str,
        content: &str,
        actor: Actor,
        expected: Option<(bool, &str)>,
    ) -> DevelopmentResult<()> {
        self.invalidate_tree_cache();
        if content.len() > MAX_FILE_BYTES {
            return Err(DevelopmentError::InvalidInput(format!(
                "file exceeds the {} byte write limit",
                MAX_FILE_BYTES
            )));
        }
        let (absolute, relative) = self.resolve_path(path, true)?;
        let before_hash = fs::read_to_string(&absolute)
            .ok()
            .map(|existing| hash(&existing));
        let parent = absolute
            .parent()
            .ok_or_else(|| DevelopmentError::InvalidInput("file has no parent".into()))?;
        fs::create_dir_all(parent)?;
        let temporary = absolute.with_extension(format!(
            "glass-tmp-{}-{}",
            std::process::id(),
            self.revision.saturating_add(1)
        ));
        {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temporary)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
        }
        if let Some((expected_exists, expected_hash)) = expected {
            let current = match read_bounded_utf8(&absolute, MAX_FILE_BYTES, "project file") {
                Ok(content) => Some(hash(&content)),
                Err(DevelopmentError::Io(error))
                    if error.kind() == std::io::ErrorKind::NotFound =>
                {
                    None
                }
                Err(error) => {
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
            };
            if current.is_some() != expected_exists
                || current.as_deref() != expected_exists.then_some(expected_hash)
            {
                let _ = fs::remove_file(&temporary);
                return Err(DevelopmentError::Conflict(format!(
                    "{relative} changed on disk before save completed"
                )));
            }
        }
        if let Err(error) = fs::rename(&temporary, &absolute) {
            let _ = fs::remove_file(&temporary);
            return Err(error.into());
        }
        self.revision = self.revision.saturating_add(1);
        self.record_as(
            actor,
            DevelopmentEventKind::FileSaved,
            serde_json::json!({
                "path": relative,
                "bytes": content.len(),
                "beforeHash": before_hash,
                "afterHash": hash(content)
            }),
        )?;
        if self.processes.list_checked()?.iter().any(|process| {
            matches!(process.state, super::ProcessState::Running)
                && (!process.detected_urls.is_empty()
                    || self
                        .detection
                        .dev_command
                        .as_deref()
                        .is_some_and(|command| command == process.command))
        }) {
            self.record(
                DevelopmentEventKind::HmrObserved,
                serde_json::json!({
                    "path": relative,
                    "status": "pending-runtime-observation",
                    "browserUrl": self.detection.browser_url
                }),
            )?;
        }
        Ok(())
    }

    pub(crate) fn start_process(
        &mut self,
        name: &str,
        command: &str,
    ) -> DevelopmentResult<super::ProcessSnapshot> {
        let snapshot = self.processes.start(name, command)?;
        self.revision = self.revision.saturating_add(1);
        self.record(
            DevelopmentEventKind::ProcessStarted,
            serde_json::json!({
                "name": name,
                "commandBytes": command.len(),
                "commandSha256": hash(command),
                "pid": snapshot.pid
            }),
        )?;
        Ok(snapshot)
    }

    pub(crate) fn stop_process(&mut self, name: &str) -> DevelopmentResult<super::ProcessSnapshot> {
        let snapshot = self.processes.stop(name)?;
        self.revision = self.revision.saturating_add(1);
        self.record(
            DevelopmentEventKind::ProcessExited,
            serde_json::json!({"name": name, "state": snapshot.state}),
        )?;
        Ok(snapshot)
    }

    pub(crate) fn run_verification(
        &mut self,
        name: &str,
        command: &str,
        timeout: Duration,
    ) -> DevelopmentResult<super::ProcessSnapshot> {
        self.record(
            DevelopmentEventKind::TestStarted,
            serde_json::json!({
                "name": name,
                "commandBytes": command.len(),
                "commandSha256": hash(command)
            }),
        )?;
        #[cfg(windows)]
        {
            let snapshot = self.processes.run_bounded(name, command, timeout)?;
            self.record(
                DevelopmentEventKind::TestCompleted,
                serde_json::json!({
                    "name": name,
                    "state": snapshot.state,
                    "outputBytes": snapshot.output.len(),
                    "outputSha256": hash(&snapshot.output)
                }),
            )?;
            return Ok(snapshot);
        }
        #[cfg(not(windows))]
        self.start_process(name, command)?;
        #[cfg(not(windows))]
        self.processes.close_input(name)?;
        #[cfg(not(windows))]
        let deadline = Instant::now() + timeout;
        #[cfg(not(windows))]
        let snapshot = loop {
            let snapshot = self
                .processes
                .poll()?
                .into_iter()
                .find(|snapshot| snapshot.name == name)
                .ok_or_else(|| DevelopmentError::NotFound(format!("process {name}")))?;
            if !matches!(snapshot.state, super::ProcessState::Running) {
                break snapshot;
            }
            if Instant::now() >= deadline {
                self.stop_process(name)?;
                self.record(
                    DevelopmentEventKind::TestCompleted,
                    serde_json::json!({"name": name, "status": "timeout"}),
                )?;
                return Err(DevelopmentError::Process(format!(
                    "verification {name} exceeded {} seconds",
                    timeout.as_secs()
                )));
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        #[cfg(not(windows))]
        self.record(
            DevelopmentEventKind::TestCompleted,
            serde_json::json!({
                "name": name,
                "state": snapshot.state,
                "outputBytes": snapshot.output.len(),
                "outputSha256": hash(&snapshot.output)
            }),
        )?;
        #[cfg(not(windows))]
        Ok(snapshot)
    }

    pub(crate) fn run_command_to_completion(
        &mut self,
        name: &str,
        command: &str,
        timeout: Duration,
    ) -> DevelopmentResult<super::ProcessSnapshot> {
        #[cfg(windows)]
        return self.processes.run_bounded(name, command, timeout);

        #[cfg(not(windows))]
        self.start_process(name, command)?;
        #[cfg(not(windows))]
        self.processes.close_input(name)?;
        #[cfg(not(windows))]
        let deadline = Instant::now() + timeout;
        #[cfg(not(windows))]
        loop {
            let snapshot = self
                .processes
                .poll()?
                .into_iter()
                .find(|snapshot| snapshot.name == name)
                .ok_or_else(|| DevelopmentError::NotFound(format!("process {name}")))?;
            if !matches!(snapshot.state, super::ProcessState::Running) {
                self.record(
                    DevelopmentEventKind::ProcessExited,
                    serde_json::json!({
                        "name": name,
                        "state": snapshot.state,
                        "outputBytes": snapshot.output.len(),
                        "outputSha256": hash(&snapshot.output)
                    }),
                )?;
                return Ok(snapshot);
            }
            if Instant::now() >= deadline {
                self.stop_process(name)?;
                return Err(DevelopmentError::Process(format!(
                    "command {name} exceeded {} seconds",
                    timeout.as_secs()
                )));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Record a live-update proof only after a browser consumer has observed a
    /// strictly newer semantic revision. This keeps HMR/build claims tied to
    /// caller-supplied browser evidence instead of treating a file save as
    /// proof that the running application changed.
    #[allow(dead_code)]
    pub(crate) fn confirm_live_update(
        &mut self,
        source_path: &str,
        before_revision: u64,
        after_revision: u64,
        semantic_changes: usize,
        actor: Actor,
    ) -> DevelopmentResult<()> {
        self.resolve_path(source_path, false)?;
        if after_revision <= before_revision {
            return Err(DevelopmentError::InvalidInput(
                "live update proof requires a newer browser revision".into(),
            ));
        }
        self.record_as(
            actor,
            DevelopmentEventKind::HmrObserved,
            serde_json::json!({
                "sourcePath": source_path,
                "status": "confirmed-runtime-observation",
                "beforeBrowserRevision": before_revision,
                "afterBrowserRevision": after_revision,
                "semanticChanges": semantic_changes,
            }),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn link_runtime_source(
        &mut self,
        entity_id: &str,
        path: &str,
        start_line: u32,
        end_line: u32,
        provenance: LinkProvenance,
        detail: &str,
        confidence: f32,
        actor: Actor,
    ) -> DevelopmentResult<RuntimeLink> {
        let (_, relative) = self.resolve_path(path, false)?;
        let link = RuntimeLink {
            entity_id: entity_id.into(),
            source: SourceLocation::new(relative, start_line, end_line)?,
            evidence: LinkEvidence {
                provenance,
                detail: detail.into(),
                confidence,
            },
        };
        self.graph.link(link.clone())?;
        self.graph.save(&self.graph_path)?;
        self.revision = self.revision.saturating_add(1);
        self.record_as(
            actor,
            DevelopmentEventKind::SourceRuntimeLinked,
            serde_json::to_value(&link)?,
        )?;
        Ok(link)
    }

    pub(crate) fn diff(&mut self) -> DevelopmentResult<ProjectDiff> {
        build_diff(&self.root, &self.timeline, &self.graph, &mut self.processes)
    }

    pub(crate) fn discover_runtime_links(&mut self) -> DevelopmentResult<Vec<RuntimeLink>> {
        let mut candidate = self.graph.clone();
        let discovered = candidate.discover_explicit_markers(&self.root)?;
        candidate.save(&self.graph_path)?;
        self.graph = candidate;
        for link in &discovered {
            self.record(
                DevelopmentEventKind::SourceRuntimeLinked,
                serde_json::to_value(link)?,
            )?;
        }
        if !discovered.is_empty() {
            self.revision = self.revision.saturating_add(1);
        }
        Ok(discovered)
    }

    pub(crate) fn publish_rust_diagnostics(
        &mut self,
        path: &str,
    ) -> DevelopmentResult<Vec<LanguageDiagnostic>> {
        if self.language.is_none() {
            self.language = Some(LspClient::rust_analyzer(&self.root)?);
        }
        let diagnostics = self
            .language
            .as_mut()
            .expect("language client initialized")
            .diagnostics(path)?;
        self.publish_diagnostics(path, diagnostics.clone())?;
        Ok(diagnostics)
    }

    pub(crate) fn publish_diagnostics(
        &mut self,
        path: &str,
        diagnostics: Vec<LanguageDiagnostic>,
    ) -> DevelopmentResult<()> {
        let (_, relative) = self.resolve_path(path, false)?;
        self.diagnostics
            .insert(relative.clone(), diagnostics.clone());
        self.record(
            DevelopmentEventKind::DiagnosticsPublished,
            serde_json::json!({"path": relative, "count": diagnostics.len(), "diagnostics": diagnostics}),
        )?;
        Ok(())
    }

    pub(crate) fn evaluate_semantic_breakpoints(
        &mut self,
        breakpoints: &[SemanticBreakpoint],
        before: &SemanticSnapshot,
        after: &SemanticSnapshot,
    ) -> DevelopmentResult<Vec<SemanticBreakpointHit>> {
        let hits = super::evaluate_breakpoints(breakpoints, before, after, &self.graph);
        for hit in &hits {
            self.record(
                DevelopmentEventKind::SemanticBreakpointHit,
                serde_json::to_value(hit)?,
            )?;
        }
        Ok(hits)
    }

    pub fn replay(&self, start: usize, limit: usize) -> DevelopmentResult<ReplayWindow> {
        super::replay(&self.timeline, start, limit)
    }

    pub(crate) fn search(
        &mut self,
        query: &str,
        limit: usize,
    ) -> DevelopmentResult<ProjectSearchResult> {
        if query.trim().is_empty() || query.len() > 256 || limit == 0 || limit > 256 {
            return Err(DevelopmentError::InvalidInput(
                "search requires a 1-256 byte query and a 1-256 result limit".into(),
            ));
        }
        let tree = self.list_files_result()?;
        let file_listing = FileListingCoverage {
            truncated: tree.truncated,
            limit: tree.limit,
            ignored_directories: tree.ignored_directories,
            skipped_symlinks: tree.skipped_symlinks,
        };
        let mut hits = Vec::new();
        for file in tree.entries {
            if let Some(score) = super::fuzzy_score(query, &file.path) {
                hits.push(SearchHit {
                    kind: SearchKind::File,
                    label: file.path,
                    detail: file.git_status.unwrap_or_else(|| "project file".into()),
                    score,
                });
            }
        }
        for entity in self.graph.links.keys() {
            if let Some(score) = super::fuzzy_score(query, entity) {
                hits.push(SearchHit {
                    kind: SearchKind::BrowserEntity,
                    label: entity.clone(),
                    detail: "runtime/source graph entity".into(),
                    score,
                });
            }
        }
        for process in self.processes.list_checked()? {
            if let Some(score) = super::fuzzy_score(query, &process.name) {
                hits.push(SearchHit {
                    kind: SearchKind::Process,
                    label: process.name,
                    detail: format!("{:?}", process.state),
                    score,
                });
            }
        }
        for event in self.timeline.events() {
            let label = format!("{:?}", event.kind);
            if let Some(score) = super::fuzzy_score(query, &label) {
                hits.push(SearchHit {
                    kind: SearchKind::Event,
                    label,
                    detail: event.id.clone(),
                    score,
                });
            }
        }
        for command in [
            "project files",
            "project open",
            "project diagnostics",
            "project run",
            "project diff",
            "project timeline",
            "project replay",
            "project graph",
            "project experiment",
            "project neovim",
            "agent prompt",
        ] {
            if let Some(score) = super::fuzzy_score(query, command) {
                hits.push(SearchHit {
                    kind: SearchKind::Command,
                    label: command.into(),
                    detail: "command palette".into(),
                    score,
                });
            }
        }
        Ok(ProjectSearchResult {
            hits: super::rank(hits, limit),
            file_listing,
        })
    }

    pub(crate) fn record(
        &mut self,
        kind: DevelopmentEventKind,
        payload: serde_json::Value,
    ) -> DevelopmentResult<()> {
        self.record_as(self.actor.clone(), kind, payload)
    }

    pub(crate) fn record_as(
        &mut self,
        actor: Actor,
        kind: DevelopmentEventKind,
        payload: serde_json::Value,
    ) -> DevelopmentResult<()> {
        self.timeline
            .record(actor, kind, self.root.display().to_string(), payload)?;
        Ok(())
    }

    fn resolve_path(
        &self,
        input: &str,
        allow_missing: bool,
    ) -> DevelopmentResult<(PathBuf, String)> {
        if input.is_empty() || input.len() > 512 {
            return Err(DevelopmentError::InvalidInput(
                "relative path must be 1-512 bytes".into(),
            ));
        }
        let path = Path::new(input);
        if path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(DevelopmentError::PathOutsideWorkspace(path.to_path_buf()));
        }
        let candidate = self.root.join(path);
        let mut existing_parent = candidate
            .parent()
            .ok_or_else(|| DevelopmentError::InvalidInput("path has no parent".into()))?;
        while !existing_parent.exists() {
            existing_parent = existing_parent
                .parent()
                .ok_or_else(|| DevelopmentError::PathOutsideWorkspace(candidate.clone()))?;
        }
        let canonical_parent = fs::canonicalize(existing_parent)?;
        if !canonical_parent.starts_with(&self.root) {
            return Err(DevelopmentError::PathOutsideWorkspace(candidate));
        }
        if candidate.exists() {
            let canonical = fs::canonicalize(&candidate)?;
            if !canonical.starts_with(&self.root) {
                return Err(DevelopmentError::PathOutsideWorkspace(candidate));
            }
        } else if !allow_missing {
            return Err(DevelopmentError::NotFound(input.into()));
        }
        Ok((candidate, portable_relative_path(path)))
    }
}

fn portable_relative_path(path: &Path) -> String {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn load_editor_checkpoints(
    path: &Path,
) -> DevelopmentResult<BTreeMap<String, super::EditorCheckpoint>> {
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let data = read_bounded_utf8(path, MAX_FILE_BYTES, "editor checkpoints")?.into_bytes();
    serde_json::from_slice(&data)
        .map_err(|error| DevelopmentError::Config(format!("invalid editor checkpoints: {error}")))
}

fn comments_from_timeline(timeline: &Timeline) -> BTreeMap<String, Vec<super::EditorComment>> {
    let mut comments: BTreeMap<String, Vec<super::EditorComment>> = BTreeMap::new();
    for event in timeline.events() {
        match event.kind {
            DevelopmentEventKind::EditorCommentAdded => {
                if let Ok(comment) =
                    serde_json::from_value::<super::EditorComment>(event.payload.clone())
                {
                    comments
                        .entry(comment.path.clone())
                        .or_default()
                        .push(comment);
                }
            }
            DevelopmentEventKind::EditorCommentResolved => {
                let Some(id) = event.payload.get("id").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                for comment in comments.values_mut().flat_map(|items| items.iter_mut()) {
                    if comment.id == id {
                        comment.state = super::EditorCommentState::Resolved;
                        if let Some(revision) = event
                            .payload
                            .get("updatedRevision")
                            .and_then(serde_json::Value::as_u64)
                        {
                            comment.updated_revision = revision;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    comments
}

fn proposals_from_timeline(timeline: &Timeline) -> BTreeMap<String, super::EditorProposal> {
    let mut proposals = BTreeMap::new();
    for event in timeline.events() {
        match event.kind {
            DevelopmentEventKind::EditorProposalCreated => {
                if let Ok(proposal) =
                    serde_json::from_value::<super::EditorProposal>(event.payload.clone())
                {
                    proposals.insert(proposal.id.clone(), proposal);
                }
            }
            DevelopmentEventKind::EditorProposalAccepted
            | DevelopmentEventKind::EditorProposalRejected => {
                let Some(id) = event.payload.get("id").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                if let Some(proposal) = proposals.get_mut(id) {
                    proposal.state =
                        if matches!(event.kind, DevelopmentEventKind::EditorProposalAccepted) {
                            super::EditorProposalState::Accepted
                        } else if event
                            .payload
                            .get("reason")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|reason| reason.contains("stale"))
                        {
                            super::EditorProposalState::Stale
                        } else {
                            super::EditorProposalState::Rejected
                        };
                }
            }
            _ => {}
        }
    }
    proposals
}

pub fn detect_project(root: impl AsRef<Path>) -> DevelopmentResult<ProjectDetection> {
    let root = canonical_root(root.as_ref())?;
    let config_path = [root.join("glass.toml"), root.join(".glass.toml")]
        .into_iter()
        .find(|path| path.is_file());
    let mut languages = Vec::new();
    if root.join("Cargo.toml").is_file() {
        languages.push("Rust".into());
    }
    if root.join("package.json").is_file() {
        languages.push("JavaScript/TypeScript".into());
    }
    if root.join("pyproject.toml").is_file() || root.join("requirements.txt").is_file() {
        languages.push("Python".into());
    }
    if root.join("go.mod").is_file() {
        languages.push("Go".into());
    }
    let package_manager = if root.join("pnpm-lock.yaml").is_file() {
        Some("pnpm".into())
    } else if root.join("yarn.lock").is_file() {
        Some("yarn".into())
    } else if root.join("bun.lockb").is_file() || root.join("bun.lock").is_file() {
        Some("bun".into())
    } else if root.join("package-lock.json").is_file() {
        Some("npm".into())
    } else if root.join("Cargo.lock").is_file() {
        Some("cargo".into())
    } else {
        None
    };
    let framework = detect_framework(&root);
    let config = load_project_config(config_path.as_deref())?;
    let defaults = default_commands(&root, package_manager.as_deref());
    let build_system = if root.join("Cargo.toml").is_file() {
        Some("cargo".into())
    } else if root.join("package.json").is_file() {
        Some(package_manager.clone().unwrap_or_else(|| "npm".into()))
    } else if root.join("pyproject.toml").is_file() {
        Some("pyproject".into())
    } else if root.join("go.mod").is_file() {
        Some("go".into())
    } else {
        None
    };
    let formatter = if root.join("Cargo.toml").is_file() {
        Some("rustfmt".into())
    } else if root.join("package.json").is_file() {
        Some("prettier".into())
    } else if root.join("pyproject.toml").is_file() {
        Some("ruff format".into())
    } else if root.join("go.mod").is_file() {
        Some("gofmt".into())
    } else {
        None
    };
    let lsp_servers = [
        ("Rust", "rust-analyzer"),
        ("JavaScript/TypeScript", "typescript-language-server"),
        ("Python", "pyright-langserver"),
        ("Go", "gopls"),
    ]
    .into_iter()
    .filter(|(language, server)| {
        languages.iter().any(|value| value == language) && command_available(server)
    })
    .map(|(_, server)| server.to_string())
    .collect();
    let browser_url = config.browser.url;
    let local_development_urls = browser_url.iter().cloned().collect();
    Ok(ProjectDetection {
        root: root.clone(),
        languages,
        package_manager,
        framework,
        build_system,
        formatter,
        lsp_servers,
        git_branch: git_branch(&root),
        dev_command: config.commands.dev.or(defaults.0),
        test_command: config.commands.test.or(defaults.1),
        lint_command: config.commands.lint.or(defaults.2),
        build_command: config.commands.build.or(defaults.3),
        browser_url,
        local_development_urls,
        editor_engine: config.editor.engine,
        agent_harness: config.agent.harness,
        config_path,
    })
}

fn load_project_config(path: Option<&Path>) -> DevelopmentResult<GlassProjectConfig> {
    path.map(read_project_config_text)
        .transpose()?
        .map(|text| {
            toml::from_str::<GlassProjectConfig>(&text)
                .map_err(|error| DevelopmentError::Config(error.to_string()))
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

fn read_project_config_text(path: &Path) -> DevelopmentResult<String> {
    let file = fs::File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(DevelopmentError::InvalidInput(
            "project configuration is not a regular file".into(),
        ));
    }
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(DevelopmentError::InvalidInput(format!(
            "project configuration exceeds the {MAX_FILE_BYTES} byte limit"
        )));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(DevelopmentError::InvalidInput(format!(
            "project configuration exceeds the {MAX_FILE_BYTES} byte limit"
        )));
    }
    String::from_utf8(bytes).map_err(|_| {
        DevelopmentError::InvalidInput("project configuration is not valid UTF-8".into())
    })
}

pub(crate) fn canonical_root(root: &Path) -> DevelopmentResult<PathBuf> {
    let root = if root.is_file() {
        root.parent().unwrap_or(root)
    } else {
        root
    };
    let root = fs::canonicalize(root)?;
    if !root.is_dir() {
        return Err(DevelopmentError::InvalidInput(
            "project root must be a directory".into(),
        ));
    }
    Ok(root)
}

fn visit_files(
    root: &Path,
    current: &Path,
    result: &mut ProjectTreeResult,
    file_count: &mut usize,
    tree_entry_count: &mut usize,
) -> DevelopmentResult<()> {
    const MAX_TREE_ENTRIES: usize = MAX_FILE_ENTRIES * 2;
    if *file_count >= MAX_FILE_ENTRIES || *tree_entry_count >= MAX_TREE_ENTRIES {
        result.truncated = true;
        return Ok(());
    }
    let mut children =
        fs::read_dir(current).map(|entries| entries.collect::<Result<Vec<_>, _>>())??;
    children.sort_by_key(|entry| entry.file_name());
    for entry in children {
        if *file_count >= MAX_FILE_ENTRIES || *tree_entry_count >= MAX_TREE_ENTRIES {
            result.truncated = true;
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" || name == "target" || name == "node_modules" || name == ".glass" {
            result.ignored_directories.push(name);
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            result.skipped_symlinks = result.skipped_symlinks.saturating_add(1);
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| DevelopmentError::PathOutsideWorkspace(path.clone()))?;
        let relative = portable_relative_path(relative);
        if metadata.is_dir() {
            result.entries.push(FileEntry {
                path: relative,
                kind: FileKind::Directory,
                bytes: None,
                readable: false,
                git_status: None,
                dirty: false,
                actor: None,
            });
            *tree_entry_count += 1;
            visit_files(root, &path, result, file_count, tree_entry_count)?;
        } else if metadata.is_file() {
            result.entries.push(FileEntry {
                path: relative,
                kind: FileKind::File,
                bytes: Some(metadata.len()),
                readable: metadata.len() <= MAX_FILE_BYTES as u64,
                git_status: None,
                dirty: false,
                actor: None,
            });
            *file_count += 1;
            *tree_entry_count += 1;
        }
    }
    Ok(())
}

fn hash(content: &str) -> String {
    Sha256::digest(content.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn git_branch(root: &Path) -> Option<String> {
    crate::git::git_command(root)
        .args([
            "-c",
            "alias.rev-parse=",
            "rev-parse",
            "--abbrev-ref",
            "HEAD",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|branch| branch.trim().to_string())
        .filter(|branch| !branch.is_empty())
}

fn git_statuses(root: &Path) -> BTreeMap<String, String> {
    let Ok(service) = crate::git::GitService::open(root) else {
        return BTreeMap::new();
    };
    let Ok(status) = service.status() else {
        return BTreeMap::new();
    };
    status
        .entries
        .into_iter()
        .map(|entry| {
            let value = if entry.untracked {
                "??".to_string()
            } else {
                format!("{}{}", entry.index_status, entry.worktree_status)
                    .trim()
                    .to_string()
            };
            (entry.path, value)
        })
        .collect()
}

fn detect_framework(root: &Path) -> Option<String> {
    if let Ok(package) = read_bounded_utf8(
        &root.join("package.json"),
        MAX_FILE_BYTES,
        "package manifest",
    ) && let Ok(value) = serde_json::from_str::<serde_json::Value>(&package)
    {
        let dependencies = value
            .get("dependencies")
            .and_then(serde_json::Value::as_object);
        let dev_dependencies = value
            .get("devDependencies")
            .and_then(serde_json::Value::as_object);
        if let Some(framework) =
            ["next", "vite", "react", "vue", "svelte"]
                .into_iter()
                .find(|framework| {
                    dependencies.is_some_and(|values| values.contains_key(*framework))
                        || dev_dependencies.is_some_and(|values| values.contains_key(*framework))
                })
        {
            return Some(framework.into());
        }
    }
    let python = read_bounded_utf8(
        &root.join("pyproject.toml"),
        MAX_FILE_BYTES,
        "Python project manifest",
    )
    .or_else(|_| {
        read_bounded_utf8(
            &root.join("requirements.txt"),
            MAX_FILE_BYTES,
            "Python requirements",
        )
    })
    .unwrap_or_default()
    .to_ascii_lowercase();
    ["django", "flask", "fastapi"]
        .into_iter()
        .find(|framework| python.contains(framework))
        .map(str::to_string)
}

fn default_commands(
    root: &Path,
    package_manager: Option<&str>,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    if root.join("Cargo.toml").is_file() {
        return (
            None,
            Some("cargo test".into()),
            Some("cargo clippy --all-targets --all-features -- -D warnings".into()),
            Some("cargo build".into()),
        );
    }
    if root.join("package.json").is_file() {
        let manager = package_manager.unwrap_or("npm");
        let package = read_bounded_utf8(
            &root.join("package.json"),
            MAX_FILE_BYTES,
            "package manifest",
        )
        .ok()
        .and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok());
        let command = |script: &str| {
            package
                .as_ref()
                .and_then(|value| value.pointer(&format!("/scripts/{script}")))
                .and_then(serde_json::Value::as_str)
                .map(|_| format!("{manager} run {script}"))
        };
        return (
            command("dev"),
            command("test"),
            command("lint"),
            command("build"),
        );
    }
    if root.join("pyproject.toml").is_file() {
        return (
            None,
            Some("python -m pytest".into()),
            Some("ruff check .".into()),
            None,
        );
    }
    if root.join("go.mod").is_file() {
        return (
            None,
            Some("go test ./...".into()),
            Some("go vet ./...".into()),
            Some("go build ./...".into()),
        );
    }
    (None, None, None, None)
}

fn command_available(command: &str) -> bool {
    Command::new(command)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fixture() -> PathBuf {
        static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "glass-project-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n",
        )
        .unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        root
    }

    #[test]
    fn project_config_is_bounded_before_toml_parsing() {
        let root = fixture();
        let path = root.join("glass.toml");
        fs::write(&path, vec![b' '; MAX_FILE_BYTES + 1]).unwrap();

        let error = load_project_config(Some(&path)).expect_err("oversized config is rejected");

        assert!(error.to_string().contains("project configuration exceeds"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn editor_checkpoint_reader_rejects_oversized_json_before_parsing() {
        let root = fixture();
        let path = root.join("editor-checkpoints.json");
        fs::write(&path, vec![b' '; MAX_FILE_BYTES + 1]).unwrap();
        let error = load_editor_checkpoints(&path).expect_err("oversized checkpoint file");
        assert!(error.to_string().contains("editor checkpoints exceeds"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn framework_detection_ignores_oversized_package_manifests() {
        let root = fixture();
        fs::write(root.join("package.json"), vec![b' '; MAX_FILE_BYTES + 1]).unwrap();
        assert_eq!(detect_framework(&root), None);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn opening_a_path_alias_reuses_the_existing_dirty_buffer() {
        let root = fixture();
        let original = "fn main() {}\n";
        let unsaved = "fn main() { /* unsaved */ }\n";
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        project
            .edit_buffer("src/main.rs", unsaved.into(), Actor::local())
            .unwrap();

        let reopened = project
            .open_buffer("src/./main.rs", Actor::local())
            .unwrap();

        assert_eq!(reopened.path, "src/main.rs");
        assert!(reopened.dirty);
        assert_eq!(reopened.content, unsaved);
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            original
        );
        assert_eq!(
            project
                .normalize_existing_file_path("src/./main.rs")
                .unwrap(),
            "src/main.rs"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reconciliation_refreshes_clean_and_preserves_dirty_with_compare_reload_keep_local() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project
            .open_buffer("src/main.rs", Actor::embedded())
            .unwrap();
        fs::write(root.join("src/main.rs"), "fn external() {}\n").unwrap();
        assert!(project.reconcile_open_buffers().unwrap());
        assert_eq!(
            project.buffer("src/main.rs").unwrap().content,
            "fn external() {}\n"
        );
        assert!(!project.buffer("src/main.rs").unwrap().dirty);
        assert_eq!(
            project.buffer("src/main.rs").unwrap().actor.kind,
            super::super::events::ActorKind::Unknown
        );

        project
            .edit_buffer("src/main.rs", "fn local() {}\n".into(), Actor::local())
            .unwrap();
        fs::write(root.join("src/main.rs"), "fn changed_again() {}\n").unwrap();
        project.reconcile_open_buffers().unwrap();
        let observed = project.compare_buffer("src/main.rs").unwrap();
        assert_eq!(observed.content.as_deref(), Some("fn changed_again() {}\n"));
        assert_eq!(observed.actor, None);
        assert_eq!(
            project.buffer("src/main.rs").unwrap().content,
            "fn local() {}\n"
        );
        project.keep_local_buffer("src/main.rs").unwrap();
        assert!(project.buffer("src/main.rs").unwrap().dirty);
        project.save_buffer("src/main.rs").unwrap();
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "fn local() {}\n"
        );

        fs::write(root.join("src/main.rs"), "fn reloaded() {}\n").unwrap();
        project.reconcile_open_buffers().unwrap();
        project
            .reload_buffer_from_disk("src/main.rs", Actor::local())
            .unwrap();
        assert_eq!(
            project.buffer("src/main.rs").unwrap().content,
            "fn reloaded() {}\n"
        );
        assert!(!project.buffer("src/main.rs").unwrap().dirty);
        assert_eq!(
            project.buffer("src/main.rs").unwrap().actor.kind,
            super::super::events::ActorKind::Unknown
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn save_guards_target_identity_but_ignores_unrelated_file_changes() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        project
            .edit_buffer("src/main.rs", "fn local() {}\n".into(), Actor::local())
            .unwrap();
        project
            .write_file("README.md", "unrelated\n", Actor::local())
            .unwrap();
        project.save_buffer("src/main.rs").unwrap();
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "fn local() {}\n"
        );

        project
            .edit_buffer("src/main.rs", "fn second() {}\n".into(), Actor::local())
            .unwrap();
        fs::write(root.join("src/main.rs"), "fn outside() {}\n").unwrap();
        assert!(matches!(
            project.save_buffer("src/main.rs"),
            Err(DevelopmentError::Conflict(_))
        ));
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "fn outside() {}\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn deleted_open_source_is_detected_and_keep_local_can_recreate_it() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        project
            .edit_buffer("src/main.rs", "fn preserved() {}\n".into(), Actor::local())
            .unwrap();
        fs::remove_file(root.join("src/main.rs")).unwrap();
        project.reconcile_open_buffers().unwrap();
        let snapshot = project.compare_buffer("src/main.rs").unwrap();
        assert!(!snapshot.exists);
        assert_eq!(
            project.buffer("src/main.rs").unwrap().content,
            "fn preserved() {}\n"
        );
        project.keep_local_buffer("src/main.rs").unwrap();
        project.save_buffer("src/main.rs").unwrap();
        assert_eq!(
            fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "fn preserved() {}\n"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn absent_new_buffer_is_not_reported_as_an_external_deletion() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project
            .edit_buffer("src/new.rs", String::new(), Actor::local())
            .unwrap();
        assert!(!project.reconcile_open_buffers().unwrap());
        assert!(
            project
                .buffer("src/new.rs")
                .unwrap()
                .external_change
                .is_none()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_buffer_without_existence_flag_defaults_to_existing_file() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        let buffer = project.open_buffer("src/main.rs", Actor::local()).unwrap();
        let mut serialized = serde_json::to_value(buffer).unwrap();
        serialized.as_object_mut().unwrap().remove("originalExists");
        let restored: EditorBuffer = serde_json::from_value(serialized).unwrap();
        assert!(restored.original_exists);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reloading_unchanged_disk_identity_preserves_buffer_attribution() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project
            .open_buffer("src/main.rs", Actor::embedded())
            .unwrap();
        project
            .edit_buffer("src/main.rs", "fn local() {}\n".into(), Actor::local())
            .unwrap();

        let reloaded = project
            .reload_buffer_from_disk("src/main.rs", Actor::unknown_external())
            .unwrap();

        assert_eq!(reloaded.content, "fn main() {}\n");
        assert_eq!(reloaded.actor, Actor::local());

        fs::write(root.join("src/main.rs"), "fn external() {}\n").unwrap();
        let externally_reloaded = project
            .reload_buffer_from_disk("src/main.rs", Actor::local())
            .unwrap();
        assert_eq!(externally_reloaded.content, "fn external() {}\n");
        assert_eq!(
            externally_reloaded.actor.kind,
            super::super::events::ActorKind::Unknown
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn external_empty_diagnostics_replace_project_state_and_publish_clear_event() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project
            .publish_diagnostics("src/main.rs", Vec::new())
            .unwrap();

        assert_eq!(project.diagnostics().get("src/main.rs"), Some(&Vec::new()));
        let page = ProjectWorkspace::event_page(&root, None, 16).unwrap();
        assert!(page.events.iter().any(|event| {
            event.kind == DevelopmentEventKind::DiagnosticsPublished
                && event.payload["path"] == "src/main.rs"
                && event.payload["count"] == 0
        }));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn project_file_status_uses_porcelain_v2_rename_paths() {
        let root = fixture();
        for arguments in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Glass Test"],
            vec!["config", "user.email", "glass@example.invalid"],
        ] {
            assert!(
                Command::new("git")
                    .args(arguments)
                    .current_dir(&root)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let original = "rename source with enough content to pass Git's similarity check
";
        fs::write(root.join("old name.txt"), original).unwrap();
        assert!(
            Command::new("git")
                .args(["add", "--", "old name.txt"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-qm", "test: add rename fixture"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["mv", "--", "old name.txt", "new name.txt"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );

        let statuses = git_statuses(&root);
        assert_eq!(statuses.get("new name.txt").map(String::as_str), Some("R"));
        assert!(!statuses.contains_key("old name.txt"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detects_cargo_project_and_defaults() {
        let root = fixture();
        let detection = detect_project(&root).unwrap();
        assert_eq!(detection.languages, vec!["Rust"]);
        assert_eq!(detection.test_command.as_deref(), Some("cargo test"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn event_feed_reads_do_not_record_monitoring_activity() {
        let root = fixture();
        drop(ProjectWorkspace::open(&root).unwrap());
        let before = ProjectWorkspace::timeline_snapshot(&root).unwrap();
        let page = ProjectWorkspace::event_page(&root, None, 64).unwrap();
        let after = ProjectWorkspace::timeline_snapshot(&root).unwrap();
        assert_eq!(page.events, before);
        assert_eq!(after, before);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn file_writes_are_confined_and_atomic() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project
            .write_file("src/lib.rs", "pub fn ok() {}\n", Actor::local())
            .unwrap();
        assert!(
            project
                .read_file("src/lib.rs")
                .unwrap()
                .contains("pub fn ok")
        );
        assert!(matches!(
            project.write_file("../escape", "bad", Actor::local()),
            Err(DevelopmentError::PathOutsideWorkspace(_))
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn editor_save_records_actor_and_clears_dirty_state() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        project
            .edit_buffer(
                "src/main.rs",
                "fn main() { println!(\"ok\"); }\n".into(),
                Actor::local(),
            )
            .unwrap();
        assert!(project.buffer("src/main.rs").unwrap().dirty);
        project.save_buffer("src/main.rs").unwrap();
        assert!(!project.buffer("src/main.rs").unwrap().dirty);
        assert!(
            project
                .timeline()
                .events()
                .any(|event| matches!(event.kind, DevelopmentEventKind::FileSaved))
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn editor_undo_redo_and_external_change_conflicts_are_explicit() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        project
            .edit_buffer("src/main.rs", "one".into(), Actor::local())
            .unwrap();
        project
            .edit_buffer("src/main.rs", "two".into(), Actor::local())
            .unwrap();
        assert_eq!(project.undo_buffer("src/main.rs").unwrap().content, "one");
        assert_eq!(project.redo_buffer("src/main.rs").unwrap().content, "two");
        fs::write(root.join("src/main.rs"), "external").unwrap();
        assert!(matches!(
            project.save_buffer("src/main.rs"),
            Err(DevelopmentError::Conflict(_))
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn editor_selection_replacement_is_atomic_and_unicode_safe() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        project
            .edit_buffer("src/main.rs", "αlpha\nβeta\n".into(), Actor::local())
            .unwrap();
        project
            .set_buffer_selection(
                "src/main.rs",
                Some(crate::development::TextSelection {
                    anchor: crate::development::TextPosition { line: 1, column: 2 },
                    active: crate::development::TextPosition { line: 2, column: 3 },
                }),
                Actor::local(),
            )
            .unwrap();
        assert_eq!(
            project
                .selected_editor_text("src/main.rs")
                .unwrap()
                .as_deref(),
            Some("lpha\nβe")
        );
        let original_hash = project.buffer("src/main.rs").unwrap().original_hash.clone();
        let before = project.buffer("src/main.rs").unwrap().clone();
        let before_revision = project.revision();
        let timeline_path = project.timeline().path().to_path_buf();
        project.undo.clear();
        project
            .redo
            .insert("src/main.rs".into(), vec!["stale redo".into()]);
        project.list_files_result().unwrap();
        assert!(project.tree_cache.lock().unwrap().is_some());
        let prior_event_count = project.timeline().events().len();

        assert!(matches!(
            project.replace_buffer_selection(
                "src/main.rs",
                "x".repeat(MAX_BUFFER_BYTES + 1),
                Actor::local(),
            ),
            Err(DevelopmentError::InvalidInput(_))
        ));
        assert_eq!(project.revision(), before_revision);
        assert_eq!(project.buffer("src/main.rs"), Some(&before));
        assert!(!project.undo.contains_key("src/main.rs"));
        assert_eq!(project.redo["src/main.rs"], vec!["stale redo"]);
        assert!(project.tree_cache.lock().unwrap().is_some());
        assert_eq!(project.timeline().events().len(), prior_event_count);

        let buffer = project
            .replace_buffer_selection("src/main.rs", "X\nY".into(), Actor::local())
            .unwrap();
        assert_eq!(buffer.content, "αX\nYta\n");
        assert_eq!(buffer.cursor_line, 2);
        assert_eq!(buffer.cursor_column, 2);
        assert!(buffer.selection.is_none());
        assert_eq!(buffer.original_hash, original_hash);
        assert!(buffer.dirty);
        assert_eq!(project.revision(), before_revision + 1);
        assert_eq!(project.buffer("src/main.rs"), Some(&buffer));
        assert_eq!(project.undo["src/main.rs"], vec![before.content]);
        assert!(!project.redo.contains_key("src/main.rs"));
        assert!(project.tree_cache.lock().unwrap().is_none());
        let persisted_timeline = Timeline::open(&timeline_path).unwrap();
        let event = persisted_timeline.events().last().unwrap();
        assert_eq!(event.kind, DevelopmentEventKind::EditorSelectionReplaced);
        assert_eq!(event.payload["path"], "src/main.rs");
        assert_eq!(event.payload["revision"], project.revision());
        assert_eq!(event.payload["contentHash"], hash(&buffer.content));
        assert_eq!(event.payload["originalHash"], buffer.original_hash);
        assert_eq!(event.payload["dirty"], true);
        assert!(matches!(
            project.set_buffer_selection(
                "src/main.rs",
                Some(crate::development::TextSelection {
                    anchor: crate::development::TextPosition { line: 9, column: 1 },
                    active: crate::development::TextPosition { line: 9, column: 1 },
                }),
                Actor::local(),
            ),
            Err(DevelopmentError::InvalidInput(_))
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn file_operations_support_nested_create_rename_and_safe_delete() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project
            .edit_buffer("nested/new.txt", "hello".into(), Actor::local())
            .unwrap();
        project.save_buffer("nested/new.txt").unwrap();
        project
            .rename_path("nested/new.txt", "nested/renamed.txt", Actor::local())
            .unwrap();
        assert!(root.join("nested/renamed.txt").is_file());
        project
            .delete_path("nested/renamed.txt", Actor::local())
            .unwrap();
        project.delete_path("nested", Actor::local()).unwrap();
        assert!(!root.join("nested").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn project_tree_reports_ignore_and_symlink_semantics() {
        let root = fixture();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::write(root.join("target/debug/ignored"), "ignored").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("src/main.rs"), root.join("linked.rs")).unwrap();
        let project = ProjectWorkspace::open(&root).unwrap();
        let tree = project.list_files_result().unwrap();
        assert_eq!(tree.limit, MAX_FILE_ENTRIES);
        assert!(tree.ignored_directories.contains(&"target".to_string()));
        assert!(
            !tree
                .entries
                .iter()
                .any(|entry| entry.path.contains("ignored"))
        );
        #[cfg(unix)]
        assert_eq!(tree.skipped_symlinks, 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn project_tree_file_limit_excludes_directories_and_marks_unreadable_files() {
        let root = std::env::temp_dir().join(format!(
            "glass-project-tree-file-limit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        for index in 0..(MAX_FILE_ENTRIES + 100) {
            fs::create_dir(root.join(format!("dir-{index:04}"))).unwrap();
        }
        fs::write(root.join("z-large.txt"), vec![b'x'; MAX_FILE_BYTES + 1]).unwrap();

        let project = ProjectWorkspace::open(&root).unwrap();
        let listing = project.list_files_result().unwrap();
        assert!(
            !listing.truncated,
            "directory entries do not consume file limit"
        );
        let large_file = listing
            .entries
            .iter()
            .find(|entry| entry.path == "z-large.txt")
            .expect("large file remains listed");
        assert!(!large_file.readable);
        assert_eq!(large_file.bytes, Some((MAX_FILE_BYTES + 1) as u64));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failed_graph_discovery_does_not_mutate_live_graph() {
        let root = std::env::temp_dir().join(format!(
            "glass-graph-discovery-transaction-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let markers = (0..17)
            .map(|_| "<button data-glass-entity=\"shared.action\">Run</button>")
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(root.join("source.html"), markers).unwrap();
        let mut project = ProjectWorkspace::open(&root).unwrap();

        assert!(project.discover_runtime_links().is_err());
        assert!(project.graph.best_link("shared.action").is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn editor_comments_replay_and_proposals_require_approval() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        let comment = project
            .add_editor_comment(
                "src/main.rs",
                1,
                1,
                "Prefer an explicit return here".into(),
                Actor::local(),
            )
            .unwrap();
        assert_eq!(project.editor_comments(None).len(), 1);
        assert_eq!(project.editor_proposals().len(), 0);
        let proposal = project
            .propose_editor_change(
                "src/main.rs",
                "fn main() {}\n".into(),
                "fn main() { println!(\"ok\"); }\n".into(),
                "Add observable output".into(),
                Actor::local(),
            )
            .unwrap();
        assert_eq!(
            project.buffer("src/main.rs").unwrap().content,
            "fn main() {}\n"
        );
        project
            .accept_editor_proposal(&proposal.id, Actor::local())
            .unwrap();
        assert_eq!(
            project.buffer("src/main.rs").unwrap().content,
            "fn main() { println!(\"ok\"); }\n"
        );
        let second = project
            .propose_editor_change(
                "src/main.rs",
                "fn main() { println!(\"ok\"); }\n".into(),
                "fn main() { println!(\"pair\"); }\n".into(),
                "Pair-apply already in buffer".into(),
                Actor::local(),
            )
            .unwrap();
        project
            .edit_buffer(
                "src/main.rs",
                "fn main() { println!(\"pair\"); }\n".into(),
                Actor::local(),
            )
            .unwrap();
        project
            .accept_editor_proposal(&second.id, Actor::local())
            .unwrap();
        assert_eq!(
            project
                .editor_proposals()
                .into_iter()
                .find(|item| item.id == second.id)
                .unwrap()
                .state,
            crate::development::EditorProposalState::Accepted
        );
        let resolved = project
            .resolve_editor_comment(&comment.id, Actor::local())
            .unwrap();
        let revision = project.revision();
        assert_eq!(
            project
                .resolve_editor_comment(&comment.id, Actor::local())
                .unwrap(),
            resolved
        );
        assert_eq!(project.revision(), revision);
        drop(project);

        let reopened = ProjectWorkspace::open(&root).unwrap();
        let comments = reopened.editor_comments(Some("src/main.rs"));
        assert_eq!(comments.len(), 1);
        assert_eq!(
            comments[0].state,
            crate::development::EditorCommentState::Resolved
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn editor_proposals_become_stale_on_buffer_conflict() {
        let root = fixture();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        let proposal = project
            .propose_editor_change(
                "src/main.rs",
                "fn main() {}\n".into(),
                "fn main() { println!(\"proposal\"); }\n".into(),
                "Add output".into(),
                Actor::local(),
            )
            .unwrap();
        project
            .edit_buffer(
                "src/main.rs",
                "fn main() { println!(\"human\"); }\n".into(),
                Actor::local(),
            )
            .unwrap();
        assert!(matches!(
            project.accept_editor_proposal(&proposal.id, Actor::local()),
            Err(DevelopmentError::Conflict(_))
        ));
        assert_eq!(
            project.editor_proposals()[0].state,
            crate::development::EditorProposalState::Stale
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn accept_pending_editor_proposals_applies_the_pack() {
        let root = fixture();
        fs::write(root.join("src/lib.rs"), "pub fn old() {}\n").unwrap();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        project.open_buffer("src/lib.rs", Actor::local()).unwrap();
        project
            .propose_editor_change(
                "src/main.rs",
                "fn main() {}\n".into(),
                "fn main() { println!(\"one\"); }\n".into(),
                "first".into(),
                Actor::local(),
            )
            .unwrap();
        project
            .propose_editor_change(
                "src/lib.rs",
                "pub fn old() {}\n".into(),
                "pub fn next() {}\n".into(),
                "second".into(),
                Actor::local(),
            )
            .unwrap();
        let buffers = project
            .accept_pending_editor_proposals(Actor::local())
            .unwrap();
        assert_eq!(buffers.len(), 2);
        assert_eq!(
            project.buffer("src/main.rs").unwrap().content,
            "fn main() { println!(\"one\"); }\n"
        );
        assert_eq!(
            project.buffer("src/lib.rs").unwrap().content,
            "pub fn next() {}\n"
        );
        assert!(
            project
                .editor_proposals()
                .iter()
                .all(|proposal| proposal.state == crate::development::EditorProposalState::Accepted)
        );
        assert!(matches!(
            project.accept_pending_editor_proposals(Actor::local()),
            Err(DevelopmentError::NotFound(_))
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn editor_checkpoints_restore_unsaved_buffers_and_survive_reopen() {
        let root = fixture();
        fs::write(root.join("src/other.rs"), "fn other() {}\n").unwrap();
        let mut project = ProjectWorkspace::open(&root).unwrap();
        project.open_buffer("src/main.rs", Actor::local()).unwrap();
        project.open_buffer("src/other.rs", Actor::local()).unwrap();
        let checkpoint = project
            .create_editor_checkpoint("before experiment".into(), Actor::local())
            .unwrap();
        let main_original_hash = project.buffer("src/main.rs").unwrap().original_hash.clone();
        let other_original_hash = project
            .buffer("src/other.rs")
            .unwrap()
            .original_hash
            .clone();
        {
            let saved = project.checkpoints.get_mut(&checkpoint.id).unwrap();
            let main = saved
                .buffers
                .iter_mut()
                .find(|buffer| buffer.path == "src/main.rs")
                .unwrap();
            main.dirty = true;
            main.cursor_line = 99;
            main.cursor_column = 99;
            let other = saved
                .buffers
                .iter_mut()
                .find(|buffer| buffer.path == "src/other.rs")
                .unwrap();
            other.content = "snapshot\n".into();
            other.dirty = false;
            other.cursor_line = 99;
            other.cursor_column = 99;
            other.selection = Some(crate::development::TextSelection {
                anchor: crate::development::TextPosition {
                    line: 99,
                    column: 1,
                },
                active: crate::development::TextPosition {
                    line: 99,
                    column: 1,
                },
            });
        }
        project.persist_checkpoints().unwrap();
        project
            .edit_buffer("src/main.rs", "current main\n".into(), Actor::local())
            .unwrap();
        project
            .edit_buffer("src/other.rs", "current other\n".into(), Actor::local())
            .unwrap();
        project.undo.clear();
        project
            .redo
            .insert("src/main.rs".into(), vec!["stale redo".into()]);
        project
            .redo
            .insert("src/other.rs".into(), vec!["stale redo".into()]);
        project.list_files_result().unwrap();
        let before_revision = project.revision();
        let timeline_path = project.timeline().path().to_path_buf();
        let before_main = project.buffer("src/main.rs").unwrap().content.clone();
        let before_other = project.buffer("src/other.rs").unwrap().content.clone();
        let restored = project
            .restore_editor_checkpoint(&checkpoint.id, Actor::local())
            .unwrap();
        assert_eq!(project.revision(), before_revision + 1);
        let main = project.buffer("src/main.rs").unwrap();
        assert_eq!(main.content, "fn main() {}\n");
        assert!(!main.dirty, "content matching original hash must be clean");
        assert_eq!(main.original_hash, main_original_hash);
        assert_eq!((main.cursor_line, main.cursor_column), (2, 1));
        let other = project.buffer("src/other.rs").unwrap();
        assert_eq!(other.content, "snapshot\n");
        assert!(
            other.dirty,
            "content differing from original hash must be dirty"
        );
        assert_eq!(other.original_hash, other_original_hash);
        assert_eq!((other.cursor_line, other.cursor_column), (2, 1));
        assert!(other.selection.is_none());
        assert_eq!(restored, vec![main.clone(), other.clone()]);
        assert_eq!(project.undo["src/main.rs"], vec![before_main]);
        assert_eq!(project.undo["src/other.rs"], vec![before_other]);
        assert!(!project.redo.contains_key("src/main.rs"));
        assert!(!project.redo.contains_key("src/other.rs"));
        assert!(project.tree_cache.lock().unwrap().is_none());
        let timeline = Timeline::open(&timeline_path).unwrap();
        let event = timeline.events().last().unwrap();
        assert_eq!(event.kind, DevelopmentEventKind::EditorCheckpointRestored);
        assert_eq!(event.payload["id"], checkpoint.id);
        assert_eq!(event.payload["revision"], project.revision());
        assert_eq!(event.payload["buffers"].as_array().unwrap().len(), 2);
        assert_eq!(event.payload["buffers"][0]["dirty"], false);
        assert_eq!(event.payload["buffers"][1]["dirty"], true);

        let invalid_checkpoint_id = "invalid-checkpoint";
        let mut invalid = checkpoint.clone();
        invalid.id = invalid_checkpoint_id.into();
        invalid.buffers[0].path = "../outside.rs".into();
        project
            .checkpoints
            .insert(invalid_checkpoint_id.into(), invalid);
        project.list_files_result().unwrap();
        let before_failure_revision = project.revision();
        let before_failure_main = project.buffer("src/main.rs").unwrap().clone();
        let before_failure_undo = project.undo.clone();
        let before_failure_event_count = project.timeline().events().len();
        assert!(matches!(
            project.restore_editor_checkpoint(invalid_checkpoint_id, Actor::local()),
            Err(DevelopmentError::PathOutsideWorkspace(_)) | Err(DevelopmentError::InvalidInput(_))
        ));
        assert_eq!(project.revision(), before_failure_revision);
        assert_eq!(project.buffer("src/main.rs"), Some(&before_failure_main));
        assert_eq!(project.undo, before_failure_undo);
        assert!(project.tree_cache.lock().unwrap().is_some());
        assert_eq!(
            project.timeline().events().len(),
            before_failure_event_count
        );
        drop(project);

        let reopened = ProjectWorkspace::open(&root).unwrap();
        assert_eq!(reopened.editor_checkpoints().len(), 1);
        assert_eq!(
            reopened.editor_checkpoints()[0]
                .buffers
                .iter()
                .find(|buffer| buffer.path == "src/other.rs")
                .unwrap()
                .content,
            "snapshot\n"
        );
        let _ = fs::remove_dir_all(root);
    }
}
