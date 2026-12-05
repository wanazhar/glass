use super::syntax::SyntaxHighlighter;
use glass_tui::theme::workspace::colors;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use std::collections::BTreeMap;

const MAX_HIGHLIGHT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileKind {
    Rust,
    JavaScript,
    TypeScript,
    Python,
    Go,
    Java,
    CLike,
    Shell,
    Json,
    Toml,
    Yaml,
    Markdown,
    Mermaid,
    Html,
    Css,
    Sql,
    Plain,
}

impl FileKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::Java => "Java",
            Self::CLike => "C/C++",
            Self::Shell => "Shell",
            Self::Json => "JSON",
            Self::Toml => "TOML",
            Self::Yaml => "YAML",
            Self::Markdown => "Markdown",
            Self::Mermaid => "Mermaid",
            Self::Html => "HTML",
            Self::Css => "CSS",
            Self::Sql => "SQL",
            Self::Plain => "Plain text",
        }
    }
}

pub(crate) fn classify(path: &str) -> FileKind {
    let lower = path.to_ascii_lowercase();
    if let Some(kind) = match lower.as_str() {
        "rust" | "rs" => Some(FileKind::Rust),
        "javascript" | "js" => Some(FileKind::JavaScript),
        "typescript" | "ts" => Some(FileKind::TypeScript),
        "python" | "py" => Some(FileKind::Python),
        "golang" | "go" => Some(FileKind::Go),
        "shell" | "bash" | "sh" => Some(FileKind::Shell),
        "json" => Some(FileKind::Json),
        "toml" => Some(FileKind::Toml),
        "yaml" | "yml" => Some(FileKind::Yaml),
        "markdown" | "md" => Some(FileKind::Markdown),
        "mermaid" | "mmd" => Some(FileKind::Mermaid),
        "html" => Some(FileKind::Html),
        "css" => Some(FileKind::Css),
        "sql" => Some(FileKind::Sql),
        _ => None,
    } {
        return kind;
    }
    let file_name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    if file_name == "dockerfile" || file_name.starts_with("dockerfile.") {
        return FileKind::Shell;
    }
    if file_name == "makefile" || file_name == "justfile" {
        return FileKind::Shell;
    }
    if file_name == "cargo.toml" || file_name == "pyproject.toml" {
        return FileKind::Toml;
    }
    if file_name == "readme" || file_name.starts_with("readme.") {
        return FileKind::Markdown;
    }
    let extension = lower.rsplit('.').next().unwrap_or_default();
    match extension {
        "rs" => FileKind::Rust,
        "js" | "jsx" | "mjs" | "cjs" => FileKind::JavaScript,
        "ts" | "tsx" | "mts" | "cts" => FileKind::TypeScript,
        "py" | "pyw" => FileKind::Python,
        "go" => FileKind::Go,
        "java" | "kt" | "kts" | "scala" => FileKind::Java,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => FileKind::CLike,
        "sh" | "bash" | "zsh" | "fish" | "ps1" => FileKind::Shell,
        "json" | "jsonc" | "json5" => FileKind::Json,
        "toml" => FileKind::Toml,
        "yaml" | "yml" => FileKind::Yaml,
        "md" | "markdown" | "mdx" => FileKind::Markdown,
        "mmd" | "mermaid" => FileKind::Mermaid,
        "html" | "htm" | "xml" | "svg" => FileKind::Html,
        "css" | "scss" | "less" => FileKind::Css,
        "sql" => FileKind::Sql,
        _ => FileKind::Plain,
    }
}

pub(crate) fn render_editor(
    path: &str,
    content: &str,
    selection: Option<&crate::development::TextSelection>,
) -> Text<'static> {
    let selection = selection.filter(|selection| !selection.is_empty());
    if !content
        .lines()
        .any(|line| editor_header_path(line).is_some())
    {
        return render_source(path, content);
    }
    let fallback_kind = classify(path);
    if fallback_kind == FileKind::Mermaid
        && selection.is_none()
        && let Some(source) = editor_source_for_path(path, content)
        && let Some(diagram) = render_mermaid(&source)
    {
        let mut lines = Vec::with_capacity(diagram.len() + 1);
        if let Some(header) = content
            .lines()
            .find(|line| editor_header_path(line) == Some(path))
        {
            lines.push(Line::from(vec![
                Span::styled("▎ ", Style::default().fg(colors().accent)),
                Span::styled(
                    header.to_string(),
                    Style::default()
                        .fg(colors().accent_bright)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
        }
        lines.extend(diagram);
        return Text::from(lines);
    }
    let mut current_kind = fallback_kind;
    let mut highlighter = SyntaxHighlighter::for_path(path);
    let mut lines = Vec::new();
    let mut saw_editor_header = false;
    let mut source_line = 0;
    let mut markdown_fence = None;
    let mut markdown_highlighter = None;

    for line in content.lines() {
        if let Some(header_path) = editor_header_path(line) {
            current_kind = classify(header_path);
            highlighter = SyntaxHighlighter::for_path(header_path);
            markdown_fence = None;
            markdown_highlighter = None;
            saw_editor_header = true;
            lines.push(Line::from(vec![
                Span::styled("▎ ", Style::default().fg(colors().accent)),
                Span::styled(
                    line.to_string(),
                    Style::default()
                        .fg(colors().accent_bright)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            continue;
        }
        if let Some((gutter, source)) = line.split_once(" │ ") {
            let line_number = editor_line_number(gutter).unwrap_or(source_line + 1);
            source_line = line_number;
            let mut rendered = vec![Span::styled(
                format!("{gutter} │ "),
                Style::default().fg(if gutter.trim_start().starts_with('▶') {
                    colors().success
                } else {
                    colors().muted
                }),
            )];
            let source_spans = editor_source_spans(
                current_kind,
                source,
                &mut markdown_fence,
                &mut markdown_highlighter,
                &mut highlighter,
            );
            rendered.extend(apply_selection_background(
                source_spans,
                selection_columns(selection, line_number, source),
            ));
            lines.push(Line::from(rendered));
        } else if line.trim().is_empty() {
            if saw_editor_header {
                source_line = source_line.saturating_add(1);
            }
            lines.push(Line::default());
        } else if saw_editor_header {
            source_line = source_line.saturating_add(1);
            let source_spans = editor_source_spans(
                current_kind,
                line,
                &mut markdown_fence,
                &mut markdown_highlighter,
                &mut highlighter,
            );
            lines.push(Line::from(apply_selection_background(
                source_spans,
                selection_columns(selection, source_line, line),
            )));
        } else {
            lines.push(Line::from(editor_source_spans(
                fallback_kind,
                line,
                &mut markdown_fence,
                &mut markdown_highlighter,
                &mut highlighter,
            )));
        }
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "No file open · choose a file from the list",
            Style::default().fg(colors().muted),
        )));
    }
    Text::from(lines)
}

pub(crate) struct EditorDecorations<'a> {
    pub semantic: &'a [super::code_structure::Semantic],
    pub marks: &'a [(u32, String)],
    pub inlays: &'a [super::editor::EditorInlay],
    pub extra_selections: &'a [crate::development::TextSelection],
}

fn semantic_spans(
    spans: Vec<Span<'static>>,
    line: u32,
    tokens: &[super::code_structure::Semantic],
) -> Vec<Span<'static>> {
    let start = tokens.partition_point(|t| t.line < line);
    let end = tokens.partition_point(|t| t.line <= line);
    let mut colors = tokens[start..end].iter().peekable();
    if colors.peek().is_none() {
        return spans;
    }
    let mut result = Vec::new();
    let mut index = 0;
    let mut chunk = String::new();
    let mut style = None;
    for span in spans {
        for c in span.content.chars() {
            while colors.peek().is_some_and(|t| t.end <= index) {
                colors.next();
            }
            let current = colors
                .peek()
                .filter(|t| t.start <= index && index < t.end)
                .map_or(span.style, |t| span.style.patch(t.style));
            if style.is_some_and(|s| s != current) && !chunk.is_empty() {
                result.push(Span::styled(std::mem::take(&mut chunk), style.unwrap()));
            }
            style = Some(current);
            chunk.push(c);
            index += 1;
        }
    }
    if !chunk.is_empty() {
        result.push(Span::styled(chunk, style.unwrap_or_default()));
    }
    result
}

pub(crate) fn editor_gutter_prefix_width(line_count: usize, marks: &[(u32, String)]) -> usize {
    let mark_width = marks
        .iter()
        .map(|(_, glyphs)| glyphs.chars().count())
        .max()
        .unwrap_or(0)
        .max(1);
    1 + mark_width + line_count.max(1).to_string().len().max(3) + 3
}

pub(crate) fn coalesce_editor_marks(
    marks: impl IntoIterator<Item = (u32, super::editor::GutterMark)>,
) -> Vec<(u32, String)> {
    let mut by_line = std::collections::BTreeMap::<u32, String>::new();
    for (line, mark) in marks {
        let glyphs = by_line.entry(line).or_default();
        let glyph = mark.glyph();
        if !glyphs.contains(glyph) {
            glyphs.push(glyph);
        }
    }
    by_line.into_iter().collect()
}

fn byte_index_for_character(text: &str, character: usize) -> usize {
    text.char_indices()
        .nth(character)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

fn inlay_display(label: &str) -> String {
    format!(" {} ", label.trim())
}

fn insert_inlay_span(
    spans: &[Span<'static>],
    column: usize,
    label: &str,
    style: Style,
) -> Vec<Span<'static>> {
    let display = inlay_display(label);
    let mut output = Vec::with_capacity(spans.len() + 2);
    let mut position = 0usize;
    let mut inserted = false;
    for span in spans {
        let length = span.content.chars().count();
        if !inserted && column <= position + length {
            let offset = byte_index_for_character(&span.content, column.saturating_sub(position));
            let (before, after) = span.content.split_at(offset);
            if !before.is_empty() {
                output.push(Span::styled(before.to_string(), span.style));
            }
            output.push(Span::styled(display.clone(), style));
            if !after.is_empty() {
                output.push(Span::styled(after.to_string(), span.style));
            }
            inserted = true;
        } else {
            output.push(span.clone());
        }
        position += length;
    }
    if !inserted {
        output.push(Span::styled(display, style));
    }
    output
}

fn position_line_inlays(
    source_spans: Vec<Span<'static>>,
    inlays: &[super::editor::EditorInlay],
    line_number: u32,
) -> Vec<Span<'static>> {
    let style = Style::default()
        .fg(colors().muted)
        .add_modifier(Modifier::ITALIC);
    let mut positioned = inlays
        .iter()
        .filter(|hint| hint.line == line_number && hint.column.is_some())
        .collect::<Vec<_>>();
    positioned.sort_by_key(|hint| hint.column.unwrap_or(0));
    let mut spans = source_spans;
    for hint in positioned.iter().rev() {
        spans = insert_inlay_span(
            &spans,
            hint.column.unwrap_or(0) as usize,
            &hint.label,
            style,
        );
    }
    spans
}

fn suffix_line_inlays(inlays: &[super::editor::EditorInlay], line_number: u32) -> Option<String> {
    let labels = inlays
        .iter()
        .filter(|hint| hint.line == line_number && hint.column.is_none())
        .map(|hint| hint.label.clone())
        .collect::<Vec<_>>();
    (!labels.is_empty()).then(|| labels.join("  "))
}

pub(crate) fn render_editable_source(
    path: &str,
    content: &str,
    cursor_line: u32,
    cursor_column: u32,
    selection: Option<&crate::development::TextSelection>,
    decorations: &EditorDecorations<'_>,
) -> Text<'static> {
    let selection = selection.filter(|selection| !selection.is_empty());
    let kind = classify(path);
    let mut highlighter = SyntaxHighlighter::for_path(path);
    let mut markdown_fence = None;
    let mut markdown_highlighter = None;
    let source_lines = content.split('\n').collect::<Vec<_>>();
    let skip_highlighting = content.len() > MAX_HIGHLIGHT_BYTES;
    let line_number_width = source_lines.len().max(1).to_string().len().max(3);
    let mark_width = decorations
        .marks
        .iter()
        .map(|(_, glyphs)| glyphs.chars().count())
        .max()
        .unwrap_or(0)
        .max(1);
    let mut lines = Vec::with_capacity(source_lines.len());

    for (index, source) in source_lines.into_iter().enumerate() {
        let line_number = index as u32 + 1;
        let active = line_number == cursor_line;
        let source_spans = if skip_highlighting {
            vec![Span::raw(source.to_string())]
        } else {
            editor_source_spans(
                kind,
                source,
                &mut markdown_fence,
                &mut markdown_highlighter,
                &mut highlighter,
            )
        };
        let source_spans = semantic_spans(source_spans, line_number, decorations.semantic);
        let mut source_spans = apply_selection_background(
            source_spans,
            selection_columns(selection, line_number, source),
        );
        for extra in decorations.extra_selections {
            if !extra.is_empty() {
                source_spans = apply_selection_background(
                    source_spans,
                    selection_columns(Some(extra), line_number, source),
                );
            }
        }
        let source_spans = apply_active_line_background(source_spans, active);
        let extra_columns = extra_cursor_columns(line_number, decorations.extra_selections);
        let source_spans = apply_cursor_style(
            source_spans,
            line_number == cursor_line,
            cursor_column,
            &extra_columns,
        );
        let gutter_style = if active {
            Style::default()
                .fg(colors().accent_bright)
                .bg(colors().selection)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(colors().muted)
        };
        let mark = decorations
            .marks
            .iter()
            .find(|(line, _)| *line == line_number)
            .map(|(_, glyphs)| glyphs.as_str())
            .unwrap_or("");
        let mut rendered = vec![Span::styled(
            format!(
                "{arrow}{mark:<mark_width$}{line_number:>line_number_width$} │ ",
                arrow = if active { "▶" } else { " " },
                mark = mark,
                line_number = line_number,
                mark_width = mark_width,
                line_number_width = line_number_width
            ),
            gutter_style,
        )];
        let source_spans = position_line_inlays(source_spans, decorations.inlays, line_number);
        rendered.extend(source_spans);
        if let Some(hint) = suffix_line_inlays(decorations.inlays, line_number) {
            rendered.push(Span::styled(
                format!("  {hint}"),
                Style::default()
                    .fg(colors().muted)
                    .add_modifier(Modifier::ITALIC),
            ));
        }
        lines.push(Line::from(rendered));
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "No file open",
            Style::default().fg(colors().muted),
        )));
    }
    Text::from(lines)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EditorVisualCursor {
    pub(crate) row: usize,
    pub(crate) column: usize,
}

pub(crate) struct WrappedEditorSource {
    pub(crate) text: Text<'static>,
    pub(crate) cursor: Option<EditorVisualCursor>,
}

pub(crate) fn insert_ghost_at_cursor(source: &mut WrappedEditorSource, ghost: &str, style: Style) {
    let Some(cursor) = source.cursor else {
        return;
    };
    let Some(line) = source.text.lines.get_mut(cursor.row) else {
        return;
    };
    let old_spans = std::mem::take(&mut line.spans);
    let mut spans = Vec::with_capacity(old_spans.len() + 1);
    let mut column = 0;
    let mut inserted = false;
    for span in old_spans {
        for cluster in glass_tui::text::graphemes(&span.content) {
            if !inserted && column == cursor.column {
                spans.push(Span::styled(ghost.to_string(), style));
                inserted = true;
            }
            append_unit(
                &mut spans,
                &StyledUnit {
                    text: cluster.to_string(),
                    style: span.style,
                    source_index: None,
                    source_end: None,
                    width: display_width(cluster),
                    whitespace: cluster.chars().all(char::is_whitespace),
                },
            );
            column = column.saturating_add(display_width(cluster));
        }
    }
    if !inserted {
        spans.push(Span::styled(ghost.to_string(), style));
    }
    line.spans = spans;
}

pub(crate) fn insert_ghost_at_source_cursor(
    text: &mut Text<'static>,
    line_index: usize,
    cursor_index: usize,
    source_length: usize,
    ghost: &str,
    style: Style,
) {
    let Some(line) = text.lines.get_mut(line_index) else {
        return;
    };
    let old_spans = std::mem::take(&mut line.spans);
    let mut spans = Vec::with_capacity(old_spans.len() + 1);
    let mut source_index = 0;
    let mut inserted = false;
    for (span_index, span) in old_spans.into_iter().enumerate() {
        if span_index == 0 {
            spans.push(span);
            continue;
        }
        let mut chunk = String::new();
        for character in span.content.chars() {
            let is_source = source_index < source_length;
            if !inserted
                && ((is_source && source_index == cursor_index)
                    || (!is_source && cursor_index >= source_length))
            {
                if !chunk.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut chunk), span.style));
                }
                spans.push(Span::styled(ghost.to_string(), style));
                inserted = true;
            }
            chunk.push(character);
            if is_source {
                source_index += 1;
            }
        }
        if !chunk.is_empty() {
            spans.push(Span::styled(chunk, span.style));
        }
    }
    if !inserted {
        spans.push(Span::styled(ghost.to_string(), style));
    }
    line.spans = spans;
}

#[derive(Clone)]
struct StyledUnit {
    text: String,
    style: Style,
    source_index: Option<usize>,
    source_end: Option<usize>,
    width: usize,
    whitespace: bool,
}

pub(crate) fn render_editable_source_wrapped(
    path: &str,
    content: &str,
    cursor_line: u32,
    cursor_column: u32,
    selection: Option<&crate::development::TextSelection>,
    width: u16,
    decorations: &EditorDecorations<'_>,
) -> WrappedEditorSource {
    let source = render_editable_source(
        path,
        content,
        cursor_line,
        cursor_column,
        selection,
        decorations,
    );
    let available_width = usize::from(width.max(1));
    let Text {
        alignment,
        style,
        lines: source_lines,
    } = source;
    let mut lines = Vec::new();
    let mut cursor = None;
    let cursor_index = cursor_column.saturating_sub(1) as usize;

    for (line_index, (line, source_content)) in source_lines
        .into_iter()
        .zip(content.split('\n'))
        .enumerate()
    {
        let actual_source_length = source_content.chars().count();
        let Some((prefix, source_spans)) = line.spans.split_first() else {
            lines.push(Line {
                style: line.style,
                alignment: line.alignment,
                spans: Vec::new(),
            });
            continue;
        };
        let prefix_units = styled_units(prefix);
        let prefix_width = prefix_units.iter().map(|unit| unit.width).sum::<usize>();
        let source_width = available_width.saturating_sub(prefix_width).max(1);
        let active = line_index + 1 == cursor_line as usize;
        let mut source_units = Vec::new();
        let mut source_index = 0;
        let mut positional_hints = decorations
            .inlays
            .iter()
            .filter(|hint| hint.line as usize == line_index + 1 && hint.column.is_some())
            .map(|hint| inlay_display(&hint.label))
            .collect::<Vec<_>>();
        for span in source_spans {
            let is_positional_hint = positional_hints
                .iter()
                .position(|hint| hint == span.content.as_ref())
                .map(|index| {
                    positional_hints.remove(index);
                })
                .is_some();
            for cluster in glass_tui::text::graphemes(&span.content) {
                let cluster_chars = cluster.chars().count();
                let unit_index = if is_positional_hint {
                    None
                } else if source_index < actual_source_length {
                    Some(source_index)
                } else if active && cursor_index >= actual_source_length {
                    Some(cursor_index)
                } else {
                    None
                };
                let unit_end = unit_index.map(|start| {
                    if start == cursor_index && cursor_index >= actual_source_length {
                        start.saturating_add(1)
                    } else {
                        start.saturating_add(cluster_chars)
                    }
                });
                for _ in 0..if cluster == "\t" { 4 } else { 1 } {
                    source_units.push(StyledUnit {
                        text: if cluster == "\t" {
                            " ".into()
                        } else {
                            cluster.into()
                        },
                        style: span.style,
                        source_index: unit_index,
                        source_end: unit_end,
                        width: if cluster == "\t" {
                            1
                        } else {
                            display_width(cluster)
                        },
                        whitespace: cluster.chars().all(char::is_whitespace),
                    });
                }
                if !is_positional_hint {
                    source_index += cluster_chars;
                }
            }
        }
        let chunks = wrap_units(source_units, source_width);
        for (chunk_index, mut chunk) in chunks.into_iter().enumerate() {
            if chunk.is_empty() && active && cursor_index >= actual_source_length {
                chunk.push(StyledUnit {
                    text: " ".into(),
                    style: Style::default()
                        .fg(colors().on_accent)
                        .bg(colors().accent_bright)
                        .add_modifier(Modifier::BOLD),
                    source_index: Some(cursor_index),
                    source_end: Some(cursor_index.saturating_add(1)),
                    width: 1,
                    whitespace: true,
                });
            }
            let mut spans = Vec::new();
            if chunk_index == 0 {
                append_units(&mut spans, &prefix_units);
            } else {
                spans.push(Span::styled(
                    continuation_prefix(prefix_width),
                    Style::default().fg(colors().muted),
                ));
            }
            let mut column = prefix_width;
            for unit in chunk {
                if active
                    && unit.source_index.is_some_and(|start| {
                        start <= cursor_index
                            && unit.source_end.is_some_and(|end| cursor_index < end)
                    })
                    && cursor.is_none()
                {
                    cursor = Some(EditorVisualCursor {
                        row: lines.len(),
                        column,
                    });
                }
                append_unit(&mut spans, &unit);
                column = column.saturating_add(unit.width);
            }
            lines.push(Line {
                style: line.style,
                alignment: line.alignment,
                spans,
            });
        }
    }

    WrappedEditorSource {
        text: Text {
            alignment,
            style,
            lines,
        },
        cursor,
    }
}

fn continuation_prefix(width: usize) -> String {
    if width < 3 {
        return " ".repeat(width);
    }
    format!("{:>padding$}│ ", "↪", padding = width - 2)
}

/// Wrap a diff in visual rows without letting continuations escape its gutter.
pub(crate) fn render_diff_wrapped(path: &str, content: &str, width: u16) -> Text<'static> {
    render_diff_wrapped_mapped(path, content, width).0
}

/// Width-wrap a diff while retaining the original logical diff row for every
/// visual row. Review surfaces use the mapping to keep anchors and selection
/// attached to wrapped source text rather than to whichever fragment is first.
pub(crate) fn render_diff_wrapped_mapped(
    path: &str,
    content: &str,
    width: u16,
) -> (Text<'static>, Vec<usize>) {
    let mut text = render_diff(path, content);
    let width = usize::from(width.max(1));
    let compact = width < 64;
    let digits = text
        .lines
        .iter()
        .filter_map(|line| line.spans.first())
        .flat_map(|span| span.content.split_whitespace())
        .filter(|value| value.parse::<u32>().is_ok())
        .map(str::len)
        .max()
        .unwrap_or(2)
        .max(2);
    let mut rows = Vec::new();
    let mut logical_rows = Vec::new();
    let source_lines = std::mem::take(&mut text.lines);
    for (source_index, line) in source_lines.into_iter().enumerate() {
        let body_line =
            line.spans.len() >= 2 && matches!(line.spans[1].content.as_ref(), "+" | "-" | " ");
        let mut spans = line.spans;
        let prefix_count = if body_line { 2 } else { 0 };
        if body_line && compact {
            let number = spans[0]
                .content
                .split_whitespace()
                .last()
                .unwrap_or("")
                .to_string();
            spans[0].content = format!("{number:>digits$} ").into();
        } else if !body_line && spans.len() == 1 && spans[0].content.trim_start().starts_with("@@")
        {
            spans[0].content = spans[0].content.trim_start().to_string().into();
        }
        let prefix = spans.iter().take(prefix_count).cloned().collect::<Vec<_>>();
        let prefix_width = prefix.iter().map(Span::width).sum::<usize>();
        let units = spans
            .iter()
            .skip(prefix_count)
            .flat_map(styled_units)
            .collect();
        let chunks = wrap_units(units, width.saturating_sub(prefix_width).max(1));
        let background = prefix.first().and_then(|s| s.style.bg);
        for (index, chunk) in chunks.into_iter().enumerate() {
            let mut rendered = if index == 0 {
                prefix.clone()
            } else if body_line {
                let mut p = vec![Span::styled(
                    format!(
                        "{:>padding$} ",
                        "↪",
                        padding = prefix_width.saturating_sub(2)
                    ),
                    prefix[0].style,
                )];
                p.push(prefix[1].clone());
                p
            } else {
                Vec::new()
            };
            append_units(&mut rendered, &chunk);
            let mut row = Line::from(rendered).style(line.style);
            if let Some(bg) = background {
                row = row.style(Style::default().bg(bg));
            }
            rows.push(row);
            logical_rows.push(source_index);
        }
    }
    text.lines = rows;
    (text, logical_rows)
}

fn styled_units(span: &Span<'_>) -> Vec<StyledUnit> {
    glass_tui::text::graphemes(&span.content)
        .flat_map(|cluster| {
            (0..if cluster == "\t" { 4 } else { 1 }).map(move |_| StyledUnit {
                text: if cluster == "\t" {
                    " ".into()
                } else {
                    cluster.into()
                },
                style: span.style,
                source_index: None,
                source_end: None,
                width: if cluster == "\t" {
                    1
                } else {
                    display_width(cluster)
                },
                whitespace: cluster.chars().all(char::is_whitespace),
            })
        })
        .collect()
}

pub(crate) fn expand_source_tabs(text: &mut Text<'static>) {
    for line in &mut text.lines {
        for span in &mut line.spans {
            if span.content.contains('\t') {
                span.content = span.content.replace('\t', "    ").into();
            }
        }
    }
}

fn display_width(text: &str) -> usize {
    glass_tui::text::width(text)
}

fn wrap_units(units: Vec<StyledUnit>, width: usize) -> Vec<Vec<StyledUnit>> {
    if units.is_empty() {
        return vec![Vec::new()];
    }
    let width = width.max(1);
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < units.len() {
        let mut index = start;
        let mut used: usize = 0;
        let mut last_break = None;
        while index < units.len() {
            let unit_width = units[index].width;
            if index > start && used.saturating_add(unit_width) > width {
                break;
            }
            used = used.saturating_add(unit_width);
            index += 1;
            if units[index - 1].whitespace {
                last_break = Some(index);
            }
            if used >= width {
                while index < units.len() && units[index].width == 0 {
                    index += 1;
                }
                break;
            }
        }
        let end = if index < units.len() {
            last_break
                .filter(|break_at| *break_at > start)
                .unwrap_or(index)
        } else {
            index
        };
        let end = end.max(start + 1).min(units.len());
        chunks.push(units[start..end].to_vec());
        start = end;
    }
    chunks
}

fn append_units(spans: &mut Vec<Span<'static>>, units: &[StyledUnit]) {
    for unit in units {
        append_unit(spans, unit);
    }
}

fn append_unit(spans: &mut Vec<Span<'static>>, unit: &StyledUnit) {
    if let Some(previous) = spans.last_mut()
        && previous.style == unit.style
    {
        let mut content = previous.content.to_string();
        content.push_str(&unit.text);
        *previous = Span::styled(content, unit.style);
    } else {
        spans.push(Span::styled(unit.text.clone(), unit.style));
    }
}

fn apply_active_line_background(spans: Vec<Span<'static>>, active: bool) -> Vec<Span<'static>> {
    if !active {
        return spans;
    }
    spans
        .into_iter()
        .map(|span| {
            let style = if span.style.bg.is_none() {
                span.style.bg(colors().current_line)
            } else {
                span.style
            };
            Span::styled(span.content.to_string(), style)
        })
        .collect()
}

fn extra_cursor_columns(line: u32, extras: &[crate::development::TextSelection]) -> Vec<usize> {
    extras
        .iter()
        .filter(|selection| selection.active.line == line)
        .map(|selection| selection.active.column.saturating_sub(1) as usize)
        .collect()
}

fn apply_cursor_style(
    spans: Vec<Span<'static>>,
    active: bool,
    cursor_column: u32,
    extra_columns: &[usize],
) -> Vec<Span<'static>> {
    if !active && extra_columns.is_empty() {
        return spans;
    }
    let cursor_index = cursor_column.saturating_sub(1) as usize;
    let primary_style = Style::default()
        .fg(colors().on_accent)
        .bg(colors().accent_bright)
        .add_modifier(Modifier::BOLD);
    let primary_style = if colors().accent_bright == Color::Reset {
        primary_style.add_modifier(Modifier::REVERSED)
    } else {
        primary_style
    };
    let extra_style = Style::default()
        .fg(colors().on_accent)
        .bg(colors().core)
        .add_modifier(Modifier::BOLD);
    let extra_style = if colors().core == Color::Reset {
        extra_style.add_modifier(Modifier::REVERSED)
    } else {
        extra_style
    };
    let mut rendered = Vec::with_capacity(spans.len() + 1);
    let mut position = 0usize;
    for span in spans {
        let style = span.style;
        let mut chunk = String::new();
        let mut chunk_kind = None::<u8>;
        for cluster in glass_tui::text::graphemes(&span.content) {
            let cluster_chars = cluster.chars().count();
            let cluster_end = position.saturating_add(cluster_chars);
            let kind = if active && position <= cursor_index && cursor_index < cluster_end {
                1
            } else if extra_columns
                .iter()
                .any(|column| position <= *column && *column < cluster_end)
            {
                2
            } else {
                0
            };
            if chunk_kind != Some(kind) && !chunk.is_empty() {
                rendered.push(Span::styled(
                    std::mem::take(&mut chunk),
                    match chunk_kind {
                        Some(1) => primary_style,
                        Some(2) => extra_style,
                        _ => style,
                    },
                ));
            }
            chunk_kind = Some(kind);
            chunk.push_str(cluster);
            position = cluster_end;
        }
        if !chunk.is_empty() {
            rendered.push(Span::styled(
                chunk,
                match chunk_kind {
                    Some(1) => primary_style,
                    Some(2) => extra_style,
                    _ => style,
                },
            ));
        }
    }
    if active && cursor_index >= position {
        rendered.push(Span::styled(" ", primary_style));
    }
    rendered
}

fn editor_line_number(gutter: &str) -> Option<u32> {
    gutter.trim_start_matches(['▶', ' ']).trim().parse().ok()
}

fn selection_columns(
    selection: Option<&crate::development::TextSelection>,
    line_number: u32,
    line: &str,
) -> Option<(usize, usize)> {
    let selection = selection?;
    let (start, end) = selection.ordered();
    if line_number < start.line || line_number > end.line {
        return None;
    }
    let character_count = line.chars().count();
    let start_column = if line_number == start.line {
        start.column.saturating_sub(1) as usize
    } else {
        0
    }
    .min(character_count);
    let end_column = if line_number == end.line {
        end.column.saturating_sub(1) as usize
    } else {
        character_count
    }
    .min(character_count);
    (start_column < end_column).then_some((start_column, end_column))
}

fn selection_style(style: Style) -> Style {
    if colors().selection == Color::Reset {
        style.add_modifier(Modifier::REVERSED)
    } else {
        style.bg(colors().selection)
    }
}

fn apply_selection_background(
    spans: Vec<Span<'static>>,
    range: Option<(usize, usize)>,
) -> Vec<Span<'static>> {
    let Some((selection_start, selection_end)) = range else {
        return spans;
    };
    let mut rendered = Vec::with_capacity(spans.len() + 2);
    let mut position = 0usize;
    for span in spans {
        let style = span.style;
        let mut chunk = String::new();
        let mut chunk_selected = None;
        for cluster in glass_tui::text::graphemes(&span.content) {
            let cluster_chars = cluster.chars().count();
            let cluster_end = position.saturating_add(cluster_chars);
            let selected = position < selection_end && cluster_end > selection_start;
            if chunk_selected != Some(selected) && !chunk.is_empty() {
                let chunk_style = if chunk_selected == Some(true) {
                    selection_style(style)
                } else {
                    style
                };
                rendered.push(Span::styled(std::mem::take(&mut chunk), chunk_style));
            }
            chunk_selected = Some(selected);
            chunk.push_str(cluster);
            position = cluster_end;
        }
        if !chunk.is_empty() {
            let chunk_style = if chunk_selected == Some(true) {
                selection_style(style)
            } else {
                style
            };
            rendered.push(Span::styled(chunk, chunk_style));
        }
    }
    rendered
}

fn editor_source_for_path(path: &str, content: &str) -> Option<String> {
    let mut current_path = None;
    let mut source = Vec::new();
    for line in content.lines() {
        if let Some(header_path) = editor_header_path(line) {
            current_path = Some(header_path);
            continue;
        }
        if current_path == Some(path)
            && let Some((_, line)) = line.split_once(" │ ")
        {
            source.push(line);
        }
    }
    (!source.is_empty()).then(|| source.join("\n"))
}

fn editor_source_spans(
    kind: FileKind,
    line: &str,
    markdown_fence: &mut Option<FileKind>,
    markdown_highlighter: &mut Option<SyntaxHighlighter>,
    highlighter: &mut SyntaxHighlighter,
) -> Vec<Span<'static>> {
    match kind {
        FileKind::Markdown => {
            render_markdown_line(line, markdown_fence, markdown_highlighter).spans
        }
        FileKind::Mermaid => render_mermaid_source_line(line).spans,
        _ => highlight_or_manual(highlighter, kind, line, None),
    }
}

fn highlight_or_manual(
    highlighter: &mut SyntaxHighlighter,
    kind: FileKind,
    line: &str,
    background: Option<Color>,
) -> Vec<Span<'static>> {
    highlighter
        .highlight(line, background)
        .unwrap_or_else(|| source_line_spans(kind, line, background))
}

pub(crate) fn render_source(path: &str, content: &str) -> Text<'static> {
    let kind = classify(path);
    if content.len() > MAX_HIGHLIGHT_BYTES {
        return Text::from(
            content
                .lines()
                .map(|line| Line::from(Span::raw(line.to_string())))
                .collect::<Vec<_>>(),
        );
    }
    if kind == FileKind::Mermaid
        && let Some(diagram) = render_mermaid(content)
    {
        return Text::from(diagram);
    }

    let mut lines = Vec::new();
    let mut highlighter = SyntaxHighlighter::for_path(path);
    let mut markdown_fence = None;
    let mut markdown_highlighter = None;
    for line in content.lines() {
        let rendered = match kind {
            FileKind::Markdown => {
                render_markdown_line(line, &mut markdown_fence, &mut markdown_highlighter)
            }
            FileKind::Mermaid => render_mermaid_source_line(line),
            _ => Line::from(highlight_or_manual(&mut highlighter, kind, line, None)),
        };
        lines.push(rendered);
    }
    if lines.is_empty() {
        lines.push(Line::default());
    }
    Text::from(lines)
}

pub(crate) fn render_diff(path: &str, content: &str) -> Text<'static> {
    let mut old_line = 0u32;
    let mut new_line = 0u32;
    let mut active_path = path.to_string();
    let mut highlighter = SyntaxHighlighter::for_path(path);
    let mut markdown_fence = None;
    let mut markdown_highlighter = None;
    let mut lines = Vec::new();
    for line in content.lines() {
        if let Some(header_path) = diff_file_path(line) {
            active_path = header_path;
            highlighter = SyntaxHighlighter::for_path(&active_path);
            markdown_fence = None;
            markdown_highlighter = None;
        }
        if line.starts_with("@@") {
            old_line = diff_hunk_start(line, '-').unwrap_or(0);
            new_line = diff_hunk_start(line, '+').unwrap_or(0);
            lines.push(Line::from(Span::styled(
                format!("        {line}"),
                Style::default()
                    .fg(colors().accent_bright)
                    .bg(colors().selection)
                    .add_modifier(Modifier::BOLD),
            )));
            continue;
        }

        let (gutter, marker, body, background, marker_color) =
            if line.starts_with('+') && !line.starts_with("+++") {
                let number = format!("     {new_line:>4} ");
                new_line = new_line.saturating_add(1);
                (
                    number,
                    "+",
                    line.strip_prefix('+').unwrap_or_default(),
                    colors().diff_add,
                    colors().success,
                )
            } else if line.starts_with('-') && !line.starts_with("---") {
                let number = format!("{old_line:>4}      ");
                old_line = old_line.saturating_add(1);
                (
                    number,
                    "-",
                    line.strip_prefix('-').unwrap_or_default(),
                    colors().diff_remove,
                    colors().error,
                )
            } else if line.starts_with(' ') {
                let number = format!("{old_line:>4} {new_line:>4} ");
                old_line = old_line.saturating_add(1);
                new_line = new_line.saturating_add(1);
                (
                    number,
                    " ",
                    line.strip_prefix(' ').unwrap_or_default(),
                    colors().inset,
                    colors().muted,
                )
            } else {
                lines.push(Line::from(Span::styled(
                    line.to_string(),
                    Style::default().fg(if line.starts_with("diff ") {
                        colors().accent_bright
                    } else {
                        colors().muted
                    }),
                )));
                continue;
            };

        let mut rendered = vec![
            Span::styled(gutter, Style::default().fg(colors().muted).bg(background)),
            Span::styled(
                marker,
                Style::default()
                    .fg(marker_color)
                    .bg(background)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        let kind = classify(&active_path);
        if kind == FileKind::Markdown {
            rendered.extend(
                render_markdown_line(body, &mut markdown_fence, &mut markdown_highlighter)
                    .spans
                    .into_iter()
                    .map(|span| {
                        let mut style = span.style;
                        style.bg = Some(background);
                        Span::styled(span.content.to_string(), style)
                    }),
            );
        } else {
            rendered.extend(highlight_or_manual(
                &mut highlighter,
                kind,
                body,
                Some(background),
            ));
        }
        lines.push(Line::from(rendered));
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "No diff",
            Style::default().fg(colors().muted),
        )));
    }
    Text::from(lines)
}

fn editor_header_path(line: &str) -> Option<&str> {
    let line = line
        .strip_prefix("● ")
        .or_else(|| line.strip_prefix("○ "))?;
    let end = line.find(" · cursor ")?;
    Some(&line[..end])
}

fn diff_file_path(line: &str) -> Option<String> {
    let raw = line
        .strip_prefix("+++ ")
        .or_else(|| line.strip_prefix("--- "))?;
    if raw == "/dev/null" {
        return None;
    }
    Some(
        raw.strip_prefix("a/")
            .or_else(|| raw.strip_prefix("b/"))
            .unwrap_or(raw)
            .to_string(),
    )
}

fn diff_hunk_start(line: &str, marker: char) -> Option<u32> {
    let offset = line.find(marker)? + 1;
    line[offset..].split([',', ' ', '@']).next()?.parse().ok()
}

fn source_line_spans(kind: FileKind, line: &str, background: Option<Color>) -> Vec<Span<'static>> {
    if kind == FileKind::Plain {
        return vec![span(
            line.to_string(),
            colors().text,
            background,
            Modifier::empty(),
        )];
    }
    let chars = line.chars().collect::<Vec<_>>();
    let mut spans = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if let Some(end) = comment_end(kind, &chars, index) {
            spans.push(span(
                chars[index..end].iter().collect::<String>(),
                colors().muted,
                background,
                Modifier::ITALIC,
            ));
            index = end;
            continue;
        }
        let character = chars[index];
        if matches!(character, '\'' | '"' | '`') {
            let quote = character;
            let mut end = index + 1;
            let mut escaped = false;
            while end < chars.len() {
                let current = chars[end];
                if escaped {
                    escaped = false;
                } else if current == '\\' {
                    escaped = true;
                } else if current == quote {
                    end += 1;
                    break;
                }
                end += 1;
            }
            spans.push(span(
                chars[index..end].iter().collect::<String>(),
                colors().success,
                background,
                Modifier::empty(),
            ));
            index = end;
            continue;
        }
        if character.is_ascii_digit()
            && (index == 0 || !is_identifier_char(chars[index.saturating_sub(1)]))
        {
            let mut end = index + 1;
            while end < chars.len()
                && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '.' | '_'))
            {
                end += 1;
            }
            spans.push(span(
                chars[index..end].iter().collect::<String>(),
                colors().number,
                background,
                Modifier::empty(),
            ));
            index = end;
            continue;
        }
        if is_identifier_start(character) {
            let mut end = index + 1;
            while end < chars.len() && is_identifier_char(chars[end]) {
                end += 1;
            }
            let token = chars[index..end].iter().collect::<String>();
            let color = if is_keyword(kind, &token) {
                colors().keyword
            } else {
                colors().text
            };
            let modifier = if is_keyword(kind, &token) {
                Modifier::BOLD
            } else {
                Modifier::empty()
            };
            spans.push(span(token, color, background, modifier));
            index = end;
            continue;
        }
        if is_punctuation(character) {
            spans.push(span(
                character.to_string(),
                colors().function,
                background,
                Modifier::empty(),
            ));
            index += 1;
            continue;
        }

        let mut end = index + 1;
        while end < chars.len()
            && !is_identifier_start(chars[end])
            && !chars[end].is_ascii_digit()
            && !matches!(chars[end], '\'' | '"' | '`')
            && !is_punctuation(chars[end])
            && comment_end(kind, &chars, end).is_none()
        {
            end += 1;
        }
        spans.push(span(
            chars[index..end].iter().collect::<String>(),
            colors().text,
            background,
            Modifier::empty(),
        ));
        index = end;
    }
    if spans.is_empty() {
        spans.push(span(
            String::new(),
            colors().text,
            background,
            Modifier::empty(),
        ));
    }
    spans
}

fn span(
    text: String,
    foreground: Color,
    background: Option<Color>,
    modifier: Modifier,
) -> Span<'static> {
    let mut style = Style::default().fg(foreground).add_modifier(modifier);
    if let Some(background) = background {
        style = style.bg(background);
    }
    Span::styled(text, style)
}

fn is_identifier_start(character: char) -> bool {
    character.is_ascii_alphabetic() || character == '_'
}

fn is_identifier_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn is_punctuation(character: char) -> bool {
    matches!(
        character,
        '{' | '}'
            | '['
            | ']'
            | '('
            | ')'
            | '<'
            | '>'
            | ':'
            | ';'
            | ','
            | '.'
            | '='
            | '+'
            | '-'
            | '*'
            | '/'
            | '%'
            | '!'
            | '?'
            | '|'
            | '&'
            | '@'
    )
}

fn comment_end(kind: FileKind, chars: &[char], index: usize) -> Option<usize> {
    let slash_comment = matches!(
        kind,
        FileKind::Rust
            | FileKind::JavaScript
            | FileKind::TypeScript
            | FileKind::Go
            | FileKind::Java
            | FileKind::CLike
            | FileKind::Css
            | FileKind::Json
    ) && starts_with(chars, index, &['/', '/']);
    let hash_comment = matches!(
        kind,
        FileKind::Python | FileKind::Shell | FileKind::Toml | FileKind::Yaml
    ) && chars.get(index) == Some(&'#');
    let sql_comment = kind == FileKind::Sql && starts_with(chars, index, &['-', '-']);
    let block_comment = matches!(
        kind,
        FileKind::Rust
            | FileKind::JavaScript
            | FileKind::TypeScript
            | FileKind::Go
            | FileKind::Java
            | FileKind::CLike
            | FileKind::Css
    ) && starts_with(chars, index, &['/', '*']);
    if slash_comment || hash_comment || sql_comment || block_comment {
        Some(chars.len())
    } else {
        None
    }
}

fn starts_with(chars: &[char], index: usize, expected: &[char]) -> bool {
    chars.get(index..index.saturating_add(expected.len())) == Some(expected)
}

fn is_keyword(kind: FileKind, token: &str) -> bool {
    let keywords: &[&str] = match kind {
        FileKind::Rust => &[
            "as", "async", "await", "const", "crate", "else", "enum", "fn", "for", "if", "impl",
            "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self",
            "Self", "static", "struct", "trait", "type", "unsafe", "use", "where", "while", "dyn",
            "true", "false",
        ],
        FileKind::JavaScript | FileKind::TypeScript => &[
            "as",
            "async",
            "await",
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "debugger",
            "default",
            "delete",
            "else",
            "export",
            "extends",
            "false",
            "finally",
            "for",
            "from",
            "function",
            "if",
            "import",
            "in",
            "instanceof",
            "let",
            "new",
            "null",
            "of",
            "return",
            "static",
            "switch",
            "this",
            "throw",
            "true",
            "try",
            "typeof",
            "undefined",
            "var",
            "void",
            "while",
            "with",
            "yield",
            "interface",
            "type",
        ],
        FileKind::Python => &[
            "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
            "elif", "else", "False", "finally", "for", "from", "global", "if", "import", "in",
            "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True",
            "try", "while", "with", "yield",
        ],
        FileKind::Go => &[
            "break",
            "case",
            "chan",
            "const",
            "continue",
            "default",
            "defer",
            "else",
            "fallthrough",
            "for",
            "func",
            "go",
            "goto",
            "if",
            "import",
            "interface",
            "map",
            "package",
            "range",
            "return",
            "select",
            "struct",
            "switch",
            "type",
            "var",
            "true",
            "false",
            "nil",
        ],
        FileKind::Java => &[
            "abstract",
            "boolean",
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "default",
            "do",
            "else",
            "enum",
            "extends",
            "final",
            "finally",
            "for",
            "if",
            "implements",
            "import",
            "instanceof",
            "interface",
            "native",
            "new",
            "null",
            "package",
            "private",
            "protected",
            "public",
            "return",
            "static",
            "super",
            "switch",
            "this",
            "throw",
            "throws",
            "transient",
            "try",
            "void",
            "volatile",
            "while",
            "true",
            "false",
        ],
        FileKind::CLike => &[
            "auto",
            "bool",
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "default",
            "delete",
            "do",
            "else",
            "enum",
            "extern",
            "false",
            "for",
            "if",
            "include",
            "inline",
            "namespace",
            "new",
            "nullptr",
            "private",
            "protected",
            "public",
            "return",
            "sizeof",
            "static",
            "struct",
            "switch",
            "template",
            "this",
            "throw",
            "true",
            "try",
            "typedef",
            "typename",
            "using",
            "virtual",
            "void",
            "volatile",
            "while",
        ],
        FileKind::Shell => &[
            "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if",
            "in", "local", "readonly", "select", "then", "time", "until", "while",
        ],
        FileKind::Json | FileKind::Toml | FileKind::Yaml => &["true", "false", "null"],
        FileKind::Sql => &[
            "alter",
            "and",
            "as",
            "begin",
            "by",
            "case",
            "create",
            "delete",
            "distinct",
            "drop",
            "else",
            "end",
            "from",
            "group",
            "having",
            "insert",
            "into",
            "join",
            "left",
            "limit",
            "not",
            "null",
            "on",
            "or",
            "order",
            "primary",
            "references",
            "select",
            "set",
            "table",
            "then",
            "union",
            "update",
            "values",
            "when",
            "where",
            "with",
        ],
        FileKind::Html
        | FileKind::Css
        | FileKind::Markdown
        | FileKind::Mermaid
        | FileKind::Plain => &[],
    };
    keywords
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(token))
}

fn render_markdown_line(
    line: &str,
    fence: &mut Option<FileKind>,
    fence_highlighter: &mut Option<SyntaxHighlighter>,
) -> Line<'static> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        if fence.is_some() {
            *fence = None;
            *fence_highlighter = None;
        } else {
            let language = trimmed
                .trim_start_matches(['`', '~'])
                .split_whitespace()
                .next()
                .unwrap_or_default();
            *fence = Some(classify(language));
            *fence_highlighter = Some(SyntaxHighlighter::for_token(language));
        }
        return Line::from(Span::styled(
            line.to_string(),
            Style::default()
                .fg(colors().warning)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(kind) = *fence {
        if let Some(highlighter) = fence_highlighter.as_mut() {
            return Line::from(highlight_or_manual(highlighter, kind, line, None));
        }
        return Line::from(source_line_spans(kind, line, None));
    }
    if trimmed.starts_with('#') {
        return Line::from(vec![
            Span::styled("▎ ", Style::default().fg(colors().accent)),
            Span::styled(
                line.to_string(),
                Style::default()
                    .fg(colors().accent_bright)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
    }
    if trimmed.starts_with('>') {
        return Line::from(vec![
            Span::styled("> ", Style::default().fg(colors().core)),
            Span::styled(
                trimmed.trim_start_matches('>').trim_start().to_string(),
                Style::default()
                    .fg(colors().core)
                    .add_modifier(Modifier::ITALIC),
            ),
        ]);
    }
    if trimmed == "---" || trimmed == "***" || trimmed == "___" {
        return Line::from(Span::styled(
            line.to_string(),
            Style::default().fg(colors().muted),
        ));
    }
    let indent = &line[..line.len() - trimmed.len()];
    let marker_len = trimmed
        .find(|character: char| {
            !matches!(character, '-' | '*' | '+' | ' ' | '\t' | '0'..='9' | '.')
        })
        .unwrap_or(0);
    if marker_len > 0 {
        let marker = &trimmed[..marker_len];
        let body = &trimmed[marker_len..];
        let mut spans = vec![Span::styled(
            format!("{indent}{marker}"),
            Style::default()
                .fg(colors().success)
                .add_modifier(Modifier::BOLD),
        )];
        spans.extend(markdown_inline_spans(body));
        return Line::from(spans);
    }
    Line::from(markdown_inline_spans(line))
}

fn markdown_inline_spans(line: &str) -> Vec<Span<'static>> {
    let chars = line.chars().collect::<Vec<_>>();
    let mut spans = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '`'
            && let Some(end) = chars[index + 1..]
                .iter()
                .position(|character| *character == '`')
        {
            let end = index + end + 2;
            spans.push(span(
                chars[index..end].iter().collect::<String>(),
                colors().warning,
                None,
                Modifier::empty(),
            ));
            index = end;
            continue;
        }
        if chars[index] == '['
            && let Some(close) = chars[index + 1..]
                .iter()
                .position(|character| *character == ']')
        {
            let close = index + close + 1;
            if chars.get(close + 1) == Some(&'(')
                && let Some(end) = chars[close + 2..]
                    .iter()
                    .position(|character| *character == ')')
            {
                let end = close + end + 3;
                spans.push(span(
                    chars[index..end].iter().collect::<String>(),
                    colors().accent,
                    None,
                    Modifier::UNDERLINED,
                ));
                index = end;
                continue;
            }
        }
        let mut end = index + 1;
        while end < chars.len() && chars[end] != '`' && chars[end] != '[' {
            end += 1;
        }
        spans.push(span(
            chars[index..end].iter().collect::<String>(),
            colors().text,
            None,
            Modifier::empty(),
        ));
        index = end;
    }
    if spans.is_empty() {
        spans.push(span(String::new(), colors().text, None, Modifier::empty()));
    }
    spans
}

fn render_mermaid_source_line(line: &str) -> Line<'static> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("%%") {
        return Line::from(Span::styled(
            line.to_string(),
            Style::default()
                .fg(colors().muted)
                .add_modifier(Modifier::ITALIC),
        ));
    }
    if trimmed.starts_with("flowchart")
        || trimmed.starts_with("graph")
        || trimmed.starts_with("sequenceDiagram")
        || trimmed.starts_with("classDiagram")
    {
        return Line::from(Span::styled(
            line.to_string(),
            Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let mut spans = Vec::new();
    for token in line.split_inclusive(|character: char| character.is_whitespace()) {
        let color = if token.contains("-->") || token.contains("->") || token.contains("==") {
            colors().success
        } else if token.contains('[') || token.contains('{') || token.contains('(') {
            colors().accent
        } else {
            colors().text
        };
        spans.push(Span::styled(token.to_string(), Style::default().fg(color)));
    }
    Line::from(spans)
}

fn render_mermaid(content: &str) -> Option<Vec<Line<'static>>> {
    let mut nonempty = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = nonempty.next()?;
    if first.starts_with("sequenceDiagram") {
        let rows = content
            .lines()
            .filter_map(parse_sequence_edge)
            .map(|(from, to, label)| {
                Line::from(vec![
                    Span::styled(
                        format!("{from:<16}"),
                        Style::default().fg(colors().accent_bright),
                    ),
                    Span::styled(
                        " ──▶ ",
                        Style::default()
                            .fg(colors().success)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{to:<16}"),
                        Style::default().fg(colors().accent_bright),
                    ),
                    Span::styled(label, Style::default().fg(colors().text)),
                ])
            })
            .collect::<Vec<_>>();
        return (!rows.is_empty()).then_some(rows);
    }
    if !(first.starts_with("flowchart") || first.starts_with("graph")) {
        return None;
    }
    let direction = first.split_whitespace().nth(1).unwrap_or("TD");
    let mut nodes = BTreeMap::<String, String>::new();
    let mut edges = Vec::new();
    for line in content.lines().skip(1) {
        if let Some((from, to, label)) = parse_flow_edge(line) {
            let from_node = parse_mermaid_node(&from);
            let to_node = parse_mermaid_node(&to);
            nodes
                .entry(from_node.0.clone())
                .or_insert(from_node.1.clone());
            nodes.entry(to_node.0.clone()).or_insert(to_node.1.clone());
            edges.push((from_node.0, to_node.0, label));
        }
    }
    if edges.is_empty() {
        return None;
    }

    let mut rows = vec![Line::from(vec![
        Span::styled(
            "DIAGRAM ",
            Style::default()
                .fg(colors().accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(direction.to_string(), Style::default().fg(colors().muted)),
    ])];
    for (from, to, label) in edges {
        let from_label = nodes.get(&from).map(String::as_str).unwrap_or(&from);
        let to_label = nodes.get(&to).map(String::as_str).unwrap_or(&to);
        let arrow = if direction.eq_ignore_ascii_case("LR") {
            " ──▶ "
        } else if direction.eq_ignore_ascii_case("RL") {
            " ◀── "
        } else if direction.eq_ignore_ascii_case("BT") {
            " ▲ "
        } else {
            " ▼ "
        };
        let mut line = vec![
            Span::styled(
                format!("[{}]", from_label),
                Style::default().fg(colors().accent_bright),
            ),
            Span::styled(
                arrow.to_string(),
                Style::default()
                    .fg(colors().success)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("[{}]", to_label),
                Style::default().fg(colors().accent_bright),
            ),
        ];
        if let Some(label) = label {
            line.push(Span::styled(
                format!("  {label}"),
                Style::default().fg(colors().core),
            ));
        }
        rows.push(Line::from(line));
    }
    Some(rows)
}

fn parse_sequence_edge(line: &str) -> Option<(String, String, String)> {
    let arrows = ["-->>", "->>", "-->", "->", "-)"];
    let (index, arrow) = arrows
        .iter()
        .filter_map(|arrow| line.find(arrow).map(|index| (index, *arrow)))
        .min_by_key(|(index, _)| *index)?;
    let from = line[..index].trim();
    let rest = line[index + arrow.len()..].trim();
    let (to, label) = rest.split_once(':').unwrap_or((rest, ""));
    if from.is_empty() || to.trim().is_empty() {
        return None;
    }
    Some((
        from.to_string(),
        to.trim().to_string(),
        if label.is_empty() {
            String::new()
        } else {
            format!("  · {}", label.trim())
        },
    ))
}

fn parse_flow_edge(line: &str) -> Option<(String, String, Option<String>)> {
    let arrows = ["-.->", "==>", "-->", "---"];
    let (index, arrow) = arrows
        .iter()
        .filter_map(|arrow| line.find(arrow).map(|index| (index, *arrow)))
        .min_by_key(|(index, _)| *index)?;
    let from = line[..index].trim();
    let rest = line[index + arrow.len()..].trim();
    if from.is_empty() || rest.is_empty() {
        return None;
    }
    let (to, label) = if let Some(rest) = rest.strip_prefix('|') {
        let (label, rest) = rest.split_once('|')?;
        (rest.trim(), Some(label.trim().to_string()))
    } else {
        (rest.split_whitespace().next().unwrap_or_default(), None)
    };
    if to.is_empty() {
        None
    } else {
        Some((from.to_string(), to.to_string(), label))
    }
}

fn parse_mermaid_node(raw: &str) -> (String, String) {
    let raw = raw.trim().trim_end_matches(';');
    let mut id_end = 0;
    for (index, character) in raw.char_indices() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            id_end = index + character.len_utf8();
        } else {
            break;
        }
    }
    let id = if id_end == 0 { raw } else { &raw[..id_end] };
    let remainder = raw[id_end..].trim();
    let label = if remainder.len() >= 2 {
        let pairs = [('[', ']'), ('{', '}'), ('(', ')')];
        pairs
            .iter()
            .find(|(open, close)| remainder.starts_with(*open) && remainder.ends_with(*close))
            .map(|(open, close)| {
                remainder
                    .trim_start_matches(*open)
                    .trim_end_matches(*close)
                    .to_string()
            })
            .unwrap_or_else(|| id.to_string())
    } else {
        id.to_string()
    };
    (id.to_string(), label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbols(text: Text<'static>) -> String {
        text.lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn has_selection_treatment(span: &Span<'static>) -> bool {
        span.style.bg == Some(colors().selection)
            || (colors().selection == Color::Reset
                && span.style.add_modifier.contains(Modifier::REVERSED))
    }

    #[test]
    fn classifies_common_development_files() {
        assert_eq!(classify("src/lib.rs"), FileKind::Rust);
        assert_eq!(classify("web/app.tsx"), FileKind::TypeScript);
        assert_eq!(classify("README.md"), FileKind::Markdown);
        assert_eq!(classify("docs/architecture.mmd"), FileKind::Mermaid);
        assert_eq!(classify("config/unknown.data"), FileKind::Plain);
    }
    #[test]
    fn renders_path_selected_syntax_for_common_ecosystems() {
        let fixtures = [
            ("web/app.tsx", "const answer = 42;"),
            ("service.swift", "let answer = 42"),
            ("android/MainActivity.kt", "val answer = 42"),
            ("tools/build.dart", "final answer = 42;"),
            ("infra/Dockerfile", "FROM alpine\nRUN echo ok"),
        ];
        for (path, source) in fixtures {
            let rendered = render_source(path, source);
            assert_eq!(symbols(rendered.clone()), source, "{path} content changed");
            assert!(
                rendered.lines.iter().any(|line| line.spans.len() > 1),
                "{path} did not receive token-level styling"
            );
        }
    }
    #[test]
    fn unknown_format_keeps_plain_text_fallback() {
        let source = "opaque syntax { still visible: true }";
        let rendered = render_source("notes/example.unknown-glass-format", source);
        assert_eq!(symbols(rendered.clone()), source);
        assert_eq!(rendered.lines.len(), 1);
        assert_eq!(rendered.lines[0].spans.len(), 1);
    }

    #[test]
    fn markdown_renderer_preserves_content_and_marks_fenced_code() {
        let output = symbols(render_source(
            "README.md",
            "# Title\n\n- item with `code`\n\n```rust\nlet answer = 42;\n```",
        ));
        assert!(output.contains("# Title"));
        assert!(output.contains("- item with `code`"));
        assert!(output.contains("let answer = 42;"));
    }

    #[test]
    fn mermaid_flowchart_gets_a_terminal_representation() {
        let output = symbols(render_source(
            "docs/flow.mmd",
            "flowchart LR\n  start[Start] --> finish{Done}",
        ));
        assert!(output.contains("DIAGRAM LR"));
        assert!(output.contains("[Start]"));
        assert!(output.contains("[Done]"));
        assert!(output.contains("──▶"));
    }

    #[test]
    fn editor_renderer_keeps_gutters_and_highlights_source() {
        let output = render_editor(
            "src/main.rs",
            "○ src/main.rs · cursor 1:1 · actor local · 1 lines\n▶  1 │ fn main() { true }",
            None,
        );
        assert_eq!(output.lines.len(), 2);
        assert!(output.lines[1].spans[0].content.contains('1'));
        assert!(
            output.lines[1]
                .spans
                .iter()
                .any(|span| span.content == "fn")
        );
    }

    #[test]
    fn editor_renderer_marks_the_active_selection() {
        let selection = crate::development::TextSelection {
            anchor: crate::development::TextPosition { line: 1, column: 4 },
            active: crate::development::TextPosition { line: 1, column: 8 },
        };
        let output = render_editor(
            "src/main.rs",
            "○ src/main.rs · cursor 1:8 · actor local · 1 lines\n▶  1 │ fn main() { true }",
            Some(&selection),
        );
        assert!(
            output.lines[1]
                .spans
                .iter()
                .any(|span| has_selection_treatment(span))
        );
    }

    #[test]
    fn mermaid_editor_selection_shows_selectable_source() {
        let selection = crate::development::TextSelection {
            anchor: crate::development::TextPosition { line: 1, column: 0 },
            active: crate::development::TextPosition { line: 1, column: 9 },
        };
        let output = render_editor(
            "docs/flow.mmd",
            "○ docs/flow.mmd · cursor 1:9 · actor local · 1 lines\n▶  1 │ flowchart LR",
            Some(&selection),
        );
        let rendered = symbols(output.clone());
        assert!(!rendered.contains("DIAGRAM LR"));
        assert!(rendered.contains("flowchart LR"));
        assert!(
            output
                .lines
                .iter()
                .any(|line| { line.spans.iter().any(|span| has_selection_treatment(span)) })
        );
    }

    #[test]
    fn editable_renderer_marks_line_numbers_active_line_and_cursor() {
        let output = render_editable_source(
            "src/main.rs",
            "fn main() {}\n",
            1,
            4,
            None,
            &EditorDecorations {
                marks: &[],
                inlays: &[],
                semantic: &[],
                extra_selections: &[],
            },
        );
        assert_eq!(symbols(output.clone()), "▶   1 │ fn main() {}\n    2 │ ");
        assert!(
            output.lines[0]
                .spans
                .iter()
                .any(|span| span.style.bg == Some(colors().accent_bright)),
            "cursor cell should be visibly highlighted"
        );
        assert_eq!(output.lines[0].spans[0].content, "▶   1 │ ");
    }

    #[test]
    fn editable_gutter_keeps_multiple_states_on_one_line_visible() {
        let marks = coalesce_editor_marks([
            (1, super::super::editor::GutterMark::Lsp),
            (1, super::super::editor::GutterMark::Proof),
        ]);
        let output = render_editable_source(
            "src/main.rs",
            "fn main() {}\nfn next() {}\n",
            1,
            4,
            None,
            &EditorDecorations {
                marks: &marks,
                inlays: &[],
                semantic: &[],
                extra_selections: &[],
            },
        );
        assert!(output.lines[0].spans[0].content.contains("!✓"));
        assert_eq!(
            output.lines[0].spans[0].content.chars().count(),
            output.lines[1].spans[0].content.chars().count(),
            "empty and populated mark slots must keep the same cursor prefix width"
        );
    }

    #[test]
    fn editable_renderer_appends_muted_inlay_suffixes() {
        let inlays = [super::super::editor::EditorInlay {
            line: 1,
            column: None,
            label: ": ()".into(),
        }];
        let output = render_editable_source(
            "src/main.rs",
            "fn main() {}\n",
            1,
            4,
            None,
            &EditorDecorations {
                marks: &[],
                inlays: &inlays,
                semantic: &[],
                extra_selections: &[],
            },
        );
        assert!(
            output.lines[0]
                .spans
                .iter()
                .any(|span| span.content.contains(": ()")
                    && span.style.add_modifier.contains(Modifier::ITALIC)),
            "inlay hint should render as a muted italic suffix"
        );
    }

    #[test]
    fn editable_renderer_places_argument_inlays_at_their_source_columns() {
        let inlays = [
            super::super::editor::EditorInlay {
                line: 1,
                column: Some(4),
                label: "left:".into(),
            },
            super::super::editor::EditorInlay {
                line: 1,
                column: Some(11),
                label: "right:".into(),
            },
        ];
        let output = render_editable_source(
            "src/main.rs",
            "sum(alpha, beta)\n",
            1,
            1,
            None,
            &EditorDecorations {
                marks: &[],
                inlays: &inlays,
                semantic: &[],
                extra_selections: &[],
            },
        );
        let text = output.lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(
            text.contains("sum(") && text.contains("left:") && text.contains("right:"),
            "{text}"
        );
        let left = text.find("left:").unwrap();
        let alpha = text.find("alpha").unwrap();
        let right = text.find("right:").unwrap();
        let beta = text.find("beta").unwrap();
        assert!(left < alpha && alpha < right && right < beta);
        assert!(output.lines[0].spans.iter().any(|span| {
            span.content.contains("left:") && span.style.add_modifier.contains(Modifier::ITALIC)
        }));
    }

    #[test]
    fn wrapped_editor_keeps_positional_inlays_outside_source_indices() {
        let inlays = [
            super::super::editor::EditorInlay {
                line: 1,
                column: Some(4),
                label: "left:".into(),
            },
            super::super::editor::EditorInlay {
                line: 1,
                column: Some(11),
                label: "right:".into(),
            },
        ];
        let output = render_editable_source_wrapped(
            "src/main.rs",
            "sum(alpha, beta)\n",
            1,
            12,
            None,
            24,
            &EditorDecorations {
                marks: &[],
                inlays: &inlays,
                semantic: &[],
                extra_selections: &[],
            },
        );
        let text = output
            .text
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(text.contains("left:"), "{text}");
        assert!(text.contains("right:"), "{text}");
        assert!(output.cursor.is_some(), "source cursor remains mapped");
    }

    #[test]
    fn wrapped_tabs_keep_source_indices_and_cursor_cell_position() {
        let decorations = EditorDecorations {
            marks: &[],
            inlays: &[],
            semantic: &[],
            extra_selections: &[],
        };
        let wrapped =
            render_editable_source_wrapped("a.rs", "\t東京_value", 1, 2, None, 40, &decorations);
        let cursor = wrapped.cursor.unwrap();
        assert_eq!(cursor.column, editor_gutter_prefix_width(1, &[]) + 4);
        assert!(
            wrapped
                .text
                .lines
                .iter()
                .all(|line| !line.to_string().contains('\t'))
        );
        let diff = render_diff_wrapped("a.rs", "@@ -1 +1 @@\n-\told\n+\tnew_value\n", 18);
        assert!(
            diff.lines
                .iter()
                .all(|line| line.width() <= 18 && !line.to_string().contains('\t'))
        );
    }

    #[test]
    fn narrow_diff_continuations_keep_their_gutter_and_change_style() {
        let diff = "@@ -1 +1 @@\n-    old_value = '東京東京東京東京東京'\n+    new_value = '東京東京東京東京東京'\n";
        let text = render_diff_wrapped("a.py", diff, 24);
        assert!(text.lines.iter().all(|line| line.width() <= 24));
        let continued = text
            .lines
            .iter()
            .filter(|line| line.spans.first().is_some_and(|s| s.content.contains('↪')))
            .collect::<Vec<_>>();
        assert!(continued.len() >= 2);
        assert!(
            continued
                .iter()
                .all(|line| line.spans[1].content == "+" || line.spans[1].content == "-")
        );
        assert!(continued.iter().all(|line| line.style.bg.is_some()));
    }

    #[test]
    fn wrapped_editable_source_renders_cursor_on_empty_active_line() {
        let wrapped = render_editable_source_wrapped(
            "src/main.rs",
            "",
            1,
            1,
            None,
            24,
            &EditorDecorations {
                marks: &[],
                inlays: &[],
                semantic: &[],
                extra_selections: &[],
            },
        );
        let cursor = wrapped.cursor.expect("empty-line cursor");
        assert_eq!(cursor.row, 0);
        assert!(cursor.column > 0);
        assert_eq!(wrapped.text.lines.len(), 1);
    }

    #[test]
    fn wrapped_editable_source_keeps_cursor_inside_visual_rows() {
        let content = "one two three four five six seven eight nine ten eleven twelve";
        let wrapped = render_editable_source_wrapped(
            "src/main.rs",
            content,
            1,
            55,
            None,
            24,
            &EditorDecorations {
                marks: &[],
                inlays: &[],
                semantic: &[],
                extra_selections: &[],
            },
        );
        let cursor = wrapped.cursor.expect("wrapped source cursor");
        assert!(cursor.row > 0);
        assert!(cursor.column < 24);
        assert!(wrapped.text.lines.len() > 2);
        assert!(
            wrapped.text.lines.iter().all(|line| line.width() <= 24),
            "wrapped editor rows must fit the requested width"
        );
    }

    #[test]
    fn ghost_text_is_rendered_at_the_cursor_in_both_layouts() {
        let decorations = EditorDecorations {
            marks: &[],
            inlays: &[],
            semantic: &[],
            extra_selections: &[],
        };
        let mut plain = render_editable_source("src/main.rs", "abcdef", 1, 4, None, &decorations);
        insert_ghost_at_source_cursor(&mut plain, 0, 3, 6, "[ghost]", Style::default());
        let plain_line = plain.lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(plain_line.ends_with("abc[ghost]def"), "{plain_line:?}");

        let mut wrapped =
            render_editable_source_wrapped("src/main.rs", "abcdef", 1, 4, None, 10, &decorations);
        wrapped.cursor.expect("cursor in wrapped source");
        insert_ghost_at_cursor(&mut wrapped, "[ghost]", Style::default());
        let cursor_row = wrapped.cursor.expect("cursor in wrapped source").row;
        let wrapped_line = wrapped.text.lines[cursor_row]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(wrapped_line.contains("c[ghost]d"), "{wrapped_line:?}");
    }

    #[test]
    fn wrapped_editable_source_preserves_selection_across_visual_rows() {
        let selection = crate::development::TextSelection {
            anchor: crate::development::TextPosition { line: 1, column: 6 },
            active: crate::development::TextPosition {
                line: 1,
                column: 55,
            },
        };
        let wrapped = render_editable_source_wrapped(
            "src/main.rs",
            "one two three four five six seven eight nine ten eleven twelve",
            1,
            1,
            Some(&selection),
            24,
            &EditorDecorations {
                marks: &[],
                inlays: &[],
                semantic: &[],
                extra_selections: &[],
            },
        );
        let selected_rows = wrapped
            .text
            .lines
            .iter()
            .filter(|line| line.spans.iter().any(|span| has_selection_treatment(span)))
            .count();
        assert!(selected_rows > 1);
    }

    #[test]
    fn formatted_mermaid_editor_projection_renders_the_diagram() {
        let output = symbols(render_editor(
            "docs/flow.mmd",
            "○ docs/flow.mmd · cursor 1:1 · actor local · 2 lines\n  1 │ flowchart LR\n  2 │ start[Start] --> finish{Done}",
            None,
        ));
        assert!(output.contains("DIAGRAM LR"));
        assert!(output.contains("[Start]"));
        assert!(output.contains("[Done]"));
    }

    #[test]
    fn diff_renderer_tracks_file_headers_and_line_numbers() {
        let output = symbols(render_diff(
            "src/lib.rs",
            "diff --git a/src/lib.rs b/src/lib.rs\n@@ -1 +1 @@\n-fn old() {}\n+fn new() {}",
        ));
        assert!(output.contains("fn old() {}"));
        assert!(output.contains("fn new() {}"));
        assert!(output.contains("1"));
    }

    #[test]
    fn diff_file_headers_ignore_dev_null_but_keep_the_concrete_path() {
        assert_eq!(diff_file_path("--- /dev/null"), None);
        assert_eq!(
            diff_file_path("+++ b/src/new.rs"),
            Some("src/new.rs".into())
        );
        assert_eq!(
            diff_file_path("--- a/src/removed.rs"),
            Some("src/removed.rs".into())
        );
        assert_eq!(diff_file_path("+++ /dev/null"), None);
    }

    #[test]
    fn diff_renderer_keeps_the_concrete_file_kind_across_dev_null_header() {
        let diff = render_diff(
            "src/fallback.rs",
            "--- a/README.md\n+++ /dev/null\n@@ -1 +0,0 @@\n-# Removed heading",
        );
        let expected = render_source("README.md", "# Removed heading");
        let diff_body = diff.lines.last().unwrap();
        let expected_body = expected.lines.first().unwrap();
        let rendered_heading = diff_body
            .spans
            .iter()
            .find(|span| span.content == "# Removed heading")
            .expect("Markdown heading should retain the active file kind");
        let expected_heading = expected_body
            .spans
            .iter()
            .find(|span| span.content == "# Removed heading")
            .expect("source renderer should expose the Markdown heading");
        assert_eq!(rendered_heading.style.fg, expected_heading.style.fg);
    }

    #[test]
    fn large_source_disables_syntax_highlighting_without_losing_plain_content() {
        let source = "fn main() {} ".repeat(MAX_HIGHLIGHT_BYTES / 12 + 1);
        let rendered = render_source("src/main.rs", &source);
        assert!(
            rendered
                .lines
                .iter()
                .all(|line| { line.spans.iter().all(|span| span.style == Style::default()) })
        );
        let plain = symbols(rendered);
        assert!(plain.starts_with("fn main() {}"));
        assert!(plain.len() >= MAX_HIGHLIGHT_BYTES);
    }
}

#[cfg(test)]
mod grapheme_width_tests {
    use super::*;

    fn decorations() -> EditorDecorations<'static> {
        EditorDecorations {
            marks: &[],
            inlays: &[],
            semantic: &[],
            extra_selections: &[],
        }
    }

    #[test]
    fn wrapped_editable_source_never_splits_joined_graphemes() {
        let content = "ab👩‍💻cd界界e\u{301}xyz";
        for width in 10..22 {
            let wrapped = render_editable_source_wrapped(
                "plain.txt",
                content,
                1,
                1,
                None,
                width,
                &decorations(),
            );
            assert!(
                wrapped
                    .text
                    .lines
                    .iter()
                    .all(|line| line.width() <= usize::from(width)),
                "width {width}"
            );
            for row in wrapped.text.lines.iter().map(Line::to_string) {
                if row.contains('\u{200d}') {
                    assert!(row.contains("👩‍💻"), "split ZWJ row: {row:?}");
                }
                if row.contains('\u{301}') {
                    assert!(row.contains("e\u{301}"), "split accent row: {row:?}");
                }
            }
        }
    }

    #[test]
    fn cursor_and_selection_track_complete_joined_graphemes() {
        let decorations = decorations();
        let wrapped =
            render_editable_source_wrapped("plain.txt", "x👩‍💻y", 1, 5, None, 12, &decorations);
        let cursor = wrapped.cursor.expect("cursor after joined emoji");
        assert!(cursor.column < 12);

        let selection = crate::development::TextSelection {
            anchor: crate::development::TextPosition { line: 1, column: 2 },
            active: crate::development::TextPosition { line: 1, column: 5 },
        };
        let rendered =
            render_editable_source("plain.txt", "x👩‍💻y", 1, 1, Some(&selection), &decorations);
        for span in rendered.lines[0]
            .spans
            .iter()
            .filter(|span| span.content.contains('\u{200d}'))
        {
            assert!(
                span.content.contains("👩‍💻"),
                "split selection span: {span:?}"
            );
        }
    }
}
