use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::development::{DevelopmentError, DevelopmentResult};

pub(crate) type SavedBreakpoints = BTreeMap<String, BTreeSet<u32>>;

const MAX_BYTES: u64 = 256 * 1024;
const MAX_FILES: usize = 128;
const MAX_LINES_PER_FILE: usize = 256;

pub(crate) struct BreakpointStore {
    path: PathBuf,
}

impl BreakpointStore {
    pub fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("debug-breakpoints.json"),
        }
    }

    pub fn load(&self) -> DevelopmentResult<SavedBreakpoints> {
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(DevelopmentError::Config("invalid breakpoint store".into())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SavedBreakpoints::new());
            }
            Err(error) => return Err(error.into()),
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(&self.path)?;
        if !file.metadata()?.is_file() {
            return Err(DevelopmentError::Config("invalid breakpoint store".into()));
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(limit_error());
        }
        let saved = serde_json::from_slice(&bytes)?;
        validate_limits(&saved)?;
        Ok(saved)
    }

    pub fn toggle(&self, path: String, line: u32) -> DevelopmentResult<(SavedBreakpoints, bool)> {
        self.change(path, line, true)
    }
    pub fn ensure(&self, path: String, line: u32) -> DevelopmentResult<()> {
        self.change(path, line, false).map(|_| ())
    }
    fn change(
        &self,
        path: String,
        line: u32,
        toggle: bool,
    ) -> DevelopmentResult<(SavedBreakpoints, bool)> {
        let parent = self.path.parent().expect("breakpoint store directory");
        let lock_path = self.path.with_extension("lock");
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let lock = options.open(lock_path)?;
        if !lock.metadata()?.is_file() {
            return Err(DevelopmentError::Config(
                "invalid breakpoint store lock".into(),
            ));
        }
        fs2::FileExt::try_lock_exclusive(&lock)?;
        let mut saved = self.load()?;
        let lines = saved.entry(path.clone()).or_default();
        let added = if toggle && lines.remove(&line) {
            false
        } else {
            lines.insert(line)
        };
        if lines.is_empty() {
            saved.remove(&path);
        }
        validate_limits(&saved)?;
        let bytes = serde_json::to_vec(&saved)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(limit_error());
        }
        crate::thread_store::write_private_document(&self.path, parent, &bytes)?;
        drop(lock);
        Ok((saved, added))
    }
}

fn validate_limits(saved: &SavedBreakpoints) -> DevelopmentResult<()> {
    if saved.len() > MAX_FILES
        || saved
            .values()
            .any(|lines| lines.len() > MAX_LINES_PER_FILE || lines.contains(&0))
    {
        return Err(limit_error());
    }
    Ok(())
}

fn limit_error() -> DevelopmentError {
    DevelopmentError::InvalidInput("saved breakpoints exceed workspace limits".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_breakpoints_survive_reopen_and_toggle_independently() {
        let directory =
            std::env::temp_dir().join(crate::thread_store::random_id("breakpoints").unwrap());
        fs::create_dir(&directory).unwrap();
        let first = BreakpointStore::new(&directory);
        let second = BreakpointStore::new(&directory);
        let source = "src/main.rs".to_owned();
        assert!(first.toggle(source.clone(), 2).unwrap().1);
        assert!(second.toggle(source.clone(), 7).unwrap().1);
        assert_eq!(first.load().unwrap()[&source], BTreeSet::from([2, 7]));
        assert!(!first.toggle(source.clone(), 2).unwrap().1);
        assert!(!second.toggle(source, 7).unwrap().1);
        assert!(BreakpointStore::new(&directory).load().unwrap().is_empty());
        fs::remove_dir_all(directory).unwrap();
    }
}
