//! Head-scoped local review drafts. Never replay a submission automatically.
pub(super) use crate::github::pending_review::Comment as Inline;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum Kind {
    Inline(crate::github::pr_workbench::Anchor),
    Reply(u64),
    Review(String),
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Draft {
    pub kind: Kind,
    pub body: String,
    #[serde(default)]
    pub edit: Option<usize>,
}
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum Delivery {
    #[default]
    Draft,
    Submitting,
    Uncertain,
}
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Record {
    pub repository: String,
    pub number: u64,
    pub head: String,
    pub base: String,
    pub comments: Vec<Inline>,
    pub composing: Option<Draft>,
    pub delivery: Delivery,
}
impl Record {
    pub fn key(&self) -> String {
        format!(
            "{}#{}@{}:{}",
            self.repository, self.number, self.head, self.base
        )
    }
    pub fn empty(&self) -> bool {
        self.comments.is_empty()
            && self.composing.as_ref().is_none_or(|d| d.body.is_empty())
            && self.delivery == Delivery::Draft
    }
    fn validate(&self) -> Result<(), String> {
        if self.number == 0
            || self.repository.len() > 256
            || !self.repository.contains('/')
            || !matches!(self.head.len(), 40 | 64)
            || !self.head.bytes().all(|b| b.is_ascii_hexdigit())
            || !matches!(self.base.len(), 40 | 64)
            || !self.base.bytes().all(|b| b.is_ascii_hexdigit())
            || self.comments.len() > 100
        {
            return Err("Invalid PR draft identity or comment count".into());
        }
        if self.comments.iter().any(|c| {
            c.path.is_empty()
                || c.path.len() > 4096
                || c.line == 0
                || !matches!(c.side.as_str(), "LEFT" | "RIGHT")
                || c.body.trim().is_empty()
                || c.body.len() > 16384
        }) || self
            .composing
            .as_ref()
            .is_some_and(|d| d.body.len() > 16384)
        {
            return Err("PR draft content exceeds its limits".into());
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    records: BTreeMap<String, Record>,
}
pub(super) fn read(path: &std::path::Path) -> Result<BTreeMap<String, Record>, String> {
    let Some(mut file) = super::state_file::read::<File>(path, 2 * 1024 * 1024)? else {
        return Ok(BTreeMap::new());
    };
    if file.version != 1 || file.records.len() > 64 {
        return Err("Unsupported or oversized PR draft store".into());
    }
    for (key, r) in &mut file.records {
        r.validate()?;
        if key != &r.key() {
            return Err("PR draft key does not match its identity".into());
        }
        if r.delivery == Delivery::Submitting {
            r.delivery = Delivery::Uncertain;
        }
    }
    Ok(file.records)
}
pub(super) struct Store {
    pub records: BTreeMap<String, Record>,
    path: PathBuf,
    writer: Option<super::state_file::Writer>,
    document: Vec<u8>,
    pub failed: bool,
}
impl Store {
    pub fn new(path: PathBuf, records: BTreeMap<String, Record>) -> Self {
        Self {
            records,
            path,
            writer: None,
            document: Vec::new(),
            failed: false,
        }
    }
    pub fn put(&mut self, record: &Record) -> Result<(), String> {
        if record.head.is_empty() {
            return Ok(());
        }
        record.validate()?;
        let key = record.key();
        if record.empty() {
            self.records.remove(&key);
        } else {
            if !self.records.contains_key(&key) && self.records.len() >= 64 {
                return Err(
                    "PR draft store is full. Remove a saved draft before adding another.".into(),
                );
            }
            self.records.insert(key, record.clone());
        }
        self.save()
    }
    pub fn remove(&mut self, key: &str) -> Result<(), String> {
        self.records.remove(key);
        self.save()
    }
    fn save(&mut self) -> Result<(), String> {
        #[derive(Serialize)]
        struct View<'a> {
            version: u32,
            records: &'a BTreeMap<String, Record>,
        }
        let bytes = serde_json::to_vec(&View {
            version: 1,
            records: &self.records,
        })
        .map_err(|e| e.to_string())?;
        if bytes.len() > 2 * 1024 * 1024 {
            self.failed = true;
            return Err("PR drafts exceed 2 MiB. Remove a saved draft before leaving.".into());
        }
        if bytes == self.document && !self.failed {
            return Ok(());
        }
        if self.writer.is_none() {
            self.writer = Some(super::state_file::Writer::new(self.path.clone()));
        }
        self.writer.as_ref().unwrap().submit(bytes.clone())?;
        self.document = bytes;
        Ok(())
    }
    pub fn error(&mut self) -> Option<String> {
        let error = self.writer.as_ref().and_then(|w| w.error());
        if error.is_some() {
            self.failed = true;
        }
        error
    }
    pub fn flush(&mut self) -> Result<(), String> {
        self.save()?;
        if let Some(mut writer) = self.writer.take() {
            match writer.finish() {
                Ok(()) => self.failed = false,
                Err(e) => {
                    self.failed = true;
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drafts_are_scoped_to_head_and_interrupted_submission_is_uncertain() {
        let dir = std::env::temp_dir().join(crate::thread_store::random_id("pr-drafts").unwrap());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("drafts.json");
        let mut r = Record {
            repository: "owner/repo".into(),
            number: 7,
            head: "a".repeat(40),
            base: "c".repeat(40),
            composing: Some(Draft {
                kind: Kind::Review("COMMENT".into()),
                body: "keep my draft".into(),
                edit: None,
            }),
            ..Record::default()
        };
        let original = r.key();
        {
            let mut s = Store::new(path.clone(), BTreeMap::new());
            s.put(&r).unwrap();
            r.head = "b".repeat(40);
            r.delivery = Delivery::Submitting;
            s.put(&r).unwrap();
            s.flush().unwrap();
        }
        let records = read(&path).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[&original].composing.as_ref().unwrap().body,
            "keep my draft"
        );
        assert!(records[&r.key()].delivery == Delivery::Uncertain);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
