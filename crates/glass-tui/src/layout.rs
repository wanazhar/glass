//! Virtualized transcript layout.
//!
//! The naive approach — wrap every entry, every frame — is O(total history) per
//! frame. At 10k messages that is ~200,000 wrapped lines built to fill a
//! 30-line viewport, which is where pi's #9807 "typing lag at 800+ messages"
//! comes from. Both implementations had the same bug.
//!
//! Instead we lay out each entry once, cache the result, and hand the renderer
//! only the slice of lines the viewport needs. Frame cost becomes proportional
//! to the window, not the history.

use std::collections::HashMap;

use ratatui::{
    layout::Rect,
    text::{Line, Span, Text},
    widgets::ListItem,
};

use crate::{Role, wrap_width};

/// Lines kept in the layout cache before the least-recently-used entries are
/// dropped. Entries are cheap to re-wrap, so this is a memory/CPU tradeoff
/// rather than a correctness one.
const CACHE_CAPACITY: usize = 512;

/// One entry's wrapped lines plus the metadata the renderer needs.
#[derive(Clone)]
struct Laid {
    lines: Vec<Line<'static>>,
}

/// Cumulative line index: `starts[i]` is the first line of entry `i`.
#[derive(Default)]
pub struct Layout {
    cards: HashMap<usize, crate::ToolCard>,
    entries: Vec<(String, Role, usize)>,
    cache: HashMap<usize, Laid>,
    /// Insertion order of `cache` keys, for eviction.
    order: Vec<usize>,
    starts: Vec<usize>,
    total: usize,
    /// Width the cache is currently laid out for. A change invalidates
    /// everything, since soft-wrapping is width-dependent.
    last_width: Option<u16>,
    dirty: bool,
    /// Glass Dev opts into a denser host presentation; Core keeps the legacy
    /// transcript presentation by default.
    glass_presentation: bool,
}

impl Layout {
    pub fn new(entries: Vec<(String, Role, usize)>) -> Self {
        let mut l = Self {
            entries,
            dirty: true,
            ..Default::default()
        };
        l.rebuild_index();
        l
    }

    /// Replace the entry list, dropping the cache only if it actually changed.
    pub fn set_entries(&mut self, entries: Vec<(String, Role, usize)>) {
        if entries.len() == self.entries.len() && self.same_shape(&entries) {
            return;
        }
        self.entries = entries;
        self.dirty = true;
    }

    fn same_shape(&self, other: &[(String, Role, usize)]) -> bool {
        self.entries.iter().zip(other).all(|(a, b)| a == b)
    }

    pub fn cards(&self) -> HashMap<usize, crate::ToolCard> {
        self.cards.clone()
    }

    pub fn set_cards(&mut self, cards: HashMap<usize, crate::ToolCard>) -> bool {
        if self.cards == cards {
            return false;
        }
        self.cards = cards;
        self.dirty = true;
        true
    }

    /// Select Glass Dev's compact tool-card presentation without changing
    /// the default presentation used by standalone Glass Core.
    pub fn set_glass_presentation(&mut self, enabled: bool) {
        if self.glass_presentation != enabled {
            self.glass_presentation = enabled;
            self.dirty = true;
        }
    }

    /// Return one cached entry's presentation rows for an inline host.
    /// Surrounding transcript boundaries are omitted so the host can keep its
    /// own message separators and role framing.
    pub fn entry_lines(&mut self, entry: usize) -> Vec<Line<'static>> {
        if self.dirty {
            self.rebuild_index();
        }
        if entry >= self.entries.len() {
            return Vec::new();
        }
        let width = self.last_width.unwrap_or(80);
        let mut rows = self.lay_out(entry, width).lines;
        self.touch(entry);
        if entry > 0 && rows.first().is_some_and(|line| line.spans.is_empty()) {
            rows.remove(0);
        }
        rows
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_lines(&self) -> usize {
        self.total
    }

    /// Copy of the raw entries, used when a collapse change forces a rebuild.
    pub fn snapshot(&self) -> Vec<(String, Role, usize)> {
        self.entries.clone()
    }

    /// The entry containing `line`, for scroll clamping.
    pub fn entry_at_line(&self, line: usize) -> usize {
        match self.starts.binary_search(&line) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        }
    }

    /// First wrapped row for an entry.
    pub fn line_for_entry(&self, entry: usize) -> Option<usize> {
        self.starts
            .get(entry)
            .copied()
            .filter(|_| entry < self.entries.len())
    }

    /// Raw entry text, including full tool output rather than its rendered preview.
    pub fn entry_text(&self, entry: usize) -> Option<&str> {
        self.entries.get(entry).map(|row| row.0.as_str())
    }

    /// Recompute the line index. Requires every entry to be laid out, so this
    /// is the one genuinely O(history) pass; it only runs when entries change,
    /// not on scroll or on every keystroke.
    fn rebuild_index(&mut self) {
        self.cache.clear();
        self.order.clear();
        self.starts.clear();
        // Must reset: rebuild_index runs again on every width change, and
        // accumulating onto the previous total corrupts the line index.
        self.total = 0;
        self.starts.reserve(self.entries.len() + 1);

        let width = self.last_width.unwrap_or(80);
        for i in 0..self.entries.len() {
            self.starts.push(self.total);
            // Measure without caching: populating the LRU here would evict the
            // entries we are still counting, so every line past the cap would
            // measure as one line and the index would be wrong.
            let (text, role, _) = &self.entries[i];
            let n = self.lines(i, text, *role, width).len().max(1);
            self.total += n;
        }
        self.starts.push(self.total);
        self.dirty = false;
    }

    /// Wrap one entry, caching the result.
    fn lay_out(&mut self, idx: usize, width: u16) -> Laid {
        if let Some(l) = self.cache.get(&idx) {
            return l.clone();
        }
        let (text, role, _) = self.entries[idx].clone();
        let laid = Laid {
            lines: self.lines(idx, &text, role, width),
        };
        self.cache.insert(idx, laid.clone());
        self.order.push(idx);
        if self.order.len() > CACHE_CAPACITY {
            let victim = self.order.remove(0);
            self.cache.remove(&victim);
        }
        laid
    }

    fn lines(&self, idx: usize, text: &str, role: Role, width: u16) -> Vec<Line<'static>> {
        let Some(card) = self.cards.get(&idx).filter(|_| role != Role::Meta) else {
            return entry_lines(text, role, width, idx > 0);
        };
        if self.glass_presentation {
            let mut rows = glass_tool_lines(card, role, text, width);
            if idx > 0 && !self.cards.contains_key(&(idx - 1)) {
                let count = (idx..self.entries.len())
                    .take_while(|i| self.cards.contains_key(i))
                    .count();
                rows.insert(
                    0,
                    Line::from(Span::styled(
                        format!(
                            "Activity · {count} tool{}",
                            if count == 1 { "" } else { "s" }
                        ),
                        ratatui::style::Style::default()
                            .fg(crate::theme::color(crate::theme::Tone::Muted)),
                    )),
                );
                rows.insert(0, Line::default());
            }
            return rows;
        }
        let status = card.status.split(" · ").next().unwrap_or(&card.status);
        let failed = !matches!(status, "exit 0" | "completed" | "running");
        let name = if role == Role::Bash {
            "bash"
        } else {
            card.command.split_whitespace().next().unwrap_or("tool")
        };
        let margin = if width >= 24 {
            2
        } else if width >= 10 {
            1
        } else {
            0
        };
        let card_width = width.saturating_sub(margin + 1).max(1) as usize;
        let mut rows = crate::tool_output::lines(
            name,
            &card.command,
            failed,
            card.elapsed_ms.unwrap_or(0) as f32 / 1000.0,
            if card.expanded { "" } else { &card.output },
            card_width,
            false,
        );
        if card.status == "running" {
            rows[0] = Line::from(Span::styled(
                crate::text::clip(
                    &format!(
                        "{} {name} running · {:.1}s",
                        crate::theme::frame(0),
                        card.elapsed_ms.unwrap_or(0) as f32 / 1000.0
                    ),
                    card_width,
                ),
                role_style(Role::User),
            ));
        }
        if card.expanded {
            rows.pop(); // trailing card spacer
            rows.pop(); // empty preview placeholder
            if card.output.starts_with("## Tasks ") {
                rows.extend(crate::markdown::lines(&card.output, card_width));
            } else {
                let native_file = card.output.lines().take(2).any(|s| s.starts_with("[file "));
                let visual = matches!(
                    name,
                    "view_image" | "web_fetch" | "web_search" | "browser_verify"
                );
                for raw in card.output.lines() {
                    let style = ratatui::style::Style::new().fg(crate::theme::color(
                        crate::tool_output::output_tone(raw, failed, native_file, visual),
                    ));
                    rows.extend(
                        wrap_width(&crate::markdown::sanitize(raw), card_width)
                            .into_iter()
                            .map(|row| Line::from(Span::styled(row, style))),
                    );
                }
            }
        }
        for (show, text, role) in [
            (card.truncated, "Inline output truncated", Role::Meta),
            (
                card.spill.is_some(),
                "Full output available · /details",
                Role::Tool,
            ),
        ] {
            if show {
                rows.extend(
                    crate::text::wrap_words(text, card_width)
                        .into_iter()
                        .map(|row| Line::from(Span::styled(row, role_style(role)))),
                );
            }
        }
        for row in &mut rows {
            row.spans.insert(0, Span::raw(" ".repeat(margin as usize)));
        }
        if idx > 0 {
            rows.insert(0, Line::default());
        }
        rows
    }

    fn touch(&mut self, idx: usize) {
        if let Some(pos) = self.order.iter().position(|&i| i == idx) {
            self.order.remove(pos);
        }
        self.order.push(idx);
    }

    /// Change the wrap width. Every cached entry was wrapped for the old width,
    /// so the whole cache is invalid and the index must be rebuilt.
    pub fn set_width(&mut self, width: u16) {
        if self.last_width == Some(width) && !self.dirty {
            return;
        }
        self.last_width = Some(width);
        self.rebuild_index();
    }
    pub fn width(&self) -> u16 {
        self.last_width.unwrap_or(80)
    }

    /// Rebuild cached presentation after a host changes its semantic palette.
    pub fn invalidate_styles(&mut self) {
        self.dirty = true;
    }

    /// The lines visible in `area`, starting at `scroll`.
    ///
    /// Returns at most `area.height` items, which is the entire point: frame
    /// cost tracks the viewport, not the history.
    pub fn visible(&mut self, scroll: usize, area: Rect) -> Vec<ListItem<'static>> {
        self.visible_lines(scroll, area)
            .into_iter()
            .map(|(_, line)| ListItem::new(Text::from(line)))
            .collect()
    }

    /// The visible wrapped lines paired with their source entry indices.
    ///
    /// Inline hosts use the entry index for selection and actions while
    /// retaining the same bounded cached viewport as the fullscreen reader.
    /// The result contains no more than `area.height` lines and preserves the
    /// cached Markdown and tool-card spans for each line.
    pub fn visible_lines(&mut self, scroll: usize, area: Rect) -> Vec<(usize, Line<'static>)> {
        if self.dirty || self.last_width != Some(area.width) {
            self.last_width = Some(area.width);
            self.rebuild_index();
        }
        if self.entries.is_empty() || area.height == 0 {
            return Vec::new();
        }

        let end = (scroll + area.height as usize).min(self.total);
        let first = scroll.min(self.total.saturating_sub(1));

        let mut out = Vec::with_capacity(area.height as usize);
        let mut line_no = first;

        while line_no < end {
            let idx = self.entry_at_line(line_no);
            if idx >= self.entries.len() {
                break;
            }
            let laid = self.lay_out(idx, area.width);
            self.touch(idx);

            let start = self.starts.get(idx).copied().unwrap_or(0);
            let skip = line_no - start.min(line_no);
            let visible_in_entry = laid.lines.len().max(1);
            let take = (end - line_no).min(visible_in_entry - skip);

            for line in laid.lines.iter().skip(skip).take(take) {
                out.push((idx, line.clone()));
            }
            line_no += take.max(1);
        }
        out
    }

    /// Turn number to scroll to in order to show its first line.
    pub fn line_for_turn(&self, turn: usize) -> Option<usize> {
        self.entries
            .iter()
            .position(|(_, _, t)| *t == turn)
            .and_then(|i| self.starts.get(i).copied())
    }
}

fn completed_activity_summary(card: &crate::ToolCard, identity: &str) -> Option<String> {
    fn count_before(text: &str, word: &str) -> Option<usize> {
        let words = text.split_whitespace().collect::<Vec<_>>();
        words.windows(2).find_map(|p| {
            (p[1].trim_matches([',', ';', '.']) == word)
                .then(|| p[0].parse().ok())
                .flatten()
        })
    }
    let output = crate::markdown::sanitize(&card.output);
    let command = crate::markdown::sanitize(card.command.trim());
    let tests = identity == "Terminal"
        && [
            "pytest",
            "unittest",
            "cargo test",
            "npm test",
            "pnpm test",
            "bun test",
            "go test",
            "dotnet test",
            "vitest",
            "jest",
            "ctest",
        ]
        .iter()
        .any(|runner| command.contains(runner));
    if tests
        && let Some(line) = output
            .lines()
            .rev()
            .find(|line| line.contains(" passed") || line.contains(" failed"))
    {
        let failed = count_before(line, "failed").unwrap_or(0);
        if let Some(passed) = count_before(line, "passed") {
            return Some(format!(
                "Tests · {passed} passed{}",
                if failed > 0 {
                    format!(" · {failed} failed")
                } else {
                    String::new()
                }
            ));
        }
    }
    if tests
        && output.lines().any(|line| line.trim() == "OK")
        && let Some(count) = output.lines().find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("Ran"))
                .then(|| words.next()?.parse::<usize>().ok())
                .flatten()
        })
    {
        return Some(format!("Tests · {count} passed"));
    }
    if matches!(identity, "Terminal" | "Git")
        && command.contains("git diff")
        && let Some(line) = output
            .lines()
            .rev()
            .find(|line| line.contains(" file changed") || line.contains(" files changed"))
    {
        let files = count_before(line, "file").or_else(|| count_before(line, "files"))?;
        let inserted = count_before(line, "insertion(+)")
            .or_else(|| count_before(line, "insertions(+)"))
            .unwrap_or(0);
        let deleted = count_before(line, "deletion(-)")
            .or_else(|| count_before(line, "deletions(-)"))
            .unwrap_or(0);
        return Some(format!(
            "Git diff · {files} file{} · +{inserted} −{deleted}",
            if files == 1 { "" } else { "s" }
        ));
    }
    if command.is_empty() || command == "bash" || command.eq_ignore_ascii_case(identity) {
        return None;
    }
    let command = command.lines().next().unwrap_or_default();
    if matches!(identity.to_ascii_lowercase().as_str(), "read" | "files") {
        let path = command
            .strip_prefix("glass.file.read ")
            .or_else(|| command.strip_prefix("read "))
            .unwrap_or(command)
            .trim_matches(['\"', '\'']);
        return Some(format!(
            "Read · {}",
            path.rsplit('/').next().unwrap_or(path)
        ));
    }
    Some(format!(
        "{} · {command}",
        if identity == "Terminal" {
            "Run"
        } else {
            identity
        }
    ))
}

fn glass_tool_lines(
    card: &crate::ToolCard,
    role: Role,
    text: &str,
    width: u16,
) -> Vec<Line<'static>> {
    use crate::theme::{self, Tone};
    use ratatui::style::{Modifier, Style};

    let width = usize::from(width.max(1));
    let command = card.command.trim();
    let transcript_label = text
        .lines()
        .next()
        .unwrap_or("")
        .trim_start_matches(['✓', '×', '→', ' '])
        .split(" · ")
        .next()
        .unwrap_or("");
    let raw_identity = if role == Role::Bash {
        "bash"
    } else if !transcript_label.is_empty() {
        transcript_label
    } else {
        command.split_whitespace().next().unwrap_or("tool")
    };
    let identity = match raw_identity {
        "bash" => "Terminal".to_string(),
        name if name.starts_with("glass.browser") => "Browser".to_string(),
        name if name.starts_with("glass.git") => "Git".to_string(),
        name if name.starts_with("glass.file") => "Files".to_string(),
        "apply_patch" | "edit" => "Edit".to_string(),
        name => name.replace('_', " "),
    };
    let group = if raw_identity.starts_with("glass.") {
        "GLASS"
    } else {
        "CORE"
    };
    let status = card.status.split(" · ").next().unwrap_or(&card.status);
    let failed = !matches!(status, "exit 0" | "completed" | "running");
    let state = match status {
        "running" => "running".to_string(),
        "completed" | "exit 0" => "completed".to_string(),
        _ => status.to_string(),
    };
    let duration = card
        .elapsed_ms
        .filter(|ms| *ms >= 1_000)
        .map(|ms| format!(" · {:.1}s", ms as f32 / 1_000.0))
        .unwrap_or_default();
    let tone = if failed {
        Tone::Error
    } else if group == "GLASS" {
        Tone::Accent
    } else {
        Tone::Core
    };
    let output = card.output.trim();
    let file_path =
        if identity.eq_ignore_ascii_case("read") || command.starts_with("glass.file.read ") {
            None
        } else {
            output
                .lines()
                .find_map(|line| line.strip_prefix("[file ")?.strip_suffix(']'))
        };
    let (added, removed) = output.lines().fold((0usize, 0usize), |(add, del), line| {
        if line.starts_with("+ ") && !line.starts_with("+++ ") {
            (add + 1, del)
        } else if line.starts_with("- ") && !line.starts_with("--- ") {
            (add, del + 1)
        } else {
            (add, del)
        }
    });
    let edit_summary = file_path
        .map(|path| format!(" · {path} (+{added} −{removed})"))
        .unwrap_or_default();
    let header = format!(
        "{} {group} · {identity} · {state}{duration}{edit_summary}",
        if failed { "×" } else { "✓" }
    );
    let mut rows = vec![Line::from(Span::styled(
        crate::text::clip(&header, width),
        Style::new()
            .fg(theme::color(tone))
            .add_modifier(Modifier::BOLD),
    ))];

    // Completed activity is grouped into compact summaries. Each entry keeps
    // its original index and card, so selection, search and expansion still
    // refer to the exact same tool call and complete output.
    if !card.expanded && !failed && status != "running" && !card.call_id.starts_with("subagent:") {
        if file_path.is_none()
            && let Some(summary) = completed_activity_summary(card, &identity)
        {
            let label = crate::text::clip(&format!("✓ {group} · {summary}"), width);
            let elapsed = if crate::text::width(&label) + crate::text::width(&duration) <= width {
                duration.as_str()
            } else {
                ""
            };
            rows[0] = Line::from(vec![
                Span::styled(
                    format!(
                        "{label}{}",
                        " ".repeat(if elapsed.is_empty() {
                            0
                        } else {
                            width.saturating_sub(
                                crate::text::width(&label) + crate::text::width(elapsed),
                            )
                        })
                    ),
                    Style::new().fg(theme::color(tone)),
                ),
                Span::styled(
                    elapsed.to_owned(),
                    Style::new().fg(theme::color(Tone::Muted)),
                ),
            ]);
        }
        if let Some(path) = file_path
            && crate::text::width(&header) > width
        {
            rows[0] = Line::from(Span::styled(
                crate::text::clip(
                    &format!("✓ {group} · {identity} · {state}{duration}"),
                    width,
                ),
                Style::new().fg(theme::color(tone)),
            ));
            let basename = path.rsplit('/').next().unwrap_or(path);
            rows.push(Line::from(Span::styled(
                crate::text::clip(&format!("  {basename} (+{added} −{removed})"), width),
                Style::new().fg(theme::color(Tone::Body)),
            )));
        }
        if card.truncated {
            rows.push(Line::from(Span::styled(
                "  Output truncated in the event",
                Style::new().fg(theme::color(Tone::Warning)),
            )));
        }
        return rows;
    }

    if !command.is_empty() && command != raw_identity && command != identity {
        let command_line = if card.expanded {
            command.to_string()
        } else {
            crate::text::clip(command, width.saturating_sub(2))
        };
        for row in wrap_width(&crate::markdown::sanitize(command), width.saturating_sub(2)) {
            if !card.expanded && command_line != command {
                rows.push(Line::from(Span::styled(
                    format!("  {command_line}"),
                    Style::new().fg(theme::color(Tone::Secondary)),
                )));
                break;
            }
            rows.push(Line::from(Span::styled(
                format!("  {row}"),
                Style::new().fg(theme::color(Tone::Secondary)),
            )));
        }
    }

    if !output.is_empty() {
        const PREVIEW_OUTPUT_LINES: usize = 3;
        for raw in output.lines().take(if card.expanded {
            usize::MAX
        } else {
            PREVIEW_OUTPUT_LINES
        }) {
            let raw_tone = if failed {
                Tone::Error
            } else if raw.starts_with("+ ") && file_path.is_some() {
                Tone::Success
            } else if raw.starts_with("- ") && file_path.is_some() {
                Tone::Error
            } else if raw.starts_with("[file ") {
                Tone::Accent
            } else {
                Tone::Muted
            };
            for row in wrap_width(&crate::markdown::sanitize(raw), width.saturating_sub(2)) {
                rows.push(Line::from(Span::styled(
                    format!("  {row}"),
                    Style::new().fg(theme::color(raw_tone)),
                )));
            }
        }
        let omitted = output.lines().count().saturating_sub(PREVIEW_OUTPUT_LINES);
        if !card.expanded && omitted > 0 {
            rows.push(Line::from(Span::styled(
                format!("  … +{omitted} lines · Ctrl-O expand"),
                Style::new().fg(theme::color(Tone::Muted)),
            )));
        }
    }
    if card.truncated {
        rows.push(Line::from(Span::styled(
            "  Output truncated in the event",
            Style::new().fg(theme::color(Tone::Warning)),
        )));
    } else if output.is_empty() && card.expanded {
        rows.push(Line::from(Span::styled(
            "  (no output)",
            Style::new().fg(theme::color(Tone::Muted)),
        )));
    }
    rows
}

fn entry_lines(text: &str, role: Role, width: u16, boundary: bool) -> Vec<Line<'static>> {
    let mut lines = build_lines(text, role, width);
    if boundary {
        lines.insert(0, Line::default());
    }
    lines
}

/// Build the display lines for one entry.
///
/// Notices wrap in full in every transcript surface.
pub(crate) fn build_lines(text: &str, role: Role, width: u16) -> Vec<Line<'static>> {
    if role == Role::Meta && text.starts_with("error:") {
        return crate::text::wrap_words(&crate::markdown::sanitize(text), width.max(1) as usize)
            .into_iter()
            .map(|row| {
                Line::from(Span::styled(
                    row,
                    ratatui::style::Style::new().fg(crate::theme::color(crate::theme::Tone::Error)),
                ))
            })
            .collect();
    }
    if role == Role::Meta && text.starts_with("Context: request ") {
        return text
            .lines()
            .flat_map(|line| crate::text::wrap_words(line, width.max(1) as usize))
            .map(|row| Line::from(Span::styled(row, role_style(role))))
            .collect();
    }
    if role == Role::Meta {
        return crate::text::wrap_words(&crate::markdown::sanitize(text), width.max(1) as usize)
            .into_iter()
            .map(|row| Line::from(Span::styled(row, role_style(role))))
            .collect();
    }
    if role == Role::System {
        let margin = if width >= 24 { 2 } else { 0 };
        let column = (width as usize).saturating_sub(margin * 2 + 1).clamp(1, 88);
        let (title, body) = if let Some(body) =
            text.strip_prefix("[teammate update; attributed report, verify claims]\n")
        {
            ("Teammates · attributed reports", body)
        } else if text.starts_with("Recap ·")
            || text.starts_with("Teammate ·")
            || text.starts_with("Teammates ·")
        {
            text.split_once("\n\n").unwrap_or(("Recap", text))
        } else if text.starts_with("error:") {
            ("Error", text)
        } else {
            ("Notice", text)
        };
        let heading = ratatui::style::Style::new()
            .fg(crate::theme::color(if title == "Error" {
                crate::theme::Tone::Error
            } else {
                crate::theme::Tone::Secondary
            }))
            .add_modifier(ratatui::style::Modifier::BOLD);
        let mut rows: Vec<_> = crate::text::wrap_words(title, column)
            .into_iter()
            .map(|row| {
                Line::from(Span::styled(
                    format!("{}{row}", " ".repeat(margin)),
                    heading,
                ))
            })
            .collect();
        rows.extend(
            crate::markdown::lines(body, column)
                .into_iter()
                .map(|mut row| {
                    if row.to_string().starts_with("Alt+A") {
                        for span in &mut row.spans {
                            span.style = span
                                .style
                                .fg(crate::theme::color(crate::theme::Tone::Muted));
                        }
                    }
                    row.spans.insert(0, Span::raw(" ".repeat(margin)));
                    row
                }),
        );
        return rows;
    }

    let prefix = match role {
        Role::User => "❯ ".to_string(),
        Role::Assistant => String::new(),
        _ => crate::text::clip(
            &format!(" {} ", role.label()),
            width.saturating_sub(1) as usize,
        ),
    };
    let content_width = usize::from(width)
        .saturating_sub(crate::text::width(&prefix))
        .max(1);
    let wrapped: Vec<Line<'static>> = if role == Role::Assistant {
        // Assistant prose reads as a narrow indented column; tool cards keep
        // the full width. The margin collapses to zero on tiny terminals.
        let margin = if width >= 24 {
            2
        } else if width >= 10 {
            1
        } else {
            0
        };
        let column = (width as usize).saturating_sub(margin * 2).clamp(1, 88);
        crate::markdown::lines(trim_leading_blank_lines(text), column)
            .into_iter()
            .map(|mut row| {
                row.spans.insert(0, Span::raw(" ".repeat(margin)));
                row
            })
            .collect()
    } else {
        wrap_width(text, content_width)
            .into_iter()
            .map(Line::from)
            .collect()
    };

    // The role label appears only on the first line, so it is built once and
    // consumed on the first iteration rather than cloned per line.
    let mut first = true;
    let mut lines = Vec::with_capacity(wrapped.len());
    for mut line in wrapped {
        if first {
            first = false;
            line.spans
                .insert(0, Span::styled(prefix.clone(), role_style(role)));
        }
        lines.push(line);
    }
    lines
}

/// Remove leading empty display lines without changing the stored entry or
/// stripping indentation from the first visible line.
fn trim_leading_blank_lines(text: &str) -> &str {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        if !content.trim().is_empty() {
            break;
        }
        start += line.len();
    }
    &text[start..]
}

fn role_style(role: Role) -> ratatui::style::Style {
    use crate::theme::{Tone, color};
    use ratatui::style::{Modifier, Style};
    match role {
        Role::User => Style::new()
            .fg(color(Tone::Accent))
            .add_modifier(Modifier::BOLD),
        Role::Assistant => Style::new().fg(color(Tone::Body)),
        Role::Bash => Style::new().fg(color(Tone::Warning)),
        Role::Tool => Style::new().fg(color(Tone::Secondary)),
        Role::System => Style::new().fg(color(Tone::Secondary)),
        Role::Meta => Style::new().fg(color(Tone::Muted)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_and_metadata_wrap_without_losing_their_tail() {
        for role in [Role::System, Role::Meta] {
            for width in [20, 40, 80] {
                let text = format!("{}TAIL_MARKER", "Readable status café 世界. ".repeat(15));
                let mut layout = Layout::new(vec![(text, role, 0)]);
                layout.set_width(width);
                let rows = layout.entry_lines(0);
                assert!(
                    rows.iter()
                        .any(|row| row.to_string().contains("TAIL_MARKER"))
                );
                assert!(
                    rows.iter()
                        .all(|row| crate::text::width(&row.to_string()) <= usize::from(width))
                );
            }
        }
    }

    #[test]
    fn inline_entry_lines_reuse_width_aware_cached_presentation() {
        let mut layout = Layout::new(vec![(
            "First paragraph.\n\nSecond paragraph with **bold**.".into(),
            Role::Assistant,
            0,
        )]);
        layout.set_width(24);
        let first = layout.entry_lines(0);
        assert!(first.iter().any(|line| line.to_string().contains("First")));
        assert!(first.iter().any(|line| line.to_string().trim().is_empty()));
        assert!(first.iter().any(|line| line.to_string().contains("Second")));
        assert_eq!(layout.entry_lines(0), first);
        assert!(layout.entry_lines(4).is_empty());
    }

    #[test]
    fn detailed_tool_output_keeps_preview_colors_and_bounds_running_titles() {
        use crate::theme::{Tone, color};
        let card = crate::ToolCard {
            expanded: true,
            call_id: "file".into(),
            command: "edit src/main.rs".into(),
            output: "[file src/main.rs]\n- removed\n+ added".into(),
            status: "exit 0".into(),
            elapsed_ms: Some(100),
            spill: None,
            truncated: false,
        };
        let mut layout = Layout::new(vec![(String::new(), Role::Tool, 0)]);
        layout.set_cards(HashMap::from([(0, card.clone())]));
        let rows = layout.lines(0, "", Role::Tool, 40);
        for (text, tone) in [("- removed", Tone::Error), ("+ added", Tone::Success)] {
            let row = rows
                .iter()
                .find(|row| row.to_string().contains(text))
                .unwrap();
            assert!(
                row.spans
                    .iter()
                    .any(|span| span.content.contains(text) && span.style.fg == Some(color(tone)))
            );
        }
        let mut running = card;
        running.command = "very_long_extension_tool_name_with_no_spaces".repeat(3);
        running.status = "running".into();
        running.truncated = true;
        running.spill = Some("fixture-only".into());
        layout.set_cards(HashMap::from([(0, running)]));
        for width in 1..=80 {
            assert!(
                layout
                    .lines(0, "", Role::Tool, width)
                    .iter()
                    .all(|row| crate::text::width(&row.to_string()) <= usize::from(width))
            );
        }
    }

    #[test]
    fn completed_activity_summaries_use_observed_results_and_command_identity() {
        let mut card = crate::ToolCard {
            expanded: false,
            call_id: "t".into(),
            command: "python -m unittest".into(),
            output: "Ran 3 tests in 0.1s\n\nOK".into(),
            status: "completed".into(),
            elapsed_ms: None,
            spill: None,
            truncated: false,
        };
        assert_eq!(
            completed_activity_summary(&card, "Terminal").as_deref(),
            Some("Tests · 3 passed")
        );
        card.command = "git diff --stat".into();
        card.output = " 1 file changed, 2 insertions(+), 3 deletions(-)".into();
        assert_eq!(
            completed_activity_summary(&card, "Terminal").as_deref(),
            Some("Git diff · 1 file · +2 −3")
        );
        card.output = "not a test result".into();
        assert_eq!(
            completed_activity_summary(&card, "Terminal").as_deref(),
            Some("Run · git diff --stat")
        );
        card.command = "echo 99 passed".into();
        card.output = "99 passed".into();
        assert_eq!(
            completed_activity_summary(&card, "Terminal").as_deref(),
            Some("Run · echo 99 passed")
        );
        card.command = "src/billing/invoice.py".into();
        assert_eq!(
            completed_activity_summary(&card, "read").as_deref(),
            Some("Read · invoice.py")
        );
        card.output =
            "[file src/billing/invoice.py · revision abc · lines 11/11]\n1|def subtotal(items):\n"
                .into();
        for width in [42, 80] {
            let lines = glass_tool_lines(&card, Role::Tool, "✓ read · done", width);
            assert_eq!(lines.len(), 1);
            assert!(lines[0].to_string().contains("Read · invoice.py"));
            assert!(!lines[0].to_string().contains("(+0"));
        }
        card.expanded = true;
        assert!(
            glass_tool_lines(&card, Role::Tool, "✓ read · done", 80)
                .iter()
                .any(|line| line.to_string().contains("def subtotal"))
        );
    }

    #[test]
    fn glass_tool_summary_retains_diff_counts_and_expands_complete_colored_changes() {
        use crate::theme::{Tone, color};
        let card = crate::ToolCard {
            expanded: false,
            call_id: "edit-1".into(),
            command: "apply_patch".into(),
            output: "[file src/parser.rs]\n- old token\n+ new token\n context\n+ final token"
                .into(),
            status: "exit 0".into(),
            elapsed_ms: Some(1_240),
            spill: None,
            truncated: false,
        };
        let mut layout = Layout::new(vec![("✓ apply_patch · done".into(), Role::Tool, 0)]);
        layout.set_cards(HashMap::from([(0, card.clone())]));
        layout.set_glass_presentation(true);
        layout.set_width(80);
        let preview_lines = layout.entry_lines(0);
        let preview = preview_lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(preview.contains("CORE · Edit · completed · 1.2s · src/parser.rs (+2 −1)"));
        assert_eq!(preview_lines.len(), 1);
        assert!(!preview.contains("+ final token"));
        let mut expanded = card;
        expanded.expanded = true;
        layout.set_cards(HashMap::from([(0, expanded)]));
        let expanded_lines = layout.entry_lines(0);
        assert!(expanded_lines.iter().any(|line| {
            line.spans.iter().any(|span| {
                span.content.contains("+ new token") && span.style.fg == Some(color(Tone::Success))
            })
        }));
        assert!(expanded_lines.iter().any(|line| {
            line.spans.iter().any(|span| {
                span.content.contains("- old token") && span.style.fg == Some(color(Tone::Error))
            })
        }));

        let all = layout
            .entry_lines(0)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("+ final token"));
        assert!(!all.contains("… +2 lines"));
    }

    #[test]
    fn glass_presentation_is_compact_and_core_default_keeps_legacy_card() {
        let card = crate::ToolCard {
            expanded: false,
            call_id: "call-1".into(),
            command: "bash".into(),
            output: String::new(),
            status: "completed".into(),
            elapsed_ms: None,
            spill: None,
            truncated: false,
        };
        let mut glass = Layout::new(vec![(String::new(), Role::Bash, 0)]);
        glass.set_cards(HashMap::from([(0, card.clone())]));
        glass.set_glass_presentation(true);
        let compact = glass
            .entry_lines(0)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(compact.contains("CORE · Terminal · completed"));
        assert!(!compact.contains("$ bash"));
        assert!(!compact.contains("0.0s"));
        assert!(!compact.contains("No output"));
        assert_eq!(
            glass.entry_lines(0)[0].spans[0].style.fg,
            Some(crate::theme::color(crate::theme::Tone::Core))
        );

        let mut core = Layout::new(vec![(String::new(), Role::Bash, 0)]);
        core.set_cards(HashMap::from([(0, card)]));
        let native = core
            .entry_lines(0)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(native.contains("bash"));
        assert!(native.contains("$ bash"));
        assert!(native.contains("0.0s"));
        assert!(native.contains("No output"));

        let browser = crate::ToolCard {
            command: "glass.browser.act navigate https://example.test".into(),
            ..crate::ToolCard {
                expanded: false,
                call_id: "call-browser".into(),
                command: String::new(),
                output: "fixture page loaded".into(),
                status: "completed".into(),
                elapsed_ms: Some(1_400),
                spill: None,
                truncated: false,
            }
        };
        let mut host = Layout::new(vec![(String::new(), Role::Tool, 0)]);
        host.set_cards(HashMap::from([(0, browser)]));
        host.set_glass_presentation(true);
        host.set_width(120);
        let row = host
            .entry_lines(0)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(row.contains("GLASS · Browser · glass.browser.act navigate"));
        assert!(row.contains("1.4s"));
    }
    #[test]
    fn tool_cards_use_bounded_colored_renderer_until_explicit_expansion() {
        let mut layout = Layout::new(vec![("legacy plain text".into(), Role::Bash, 1)]);
        layout.set_glass_presentation(true);
        let card = crate::ToolCard {
            expanded: false,
            call_id: "id".into(),
            command: format!("cat {}", "large-command ".repeat(1000)),
            output: (0..30).map(|i| format!("output {i}\n")).collect(),
            status: "exit 0".into(),
            elapsed_ms: Some(200),
            spill: None,
            truncated: false,
        };
        layout.set_cards(HashMap::from([(0, card.clone())]));
        layout.set_width(40);
        let lines = layout.lines(0, "✓ bash · done", Role::Bash, 40);
        assert!(lines.len() < 15);
        assert!(lines[0].to_string().contains("✓ CORE · Run · cat"));
        assert!(!lines.iter().any(|l| l.to_string().contains("output 29")));
        let mut truncated = card.clone();
        truncated.status = "exit 0 · truncated".into();
        truncated.truncated = true;
        layout.set_cards(HashMap::from([(0, truncated)]));
        assert!(
            layout.lines(0, "✓ bash · done", Role::Bash, 40)[0]
                .to_string()
                .contains("✓ CORE · Run · cat")
        );
        let mut expanded = card;
        expanded.expanded = true;
        layout.set_cards(HashMap::from([(0, expanded)]));
        layout.set_width(40);
        assert!(
            layout
                .lines(0, "", Role::Bash, 40)
                .iter()
                .any(|l| l.to_string().contains("output 29"))
        );
    }

    #[test]
    fn turn_summary_replays_every_line() {
        let rows = build_lines(
            "Context: request 2 · /context\nTurn: 120 input · 20 output\n140 session total tokens\n8% context\ncost unavailable",
            Role::Meta,
            20,
        );
        let text = rows
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("cost unavailable"));
        assert!(text.contains("8% context"));
        assert!(
            rows.iter()
                .all(|r| crate::text::width(&r.to_string()) <= 20)
        );
    }

    #[test]
    fn persisted_errors_are_red_and_wrap_fully() {
        let text = "error: provider returned no text or tool calls; finish=stop";
        let rows = build_lines(text, Role::Meta, 20);
        assert!(rows.len() > 1);
        assert!(
            rows.iter()
                .flat_map(|r| &r.spans)
                .all(|s| s.style.fg == Some(crate::theme::color(crate::theme::Tone::Error)))
        );
        assert!(
            rows.iter()
                .flat_map(|r| &r.spans)
                .any(|s| s.content.contains("finish=stop"))
        );
    }

    #[test]
    fn replacing_same_length_text_updates_the_layout() {
        let mut layout = Layout::new(vec![("old".into(), Role::User, 1)]);
        layout.set_entries(vec![("new".into(), Role::User, 1)]);
        assert_eq!(layout.entries[0].0, "new");
    }

    #[test]
    fn user_prompt_marker_uses_theme_accent_and_assistant_has_no_role_heading() {
        // The doc requires main chat to share theme semantics, so the marker is
        // the active palette accent rather than a hardcoded color.
        let user = build_lines("do the task", Role::User, 40);
        assert_eq!(user[0].to_string(), "❯ do the task");
        assert_eq!(
            user[0].spans[0].style.fg,
            Some(crate::theme::color(crate::theme::Tone::Accent))
        );
        assert!(
            user[0].spans[0]
                .style
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD)
        );

        // Aurora accent is the cyan-equivalent index the reader contract names.
        assert_eq!(crate::theme::current(), 0);
        assert_eq!(
            crate::theme::color(crate::theme::Tone::Accent),
            if crate::theme::no_color() {
                ratatui::style::Color::Reset
            } else {
                ratatui::style::Color::Indexed(81)
            }
        );

        let assistant = build_lines("A plain answer", Role::Assistant, 40);
        assert!(!assistant[0].to_string().contains("glass"));
        assert!(!assistant[0].to_string().contains("Assistant"));
    }

    #[test]
    fn entries_have_one_compact_blank_boundary() {
        let lines = entry_lines("reply", Role::Assistant, 40, true);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].to_string().is_empty());
        // Assistant prose sits in an indented reading column; only the margin
        // differs from the source text, which stays exact elsewhere.
        assert_eq!(lines[1].to_string(), "  reply");
        assert_eq!(lines[1].to_string().trim_start(), "reply");
    }

    #[test]
    fn assistant_display_drops_only_leading_blank_lines() {
        assert_eq!(
            trim_leading_blank_lines("\n \t\n  indented prose"),
            "  indented prose"
        );
        let assistant = build_lines("\n\nanswer", Role::Assistant, 40);
        assert_eq!(assistant.len(), 1);
        assert_eq!(assistant[0].to_string().trim_start(), "answer");
    }

    fn entries(n: usize) -> Vec<(String, Role, usize)> {
        (0..n)
            .map(|i| {
                (
                    format!("entry {i} with some text to wrap around"),
                    Role::User,
                    i,
                )
            })
            .collect()
    }

    fn rect(h: u16) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: 80,
            height: h,
        }
    }

    #[test]
    fn builds_only_the_visible_window() {
        let mut l = Layout::new(entries(5000));
        l.set_width(80);
        let items = l.visible(0, rect(30));
        assert!(
            items.len() <= 30,
            "built {} items for a 30-row viewport",
            items.len()
        );
        assert!(!items.is_empty());
    }

    #[test]
    fn inline_visible_lines_include_source_and_stay_within_height() {
        let mut l = Layout::new(entries(5000));
        let area = rect(7);
        let lines = l.visible_lines(100, area);
        assert!(!lines.is_empty());
        assert!(lines.len() <= usize::from(area.height));
        assert!(lines.iter().all(|(entry, _)| *entry < 5000));
    }

    #[test]
    fn frame_cost_is_independent_of_history() {
        // The core win: a 10-line viewport over 1,000 entries must do the same
        // work as over 100.
        let mut small = Layout::new(entries(100));
        let mut large = Layout::new(entries(10_000));
        let a = small.visible(0, rect(10)).len();
        let b = large.visible(0, rect(10)).len();
        assert_eq!(a, b, "viewport size must not depend on history length");
    }

    #[test]
    fn scrolling_moves_the_window() {
        let mut l = Layout::new(entries(200));
        let top = l.visible(0, rect(5));
        let mid = l.visible(100, rect(5));
        assert_ne!(top[0], mid[0], "scrolling must change what is shown");
    }

    #[test]
    fn total_lines_grows_with_entries() {
        let l = Layout::new(entries(50));
        assert!(
            l.total_lines() >= 50,
            "each entry contributes at least one line"
        );
    }

    #[test]
    fn entry_index_is_monotonic() {
        let l = Layout::new(entries(100));
        for line in 0..l.total_lines() {
            let e = l.entry_at_line(line);
            assert!(e < 100, "line {line} mapped to entry {e}");
        }
    }

    #[test]
    fn cache_is_bounded() {
        let mut l = Layout::new(entries(10_000));
        l.set_width(80);
        let _ = l.visible(9_000, rect(30));
        assert!(
            l.cache.len() <= CACHE_CAPACITY,
            "cache grew to {}",
            l.cache.len()
        );
    }

    #[test]
    fn width_change_invalidates_layout() {
        // Each entry is short enough to fit on one line at 80 columns, but
        // wraps to several at 20, so the total line count must grow.
        let mut l = Layout::new(entries(20));
        let wide = Rect {
            x: 0,
            y: 0,
            width: 80,
            height: 10,
        };
        let _ = l.visible(0, wide);
        let at_80 = l.total_lines();

        let narrow = Rect {
            x: 0,
            y: 0,
            width: 20,
            height: 10,
        };
        let _ = l.visible(0, narrow);
        assert!(
            l.total_lines() > at_80,
            "narrower width must re-wrap: {} vs {at_80}",
            l.total_lines()
        );
    }

    #[test]
    fn empty_transcript_renders_nothing() {
        let mut l = Layout::new(Vec::new());
        assert!(l.visible(0, rect(30)).is_empty());
        assert!(l.is_empty());
    }

    #[test]
    fn scroll_past_the_end_is_clamped() {
        let mut l = Layout::new(entries(20));
        let items = l.visible(100_000, rect(10));
        assert!(items.len() <= 10);
    }

    #[test]
    fn zero_height_returns_nothing() {
        let mut l = Layout::new(entries(100));
        assert!(
            l.visible(
                0,
                Rect {
                    x: 0,
                    y: 0,
                    width: 80,
                    height: 0
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn line_for_turn_finds_the_entry() {
        let l = Layout::new(entries(30));
        let line = l.line_for_turn(10).expect("turn 10 exists");
        assert_eq!(l.entry_at_line(line), 10);
    }

    #[test]
    fn meta_entries_collapse_to_one_line() {
        let lines = build_lines("dropped 12, kept 6", Role::Meta, 80);
        assert_eq!(lines.len(), 1, "a compaction marker must not wrap");
    }
}
