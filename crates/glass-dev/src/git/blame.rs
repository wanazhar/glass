//! Bounded line attribution for an exact editor or file snapshot.

use super::{GitError, GitResult, GitService};

pub(crate) const PAGE_LINES: usize = 1_000;

#[derive(Debug)]
pub(crate) struct BlameLine {
    pub commit: Option<String>,
    pub line: usize,
    pub author: String,
    pub summary: String,
    pub text: String,
}

#[derive(Debug)]
pub(crate) struct BlameSnapshot {
    pub path: String,
    pub fingerprint: String,
    pub start: usize,
    pub total: usize,
    pub lines: Vec<BlameLine>,
}

impl GitService {
    pub(crate) fn blame_snapshot(
        &self,
        path: &str,
        content: String,
        start: usize,
    ) -> GitResult<BlameSnapshot> {
        let path = super::validate_relative_path(path)?;
        if content.len() > crate::development::MAX_BUFFER_BYTES || content.contains('\0') {
            return Err(GitError::InvalidInput(
                "Blame requires a bounded text buffer".into(),
            ));
        }
        let total = content.lines().count();
        let start = start.max(1).min(total.max(1));
        let end = start.saturating_add(PAGE_LINES - 1).min(total);
        let fingerprint = super::diff_fingerprint(&content);
        let lines = if total == 0 {
            Vec::new()
        } else {
            let range = format!("{start},{end}");
            let mut command = super::git_command(&self.root);
            command.args(super::git_safety_overrides("blame"));
            let result = super::run_git_with_input(
                command,
                &[
                    "blame",
                    "--line-porcelain",
                    "--no-textconv",
                    "--contents",
                    "-",
                    "-L",
                    &range,
                    "--",
                    &path,
                ],
                self.timeout,
                "read line attribution",
                Some(content),
            )?;
            parse_lines(&result.stdout)?
        };
        Ok(BlameSnapshot {
            path,
            fingerprint,
            start,
            total,
            lines,
        })
    }
}

fn parse_lines(output: &str) -> GitResult<Vec<BlameLine>> {
    let invalid = || GitError::InvalidInput("Git returned incomplete line attribution".into());
    let mut rows = Vec::new();
    let mut current = None;
    for line in output.lines() {
        if let Some(text) = line.strip_prefix('\t') {
            let mut row: BlameLine = current.take().ok_or_else(invalid)?;
            row.text = text.to_owned();
            rows.push(row);
        } else if let Some(row) = &mut current {
            if let Some(author) = line.strip_prefix("author ") {
                row.author = author.to_owned();
            } else if let Some(summary) = line.strip_prefix("summary ") {
                row.summary = summary.to_owned();
            }
        } else {
            let fields: Vec<_> = line.split_whitespace().collect();
            let id = fields.first().ok_or_else(invalid)?;
            if !matches!(id.len(), 40 | 64) || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(invalid());
            }
            let number = fields
                .get(2)
                .and_then(|number| number.parse::<usize>().ok())
                .filter(|number| *number > 0)
                .ok_or_else(invalid)?;
            current = Some(BlameLine {
                commit: (!id.bytes().all(|byte| byte == b'0')).then(|| (*id).to_owned()),
                line: number,
                author: String::new(),
                summary: String::new(),
                text: String::new(),
            });
        }
    }
    if current.is_some() || rows.len() > PAGE_LINES {
        return Err(invalid());
    }
    Ok(rows)
}
