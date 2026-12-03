use serde::{Deserialize, Serialize};

/// One-based line and character-column position in editor text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TextPosition {
    /// One-based line number.
    pub line: u32,
    /// One-based character column within the line; one is before its first character.
    pub column: u32,
}

/// A selection represented by its fixed anchor and active cursor positions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TextSelection {
    /// Position where the selection began.
    pub anchor: TextPosition,
    /// Current cursor position; may be before or after `anchor`.
    pub active: TextPosition,
}
/// Lifecycle of an anchored editor comment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum EditorCommentState {
    Open,
    Resolved,
}

/// A durable human or agent comment anchored to a source range.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EditorComment {
    pub id: String,
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub text: String,
    pub actor: super::Actor,
    pub state: EditorCommentState,
    pub created_revision: u64,
    pub updated_revision: u64,
}

/// Lifecycle of a proposed editor change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum EditorProposalState {
    Pending,
    Accepted,
    Rejected,
    Stale,
}

/// An unsaved, reviewable replacement produced by an agent or human.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EditorProposal {
    pub id: String,
    pub path: String,
    pub summary: String,
    pub actor: super::Actor,
    pub base_hash: String,
    pub base_revision: u64,
    pub original: String,
    pub proposed: String,
    pub state: EditorProposalState,
    pub created_revision: u64,
    pub updated_revision: u64,
}

/// A named in-memory checkpoint of open editor buffers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EditorCheckpoint {
    pub id: String,
    pub name: String,
    pub actor: super::Actor,
    pub revision: u64,
    pub buffers: Vec<super::EditorBuffer>,
}

impl TextSelection {
    pub fn collapsed(position: TextPosition) -> Self {
        Self {
            anchor: position,
            active: position,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.active
    }

    pub fn ordered(&self) -> (TextPosition, TextPosition) {
        if (self.anchor.line, self.anchor.column) <= (self.active.line, self.active.column) {
            (self.anchor, self.active)
        } else {
            (self.active, self.anchor)
        }
    }
}

/// Convert a one-based editor position to a UTF-8 byte offset.
///
/// Columns address character boundaries, not bytes. The position immediately
/// after the final character on a line is valid, including on an empty line.
pub(crate) fn text_position_offset(content: &str, position: TextPosition) -> Option<usize> {
    if position.line == 0 || position.column == 0 {
        return None;
    }

    let mut line_start = 0;
    for (index, line) in content.split('\n').enumerate() {
        if index + 1 == position.line as usize {
            let character_index = position.column.saturating_sub(1) as usize;
            let character_count = line.chars().count();
            if character_index > character_count {
                return None;
            }
            let byte_offset = line
                .char_indices()
                .nth(character_index)
                .map(|(offset, _)| offset)
                .unwrap_or(line.len());
            return Some(line_start + byte_offset);
        }
        line_start = line_start.saturating_add(line.len() + 1);
    }
    None
}

/// Convert a UTF-8 byte offset to the nearest one-based editor position.
pub(crate) fn text_position_at_offset(content: &str, offset: usize) -> Option<TextPosition> {
    if offset > content.len() || !content.is_char_boundary(offset) {
        return None;
    }
    let prefix = &content[..offset];
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() as u32 + 1;
    let column = prefix
        .rsplit_once('\n')
        .map(|(_, current_line)| current_line.chars().count())
        .unwrap_or_else(|| prefix.chars().count()) as u32
        + 1;
    Some(TextPosition { line, column })
}

/// Return ordered UTF-8 byte offsets for a selection.
pub(crate) fn selection_offsets(
    content: &str,
    selection: &TextSelection,
) -> Option<(usize, usize)> {
    let (start, end) = selection.ordered();
    let start_offset = text_position_offset(content, start)?;
    let end_offset = text_position_offset(content, end)?;
    (start_offset <= end_offset).then_some((start_offset, end_offset))
}
/// Coarse syntax categories emitted by [`syntax_spans`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SyntaxKind {
    /// Recognized language keyword.
    Keyword,
    /// Reserved for string-token spans.
    String,
    /// A line comment.
    Comment,
    /// An ASCII decimal number token.
    Number,
}

/// Half-open byte range and category for one syntax span.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyntaxSpan {
    /// Inclusive start byte offset.
    pub start: usize,
    /// Exclusive end byte offset.
    pub end: usize,
    /// Category assigned to the span.
    pub kind: SyntaxKind,
}

/// One-based inclusive line range that can be folded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FoldRegion {
    /// Line containing the opening brace.
    pub start_line: u32,
    /// Line containing the matching closing brace.
    pub end_line: u32,
}

/// Find coarse keyword, comment, and number spans in source text.
///
/// `extension` is a bare lowercase suffix. Supported keyword tables are
/// `rs`, `js`, `jsx`, `ts`, `tsx`, `py`, and `go`; unknown suffixes produce
/// no keyword spans. Returned offsets are UTF-8 byte offsets and output is
/// capped at 4,096 spans. This low-level helper is independent of the
/// private syntect-based TUI renderer.
pub fn syntax_spans(content: &str, extension: &str) -> Vec<SyntaxSpan> {
    let keywords: &[&str] = match extension {
        "rs" => &[
            "fn", "let", "mut", "pub", "impl", "struct", "enum", "match", "use", "mod", "async",
            "await", "return",
        ],
        "js" | "jsx" | "ts" | "tsx" => &[
            "const",
            "let",
            "function",
            "class",
            "interface",
            "type",
            "import",
            "export",
            "return",
            "async",
            "await",
        ],
        "py" => &[
            "def", "class", "import", "from", "return", "async", "await", "if", "else",
        ],
        "go" => &[
            "func",
            "package",
            "import",
            "type",
            "struct",
            "interface",
            "return",
            "go",
            "defer",
        ],
        _ => &[],
    };
    let mut spans = Vec::new();
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('#') {
            let start = offset + line.len().saturating_sub(trimmed.len());
            spans.push(SyntaxSpan {
                start,
                end: offset + line.trim_end_matches('\n').len(),
                kind: SyntaxKind::Comment,
            });
            offset += line.len();
            continue;
        }
        let mut token_start = None;
        for (index, character) in line.char_indices() {
            if character.is_ascii_alphanumeric() || character == '_' {
                token_start.get_or_insert(index);
            } else if let Some(start) = token_start.take() {
                let token = &line[start..index];
                if keywords.contains(&token) {
                    spans.push(SyntaxSpan {
                        start: offset + start,
                        end: offset + index,
                        kind: SyntaxKind::Keyword,
                    });
                } else if token.chars().all(|character| character.is_ascii_digit()) {
                    spans.push(SyntaxSpan {
                        start: offset + start,
                        end: offset + index,
                        kind: SyntaxKind::Number,
                    });
                }
            }
        }
        offset += line.len();
    }
    spans.truncate(4096);
    spans
}

/// Return the matching bracket's character index, if `character_index` points
/// to `(`, `[`, `{`, `)`, `]`, or `}` and a balanced partner exists.
pub fn matching_bracket(content: &str, character_index: usize) -> Option<usize> {
    let characters = content.chars().collect::<Vec<_>>();
    let bracket = *characters.get(character_index)?;
    let (open, close, direction) = match bracket {
        '(' => ('(', ')', 1_i32),
        '[' => ('[', ']', 1),
        '{' => ('{', '}', 1),
        ')' => ('(', ')', -1),
        ']' => ('[', ']', -1),
        '}' => ('{', '}', -1),
        _ => return None,
    };
    let mut depth = 0_i32;
    let mut index = character_index as i32;
    loop {
        index += direction;
        let current = *characters.get(index as usize)?;
        if current == open {
            depth += if direction > 0 { 1 } else { -1 };
        } else if current == close {
            depth += if direction > 0 { -1 } else { 1 };
        }
        if depth == -1 {
            return Some(index as usize);
        }
    }
}

/// Collect brace-delimited fold regions using one-based inclusive line numbers.
///
/// The scan is intentionally lexical and returns at most 1,024 regions.
pub fn fold_regions(content: &str) -> Vec<FoldRegion> {
    let mut stack = Vec::new();
    let mut regions = Vec::new();
    for (line_index, line) in content.lines().enumerate() {
        for character in line.chars() {
            if character == '{' {
                stack.push(line_index as u32 + 1);
            } else if character == '}'
                && let Some(start_line) = stack.pop()
                && line_index as u32 + 1 > start_line
            {
                regions.push(FoldRegion {
                    start_line,
                    end_line: line_index as u32 + 1,
                });
            }
        }
    }
    regions.truncate(1024);
    regions
}

pub(crate) fn apply_lsp_text_edits(
    original: &str,
    edits: &[serde_json::Value],
) -> Result<String, String> {
    if edits.len() > 16_384 {
        return Err("LSP formatter returned too many edits".into());
    }
    let mut resolved = Vec::with_capacity(edits.len());
    for edit in edits {
        let range = edit
            .get("range")
            .ok_or_else(|| "LSP TextEdit omitted its range".to_string())?;
        let start = lsp_position_byte_offset(original, &range["start"])?;
        let end = lsp_position_byte_offset(original, &range["end"])?;
        if start > end {
            return Err("LSP TextEdit range ends before it starts".into());
        }
        let new_text = edit
            .get("newText")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "LSP TextEdit omitted newText".to_string())?;
        resolved.push((start, end, new_text.to_string()));
    }
    resolved.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    for pair in resolved.windows(2) {
        if pair[1].1 > pair[0].0 || pair[1].0 == pair[0].0 {
            return Err("LSP formatter returned overlapping edits".into());
        }
    }
    let mut proposed = original.to_string();
    for (start, end, new_text) in resolved {
        proposed.replace_range(start..end, &new_text);
    }
    Ok(proposed)
}

pub(crate) fn lsp_position_byte_offset(
    text: &str,
    position: &serde_json::Value,
) -> Result<usize, String> {
    let line = position
        .get("line")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "LSP position has no numeric line".to_string())?;
    let character = position
        .get("character")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "LSP position has no numeric character".to_string())?;
    let line = usize::try_from(line).map_err(|_| "LSP line exceeds platform limits".to_string())?;
    let character = usize::try_from(character)
        .map_err(|_| "LSP character exceeds platform limits".to_string())?;
    let mut line_start = 0usize;
    for _ in 0..line {
        let newline = text[line_start..]
            .find('\n')
            .ok_or_else(|| "LSP position line is outside the document".to_string())?;
        line_start += newline + 1;
    }
    let line_end = text[line_start..]
        .find('\n')
        .map(|offset| line_start + offset)
        .unwrap_or(text.len());
    let line_text = &text[line_start..line_end];
    let mut utf16_offset = 0usize;
    for (byte_offset, character_at) in line_text.char_indices() {
        if utf16_offset == character {
            return Ok(line_start + byte_offset);
        }
        utf16_offset += character_at.len_utf16();
        if utf16_offset > character {
            return Err("LSP position splits a UTF-16 surrogate pair".into());
        }
    }
    if utf16_offset == character {
        Ok(line_end)
    } else {
        Err("LSP position character is outside the line".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_intelligence_finds_keywords_brackets_and_folds() {
        let content = "pub fn main() {\n  let value = (1);\n}\n";
        assert!(
            syntax_spans(content, "rs")
                .iter()
                .any(|span| span.kind == SyntaxKind::Keyword)
        );
        let open = content
            .chars()
            .position(|character| character == '(')
            .unwrap();
        assert_eq!(
            content
                .chars()
                .nth(matching_bracket(content, open).unwrap()),
            Some(')')
        );
        assert_eq!(
            fold_regions(content),
            vec![FoldRegion {
                start_line: 1,
                end_line: 3
            }]
        );
    }
}
