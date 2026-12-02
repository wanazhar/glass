//! Read-only, bounded project message search.

use super::core_conversation::{TranscriptHit, transcript_hits};
use super::projection::{ConversationEntry, ConversationKind};
use crate::AgentId;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

const JOURNAL_BYTES: u64 = 512 * 1024;
const PROJECT_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const MAX_RESULTS: usize = 100;

pub(crate) type JournalSource = (AgentId, String, PathBuf);
pub(super) type Archives = BTreeMap<AgentId, Vec<ConversationEntry>>;

#[derive(Default)]
pub(super) struct ProjectSearch {
    pub open: bool,
    pub query: String,
    pub selection: usize,
    pub hits: Vec<ProjectHit>,
    pub archives: Archives,
    pub pending: Option<std::sync::mpsc::Receiver<Result<Archives, String>>>,
    pub error: Option<String>,
    pub preview_owner: Option<AgentId>,
}

pub(super) struct ProjectHit {
    pub agent_id: AgentId,
    pub title: String,
    pub hit: TranscriptHit,
}

pub(super) fn read_archives(sources: Vec<JournalSource>) -> Archives {
    let mut budget = PROJECT_BYTES;
    let mut archives = Archives::new();
    for (agent, session, path) in sources {
        if budget == 0 {
            break;
        }
        let limit = budget.min(JOURNAL_BYTES);
        let (entries, bytes) = read_journal(&session, &path, limit).unwrap_or_default();
        budget = budget.saturating_sub(bytes);
        if !entries.is_empty() {
            archives.insert(agent, entries);
        }
    }
    archives
}

fn read_journal(
    session: &str,
    path: &Path,
    limit: u64,
) -> std::io::Result<(Vec<ConversationEntry>, u64)> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Ok((Vec::new(), 0));
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Ok((Vec::new(), 0));
    }
    let mut reader = BufReader::new(file.take(limit));
    let mut entries = Vec::new();
    let mut offset = 0_u64;
    let mut line = Vec::new();
    loop {
        line.clear();
        let count = reader.read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        let start = offset;
        offset += count as u64;
        if line.last() != Some(&b'\n') {
            break;
        }
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        let kind = match record["k"].as_str() {
            Some("user") => ConversationKind::User,
            Some("assistant") => ConversationKind::Assistant,
            _ => continue,
        };
        let Some(text) = record["t"].as_str() else {
            continue;
        };
        entries.push(ConversationEntry {
            kind,
            text: text.chars().take(16_384).collect(),
            streaming: false,
            entry_id: Some(format!("{session}@{start}")),
            client_message_id: None,
            tool_name: None,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        });
    }
    Ok((entries, offset))
}

pub(super) fn message_hits(
    entries: &[ConversationEntry],
    query: &str,
) -> impl Iterator<Item = TranscriptHit> {
    transcript_hits(entries, query).into_iter().filter(|hit| {
        matches!(
            entries[hit.entry].kind,
            ConversationKind::User | ConversationKind::Assistant
        )
    })
}
