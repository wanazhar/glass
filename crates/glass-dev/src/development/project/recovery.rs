//! Per-process, leased journals preserve ordinary unsaved buffers across restarts.
use super::*;
use std::sync::{Arc, mpsc};
const LIMIT: usize = 16 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
struct Document {
    version: u8,
    root: PathBuf,
    buffers: Vec<EditorBuffer>,
}
struct Lease {
    path: PathBuf,
    _file: fs::File,
}
impl Lease {
    fn acquire(path: PathBuf) -> Result<Self, String> {
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options
            .open(path.with_extension("lock"))
            .map_err(|e| e.to_string())?;
        if !file.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err("Invalid editor journal lease".into());
        }
        fs2::FileExt::try_lock_exclusive(&file).map_err(|e| e.to_string())?;
        Ok(Self { path, _file: file })
    }
}
pub(super) struct Journal {
    directory: PathBuf,
    root: PathBuf,
    writer: Option<Writer>,
    pub recovered: usize,
    warning: Option<String>,
}
enum Signal {
    Wake,
    Flush(mpsc::Sender<Result<(), String>>),
}
struct Writer {
    tx: Option<mpsc::SyncSender<Signal>>,
    latest: Arc<Mutex<Option<Document>>>,
    failure: Arc<Mutex<Option<String>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}
impl Writer {
    fn new(directory: &Path) -> Result<Self, String> {
        let id = crate::thread_store::random_id("editor-journal").map_err(|e| e.to_string())?;
        let lease = Lease::acquire(directory.join(format!("{id}.json")))?;
        let (tx, rx) = mpsc::sync_channel(1);
        let latest = Arc::new(Mutex::new(None::<Document>));
        let pending = latest.clone();
        let failure = Arc::new(Mutex::new(None));
        let failed = failure.clone();
        let handle = std::thread::spawn(move || {
            let mut empty = true;
            while let Ok(signal) = rx.recv() {
                let document = pending.lock().ok().and_then(|mut value| value.take());
                if let Some(document) = document {
                    let result = serde_json::to_vec(&document)
                        .map_err(|e| e.to_string())
                        .and_then(|bytes| {
                            if bytes.len() > LIMIT {
                                return Err(
                                    "Unsaved editor journal exceeds 16 MiB; save some buffers"
                                        .into(),
                                );
                            }
                            crate::thread_store::write_private_document(
                                &lease.path,
                                lease.path.parent().unwrap(),
                                &bytes,
                            )
                            .map_err(|e| e.to_string())
                        });
                    if result.is_ok() {
                        empty = document.buffers.is_empty();
                    }
                    if let Ok(mut slot) = failed.lock() {
                        *slot = result.err();
                    }
                }
                if let Signal::Flush(reply) = signal {
                    let result = failed
                        .lock()
                        .map_err(|e| e.to_string())
                        .and_then(|e| e.clone().map_or(Ok(()), Err));
                    let _ = reply.send(result);
                }
            }
            if empty {
                let _ = fs::remove_file(&lease.path);
            }
            let _ = fs::remove_file(lease.path.with_extension("lock"));
            // Retain the entire lease, including its file handle, on this thread.
            // Capturing only `lease.path` would release the lock at construction.
            drop(lease);
        });
        Ok(Self {
            tx: Some(tx),
            latest,
            failure,
            handle: Some(handle),
        })
    }
    fn submit(&self, document: Document) -> Result<(), String> {
        *self.latest.lock().map_err(|e| e.to_string())? = Some(document);
        match self
            .tx
            .as_ref()
            .ok_or("Editor journal is closed")?
            .try_send(Signal::Wake)
        {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => Ok(()),
            Err(_) => Err("Editor journal worker stopped".into()),
        }
    }
    fn flush(&self) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .as_ref()
            .ok_or("Editor journal closed")?
            .send(Signal::Flush(reply))
            .map_err(|e| e.to_string())?;
        rx.recv_timeout(Duration::from_secs(30))
            .map_err(|e| e.to_string())?
    }
    fn finish(&mut self) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.finish();
    }
}
impl Journal {
    pub fn new(directory: PathBuf, root: PathBuf) -> Self {
        Self {
            directory,
            root,
            writer: None,
            recovered: 0,
            warning: None,
        }
    }
    fn document(&self, buffers: impl Iterator<Item = EditorBuffer>) -> Result<Document, String> {
        let buffers: Vec<_> = buffers.filter(|b| b.dirty).collect();
        if buffers.len() > 64
            || buffers.iter().map(|b| b.content.len()).sum::<usize>() > 8 * 1024 * 1024
        {
            return Err(
                "Unsaved recovery supports 64 dirty buffers and 8 MiB of text; save some buffers"
                    .into(),
            );
        }
        Ok(Document {
            version: 1,
            root: self.root.clone(),
            buffers,
        })
    }
    pub fn queue(&mut self, buffers: Vec<EditorBuffer>) {
        let result = self.document(buffers.into_iter()).and_then(|document| {
            if document.buffers.is_empty() && self.writer.is_none() {
                return Ok(());
            }
            if self.writer.is_none() {
                self.writer = Some(Writer::new(&self.directory)?);
            }
            self.writer.as_ref().unwrap().submit(document)
        });
        if let Err(error) = result {
            self.warning = Some(error);
        }
    }
    pub fn notice(&self) -> Option<String> {
        self.writer
            .as_ref()
            .and_then(|w| w.failure.lock().ok().and_then(|s| s.clone()))
            .or_else(|| self.warning.clone())
    }
}
impl ProjectWorkspace {
    pub(super) fn queue_editor_recovery(&mut self) {
        self.recovery
            .queue(self.buffers.values().filter(|b| b.dirty).cloned().collect());
    }
    pub(crate) fn editor_recovery_notice(&self) -> Option<String> {
        self.recovery.notice()
    }
    pub(crate) fn recovered_buffer_count(&self) -> usize {
        self.recovery.recovered
    }
    pub(super) fn recover_unsaved_buffers(&mut self) {
        let result = self.import_editor_journals();
        if let Err(error) = result {
            self.recovery.warning = Some(format!("Editor recovery: {error}"));
        }
    }
    fn import_editor_journals(&mut self) -> Result<(), String> {
        let mut entries = fs::read_dir(&self.recovery.directory)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("editor-journal-")
                    && e.path().extension().is_some_and(|v| v == "json")
            })
            .take(65)
            .collect::<Vec<_>>();
        if entries.len() > 64 {
            return Err(
                "Too many editor journals; preserve the journal directory before cleanup".into(),
            );
        }
        entries.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
        let mut claims = Vec::new();
        let mut recovered = BTreeMap::new();
        for entry in entries {
            let Ok(lease) = Lease::acquire(entry.path()) else {
                continue;
            };
            let candidate = (|| -> Result<Vec<(String, EditorBuffer)>, String> {
                let bytes = read_bounded_utf8(&lease.path, LIMIT, "editor journal")
                    .map_err(|e| e.to_string())?;
                let document: Document =
                    serde_json::from_str(&bytes).map_err(|e| format!("Journal retained: {e}"))?;
                if document.version != 1
                    || document.root != self.root
                    || document.buffers.len() > 64
                {
                    return Err(
                        "Journal identity or version mismatch; original journal retained".into(),
                    );
                }
                let mut valid = Vec::new();
                for mut buffer in document.buffers {
                    let (_, path) = self
                        .resolve_path(&buffer.path, true)
                        .map_err(|e| e.to_string())?;
                    if path != buffer.path
                        || buffer.content.len() > MAX_BUFFER_BYTES
                        || buffer.original_hash.len() != 64
                        || !buffer.original_hash.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return Err("Invalid recovered buffer; original journal retained".into());
                    }
                    buffer.dirty =
                        !buffer.original_exists || hash(&buffer.content) != buffer.original_hash;
                    if buffer.dirty {
                        clamp_editor_position(&mut buffer);
                        valid.push((path, buffer));
                    }
                }
                Ok(valid)
            })();
            match candidate {
                Ok(valid) => recovered.extend(valid),
                Err(error) => {
                    self.recovery.warning = Some(format!(
                        "Journal {} retained: {error}",
                        entry.file_name().to_string_lossy()
                    ));
                    continue;
                }
            }
            claims.push(lease);
        }
        if claims.is_empty() {
            return Ok(());
        }
        let document = self.recovery.document(recovered.values().cloned())?;
        let writer = Writer::new(&self.recovery.directory)?;
        writer.submit(document)?;
        writer.flush()?;
        self.recovery.writer = Some(writer);
        self.recovery.recovered = recovered.len();
        self.buffers.extend(recovered);
        self.reconcile_open_buffers().map_err(|e| e.to_string())?;
        for lease in &claims {
            fs::remove_file(&lease.path).map_err(|e| e.to_string())?;
            let _ = fs::remove_file(lease.path.with_extension("lock"));
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_and_deleted_files_recover_and_a_corrupt_journal_does_not_hide_valid_work() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("journal-new").unwrap());
        fs::create_dir(&root).unwrap();
        fs::write(root.join("old.rs"), "base").unwrap();
        let directory;
        {
            let mut project = ProjectWorkspace::open(&root).unwrap();
            directory = project.recovery.directory.clone();
            project
                .edit_buffer("new.rs", "unsaved new".into(), Actor::local())
                .unwrap();
            project
                .edit_buffer("old.rs", "unsaved old".into(), Actor::local())
                .unwrap();
        }
        fs::remove_file(root.join("old.rs")).unwrap();
        let bad = directory.join("editor-journal-broken.json");
        fs::write(&bad, "{broken").unwrap();
        {
            let mut project = ProjectWorkspace::open(&root).unwrap();
            assert_eq!(project.recovered_buffer_count(), 2);
            assert_eq!(
                project
                    .open_buffer("new.rs", Actor::local())
                    .unwrap()
                    .content,
                "unsaved new"
            );
            assert_eq!(
                project
                    .open_buffer("old.rs", Actor::local())
                    .unwrap()
                    .content,
                "unsaved old"
            );
            assert!(project.editor_recovery_notice().is_some());
            assert!(bad.exists());
            assert!(!root.join("new.rs").exists());
            assert!(!root.join("old.rs").exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn unsaved_text_recovers_without_overwriting_changed_disk_and_live_sessions_are_excluded() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("journal-test").unwrap());
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.rs"), "base").unwrap();
        {
            let mut project = ProjectWorkspace::open(&root).unwrap();
            project.open_buffer("a.rs", Actor::local()).unwrap();
            project
                .edit_buffer("a.rs", "my edits".into(), Actor::local())
                .unwrap();
            project.recovery.writer.as_ref().unwrap().flush().unwrap();
            assert!(
                ProjectWorkspace::open(&root)
                    .unwrap()
                    .buffer("a.rs")
                    .is_none()
            );
        }
        fs::write(root.join("a.rs"), "external changes").unwrap();
        {
            let mut project = ProjectWorkspace::open(&root).unwrap();
            let recovered = project.buffer("a.rs").unwrap();
            assert_eq!(recovered.content, "my edits");
            assert!(recovered.external_change.is_some());
            assert_eq!(
                fs::read_to_string(root.join("a.rs")).unwrap(),
                "external changes"
            );
            project.keep_local_buffer("a.rs").unwrap();
            project.save_buffer("a.rs").unwrap();
        }
        assert!(
            ProjectWorkspace::open(&root)
                .unwrap()
                .buffer("a.rs")
                .is_none()
        );
        fs::remove_dir_all(root).unwrap();
    }
}
