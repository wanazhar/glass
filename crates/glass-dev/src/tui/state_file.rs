//! Bounded, atomic local UI state with a coalescing writer off the input loop.
use std::{
    fs::OpenOptions,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    thread::JoinHandle,
};
pub(super) fn read<T: serde::de::DeserializeOwned>(
    path: &Path,
    limit: u64,
) -> Result<Option<T>, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("UI state must be a regular file".into());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err("UI state exceeds its storage limit".into());
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| e.to_string())
}
pub(super) struct Writer {
    signal: Option<SyncSender<()>>,
    latest: Arc<Mutex<Option<Vec<u8>>>>,
    worker: Option<JoinHandle<()>>,
    errors: Receiver<String>,
    failure: Arc<Mutex<Option<String>>>,
}
impl Writer {
    pub fn new(path: PathBuf) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let (errors, error_rx) = mpsc::sync_channel(4);
        let latest = Arc::new(Mutex::new(None::<Vec<u8>>));
        let pending = latest.clone();
        let failure = Arc::new(Mutex::new(None));
        let failed = failure.clone();
        let worker = std::thread::spawn(move || {
            while rx.recv().is_ok() {
                let bytes = pending.lock().ok().and_then(|mut p| p.take());
                if let Some(bytes) = bytes {
                    let result = crate::thread_store::write_private_document(
                        &path,
                        path.parent().expect("UI state parent"),
                        &bytes,
                    );
                    let message = result.err().map(|e| e.to_string());
                    if let Some(error) = &message {
                        let _ = errors.try_send(error.clone());
                    }
                    if let Ok(mut slot) = failed.lock() {
                        *slot = message;
                    }
                }
            }
        });
        Self {
            signal: Some(tx),
            latest,
            worker: Some(worker),
            errors: error_rx,
            failure,
        }
    }
    pub fn submit(&self, bytes: Vec<u8>) -> Result<(), String> {
        if bytes.len() > 2 * 1024 * 1024 {
            return Err("UI state exceeds 2 MiB".into());
        }
        *self.latest.lock().map_err(|e| e.to_string())? = Some(bytes);
        match self
            .signal
            .as_ref()
            .ok_or("UI state writer closed")?
            .try_send(())
        {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(()),
            Err(_) => Err("UI state writer stopped".into()),
        }
    }
    pub fn finish(&mut self) -> Result<(), String> {
        self.signal.take();
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| "UI state writer failed".to_owned())?;
        }
        self.failure
            .lock()
            .map_err(|e| e.to_string())?
            .clone()
            .map_or(Ok(()), Err)
    }
    pub fn error(&self) -> Option<String> {
        self.errors.try_iter().last()
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coalesced_state_flushes_latest_on_close_and_bounds_reads() {
        let dir = std::env::temp_dir().join(crate::thread_store::random_id("ui-state").unwrap());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("state.json");
        {
            let w = Writer::new(path.clone());
            for n in 0..64 {
                w.submit(serde_json::to_vec(&n).unwrap()).unwrap();
            }
        }
        assert_eq!(read::<u32>(&path, 1024).unwrap(), Some(63));
        assert!(read::<u32>(&path, 1).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
