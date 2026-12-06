//! Private, versioned project-local identities for resident conversations.

use crate::development::{DevelopmentError, DevelopmentResult};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const VERSION: u32 = 1;
const MAX_BYTES: u64 = 256 * 1024;
const MAX_THREADS: usize = 256;
const MAX_SEND_ATTEMPTS: usize = 32;
const MAX_SEND_ATTEMPT_TEXT_BYTES: usize = 16 * 1024;
const REGISTRY_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const REGISTRY_LOCK_RETRY: Duration = Duration::from_millis(20);
#[cfg(unix)]
const MAX_DRAFT_BYTES: usize = 64 * 1024;
#[cfg(unix)]
const MAX_FOLLOW_UP_QUEUE_TEXT_BYTES: usize = 64 * 1024;
#[cfg(unix)]
const MAX_FOLLOW_UP_QUEUE_ENTRIES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ThreadRecord {
    pub thread_id: String,
    pub title: String,
    pub role: String,
    pub created_at_ms: u128,
    /// Application that first created this conversation. Missing legacy data stays unknown.
    #[serde(default)]
    pub origin: CreationOrigin,
    pub runs: Vec<RunRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_git_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_worktree: Option<PathBuf>,
    #[cfg(unix)]
    #[serde(default)]
    pub send_attempts: Vec<SendAttemptRecord>,
    // Windows must not decode prompt text into the typed attempt model. Keep
    // the serialized value opaque so unrelated thread mutations preserve it.
    #[cfg(windows)]
    #[serde(skip)]
    pub send_attempts: Vec<SendAttemptRecord>,
    #[cfg(windows)]
    #[serde(
        default,
        rename = "sendAttempts",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) send_attempts_opaque: Option<serde_json::Value>,
    #[cfg(unix)]
    #[serde(default)]
    pub composer_draft: Option<ComposerDraftRecord>,
    #[cfg(windows)]
    #[serde(default)]
    pub composer_draft: Option<serde_json::Value>,
    #[cfg(unix)]
    #[serde(default)]
    pub follow_up_queue: Option<Vec<FollowUpQueueRecord>>,
    #[cfg(windows)]
    #[serde(default)]
    pub follow_up_queue: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SendAttemptMode {
    Prompt,
    FollowUp,
    Steer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SendAttemptStatus {
    Dispatching,
    Accepted,
    Working,
    Waiting,
    Settled,
    Failed,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SendAttemptRecord {
    pub attempt_id: String,
    pub client_message_id: String,
    pub target_run_id: String,
    pub mode: SendAttemptMode,
    pub text: String,
    pub status: SendAttemptStatus,
    pub engine_request_id: Option<String>,
    pub created_at_ms: u128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum FollowUpQueueMode {
    FollowUp,
    Steer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum FollowUpQueueState {
    Ready,
    Dispatching,
    NeedsReview,
    Accepted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FollowUpQueueRecord {
    pub entry_id: String,
    pub target_run_id: String,
    pub mode: FollowUpQueueMode,
    pub text: String,
    pub state: FollowUpQueueState,
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ComposerDraftRecord {
    pub text: String,
    pub cursor: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RunRecord {
    pub run_id: String,
    pub engine: String,
    pub core_session_id: Option<String>,
    /// Canonical Core JSONL path retained so another Glass process can adopt the same log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_session_path: Option<PathBuf>,
    pub classification: RunClassification,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CreationOrigin {
    Glass,
    Gc,
    #[default]
    Unknown,
}

impl CreationOrigin {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Glass => "Created in Glass",
            Self::Gc => "Created in GC",
            Self::Unknown => "Unknown origin",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RunClassification {
    Queued,
    Starting,
    Idle,
    Working,
    Waiting,
    RecoveryPending,
    Completed,
    Failed,
    Cancelled,
}

impl RunClassification {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Starting => "starting",
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::RecoveryPending => "recovery pending",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    version: u32,
    project_identity: ProjectIdentity,
    threads: Vec<ThreadRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectIdentity {
    canonical_root: PathBuf,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct ThreadStore {
    root: PathBuf,
    path: PathBuf,
    identity: ProjectIdentity,
}

impl ThreadStore {
    pub(crate) fn open(root: &Path) -> DevelopmentResult<Self> {
        let root = fs::canonicalize(root)?;
        let metadata = fs::metadata(&root)?;
        if !metadata.is_dir() {
            return Err(config("thread store project root is not a directory"));
        }
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            ProjectIdentity {
                canonical_root: root.clone(),
                device: metadata.dev(),
                inode: metadata.ino(),
            }
        };
        #[cfg(not(unix))]
        let identity = ProjectIdentity {
            canonical_root: root.clone(),
        };
        let path = root.join(".glass/threads/registry.json");
        let store = Self {
            root,
            path,
            identity,
        };
        #[cfg(unix)]
        let loaded = store.load()?;
        #[cfg(not(unix))]
        let _ = store.load()?;
        #[cfg(unix)]
        {
            if loaded
                .threads
                .iter()
                .flat_map(|thread| &thread.send_attempts)
                .any(|attempt| {
                    matches!(
                        attempt.status,
                        SendAttemptStatus::Dispatching
                            | SendAttemptStatus::Accepted
                            | SendAttemptStatus::Working
                            | SendAttemptStatus::Waiting
                    )
                })
            {
                store.mutate(|doc| {
                    for attempt in doc
                        .threads
                        .iter_mut()
                        .flat_map(|thread| &mut thread.send_attempts)
                    {
                        if matches!(
                            attempt.status,
                            SendAttemptStatus::Dispatching
                                | SendAttemptStatus::Accepted
                                | SendAttemptStatus::Working
                                | SendAttemptStatus::Waiting
                        ) {
                            attempt.status = SendAttemptStatus::Uncertain;
                        }
                    }
                    Ok(())
                })?;
            }
        }
        Ok(store)
    }

    fn validate_managed_path(&self, thread: &ThreadRecord) -> DevelopmentResult<()> {
        if let Some(path) = &thread.managed_worktree
            && !crate::tasks::worktree::is_managed_path(&self.root, path)
        {
            return Err(config("invalid managed worktree path for this thread"));
        }
        Ok(())
    }

    pub(crate) fn list(&self) -> DevelopmentResult<Vec<ThreadRecord>> {
        Ok(self.load()?.threads)
    }

    pub(crate) fn record_git_commit(&self, thread_id: &str, commit: &str) -> DevelopmentResult<()> {
        if !crate::git::is_commit_id(commit) {
            return Err(config("invalid recorded Git commit ID"));
        }
        self.mutate(|doc| {
            let thread = doc
                .threads
                .iter_mut()
                .find(|thread| thread.thread_id == thread_id)
                .ok_or_else(|| config("Git commit thread was not found"))?;
            thread.last_git_commit = Some(commit.to_owned());
            Ok(())
        })
    }

    pub(crate) fn send_attempts(
        &self,
        thread_id: &str,
    ) -> DevelopmentResult<Vec<SendAttemptRecord>> {
        #[cfg(unix)]
        {
            self.load()?
                .threads
                .into_iter()
                .find(|thread| thread.thread_id == thread_id)
                .map(|thread| thread.send_attempts)
                .ok_or_else(|| config("send attempt thread was not found"))
        }
        #[cfg(not(unix))]
        {
            let _ = thread_id;
            Ok(Vec::new())
        }
    }

    #[cfg(unix)]
    pub(crate) fn composer_draft(
        &self,
        thread_id: &str,
    ) -> DevelopmentResult<Option<ComposerDraftRecord>> {
        self.load()?
            .threads
            .into_iter()
            .find(|thread| thread.thread_id == thread_id)
            .map(|thread| thread.composer_draft)
            .ok_or_else(|| config("composer draft thread was not found"))
    }

    #[cfg(unix)]
    pub(crate) fn set_composer_draft(
        &self,
        thread_id: &str,
        draft: ComposerDraftRecord,
    ) -> DevelopmentResult<()> {
        validate_composer_draft(&draft)?;
        self.mutate(|doc| {
            let thread = doc
                .threads
                .iter_mut()
                .find(|thread| thread.thread_id == thread_id)
                .ok_or_else(|| config("composer draft thread was not found"))?;
            thread.composer_draft = Some(draft);
            Ok(())
        })
    }

    #[cfg(unix)]
    pub(crate) fn clear_composer_draft(&self, thread_id: &str) -> DevelopmentResult<()> {
        self.mutate(|doc| {
            let thread = doc
                .threads
                .iter_mut()
                .find(|thread| thread.thread_id == thread_id)
                .ok_or_else(|| config("composer draft thread was not found"))?;
            thread.composer_draft = None;
            Ok(())
        })
    }

    #[cfg(unix)]
    pub(crate) fn follow_up_queue(
        &self,
        thread_id: &str,
    ) -> DevelopmentResult<Vec<FollowUpQueueRecord>> {
        self.load()?
            .threads
            .into_iter()
            .find(|thread| thread.thread_id == thread_id)
            .map(|thread| thread.follow_up_queue.unwrap_or_default())
            .ok_or_else(|| config("follow-up queue thread was not found"))
    }

    #[cfg(unix)]
    pub(crate) fn set_follow_up_queue(
        &self,
        thread_id: &str,
        queue: Vec<FollowUpQueueRecord>,
    ) -> DevelopmentResult<()> {
        self.mutate(|doc| {
            let thread = doc
                .threads
                .iter_mut()
                .find(|thread| thread.thread_id == thread_id)
                .ok_or_else(|| config("follow-up queue thread was not found"))?;
            validate_follow_up_queue(&queue, &thread.runs)?;
            thread.follow_up_queue = (!queue.is_empty()).then_some(queue);
            Ok(())
        })
    }

    pub(crate) fn create(&self, thread: ThreadRecord) -> DevelopmentResult<()> {
        validate_thread(&thread)?;
        self.validate_managed_path(&thread)?;
        self.mutate(|doc| {
            let mut candidate_runs = std::collections::BTreeSet::new();
            if thread
                .runs
                .iter()
                .any(|run| !candidate_runs.insert(run.run_id.as_str()))
            {
                return Err(config("duplicate run identifier in new thread"));
            }
            if doc.threads.len() >= MAX_THREADS {
                return Err(config("thread registry reached its limit"));
            }
            if doc
                .threads
                .iter()
                .any(|existing| existing.thread_id == thread.thread_id)
                || thread.runs.iter().any(|candidate| {
                    doc.threads
                        .iter()
                        .flat_map(|t| &t.runs)
                        .any(|run| run.run_id == candidate.run_id)
                })
            {
                return Err(config("duplicate thread or run identifier"));
            }
            doc.threads.push(thread);
            Ok(())
        })
    }

    pub(crate) fn append_run(&self, thread_id: &str, run: RunRecord) -> DevelopmentResult<()> {
        validate_id(&run.run_id, "run")?;
        validate_run(&run)?;
        self.mutate(|doc| {
            if doc
                .threads
                .iter()
                .flat_map(|t| &t.runs)
                .any(|existing| existing.run_id == run.run_id)
            {
                return Err(config("duplicate run identifier"));
            }
            let thread = doc
                .threads
                .iter_mut()
                .find(|thread| thread.thread_id == thread_id)
                .ok_or_else(|| config("thread disappeared before run persistence"))?;
            if thread.runs.len() >= 32 {
                return Err(config("thread run history reached its limit"));
            }
            thread.runs.push(run);
            Ok(())
        })
    }

    pub(crate) fn set_origin(
        &self,
        thread_id: &str,
        origin: CreationOrigin,
    ) -> DevelopmentResult<()> {
        self.mutate(|doc| {
            let thread = doc
                .threads
                .iter_mut()
                .find(|thread| thread.thread_id == thread_id)
                .ok_or_else(|| config("conversation disappeared"))?;
            if thread.origin == CreationOrigin::Unknown {
                thread.origin = origin;
            }
            Ok(())
        })
    }

    pub(crate) fn set_session(
        &self,
        thread_id: &str,
        run_id: &str,
        session_id: &str,
        session_path: Option<&Path>,
    ) -> DevelopmentResult<()> {
        if session_id.is_empty()
            || session_id.len() > 256
            || session_id.chars().any(char::is_control)
        {
            return Err(config("Core returned an invalid session reference"));
        }
        self.mutate(|doc| {
            let run = doc
                .threads
                .iter_mut()
                .find(|t| t.thread_id == thread_id)
                .and_then(|t| t.runs.iter_mut().find(|r| r.run_id == run_id))
                .ok_or_else(|| config("thread run disappeared before session persistence"))?;
            if run.engine != "glass-core" {
                return Err(config(
                    "only glass-core runs may store a Core session reference",
                ));
            }
            if run
                .core_session_id
                .as_deref()
                .is_some_and(|existing| existing != session_id)
            {
                return Err(config(
                    "Core session reference cannot be replaced for an existing run",
                ));
            }
            if run
                .core_session_path
                .as_deref()
                .zip(session_path)
                .is_some_and(|(existing, incoming)| existing != incoming)
            {
                return Err(config(
                    "Core session path cannot be replaced for an existing run",
                ));
            }
            run.core_session_id = Some(session_id.to_owned());
            if run.core_session_path.is_none() {
                run.core_session_path = session_path.map(Path::to_path_buf);
            }
            run.classification = RunClassification::RecoveryPending;
            validate_run(run)
        })
    }

    pub(crate) fn classify_run(
        &self,
        thread_id: &str,
        run_id: &str,
        classification: RunClassification,
    ) -> DevelopmentResult<()> {
        self.mutate(|doc| {
            let run = doc
                .threads
                .iter_mut()
                .find(|t| t.thread_id == thread_id)
                .and_then(|t| t.runs.iter_mut().find(|r| r.run_id == run_id))
                .ok_or_else(|| config("thread run disappeared before lifecycle persistence"))?;
            run.classification = classification;
            validate_run(run)
        })
    }

    pub(crate) fn create_send_attempt(
        &self,
        thread_id: &str,
        attempt: SendAttemptRecord,
    ) -> DevelopmentResult<()> {
        self.mutate(|doc| {
            let thread = doc
                .threads
                .iter_mut()
                .find(|t| t.thread_id == thread_id)
                .ok_or_else(|| config("send attempt thread was not found"))?;
            validate_send_attempt(&attempt, &thread.runs)?;
            if attempt.status != SendAttemptStatus::Dispatching {
                return Err(config("new send attempts must start in dispatching state"));
            }
            if thread
                .send_attempts
                .iter()
                .any(|existing| existing.attempt_id == attempt.attempt_id)
            {
                return Err(config("duplicate send attempt identifier"));
            }
            let mut aggregate_text_bytes = thread
                .send_attempts
                .iter()
                .map(|existing| existing.text.len())
                .sum::<usize>();
            while thread.send_attempts.len() >= MAX_SEND_ATTEMPTS
                || aggregate_text_bytes + attempt.text.len() > MAX_SEND_ATTEMPT_TEXT_BYTES
            {
                let Some(terminal_index) = thread.send_attempts.iter().position(|existing| {
                    matches!(
                        existing.status,
                        SendAttemptStatus::Settled | SendAttemptStatus::Failed
                    )
                }) else {
                    return Err(config(
                        "unresolved send attempts reached their storage limit",
                    ));
                };
                let removed = thread.send_attempts.remove(terminal_index);
                aggregate_text_bytes = aggregate_text_bytes.saturating_sub(removed.text.len());
            }
            thread.send_attempts.push(attempt);
            Ok(())
        })
    }

    pub(crate) fn update_send_attempt(
        &self,
        thread_id: &str,
        attempt_id: &str,
        status: SendAttemptStatus,
        engine_request_id: Option<String>,
    ) -> DevelopmentResult<()> {
        self.mutate(|doc| {
            let thread = doc
                .threads
                .iter_mut()
                .find(|t| t.thread_id == thread_id)
                .ok_or_else(|| config("send attempt thread was not found"))?;
            let attempt = thread
                .send_attempts
                .iter_mut()
                .find(|a| a.attempt_id == attempt_id)
                .ok_or_else(|| config("send attempt was not found"))?;
            if !valid_attempt_transition(attempt.status, status) {
                return Err(config("invalid send attempt status transition"));
            }
            if let Some(id) = &engine_request_id {
                if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
                    return Err(config("engine returned an invalid request identifier"));
                }
                if attempt
                    .engine_request_id
                    .as_ref()
                    .is_some_and(|existing| existing != id)
                {
                    return Err(config("engine request identifier cannot be replaced"));
                }
            }
            attempt.status = status;
            if engine_request_id.is_some() {
                attempt.engine_request_id = engine_request_id;
            }
            Ok(())
        })
    }

    fn mutate(
        &self,
        f: impl FnOnce(&mut Document) -> DevelopmentResult<()>,
    ) -> DevelopmentResult<()> {
        ensure_store_directories(&self.root)?;
        let lock_path = self.path.with_extension("lock");
        let mut lock_options = OpenOptions::new();
        lock_options
            .create(true)
            .truncate(false)
            .read(true)
            .write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            lock_options.mode(0o600);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            lock_options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let lock = lock_options.open(lock_path)?;
        if !lock.metadata()?.is_file() {
            return Err(config("thread registry lock is not a regular file"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if lock.metadata()?.nlink() != 1 {
                return Err(config(
                    "thread registry lock has an unexpected hard-link count",
                ));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            lock.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        acquire_registry_lock(&lock)?;
        let result = (|| {
            let mut doc = self.load()?;
            f(&mut doc)?;
            validate_draft_budget(&doc)?;
            self.save(&doc)
        })();
        let _ = fs2::FileExt::unlock(&lock);
        result
    }

    fn load(&self) -> DevelopmentResult<Document> {
        validate_store_directories(&self.root)?;
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Document {
                    version: VERSION,
                    project_identity: self.identity.clone(),
                    threads: Vec::new(),
                });
            }
            Err(error) => return Err(error.into()),
        };
        if !metadata.file_type().is_file() || metadata.len() > MAX_BYTES {
            return Err(config("thread registry is not a bounded regular file"));
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        let mut open_options = OpenOptions::new();
        open_options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open_options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        open_options
            .open(&self.path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(config("thread registry exceeds its size limit"));
        }
        let doc: Document = serde_json::from_slice(&bytes)
            .map_err(|e| config(format!("invalid thread registry: {e}")))?;
        if doc.version != VERSION {
            return Err(config(format!(
                "unsupported thread registry version {}",
                doc.version
            )));
        }
        if doc.project_identity != self.identity {
            return Err(config(
                "thread registry belongs to a different project identity",
            ));
        }
        if doc.threads.len() > MAX_THREADS {
            return Err(config("thread registry exceeds its record limit"));
        }
        let mut thread_ids = std::collections::BTreeSet::new();
        let mut run_ids = std::collections::BTreeSet::new();
        for thread in &doc.threads {
            validate_thread(thread)?;
            self.validate_managed_path(thread)?;
            if !thread_ids.insert(thread.thread_id.as_str()) {
                return Err(config("duplicate thread identifier in registry"));
            }
            for run in &thread.runs {
                if !run_ids.insert(run.run_id.as_str()) {
                    return Err(config("duplicate run identifier in registry"));
                }
            }
        }
        validate_draft_budget(&doc)?;
        Ok(doc)
    }

    fn save(&self, doc: &Document) -> DevelopmentResult<()> {
        let parent = self.path.parent().unwrap_or(&self.root);
        let bytes = serde_json::to_vec_pretty(doc)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(config("thread registry exceeds its size limit"));
        }
        write_private_document(&self.path, parent, &bytes)
    }
}

pub(crate) fn write_private_document(
    path: &Path,
    parent: &Path,
    bytes: &[u8],
) -> DevelopmentResult<()> {
    let (temporary, mut file) = create_temporary(path)?;
    let _cleanup = TemporaryFile(temporary.clone());
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    replace_then_sync(&temporary, path, parent, sync_directory)
}

fn acquire_registry_lock(lock: &File) -> std::io::Result<()> {
    let deadline = Instant::now() + REGISTRY_LOCK_TIMEOUT;
    loop {
        match fs2::FileExt::try_lock_exclusive(lock) {
            Ok(()) => return Ok(()),
            Err(error) if registry_lock_is_contended(&error) => {
                if Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "thread registry lock remained busy beyond 2 seconds",
                    ));
                }
                std::thread::sleep(REGISTRY_LOCK_RETRY);
            }
            Err(error) => return Err(error),
        }
    }
}

fn registry_lock_is_contended(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || (cfg!(windows) && error.raw_os_error() == Some(33))
}

fn create_temporary(path: &Path) -> DevelopmentResult<(PathBuf, fs::File)> {
    for _ in 0..8 {
        let suffix = random_id("tmp")?;
        let temporary = path.with_extension(format!("tmp-{}-{suffix}", std::process::id()));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        match options.open(&temporary) {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(config("could not allocate a unique temporary state file"))
}

fn validate_store_directories(root: &Path) -> DevelopmentResult<()> {
    let glass = root.join(".glass");
    let threads = glass.join("threads");
    for path in [&glass, &threads] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return Err(config("thread registry parent must be a real directory")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn ensure_store_directories(root: &Path) -> DevelopmentResult<()> {
    let glass = root.join(".glass");
    let threads = glass.join("threads");
    for path in [&glass, &threads] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return Err(config("thread registry parent must be a real directory")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match fs::create_dir(path) {
                    Ok(()) => {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
                let metadata = fs::symlink_metadata(path)?;
                if !metadata.file_type().is_dir() {
                    return Err(config("thread registry parent must be a real directory"));
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> DevelopmentResult<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: both paths are valid NUL-terminated UTF-16 buffers for the call.
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn replace_then_sync(
    source: &Path,
    destination: &Path,
    parent: &Path,
    sync: impl FnOnce(&Path) -> std::io::Result<()>,
) -> DevelopmentResult<()> {
    replace_file(source, destination)?;
    #[cfg(unix)]
    sync(parent).map_err(|error| {
        config(format!(
            "thread registry replacement already occurred, but parent-directory sync failed; durability is uncertain: {error}"
        ))
    })?;
    #[cfg(not(unix))]
    let _ = (parent, sync);
    Ok(())
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> std::io::Result<()> {
    OpenOptions::new().read(true).open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> DevelopmentResult<()> {
    fs::rename(source, destination)?;
    Ok(())
}

struct TemporaryFile(PathBuf);
impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) fn random_id(prefix: &str) -> DevelopmentResult<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| config(format!("secure random ID generation failed: {e}")))?;
    Ok(format!(
        "{prefix}-{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

fn validate_id(id: &str, prefix: &str) -> DevelopmentResult<()> {
    if id.len() != prefix.len() + 33
        || !id.starts_with(&format!("{prefix}-"))
        || !id[prefix.len() + 1..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return Err(config(format!(
            "invalid {prefix} identifier in thread registry"
        )));
    }
    Ok(())
}

fn validate_thread(thread: &ThreadRecord) -> DevelopmentResult<()> {
    validate_id(&thread.thread_id, "thread")?;
    if thread
        .last_git_commit
        .as_deref()
        .is_some_and(|id| !crate::git::is_commit_id(id))
    {
        return Err(config("invalid recorded Git commit ID"));
    }
    if thread.title.len() > 256
        || thread.role.len() > 128
        || thread.title.chars().any(char::is_control)
        || thread.role.chars().any(char::is_control)
        || thread.runs.is_empty()
        || thread.runs.len() > 32
    {
        return Err(config("thread registry record exceeds its field limits"));
    }
    #[cfg(unix)]
    if let Some(draft) = &thread.composer_draft {
        validate_composer_draft(draft)?;
    }
    #[cfg(unix)]
    if let Some(queue) = &thread.follow_up_queue {
        validate_follow_up_queue(queue, &thread.runs)?;
    }
    validate_send_attempts(&thread.send_attempts, &thread.runs)?;
    for run in &thread.runs {
        validate_id(&run.run_id, "run")?;
        validate_run(run)?;
    }
    Ok(())
}

fn validate_send_attempts(
    attempts: &[SendAttemptRecord],
    runs: &[RunRecord],
) -> DevelopmentResult<()> {
    if attempts.len() > MAX_SEND_ATTEMPTS {
        return Err(config("thread send attempts reached their limit"));
    }
    let mut attempt_ids = std::collections::BTreeSet::new();
    let mut aggregate = 0usize;
    for attempt in attempts {
        validate_send_attempt(attempt, runs)?;
        if !attempt_ids.insert(attempt.attempt_id.as_str()) {
            return Err(config("duplicate send attempt identifier"));
        }
        aggregate = aggregate
            .checked_add(attempt.text.len())
            .ok_or_else(|| config("thread send attempts exceed their aggregate limit"))?;
    }
    if aggregate > MAX_SEND_ATTEMPT_TEXT_BYTES {
        return Err(config("thread send attempts exceed their aggregate limit"));
    }
    Ok(())
}

fn validate_send_attempt(attempt: &SendAttemptRecord, runs: &[RunRecord]) -> DevelopmentResult<()> {
    validate_id(&attempt.attempt_id, "attempt")?;
    if attempt.client_message_id.is_empty()
        || attempt.client_message_id.len() > 128
        || !attempt
            .client_message_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        return Err(config("send attempt client message identifier is invalid"));
    }
    validate_id(&attempt.target_run_id, "run")?;
    if !runs.iter().any(|run| run.run_id == attempt.target_run_id) {
        return Err(config("send attempt target run is not in its thread"));
    }
    if attempt.text.is_empty()
        || attempt.text.len() > MAX_SEND_ATTEMPT_TEXT_BYTES
        || attempt.text.contains('\0')
        || attempt.text.trim().is_empty()
    {
        return Err(config("send attempt text exceeds its field limits"));
    }
    if attempt
        .engine_request_id
        .as_ref()
        .is_some_and(|id| id.is_empty() || id.len() > 256 || id.chars().any(char::is_control))
    {
        return Err(config("send attempt engine request identifier is invalid"));
    }
    Ok(())
}

fn valid_attempt_transition(from: SendAttemptStatus, to: SendAttemptStatus) -> bool {
    use SendAttemptStatus::*;
    match from {
        Dispatching => matches!(to, Accepted | Working | Failed | Uncertain),
        Accepted => matches!(to, Working | Waiting | Settled | Failed | Uncertain),
        Working => matches!(to, Waiting | Settled | Failed | Uncertain),
        Waiting => matches!(to, Working | Settled | Failed | Uncertain),
        Settled | Failed | Uncertain => false,
    }
}

#[cfg(unix)]
fn validate_composer_draft(draft: &ComposerDraftRecord) -> DevelopmentResult<()> {
    if draft.text.len() > 16 * 1024
        || draft.text.contains('\0')
        || draft.cursor > draft.text.len()
        || !draft.text.is_char_boundary(draft.cursor)
    {
        return Err(config("thread composer draft exceeds its field limits"));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_draft_budget(doc: &Document) -> DevelopmentResult<()> {
    let total = doc
        .threads
        .iter()
        .filter_map(|thread| thread.composer_draft.as_ref())
        .try_fold(0usize, |total, draft| total.checked_add(draft.text.len()))
        .ok_or_else(|| config("thread composer drafts exceed their aggregate limit"))?;
    let queue_total = doc
        .threads
        .iter()
        .filter_map(|thread| thread.follow_up_queue.as_ref())
        .flatten()
        .try_fold(0usize, |total, item| total.checked_add(item.text.len()))
        .ok_or_else(|| config("thread follow-up queues exceed their aggregate limit"))?;
    if total > MAX_DRAFT_BYTES || queue_total > MAX_FOLLOW_UP_QUEUE_TEXT_BYTES {
        return Err(config(
            "thread composer drafts or follow-up queues exceed their aggregate limit",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_follow_up_queue(
    queue: &[FollowUpQueueRecord],
    runs: &[RunRecord],
) -> DevelopmentResult<()> {
    if queue.len() > MAX_FOLLOW_UP_QUEUE_ENTRIES {
        return Err(config("thread follow-up queue reached its entry limit"));
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut aggregate = 0usize;
    for item in queue {
        validate_id(&item.entry_id, "queue")?;
        validate_id(&item.target_run_id, "run")?;
        if !ids.insert(item.entry_id.as_str()) {
            return Err(config("duplicate follow-up queue entry identifier"));
        }
        if !runs.iter().any(|run| run.run_id == item.target_run_id) {
            return Err(config("follow-up queue target run is not in its thread"));
        }
        if item.text.is_empty()
            || item.text.len() > 16 * 1024
            || item.text.contains('\0')
            || item.text.trim().is_empty()
        {
            return Err(config("follow-up queue text exceeds its field limits"));
        }
        aggregate = aggregate
            .checked_add(item.text.len())
            .ok_or_else(|| config("thread follow-up queue exceeds its aggregate limit"))?;
    }
    if aggregate > MAX_FOLLOW_UP_QUEUE_TEXT_BYTES {
        return Err(config("thread follow-up queue exceeds its aggregate limit"));
    }
    Ok(())
}

#[cfg(windows)]
fn validate_draft_budget(_doc: &Document) -> DevelopmentResult<()> {
    Ok(())
}

fn validate_run(run: &RunRecord) -> DevelopmentResult<()> {
    if run.engine.is_empty()
        || run.engine.len() > 64
        || run.engine.chars().any(char::is_control)
        || run
            .core_session_id
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
    {
        return Err(config("thread registry run is invalid"));
    }
    let has_session = run.core_session_id.is_some();
    if has_session && run.engine != "glass-core" {
        return Err(config(
            "only glass-core runs may store a Core session reference",
        ));
    }
    if run.classification == RunClassification::RecoveryPending
        && (run.engine != "glass-core" || !has_session)
    {
        return Err(config(
            "recovery-pending runs require an actual Core session reference",
        ));
    }
    if has_session
        && matches!(
            run.classification,
            RunClassification::Queued | RunClassification::Starting
        )
    {
        return Err(config(
            "queued or starting runs cannot have a Core session reference",
        ));
    }
    Ok(())
}
fn config(message: impl Into<String>) -> DevelopmentError {
    DevelopmentError::Config(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn root() -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("glass-thread-store-{n}"));
        fs::create_dir_all(&p).unwrap();
        p
    }
    fn record() -> ThreadRecord {
        ThreadRecord {
            thread_id: random_id("thread").unwrap(),
            title: "Build feature".into(),
            role: "builder".into(),
            created_at_ms: 1,
            origin: crate::thread_store::CreationOrigin::Glass,
            composer_draft: None,
            follow_up_queue: None,
            last_git_commit: None,
            managed_worktree: None,
            send_attempts: Vec::new(),
            #[cfg(windows)]
            send_attempts_opaque: None,
            runs: vec![RunRecord {
                run_id: random_id("run").unwrap(),
                engine: "glass-core".into(),
                core_session_id: None,
                core_session_path: None,
                classification: RunClassification::Starting,
            }],
        }
    }
    #[test]
    fn round_trip_and_reopen_preserves_durable_ids() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let row = record();
        store.create(row.clone()).unwrap();
        let again = ThreadStore::open(&root).unwrap();
        assert_eq!(again.list().unwrap(), vec![row]);
        let bytes = fs::read(root.join(".glass/threads/registry.json")).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("agent-"));
        assert!(!text.contains("job"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mutation_returns_a_timed_error_when_registry_lock_is_held() {
        use fs2::FileExt;

        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        fs::create_dir_all(root.join(".glass/threads")).unwrap();
        let lock_path = root.join(".glass/threads/registry.lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)
            .unwrap();
        lock.lock_exclusive().unwrap();

        let started = Instant::now();
        let error = store.create(record()).unwrap_err();
        let elapsed = started.elapsed();
        FileExt::unlock(&lock).unwrap();

        assert!(
            error
                .to_string()
                .contains("thread registry lock remained busy")
        );
        assert!(elapsed >= REGISTRY_LOCK_TIMEOUT);
        assert!(elapsed < REGISTRY_LOCK_TIMEOUT + Duration::from_secs(1));
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn unrelated_mutation_preserves_send_attempt_payload_without_decoding_it() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let row = record();
        let thread_id = row.thread_id.clone();
        let run_id = row.runs[0].run_id.clone();
        store.create(row).unwrap();

        let path = root.join(".glass/threads/registry.json");
        let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let secret_payload = serde_json::json!([{
            "attemptId": "attempt-opaque-fixture",
            "clientMessageId": "message-opaque-fixture",
            "runId": run_id,
            "mode": "prompt",
            "text": "private prompt must stay opaque",
            "status": "working",
            "createdAtMs": 1,
            "engineRequestId": "request-opaque-fixture"
        }]);
        raw["threads"][0]["sendAttempts"] = secret_payload.clone();
        fs::write(&path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

        let reopened = ThreadStore::open(&root).unwrap();
        assert!(reopened.send_attempts(&thread_id).unwrap().is_empty());
        reopened
            .set_session(&thread_id, &run_id, "session-after-mutation", None)
            .unwrap();

        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["threads"][0]["sendAttempts"], secret_payload);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn composer_draft_round_trips_and_rejects_invalid_cursor_without_overwrite() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let row = record();
        let thread_id = row.thread_id.clone();
        store.create(row).unwrap();
        let draft = ComposerDraftRecord {
            text: "hello λ".into(),
            cursor: "hello ".len(),
        };
        store.set_composer_draft(&thread_id, draft.clone()).unwrap();
        assert_eq!(
            ThreadStore::open(&root)
                .unwrap()
                .composer_draft(&thread_id)
                .unwrap(),
            Some(draft)
        );
        let before = fs::read(&store.path).unwrap();
        let error = store
            .set_composer_draft(
                &thread_id,
                ComposerDraftRecord {
                    text: "λ".into(),
                    cursor: 1,
                },
            )
            .unwrap_err();
        assert!(error.to_string().contains("composer draft"));
        assert_eq!(fs::read(&store.path).unwrap(), before);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn follow_up_queue_round_trips_and_rejects_cross_thread_run_without_overwrite() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let first = record();
        let thread_id = first.thread_id.clone();
        let run_id = first.runs[0].run_id.clone();
        store.create(first).unwrap();
        let entry = FollowUpQueueRecord {
            entry_id: random_id("queue").unwrap(),
            target_run_id: run_id,
            mode: FollowUpQueueMode::Steer,
            text: "Use the tested approach".into(),
            state: FollowUpQueueState::Ready,
        };
        store
            .set_follow_up_queue(&thread_id, vec![entry.clone()])
            .unwrap();
        assert_eq!(
            ThreadStore::open(&root)
                .unwrap()
                .follow_up_queue(&thread_id)
                .unwrap(),
            vec![entry.clone()]
        );
        let before = fs::read(&store.path).unwrap();
        let error = store
            .set_follow_up_queue(
                &thread_id,
                vec![FollowUpQueueRecord {
                    entry_id: random_id("queue").unwrap(),
                    target_run_id: random_id("run").unwrap(),
                    mode: FollowUpQueueMode::FollowUp,
                    text: "Do this later".into(),
                    state: FollowUpQueueState::Ready,
                }],
            )
            .unwrap_err();
        assert!(error.to_string().contains("target run"));
        assert_eq!(fs::read(&store.path).unwrap(), before);
        assert_eq!(store.follow_up_queue(&thread_id).unwrap(), vec![entry]);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn aggregate_follow_up_queue_limit_preserves_committed_queues() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let mut targets = Vec::new();
        for _ in 0..5 {
            let thread = record();
            let target = (thread.thread_id.clone(), thread.runs[0].run_id.clone());
            store.create(thread).unwrap();
            targets.push(target);
        }
        for (thread_id, run_id) in &targets[..4] {
            let queue = (0..4)
                .map(|_| FollowUpQueueRecord {
                    entry_id: random_id("queue").unwrap(),
                    target_run_id: run_id.clone(),
                    mode: FollowUpQueueMode::FollowUp,
                    text: "x".repeat(4096),
                    state: FollowUpQueueState::Ready,
                })
                .collect();
            store.set_follow_up_queue(thread_id, queue).unwrap();
        }
        let before = fs::read(&store.path).unwrap();
        let overflow = vec![FollowUpQueueRecord {
            entry_id: random_id("queue").unwrap(),
            target_run_id: targets[4].1.clone(),
            mode: FollowUpQueueMode::FollowUp,
            text: "x".repeat(16 * 1024),
            state: FollowUpQueueState::Ready,
        }];
        assert!(
            store
                .set_follow_up_queue(&targets[4].0, overflow)
                .unwrap_err()
                .to_string()
                .contains("aggregate limit")
        );
        assert_eq!(fs::read(&store.path).unwrap(), before);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn aggregate_composer_draft_limit_preserves_the_last_committed_registry() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let mut thread_ids = Vec::new();
        for _ in 0..5 {
            let row = record();
            thread_ids.push(row.thread_id.clone());
            store.create(row).unwrap();
        }
        let draft = ComposerDraftRecord {
            text: "x".repeat(16 * 1024),
            cursor: 16 * 1024,
        };
        for thread_id in &thread_ids[..4] {
            store.set_composer_draft(thread_id, draft.clone()).unwrap();
        }
        let before = fs::read(&store.path).unwrap();
        let error = store.set_composer_draft(&thread_ids[4], draft).unwrap_err();
        assert!(error.to_string().contains("aggregate limit"));
        assert_eq!(fs::read(&store.path).unwrap(), before);
        assert_eq!(store.list().unwrap().len(), 5);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn concurrent_mutations_keep_every_thread_record() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let writers: Vec<_> = (0..8)
            .map(|index| {
                let store = store.clone();
                std::thread::spawn(move || {
                    let mut row = record();
                    row.title = format!("writer-{index}");
                    store.create(row).unwrap();
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        assert_eq!(store.list().unwrap().len(), 8);
        let _ = fs::remove_dir_all(root);
    }

    fn attempt(run_id: String) -> SendAttemptRecord {
        SendAttemptRecord {
            attempt_id: random_id("attempt").unwrap(),
            client_message_id: random_id("message").unwrap(),
            target_run_id: run_id,
            mode: SendAttemptMode::FollowUp,
            text: "Please continue with the implementation".into(),
            status: SendAttemptStatus::Dispatching,
            engine_request_id: None,
            created_at_ms: 42,
        }
    }

    #[cfg(unix)]
    #[test]
    fn send_attempt_round_trip_and_status_transitions() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let mut row = record();
        let thread_id = row.thread_id.clone();
        let mut send = attempt(row.runs[0].run_id.clone());
        let attempt_id = send.attempt_id.clone();
        row.send_attempts.clear();
        store.create(row).unwrap();
        store.create_send_attempt(&thread_id, send.clone()).unwrap();
        let mut retry = send.clone();
        retry.attempt_id = random_id("attempt").unwrap();
        store.create_send_attempt(&thread_id, retry).unwrap();
        store
            .update_send_attempt(
                &thread_id,
                &attempt_id,
                SendAttemptStatus::Accepted,
                Some("req-17".into()),
            )
            .unwrap();
        send.status = SendAttemptStatus::Accepted;
        send.engine_request_id = Some("req-17".into());
        assert_eq!(store.send_attempts(&thread_id).unwrap().len(), 2);
        assert_eq!(store.send_attempts(&thread_id).unwrap()[0], send);
        assert!(
            store
                .update_send_attempt(
                    &thread_id,
                    &attempt_id,
                    SendAttemptStatus::Dispatching,
                    None
                )
                .is_err()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn unresolved_send_attempt_becomes_uncertain_on_reopen() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let mut row = record();
        let thread_id = row.thread_id.clone();
        let send = attempt(row.runs[0].run_id.clone());
        let attempt_id = send.attempt_id.clone();
        row.send_attempts.clear();
        store.create(row).unwrap();
        store.create_send_attempt(&thread_id, send).unwrap();
        assert_eq!(
            ThreadStore::open(&root).unwrap().list().unwrap()[0].send_attempts[0].status,
            SendAttemptStatus::Uncertain
        );
        assert!(
            store
                .update_send_attempt(&thread_id, &attempt_id, SendAttemptStatus::Accepted, None)
                .is_err()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn send_attempt_validation_rejects_limits_and_wrong_target_without_overwrite() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let row = record();
        let thread_id = row.thread_id.clone();
        let run_id = row.runs[0].run_id.clone();
        store.create(row).unwrap();
        let before = fs::read(&store.path).unwrap();
        let mut oversized = attempt(run_id);
        oversized.text = "x".repeat(MAX_SEND_ATTEMPT_TEXT_BYTES + 1);
        assert!(store.create_send_attempt(&thread_id, oversized).is_err());
        let mut wrong_target = attempt(random_id("run").unwrap());
        wrong_target.text = "message".into();
        assert!(
            store
                .create_send_attempt(&thread_id, wrong_target)
                .unwrap_err()
                .to_string()
                .contains("target run")
        );
        assert_eq!(fs::read(&store.path).unwrap(), before);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn completed_attempts_are_pruned_but_unresolved_attempts_are_preserved() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let mut thread = record();
        let thread_id = thread.thread_id.clone();
        let run_id = thread.runs[0].run_id.clone();
        let mut oldest_completed_id = String::new();
        for index in 0..MAX_SEND_ATTEMPTS {
            let mut completed = attempt(run_id.clone());
            completed.client_message_id = format!("completed-{index}");
            completed.status = SendAttemptStatus::Settled;
            if index == 0 {
                oldest_completed_id.clone_from(&completed.attempt_id);
            }
            thread.send_attempts.push(completed);
        }
        store.create(thread).unwrap();
        let next = attempt(run_id.clone());
        let next_id = next.attempt_id.clone();
        store.create_send_attempt(&thread_id, next).unwrap();
        let retained = store.send_attempts(&thread_id).unwrap();
        assert_eq!(retained.len(), MAX_SEND_ATTEMPTS);
        assert!(
            !retained
                .iter()
                .any(|attempt| attempt.attempt_id == oldest_completed_id)
        );
        assert!(retained.iter().any(|attempt| attempt.attempt_id == next_id));

        let mut unresolved_thread = record();
        let unresolved_thread_id = unresolved_thread.thread_id.clone();
        let unresolved_run_id = unresolved_thread.runs[0].run_id.clone();
        for _ in 0..MAX_SEND_ATTEMPTS {
            let mut unresolved = attempt(unresolved_run_id.clone());
            unresolved.status = SendAttemptStatus::Uncertain;
            unresolved_thread.send_attempts.push(unresolved);
        }
        store.create(unresolved_thread).unwrap();
        let before = fs::read(&store.path).unwrap();
        let overflow = attempt(unresolved_run_id);
        assert!(
            store
                .create_send_attempt(&unresolved_thread_id, overflow)
                .unwrap_err()
                .to_string()
                .contains("unresolved send attempts")
        );
        assert_eq!(fs::read(&store.path).unwrap(), before);
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn rejects_unknown_schema_without_overwriting() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let row = record();
        store.create(row).unwrap();
        let path = root.join(".glass/threads/registry.json");
        let before = fs::read(&path).unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&before).unwrap();
        value["version"] = serde_json::json!(99);
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let corrupt = fs::read(&path).unwrap();
        assert!(ThreadStore::open(&root).is_err());
        assert_eq!(fs::read(path).unwrap(), corrupt);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn old_thread_records_without_composer_draft_still_open() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        store.create(record()).unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        value["threads"][0]
            .as_object_mut()
            .unwrap()
            .remove("composerDraft");
        value["threads"][0]
            .as_object_mut()
            .unwrap()
            .remove("followUpQueue");
        fs::write(&store.path, serde_json::to_vec(&value).unwrap()).unwrap();
        let reopened = ThreadStore::open(&root).unwrap();
        assert_eq!(reopened.list().unwrap()[0].composer_draft, None);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_preserves_opaque_composer_draft_during_other_registry_mutations() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let row = record();
        let thread_id = row.thread_id.clone();
        let run_id = row.runs[0].run_id.clone();
        store.create(row).unwrap();
        let draft = serde_json::json!({ "text": "private draft", "cursor": 7 });
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        value["threads"][0]["composerDraft"] = draft.clone();
        fs::write(&store.path, serde_json::to_vec(&value).unwrap()).unwrap();

        let reopened = ThreadStore::open(&root).unwrap();
        reopened
            .classify_run(&thread_id, &run_id, RunClassification::Failed)
            .unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(saved["threads"][0]["composerDraft"], draft);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_preserves_opaque_follow_up_queue_during_other_registry_mutations() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let row = record();
        let thread_id = row.thread_id.clone();
        let run_id = row.runs[0].run_id.clone();
        store.create(row).unwrap();
        let queue = serde_json::json!([{ "entryId": "queue-old", "text": "private queued text" }]);
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        value["threads"][0]["followUpQueue"] = queue.clone();
        fs::write(&store.path, serde_json::to_vec(&value).unwrap()).unwrap();

        let reopened = ThreadStore::open(&root).unwrap();
        reopened
            .classify_run(&thread_id, &run_id, RunClassification::Failed)
            .unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&store.path).unwrap()).unwrap();
        assert_eq!(saved["threads"][0]["followUpQueue"], queue);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_project_identity_mismatch_and_preserves_failed_mutation() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let first = record();
        store.create(first).unwrap();
        let path = root.join(".glass/threads/registry.json");
        let before = fs::read(&path).unwrap();
        let other = root.join("other");
        fs::create_dir_all(&other).unwrap();
        let other_store = ThreadStore::open(&other).unwrap();
        fs::create_dir_all(other_store.path.parent().unwrap()).unwrap();
        fs::copy(&path, &other_store.path).unwrap();
        assert!(other_store.list().is_err());
        let mut oversized = record();
        oversized.title = "x".repeat(MAX_BYTES as usize);
        assert!(store.create(oversized).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn registry_and_lock_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        store.create(record()).unwrap();
        let registry_mode = fs::metadata(&store.path).unwrap().permissions().mode() & 0o777;
        let lock_mode = fs::metadata(store.path.with_extension("lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(registry_mode, 0o600);
        assert_eq!(lock_mode, 0o600);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn dangling_registry_symlink_is_not_treated_as_an_empty_store() {
        use std::os::unix::fs::symlink;
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        symlink(root.join("missing-target"), &store.path).unwrap();
        assert!(ThreadStore::open(&root).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn lock_symlink_is_rejected_without_touching_its_target() {
        use std::os::unix::fs::symlink;
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        store.create(record()).unwrap();
        let bytes = fs::read(&store.path).unwrap();
        let lock = store.path.with_extension("lock");
        fs::remove_file(&lock).unwrap();
        let target = root.join("outside");
        fs::write(&target, b"leave me alone").unwrap();
        symlink(&target, &lock).unwrap();
        assert!(store.create(record()).is_err());
        assert_eq!(fs::read(target).unwrap(), b"leave me alone");
        assert_eq!(fs::read(&store.path).unwrap(), bytes);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn initialized_session_becomes_recovery_pending() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let mut row = record();
        row.runs[0].classification = RunClassification::Starting;
        let thread_id = row.thread_id.clone();
        let run_id = row.runs[0].run_id.clone();
        store.create(row).unwrap();
        store
            .set_session(&thread_id, &run_id, "core-session-from-runtime", None)
            .unwrap();
        let reopened = ThreadStore::open(&root).unwrap();
        let row = reopened.list().unwrap().remove(0);
        assert_eq!(
            row.runs[0].core_session_id.as_deref(),
            Some("core-session-from-runtime")
        );
        assert_eq!(
            row.runs[0].classification,
            RunClassification::RecoveryPending
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn initialized_session_persists_immutable_canonical_path() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let mut row = record();
        row.runs[0].classification = RunClassification::Starting;
        let thread_id = row.thread_id.clone();
        let run_id = row.runs[0].run_id.clone();
        store.create(row).unwrap();
        let path = root.join(".glass/agent-sessions/exact.jsonl");
        store
            .set_session(&thread_id, &run_id, "exact", Some(&path))
            .unwrap();
        assert!(
            store
                .set_session(
                    &thread_id,
                    &run_id,
                    "exact",
                    Some(Path::new("/other/exact.jsonl"))
                )
                .is_err()
        );
        let run = store.list().unwrap().remove(0).runs.remove(0);
        assert_eq!(run.core_session_path.as_deref(), Some(path.as_path()));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_session_classification_is_rejected_without_overwriting_registry() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        store.create(record()).unwrap();
        let path = root.join(".glass/threads/registry.json");
        let original = fs::read(&path).unwrap();
        let invalid_runs = [
            serde_json::json!({
                "runId": random_id("run").unwrap(),
                "engine": "glass-core",
                "coreSessionId": null,
                "classification": "recoveryPending"
            }),
            serde_json::json!({
                "runId": random_id("run").unwrap(),
                "engine": "unsupported",
                "coreSessionId": "not-a-core-session",
                "classification": "completed"
            }),
            serde_json::json!({
                "runId": random_id("run").unwrap(),
                "engine": "glass-core",
                "coreSessionId": "session-too-early",
                "classification": "starting"
            }),
        ];
        for invalid_run in invalid_runs {
            let mut value: serde_json::Value = serde_json::from_slice(&original).unwrap();
            value["threads"][0]["runs"][0] = invalid_run;
            fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            let invalid_bytes = fs::read(&path).unwrap();
            assert!(ThreadStore::open(&root).is_err());
            assert_eq!(fs::read(&path).unwrap(), invalid_bytes);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_classification_mutation_preserves_registry_bytes() {
        let root = root();
        let store = ThreadStore::open(&root).unwrap();
        let row = record();
        let thread_id = row.thread_id.clone();
        let run_id = row.runs[0].run_id.clone();
        store.create(row).unwrap();
        let path = root.join(".glass/threads/registry.json");
        let before = fs::read(&path).unwrap();

        let error = store
            .classify_run(&thread_id, &run_id, RunClassification::RecoveryPending)
            .unwrap_err();

        assert!(error.to_string().contains("actual Core session reference"));
        assert_eq!(fs::read(path).unwrap(), before);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn reports_uncertain_durability_when_directory_sync_fails_after_replace() {
        let root = root();
        let source = root.join("registry.tmp");
        let destination = root.join("registry.json");
        fs::write(&source, b"new registry").unwrap();
        fs::write(&destination, b"old registry").unwrap();
        let error = replace_then_sync(&source, &destination, &root, |_| {
            Err(std::io::Error::other("injected directory sync failure"))
        })
        .unwrap_err();
        assert!(error.to_string().contains("replacement already occurred"));
        assert!(error.to_string().contains("durability is uncertain"));
        assert_eq!(fs::read(destination).unwrap(), b"new registry");
        assert!(!source.exists());
        let _ = fs::remove_dir_all(root);
    }
}
