//! Bounded workspace watch expressions and breakpoint conditions.
use crate::development::{DevelopmentError, DevelopmentResult};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Conditions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_message: Option<String>,
}
impl Conditions {
    pub fn breakpoint(&self, line: u32) -> crate::debugger::SourceBreakpoint {
        let mut breakpoint = crate::debugger::SourceBreakpoint::line(u64::from(line));
        breakpoint.condition.clone_from(&self.condition);
        breakpoint.hit_condition.clone_from(&self.hit_condition);
        breakpoint.log_message.clone_from(&self.log_message);
        breakpoint
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Options {
    #[serde(default)]
    pub watches: Vec<String>,
    #[serde(default)]
    pub functions: Vec<String>,
    #[serde(default)]
    pub exceptions: Option<Vec<String>>,
    #[serde(default)]
    pub breakpoints: BTreeMap<String, BTreeMap<u32, Conditions>>,
}
pub(crate) struct Store {
    path: PathBuf,
}
impl Store {
    pub fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("debug-options.json"),
        }
    }
    pub fn load(&self) -> DevelopmentResult<Options> {
        match fs::symlink_metadata(&self.path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Options::default());
            }
            Err(error) => return Err(error.into()),
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(invalid("Invalid debug options store")),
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
            return Err(invalid("Invalid debug options store"));
        }
        let mut bytes = Vec::new();
        file.take(256 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 256 * 1024 {
            return Err(invalid("Debug options exceed 256 KiB"));
        }
        let options: Options = serde_json::from_slice(&bytes)?;
        validate(&options)?;
        Ok(options)
    }
    fn update(&self, change: impl FnOnce(&mut Options)) -> DevelopmentResult<Options> {
        let mut open = OpenOptions::new();
        open.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let lock = open.open(self.path.with_extension("lock"))?;
        if !lock.metadata()?.is_file() {
            return Err(invalid("Invalid debug options lock"));
        }
        fs2::FileExt::try_lock_exclusive(&lock)?;
        let mut options = self.load()?;
        change(&mut options);
        validate(&options)?;
        let bytes = serde_json::to_vec(&options)?;
        if bytes.len() > 256 * 1024 {
            return Err(invalid("Debug options exceed 256 KiB"));
        }
        crate::thread_store::write_private_document(
            &self.path,
            self.path.parent().expect("debug options directory"),
            &bytes,
        )?;
        Ok(options)
    }
    pub(crate) fn advanced(
        &self,
        settings: crate::debugger::advanced::Settings,
    ) -> DevelopmentResult<Options> {
        self.update(|o| {
            o.functions = settings.functions;
            o.exceptions = settings.exceptions;
        })
    }
    pub fn watches(&self, expressions: Vec<String>) -> DevelopmentResult<Options> {
        self.update(|options| options.watches = expressions)
    }
    pub fn condition(
        &self,
        path: String,
        line: u32,
        conditions: Conditions,
    ) -> DevelopmentResult<Options> {
        self.update(|options| {
            if conditions == Conditions::default() {
                if let Some(lines) = options.breakpoints.get_mut(&path) {
                    lines.remove(&line);
                    if lines.is_empty() {
                        options.breakpoints.remove(&path);
                    }
                }
            } else {
                options
                    .breakpoints
                    .entry(path)
                    .or_default()
                    .insert(line, conditions);
            }
        })
    }
}
fn invalid(message: &str) -> DevelopmentError {
    DevelopmentError::InvalidInput(message.into())
}
fn validate(options: &Options) -> DevelopmentResult<()> {
    let expression = |text: &str| {
        !text.trim().is_empty() && text.len() <= 512 && !text.chars().any(char::is_control)
    };
    if options.functions.len() > 64
        || options.functions.iter().any(|s| !expression(s))
        || options
            .exceptions
            .as_ref()
            .is_some_and(|v| v.len() > 64 || v.iter().any(|s| !expression(s)))
        || options.watches.len() > 16
        || options.watches.iter().any(|s| !expression(s))
        || options.breakpoints.len() > 128
        || options.breakpoints.iter().any(|(path, lines)| {
            path.is_empty()
                || path.len() > 4096
                || lines.len() > 256
                || lines.iter().any(|(line, conditions)| {
                    conditions
                        .log_message
                        .as_deref()
                        .is_some_and(|s| !expression(s))
                        || *line == 0
                        || conditions
                            .condition
                            .as_deref()
                            .is_some_and(|s| !expression(s))
                        || conditions
                            .hit_condition
                            .as_deref()
                            .is_some_and(|s| !expression(s))
                })
        })
    {
        return Err(invalid(
            "Use up to 16 watches and 256 breakpoints per file, with single-line expressions of 1–512 bytes",
        ));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn debugger_options_persist_independently_and_reject_invalid_values() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("debug-options").unwrap());
        fs::create_dir(&root).unwrap();
        let store = Store::new(&root);
        store.watches(vec!["count + 1".into()]).unwrap();
        let condition = Conditions {
            condition: Some("count > 2".into()),
            hit_condition: Some("3".into()),
            log_message: Some("count={count}".into()),
        };
        store
            .condition("main.rs".into(), 2, condition.clone())
            .unwrap();
        let saved = Store::new(&root).load().unwrap();
        assert_eq!(saved.watches, ["count + 1"]);
        assert_eq!(saved.breakpoints["main.rs"][&2], condition);
        assert!(store.watches(vec!["a\nb".into()]).is_err());
        assert!(store.watches(vec!["x".into(); 17]).is_err());
        assert_eq!(store.load().unwrap().watches, ["count + 1"]);
        store
            .condition("main.rs".into(), 2, Conditions::default())
            .unwrap();
        assert!(store.load().unwrap().breakpoints.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
