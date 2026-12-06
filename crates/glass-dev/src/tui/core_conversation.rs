//! Glass Core conversation presentation shared with the standalone Core TUI.
//!
//! Glass keeps its own project navigation, session identity, draft storage,
//! and event protocol. This adapter translates only conversation entries and
//! typed messages and tool cards into the reusable `glass-tui` transcript.

use super::projection::{ConversationEntry, ConversationKind};

#[derive(Default)]
pub(super) struct TranscriptSearch {
    pub(super) open: bool,
    pub(super) query: String,
    pub(super) selection: usize,
    pub(super) hits: Vec<TranscriptHit>,
}

pub(super) struct TranscriptHit {
    pub(super) entry: usize,
    pub(super) preview: String,
    pub(super) speaker: String,
    identity: Option<String>,
}

impl TranscriptHit {
    pub(super) fn same_entry(&self, other: &Self) -> bool {
        match (&self.identity, &other.identity) {
            (Some(left), Some(right)) => left == right,
            (None, None) => self.entry == other.entry && self.preview == other.preview,
            _ => false,
        }
    }
}

pub(super) fn transcript_hits(entries: &[ConversationEntry], query: &str) -> Vec<TranscriptHit> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let preview = entry.text.lines().find_map(|line| {
                let folded = line.to_lowercase();
                let offset = folded[..folded.find(&query)?]
                    .chars()
                    .count()
                    .saturating_sub(8);
                let excerpt: String = line
                    .chars()
                    .skip(offset)
                    .take(100)
                    .map(|character| {
                        if character.is_control() {
                            ' '
                        } else {
                            character
                        }
                    })
                    .collect();
                Some(if offset > 0 {
                    format!("…{excerpt}")
                } else {
                    excerpt
                })
            })?;
            let speaker = entry.tool_name.as_ref().map_or_else(
                || match entry.kind {
                    super::projection::ConversationKind::User => "USER".into(),
                    super::projection::ConversationKind::Assistant => "ASSISTANT".into(),
                    super::projection::ConversationKind::System => "SYSTEM".into(),
                    super::projection::ConversationKind::Alert => "ALERT".into(),
                    super::projection::ConversationKind::Error => "ERROR".into(),
                },
                |tool| format!("TOOL {tool}"),
            );
            Some(TranscriptHit {
                entry: index,
                preview,
                speaker,
                identity: entry
                    .entry_id
                    .clone()
                    .or_else(|| entry.client_message_id.clone()),
            })
        })
        .collect()
}

pub(super) fn edit_draft(
    text: &str,
    cursor: usize,
    key: glass_tui::crossterm::event::KeyEvent,
) -> (glass_tui::Edit, String, usize) {
    let mut editor = glass_tui::Editor::new();
    editor.set_text(text);
    editor.set_cursor(cursor);
    let outcome = editor.key(key);
    (outcome, editor.text().to_string(), editor.cursor())
}

/// Glass adapter around Core's retained transcript viewport/controller.
pub(super) struct InlineTranscript {
    transcript: glass_tui::Transcript,
    source_key: Option<InlineTranscriptKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InlineTranscriptKey {
    pub(super) event_cursor: u64,
    pub(super) selected_agent: Option<String>,
    pub(super) entry_count: usize,
    pub(super) pending_signature: Vec<(String, super::state::ChatMessageState, Option<String>)>,
    pub(super) expanded_tools: bool,
    pub(super) expanded_tool_call_id: Option<String>,
}

impl Default for InlineTranscript {
    fn default() -> Self {
        let mut transcript = glass_tui::Transcript::new(Vec::new());
        transcript.set_glass_presentation(true);
        Self {
            transcript,
            source_key: None,
        }
    }
}

impl InlineTranscript {
    pub(super) fn invalidate_styles(&mut self) {
        self.transcript.layout.invalidate_styles();
    }
    pub(super) fn set_entries_if_changed(
        &mut self,
        entries: &[ConversationEntry],
        key: InlineTranscriptKey,
        expanded_tools: bool,
    ) {
        if self.source_key.as_ref() == Some(&key) {
            return;
        }
        let expanded_tool_call_id = key.expanded_tool_call_id.clone();
        self.transcript.replace_entries(
            entries
                .iter()
                .enumerate()
                .map(|(turn, entry)| {
                    transcript_entry(
                        entry,
                        turn,
                        expanded_tools,
                        expanded_tool_call_id.as_deref(),
                    )
                })
                .collect(),
        );
        self.source_key = Some(key);
    }

    pub(super) fn visible_lines(
        &mut self,
        width: usize,
        height: usize,
        selected_entry: usize,
    ) -> Vec<glass_tui::ratatui::text::Line<'static>> {
        let width = width.clamp(1, u16::MAX as usize) as u16;
        let viewport = glass_tui::ratatui::layout::Rect::new(
            0,
            0,
            width,
            height.clamp(1, u16::MAX as usize) as u16,
        );
        self.transcript
            .visible_lines(viewport)
            .into_iter()
            .map(|visible| {
                if visible.entry_index != selected_entry {
                    return tint_tool_identity(visible.line);
                }
                let spans = visible
                    .line
                    .spans
                    .into_iter()
                    .map(|span| {
                        glass_tui::ratatui::text::Span::styled(
                            span.content.into_owned(),
                            span.style
                                .add_modifier(glass_tui::ratatui::style::Modifier::REVERSED),
                        )
                    })
                    .collect::<Vec<_>>();
                tint_tool_identity(
                    glass_tui::ratatui::text::Line::from(spans).style(visible.line.style),
                )
            })
            .collect()
    }

    pub(super) fn step(&mut self, delta: isize, height: u16) {
        self.transcript.step(delta, height);
    }

    pub(super) fn top(&mut self) {
        self.transcript.top();
    }

    pub(super) fn follow_tail(&mut self, height: u16) {
        self.transcript.follow_tail(height);
    }

    pub(super) fn focus_entry(&mut self, entry: usize, height: u16) -> bool {
        self.transcript.focus_entry(entry, height)
    }

    pub(super) fn scroll(&self) -> usize {
        self.transcript.scroll
    }

    #[cfg(test)]
    pub(super) fn is_following(&self) -> bool {
        self.transcript.follow
    }

    pub(super) fn total_lines(&self) -> usize {
        self.transcript.total_lines()
    }

    pub(super) fn set_width(&mut self, width: u16) {
        self.transcript.set_width(width.max(1));
    }
}

fn tint_tool_identity(
    mut line: glass_tui::ratatui::text::Line<'static>,
) -> glass_tui::ratatui::text::Line<'static> {
    use glass_tui::theme::{self, Tone};
    let p = theme::workspace::colors();
    let pairs = [
        (Tone::Accent, p.accent_bright),
        (Tone::Secondary, p.function),
        (Tone::Success, p.success),
        (Tone::Warning, p.warning),
        (Tone::Error, p.error),
        (Tone::Body, p.text),
        (Tone::Muted, p.muted),
        (Tone::Border, p.border),
        (Tone::Core, p.core),
    ];
    for span in &mut line.spans {
        if theme::no_color() {
            span.style.fg = Some(glass_tui::ratatui::style::Color::Reset);
            span.style.bg = Some(glass_tui::ratatui::style::Color::Reset);
        } else if let Some((_, color)) = pairs
            .iter()
            .find(|(tone, _)| span.style.fg == Some(theme::color(*tone)))
        {
            span.style.fg = Some(*color);
        }
    }
    let text = line.to_string();
    let color = if text.contains("CORE ·") {
        Some(glass_tui::theme::workspace::colors().core)
    } else if text.contains("GLASS ·") {
        Some(glass_tui::theme::workspace::colors().accent_bright)
    } else {
        None
    };
    if let Some(color) = color
        && let Some(span) = line.spans.first_mut()
    {
        span.style = span.style.fg(color);
    }
    line
}

pub(super) fn transcript_entry(
    entry: &ConversationEntry,
    turn: usize,
    expanded_tools: bool,
    expanded_tool_call_id: Option<&str>,
) -> glass_tui::Entry {
    let mut text = entry.text.clone();
    if entry.kind == ConversationKind::Assistant && entry.streaming {
        if text.is_empty() {
            text = "Thinking…".into();
        } else {
            text.push_str("\n… streaming");
        }
    }
    match entry.kind {
        ConversationKind::User => text = format!("YOU\n{text}"),
        ConversationKind::Assistant => text = format!("GLASS AGENT\n{text}"),
        // The shared transcript already labels system rows; repeating the
        // label in the body produced `system SYSTEM` in Glass.
        ConversationKind::System => {}
        ConversationKind::Alert | ConversationKind::Error => {}
    }
    let role = if entry.tool_card.is_some() {
        if entry
            .tool_card
            .as_ref()
            .is_some_and(|card| card.command == "bash")
            || entry.tool_name.as_deref() == Some("bash")
        {
            glass_tui::Role::Bash
        } else {
            glass_tui::Role::Tool
        }
    } else {
        match entry.kind {
            ConversationKind::User => glass_tui::Role::User,
            ConversationKind::Assistant => glass_tui::Role::Assistant,
            ConversationKind::System | ConversationKind::Alert | ConversationKind::Error => {
                glass_tui::Role::System
            }
        }
    };
    if entry.kind == ConversationKind::Alert {
        text = format!("⚠ ALERT\n{text}");
    } else if entry.kind == ConversationKind::Error && entry.tool_card.is_none() {
        // Browser evidence already starts with its failure marker. Keep one
        // marker while retaining the explicit error heading.
        let marker = if text.starts_with("× ") { "" } else { "× " };
        text = format!("ERROR\n{marker}{text}");
    }
    let tool_card = entry.tool_card.as_ref().map(|card| {
        let mut card = card.clone();
        card.expanded = expanded_tools || expanded_tool_call_id == Some(card.call_id.as_str());
        card
    });
    glass_tui::Entry {
        role,
        text,
        turn,
        tool_card,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: ConversationKind, text: &str) -> ConversationEntry {
        ConversationEntry {
            kind,
            text: text.into(),
            streaming: false,
            entry_id: None,
            client_message_id: None,
            tool_name: None,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        }
    }

    fn key(event_cursor: u64, entry_count: usize) -> InlineTranscriptKey {
        InlineTranscriptKey {
            event_cursor,
            selected_agent: Some("agent-a".into()),
            entry_count,
            pending_signature: Vec::new(),
            expanded_tools: false,
            expanded_tool_call_id: None,
        }
    }

    #[test]
    fn maps_glass_identity_into_shared_transcript_entries() {
        let entry = ConversationEntry {
            kind: ConversationKind::Assistant,
            text: "answer".into(),
            streaming: true,
            entry_id: Some("core-entry".into()),
            client_message_id: Some("glass-message".into()),
            tool_name: None,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        };
        let shared = transcript_entry(&entry, 7, false, None);
        assert_eq!(shared.role, glass_tui::Role::Assistant);
        assert_eq!(shared.text, "GLASS AGENT\nanswer\n… streaming");
        assert_eq!(shared.turn, 7);
        assert!(shared.tool_card.is_none());
        assert_eq!(entry.entry_id.as_deref(), Some("core-entry"));
        assert_eq!(entry.client_message_id.as_deref(), Some("glass-message"));
    }

    #[test]
    fn maps_call_identity_and_status_into_the_shared_tool_card() {
        let mut row = entry(ConversationKind::System, "read file\nfirst output");
        row.tool_name = Some("glass.file.read".into());
        row.tool_card = Some(glass_tui::ToolCard {
            expanded: false,
            call_id: "call-stable-17".into(),
            command: "glass.file.read src/main.rs".into(),
            output: "first output".into(),
            status: "completed".into(),
            elapsed_ms: Some(37),
            spill: None,
            truncated: false,
        });

        let shared = transcript_entry(&row, 4, false, None);
        assert_eq!(shared.role, glass_tui::Role::Tool);
        let card = shared.tool_card.expect("shared tool card");
        assert_eq!(card.call_id, "call-stable-17");
        assert_eq!(card.status, "completed");
        assert_eq!(card.elapsed_ms, Some(37));
    }

    #[test]
    fn expands_only_the_selected_tool_call() {
        let make_entry = |call_id: &str| {
            let mut row = entry(ConversationKind::System, "tool result");
            row.tool_card = Some(glass_tui::ToolCard {
                expanded: false,
                call_id: call_id.into(),
                command: "glass.file.read src/main.rs".into(),
                output: "contents".into(),
                status: "completed".into(),
                elapsed_ms: None,
                spill: None,
                truncated: false,
            });
            row
        };

        let first = transcript_entry(&make_entry("call-a"), 0, false, Some("call-b"));
        let second = transcript_entry(&make_entry("call-b"), 1, false, Some("call-b"));
        assert!(!first.tool_card.expect("first card").expanded);
        assert!(second.tool_card.expect("second card").expanded);
    }

    #[test]
    fn glass_embed_selects_compact_cards_without_changing_core_default() {
        let mut row = entry(ConversationKind::System, "");
        row.tool_name = Some("bash".into());
        row.tool_card = Some(glass_tui::ToolCard {
            expanded: false,
            call_id: "call-glass-1".into(),
            command: "bash".into(),
            output: String::new(),
            status: "completed".into(),
            elapsed_ms: None,
            spill: None,
            truncated: false,
        });
        let mut embedded = InlineTranscript::default();
        embedded.set_entries_if_changed(&[row], key(1, 1), false);
        let rendered = embedded
            .visible_lines(48, 8, usize::MAX)
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("CORE · Terminal · completed"));
        assert!(!rendered.contains("$ bash"));
        assert!(!rendered.contains("0.0s"));
        assert!(!rendered.contains("No output"));

        let mut core = glass_tui::Transcript::new(vec![glass_tui::Entry {
            role: glass_tui::Role::Bash,
            text: String::new(),
            turn: 0,
            tool_card: Some(glass_tui::ToolCard {
                expanded: false,
                call_id: "call-core-1".into(),
                command: "bash".into(),
                output: String::new(),
                status: "completed".into(),
                elapsed_ms: None,
                spill: None,
                truncated: false,
            }),
        }]);
        let core_lines = core.visible_lines(glass_tui::ratatui::layout::Rect::new(0, 0, 48, 8));
        let core_rendered = core_lines
            .iter()
            .map(|line| line.line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(core_rendered.contains("$ bash"));
        assert!(core_rendered.contains("0.0s"));
        assert!(core_rendered.contains("No output"));
    }

    #[test]
    fn shared_transcript_only_returns_the_bounded_viewport_and_preserves_anchor() {
        let mut transcript = InlineTranscript::default();
        let mut entries = (0..100)
            .map(|index| {
                entry(
                    if index % 2 == 0 {
                        ConversationKind::User
                    } else {
                        ConversationKind::Assistant
                    },
                    &format!("message {index} with enough detail to wrap over several lines"),
                )
            })
            .collect::<Vec<_>>();
        transcript.set_entries_if_changed(&entries, key(1, entries.len()), false);
        assert!(transcript.focus_entry(20, 8));
        let selected = transcript.visible_lines(32, 8, 20);
        assert!(selected.iter().any(|line| {
            line.to_string().contains("message 20")
                && line.spans.iter().any(|span| {
                    span.style
                        .add_modifier
                        .contains(glass_tui::ratatui::style::Modifier::REVERSED)
                })
        }));

        transcript.top();
        transcript.step(8, 8);
        let before = transcript.scroll();
        let visible = transcript.visible_lines(32, 8, usize::MAX);
        assert!(visible.len() <= 8);
        assert_eq!(transcript.scroll(), before);

        entries.push(entry(ConversationKind::User, "new tail"));
        transcript.set_entries_if_changed(&entries, key(2, entries.len()), false);
        let _ = transcript.visible_lines(32, 8, usize::MAX);
        assert_eq!(transcript.scroll(), before);
    }

    #[test]
    fn typed_alert_and_error_rows_keep_their_glass_labels() {
        let alert = transcript_entry(
            &entry(ConversationKind::Alert, "approval required"),
            0,
            false,
            None,
        );
        let error = transcript_entry(
            &entry(ConversationKind::Error, "tool failed"),
            1,
            false,
            None,
        );
        assert!(alert.text.starts_with("⚠ ALERT\napproval required"));
        assert!(error.text.starts_with("ERROR\n× tool failed"));
    }

    #[test]
    fn system_and_browser_error_rows_do_not_repeat_transcript_labels() {
        let system = transcript_entry(
            &entry(ConversationKind::System, "Tool repair 1/2"),
            0,
            false,
            None,
        );
        assert_eq!(system.text, "Tool repair 1/2");

        let error = transcript_entry(
            &entry(
                ConversationKind::Error,
                "× glass.browser.navigate · browser evidence",
            ),
            1,
            false,
            None,
        );
        assert_eq!(
            error.text,
            "ERROR\n× glass.browser.navigate · browser evidence"
        );
    }

    #[test]
    fn shared_editor_applies_edits_at_the_glass_persisted_cursor() {
        use glass_tui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let (outcome, text, cursor) = edit_draft(
            "abc",
            1,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        );
        assert_eq!(outcome, glass_tui::Edit::Continue);
        assert_eq!(text, "axbc");
        assert_eq!(cursor, 2);
    }
}

#[cfg(test)]
mod transcript_hit_speaker_tests {
    use super::*;
    use crate::tui::projection::ConversationEntry;

    #[test]
    fn transcript_hits_identify_user_assistant_and_tool_output() {
        let entries = vec![
            ConversationEntry::user("deploy failed", None, None),
            ConversationEntry::assistant("deploy failed because migrations stopped", false, None),
            ConversationEntry::error("deploy failed in cargo test", Some("shell".into())),
        ];
        let hits = transcript_hits(&entries, "deploy failed");
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].speaker, "USER");
        assert_eq!(hits[1].speaker, "ASSISTANT");
        assert_eq!(hits[2].speaker, "TOOL shell");
    }
}
