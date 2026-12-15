use super::command;
use super::editor::EditorMode;
use super::file_view;
use super::overlay::{self, ActiveOverlay};
use super::state::{
    ConversationPicker, DevSurface, DevTuiState, EditorExitPrompt, ResponsiveClass,
    safe_browser_url,
};
use glass_browser::browser::{NATIVE_BEFOREUNLOAD_MESSAGE, NATIVE_DIALOG_TEXT_LIMIT_BYTES};
use glass_tui::theme::workspace::colors;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap,
};

// Glass Dev uses graphite surfaces, teal workspace accents, and violet Core
// accents; status colors remain reserved for success, warnings, and errors.
fn panel_text(content: &str) -> Text<'static> {
    Text::from(
        content
            .lines()
            .map(|line| {
                let trimmed = line.trim();
                let heading = is_panel_heading(trimmed);
                let style = if heading {
                    Style::default()
                        .fg(colors().accent_bright)
                        .add_modifier(Modifier::BOLD)
                } else if trimmed.starts_with("Keys:")
                    || trimmed.starts_with("Use ")
                    || trimmed.starts_with("Composer:")
                    || trimmed.starts_with("Try ")
                {
                    Style::default().fg(colors().muted)
                } else if trimmed.starts_with('✓') {
                    Style::default().fg(colors().success)
                } else if trimmed.starts_with('×')
                    || (trimmed.contains("failed")
                        && !trimmed.contains("0 failed")
                        && !trimmed.starts_with("failed 0"))
                {
                    Style::default().fg(colors().error)
                } else {
                    Style::default().fg(colors().text)
                };
                if heading {
                    Line::from(vec![
                        Span::styled("▎ ", Style::default().fg(colors().accent)),
                        Span::styled(line.to_string(), style),
                    ])
                } else {
                    Line::from(Span::styled(line.to_string(), style))
                }
            })
            .collect::<Vec<_>>(),
    )
}

fn is_panel_heading(line: &str) -> bool {
    !line.is_empty()
        && !line.starts_with(' ')
        && line
            .chars()
            .any(|character| character.is_ascii_alphabetic())
        && line.chars().all(|character| {
            character.is_ascii_uppercase()
                || character.is_ascii_digit()
                || matches!(character, ' ' | '/' | '-' | '·' | ':' | '(' | ')')
        })
        && !line.starts_with("Keys:")
}

fn confirmation_card_area(area: Rect, summary: &str) -> Rect {
    let width = if area.width <= 50 {
        area.width.saturating_sub(2).max(12)
    } else {
        (area.width * 2 / 3).clamp(48, 76).min(area.width)
    };
    let maximum_height = if area.height >= 18 {
        (area.height * 2 / 3).max(7)
    } else {
        area.height.saturating_sub(2).max(5)
    }
    .min(area.height);
    let wanted = summary.lines().count() as u16 + 5;
    let height = wanted.clamp(7, maximum_height.max(7)).min(area.height);
    Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    }
}

fn status_glyph(state: &DevTuiState) -> (&'static str, Color) {
    let status = state.status.to_ascii_lowercase();
    if status.contains("error")
        || status.contains("failed")
        || status.contains("denied")
        || status.contains("cancelled")
    {
        ("×", colors().error)
    } else if status.contains("confirm")
        || status.contains("approval")
        || status.contains("required")
    {
        ("!", colors().warning)
    } else if status.contains("working")
        || status.contains("loading")
        || status.contains("running")
        || status.contains("sending")
        || status.contains("opening")
        || status.contains("pending")
    {
        ("◐", colors().accent_bright)
    } else {
        ("·", colors().muted)
    }
}

fn header_height(area: Rect) -> u16 {
    if area.height < 16 || area.width >= 104 {
        1
    } else {
        2
    }
}

pub(super) fn footer_height(state: &DevTuiState, area: Rect) -> u16 {
    if overlay::active_overlay(state) == Some(ActiveOverlay::Composer) {
        let (rows, _) = composer_visual_rows(state, area.width.saturating_sub(2));
        let capacity = area.height.saturating_sub(9).clamp(1, 6);
        (rows.len().min(usize::from(capacity)) as u16).saturating_add(2)
    } else {
        2
    }
}

fn shell_rows(state: &DevTuiState, area: Rect) -> [Rect; 3] {
    let rows = match state.responsive_class(area.width, area.height) {
        ResponsiveClass::Desktop | ResponsiveClass::Compact => Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(header_height(area)),
                Constraint::Min(8),
                Constraint::Length(footer_height(state, area)),
            ])
            .split(area),
        ResponsiveClass::Phone => Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(header_height(area)),
                Constraint::Min(5),
                Constraint::Length(footer_height(state, area)),
            ])
            .split(area),
    };
    [rows[0], rows[1], rows[2]]
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScreenGeometry {
    pub header: Rect,
    pub body: Rect,
    pub footer: Rect,
    pub navigation: Option<Rect>,
    pub surface: Rect,
    pub context: Option<Rect>,
}

pub(crate) fn screen_geometry(state: &DevTuiState, area: Rect) -> ScreenGeometry {
    let [header, body, footer] = shell_rows(state, area);
    match state.responsive_class(area.width, area.height) {
        ResponsiveClass::Desktop => {
            if matches!(
                state.surface,
                DevSurface::Agent | DevSurface::Code | DevSurface::Git
            ) {
                return ScreenGeometry {
                    header,
                    body,
                    footer,
                    navigation: None,
                    surface: body,
                    context: None,
                };
            }
            let columns = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(24),
                    Constraint::Percentage(55),
                    Constraint::Min(30),
                ])
                .split(body);
            ScreenGeometry {
                header,
                body,
                footer,
                navigation: Some(columns[0]),
                surface: columns[1],
                context: Some(columns[2]),
            }
        }
        ResponsiveClass::Compact => ScreenGeometry {
            header,
            body,
            footer,
            navigation: None,
            surface: body,
            context: None,
        },
        ResponsiveClass::Phone => ScreenGeometry {
            header,
            body,
            footer,
            navigation: None,
            surface: body,
            context: None,
        },
    }
}

pub(super) fn surface_area(state: &DevTuiState, area: Rect) -> Rect {
    screen_geometry(state, area).surface
}

fn navigation_surfaces(state: &DevTuiState) -> Vec<DevSurface> {
    let _ = state;
    DevSurface::PRIMARY.to_vec()
}

fn navigation_block() -> Block<'static> {
    glass_tui::theme::workspace::pane(" SURFACES ")
}

pub(crate) fn navigation_surface_at(
    state: &DevTuiState,
    area: Rect,
    column: u16,
    row: u16,
) -> Option<DevSurface> {
    let navigation = screen_geometry(state, area).navigation?;
    let items = navigation_surfaces(state);
    let inner = navigation_block().inner(navigation);
    let index = row.checked_sub(inner.y)? as usize;
    (column >= inner.x
        && column < inner.x.saturating_add(inner.width)
        && row < inner.y.saturating_add(inner.height))
    .then(|| items.get(index).copied())
    .flatten()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CommandMenuGeometry {
    pub list_area: Rect,
    pub list_inner: Rect,
    pub details_area: Rect,
    pub item_count: usize,
    pub scroll_offset: usize,
}

#[derive(Debug, Clone)]
pub(super) struct GcCommandMenuGeometry {
    pub modal: Rect,
    pub inner: Rect,
    pub visible_command_rows: usize,
    pub scroll_offset: usize,
    command_for_line: Vec<Option<usize>>,
}

#[derive(Debug)]
struct GcCommandMenuContent {
    lines: Vec<Line<'static>>,
    command_for_line: Vec<Option<usize>>,
}

fn command_menu_regions(area: Rect) -> [Rect; 2] {
    let rows = if area.height >= 11 {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(5), Constraint::Length(5)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(0)])
            .split(area)
    };
    [rows[0], rows[1]]
}

fn command_menu_list_block(surface: DevSurface) -> Block<'static> {
    Block::default()
        .title(format!(" ACTIONS · {} ", surface.label()))
        .title_style(
            Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(colors().border))
        .padding(Padding::horizontal(1))
}

fn command_menu_scroll_offset(selected: usize, item_count: usize, visible_rows: usize) -> usize {
    if item_count == 0 || visible_rows == 0 {
        return 0;
    }
    selected
        .min(item_count - 1)
        .saturating_add(1)
        .saturating_sub(visible_rows)
}

fn command_menu_geometry(state: &DevTuiState, area: Rect) -> CommandMenuGeometry {
    let [list_area, details_area] = command_menu_regions(area);
    let list_inner = command_menu_list_block(state.surface).inner(list_area);
    let item_count = state.surface_actions().len() + 2;
    let scroll_offset = command_menu_scroll_offset(
        state.menu_selection,
        item_count,
        usize::from(list_inner.height),
    );
    CommandMenuGeometry {
        list_area,
        list_inner,
        details_area,
        item_count,
        scroll_offset,
    }
}

pub(super) fn command_menu_geometry_for_screen(state: &DevTuiState) -> CommandMenuGeometry {
    let frame_area = Rect::new(
        0,
        0,
        state.terminal_width.max(1),
        state.terminal_height.max(1),
    );
    command_menu_geometry(state, surface_area(state, frame_area))
}

pub(super) fn command_menu_hit_index(state: &DevTuiState, column: u16, row: u16) -> Option<usize> {
    let geometry = command_menu_geometry_for_screen(state);
    let inner = geometry.list_inner;
    if column < inner.x
        || column >= inner.x.saturating_add(inner.width)
        || row < inner.y
        || row >= inner.y.saturating_add(inner.height)
    {
        return None;
    }
    let visible_row = usize::from(row - inner.y);
    let item = geometry.scroll_offset.checked_add(visible_row)?;
    (item < geometry.item_count).then_some(item)
}

fn git_header_label(state: &DevTuiState) -> Option<String> {
    if state.git_branch.is_empty() {
        return None;
    }
    Some(if state.git_dirty {
        format!("{}*", state.git_branch)
    } else {
        state.git_branch.clone()
    })
}

fn workspace_status_label(state: &DevTuiState) -> String {
    let routine = state.status.ends_with(" selected")
        || [
            "Ready",
            "Workspace ready",
            "Language service",
            "Code navigation",
            "Command palette closed",
            "File picker closed",
        ]
        .iter()
        .any(|prefix| state.status.starts_with(prefix));
    if !routine {
        return state.status.clone();
    }
    match state.surface {
        DevSurface::Code if !state.focused_editor_path.is_empty() => format!(
            "Code · {} · Ln {}:{}",
            file_view::classify(&state.focused_editor_path).label(),
            state.focused_editor_line,
            state.focused_editor_column
        ),
        DevSurface::Git => format!(
            "Git · {} changed {} · Enter diff",
            state.git_entries.len(),
            if state.git_entries.len() == 1 {
                "file"
            } else {
                "files"
            }
        ),
        DevSurface::Terminal => format!(
            "Terminal · {} running {}",
            state.process_entries.len(),
            if state.process_entries.len() == 1 {
                "process"
            } else {
                "processes"
            }
        ),
        DevSurface::App => {
            if state.browser_workspace.state().url.is_empty() {
                "Browser · no page open".into()
            } else {
                "Browser · page ready".into()
            }
        }
        _ => format!("{} · Ctrl-K actions", state.surface.label()),
    }
}

fn render_empty_surface(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    message: &str,
    action: &str,
    detail: &str,
) {
    let block = surface_block(title, colors().accent_bright);
    let mut lines = vec![
        Line::default(),
        Line::styled(
            message.to_owned(),
            Style::default()
                .fg(colors().text)
                .add_modifier(Modifier::BOLD),
        ),
        Line::default(),
        Line::styled(
            action.to_owned(),
            Style::default().fg(colors().accent_bright),
        ),
        Line::default(),
    ];
    lines.extend(
        detail
            .lines()
            .map(|line| Line::styled(line.to_owned(), Style::default().fg(colors().muted))),
    );
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn status_line(state: &DevTuiState, width: u16) -> Line<'static> {
    if state.surface == DevSurface::Agent {
        return agent_status_line(state, width);
    }
    let (glyph, color) = status_glyph(state);
    Line::from(vec![
        Span::styled(
            format!(" {glyph} "),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            compact_line(&workspace_status_label(state), width.saturating_sub(3)),
            status_style(state),
        ),
    ])
}
/// Return the inner cell area reserved for a Kitty browser frame.
///
/// The raw Kitty image is emitted after Ratatui draws, so this geometry must
/// stay identical to the Browser surface's visual panel layout.
pub fn browser_visual_area(state: &DevTuiState, area: Rect) -> Option<Rect> {
    if state.surface != DevSurface::App
        || !state.browser_visual_live
        || overlay::active_overlay(state).is_some_and(ActiveOverlay::occludes_surface)
    {
        return None;
    }

    let visual = app_surface_geometry(state, surface_area(state, area)).visual;
    let inner = visual_pixel_area(visual);
    (inner.width > 0 && inner.height > 0).then_some(inner)
}

fn visual_pixel_area(area: Rect) -> Rect {
    Rect {
        x: area.x.saturating_add(1),
        y: area.y.saturating_add(1),
        width: area.width.saturating_sub(2),
        height: area.height.saturating_sub(2),
    }
}

fn render_native_browser_dialog(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let Some(dialog) = state.browser_dialog.as_ref() else {
        return;
    };
    let is_prompt = dialog.pending.dialog.dialog_type == "prompt";
    let is_beforeunload = dialog.pending.dialog.dialog_type == "beforeunload";
    let compact = matches!(
        state.responsive_class(area.width, area.height),
        ResponsiveClass::Phone
    );
    let (kind, accent) = match dialog.pending.dialog.dialog_type.as_str() {
        "alert" => ("ALERT", colors().warning),
        "confirm" => ("CONFIRM", colors().accent_bright),
        "prompt" => ("PROMPT", colors().accent_bright),
        "beforeunload" => ("LEAVE PAGE?", colors().warning),
        _ => ("DIALOG", colors().warning),
    };
    let width = area.width.min(82);
    let height = area.height.min(16);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let title = if is_beforeunload {
        format!(" {kind} · page paused ")
    } else {
        format!(" JAVASCRIPT {kind} · page paused ")
    };
    let block = Block::default()
        .title(title)
        .title_style(Style::default().fg(accent).add_modifier(Modifier::BOLD))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(accent))
        .style(Style::default().fg(colors().text).bg(colors().background))
        .padding(Padding::horizontal(1));
    let inner = block.inner(modal);
    frame.render_widget(Clear, modal);
    frame.render_widget(block, modal);

    let mut constraints = vec![
        Constraint::Min(1),
        Constraint::Length(if compact { 2 } else { 1 }),
    ];
    if is_prompt {
        constraints.push(Constraint::Length(1));
    }
    if dialog.error.is_some() {
        constraints.push(Constraint::Length(1));
    }
    constraints.extend([Constraint::Length(1), Constraint::Length(1)]);
    if is_prompt {
        constraints.push(Constraint::Length(1));
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);
    let mut row = 0;
    frame.render_widget(
        Paragraph::new(if is_beforeunload {
            NATIVE_BEFOREUNLOAD_MESSAGE
        } else {
            dialog.pending.dialog.message.as_str()
        })
        .style(Style::default().fg(colors().text))
        .wrap(Wrap { trim: false }),
        rows[row],
    );
    row += 1;
    let page_url = safe_browser_url(&dialog.pending.dialog.url)
        .unwrap_or_else(|| "local or unavailable page".into());
    let page = if compact {
        format!("Page: {page_url}")
    } else {
        compact_line(&format!("Page: {page_url}"), inner.width)
    };
    frame.render_widget(
        Paragraph::new(page)
            .style(Style::default().fg(colors().muted))
            .wrap(Wrap { trim: false }),
        rows[row],
    );
    row += 1;
    if is_prompt {
        let cursor = dialog
            .prompt_cursor
            .min(dialog.prompt_input.chars().count());
        let before = dialog.prompt_input.chars().take(cursor).collect::<String>();
        let after = dialog.prompt_input.chars().skip(cursor).collect::<String>();
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("› ", Style::default().fg(colors().accent_bright)),
                Span::raw(before),
                Span::styled(
                    "▏",
                    Style::default()
                        .fg(colors().on_accent)
                        .bg(colors().accent_bright)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(after),
            ]))
            .style(Style::default().fg(colors().text).bg(colors().inset)),
            rows[row],
        );
        row += 1;
    }
    if let Some(error) = dialog.error.as_deref() {
        frame.render_widget(
            Paragraph::new(compact_line(&format!("Error: {error}"), inner.width))
                .style(Style::default().fg(colors().error)),
            rows[row],
        );
        row += 1;
    }
    let (first_hint, second_hint) = match (dialog.pending.dialog.dialog_type.as_str(), compact) {
        ("alert", true) => ("Enter/Esc acknowledge", "Ctrl-C quit"),
        ("alert", false) => (
            "Enter acknowledge · Esc acknowledge",
            "Ctrl-C opens quit confirmation",
        ),
        ("confirm", true) => ("Y/Enter yes · N/Esc no", "Ctrl-C quit"),
        ("confirm", false) => (
            "Y/Enter accept · N/Esc dismiss",
            "Ctrl-C opens quit confirmation",
        ),
        ("prompt", true) => (
            "Enter submit · Esc cancel",
            "←/→ edit · Home/End · Ctrl-C quit",
        ),
        ("prompt", false) => (
            "Enter submit · Esc dismiss",
            "Type to edit · ←/→ · Home/End · Ctrl-C quit",
        ),
        ("beforeunload", true) => ("Enter/Y leave · Esc/N stay", "Ctrl-C quit"),
        ("beforeunload", false) => (
            "Enter/Y leave · Esc/N stay",
            "Ctrl-C opens quit confirmation",
        ),
        _ => (
            "Enter continue · Esc dismiss",
            "Ctrl-C opens quit confirmation",
        ),
    };
    frame.render_widget(
        Paragraph::new(first_hint).style(Style::default().fg(colors().muted)),
        rows[row],
    );
    row += 1;
    frame.render_widget(
        Paragraph::new(second_hint).style(Style::default().fg(colors().muted)),
        rows[row],
    );
    if is_prompt {
        row += 1;
        frame.render_widget(
            Paragraph::new(format!(
                "Response: {}/{} UTF-8 bytes",
                dialog.prompt_input.len(),
                NATIVE_DIALOG_TEXT_LIMIT_BYTES
            ))
            .style(Style::default().fg(colors().muted)),
            rows[row],
        );
    }
}

pub fn render(frame: &mut Frame<'_>, state: &DevTuiState) {
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().fg(colors().text).bg(colors().background)),
        area,
    );
    let active = overlay::active_overlay(state);
    match active {
        Some(ActiveOverlay::QuitConfirmation) => {
            render_quit_confirmation(frame, state, area);
            return;
        }
        Some(ActiveOverlay::SecretPrompt) => {
            render_secret_prompt(frame, state, area);
            return;
        }
        Some(ActiveOverlay::ApprovalPrompt) => {
            render_approval_prompt(frame, state, area);
            return;
        }
        Some(ActiveOverlay::ToolOutputInspector) => {
            render_tool_output_inspector(frame, state, area);
            return;
        }
        Some(ActiveOverlay::SubagentsViewer) => {
            render_subagents_viewer(frame, state, area);
            return;
        }
        Some(ActiveOverlay::SendAttemptRetryConfirmation) => {
            render_send_attempt_retry_confirmation(frame, state, area);
            return;
        }
        Some(ActiveOverlay::EditorExitPrompt) => {
            if state.code_edit_mode {
                render_fullscreen_editor(frame, state, area);
            } else if let Some(prompt) = state.editor_exit_prompt {
                render_editor_exit_prompt(frame, area, prompt);
            }
            return;
        }
        Some(ActiveOverlay::BrowserDialog) => {
            render_native_browser_dialog(frame, state, area);
            return;
        }
        Some(ActiveOverlay::NativeGcUiPanel) => {
            render_native_gc_ui_panel(frame, state, area);
            return;
        }
        Some(ActiveOverlay::Help) => {
            render_help(frame, state, area);
            return;
        }
        Some(ActiveOverlay::GcCommandMenu) => {
            render_gc_command_menu(frame, state, area);
            return;
        }
        Some(ActiveOverlay::CommandPalette) => {
            frame.render_widget(Block::default().bg(colors().inset), area);
            render_command_palette(frame, state, area);
            return;
        }
        Some(ActiveOverlay::FullscreenEditor) => {
            render_fullscreen_editor(frame, state, area);
            return;
        }
        Some(ActiveOverlay::CodeDebug) => {
            render_code_debug(frame, state, area);
            return;
        }
        Some(ActiveOverlay::RunMenu) => {
            render_run_menu(frame, state, area);
            return;
        }
        _ => {}
    }
    let editor_background = state.code_edit_mode
        && matches!(
            active,
            Some(
                ActiveOverlay::FilePicker
                    | ActiveOverlay::SessionPicker
                    | ActiveOverlay::Composer
                    | ActiveOverlay::CodeStructure
            )
        );
    let isolated = matches!(
        active,
        Some(
            ActiveOverlay::FilePicker
                | ActiveOverlay::SessionPicker
                | ActiveOverlay::ThreadPicker
                | ActiveOverlay::FollowUpQueue
                | ActiveOverlay::AttentionInbox
                | ActiveOverlay::TranscriptSearch
                | ActiveOverlay::CodeSearch
                | ActiveOverlay::GitHistory
                | ActiveOverlay::GitSigning
                | ActiveOverlay::SelectiveStash
                | ActiveOverlay::GitResolve
                | ActiveOverlay::DebugWorkflows
                | ActiveOverlay::Coverage
                | ActiveOverlay::TestExplorer
                | ActiveOverlay::RepositoryAssets
                | ActiveOverlay::DebugAdvanced
                | ActiveOverlay::CodeHierarchy
                | ActiveOverlay::PrReview
                | ActiveOverlay::RepoManager
                | ActiveOverlay::GitTools
                | ActiveOverlay::GitRecovery
                | ActiveOverlay::Problems
        )
    );
    if !isolated {
        if editor_background {
            render_fullscreen_editor(frame, state, area);
        } else if state.factory_split
            && active == Some(ActiveOverlay::Composer)
            && !state.focused_editor_path.is_empty()
            && matches!(state.surface, DevSurface::Agent | DevSurface::Code)
            && !matches!(
                state.responsive_class(area.width, area.height),
                ResponsiveClass::Phone
            )
        {
            render_factory_home(frame, state, area);
            return;
        } else {
            match state.responsive_class(area.width, area.height) {
                ResponsiveClass::Desktop => render_desktop(frame, state, area),
                ResponsiveClass::Compact => render_compact(frame, state, area),
                ResponsiveClass::Phone => render_phone(frame, state, area),
            }
        }
    }
    match active {
        Some(ActiveOverlay::ThemePreview) => render_theme_preview(frame, state, area),
        Some(ActiveOverlay::CommandPalette) => render_command_palette(frame, state, area),
        Some(ActiveOverlay::FilePicker) => render_file_picker(frame, state, area),
        Some(ActiveOverlay::SessionPicker) => {
            render_conversation_picker(frame, state, area, ConversationPicker::SavedSessions)
        }
        Some(ActiveOverlay::ThreadPicker) => {
            render_conversation_picker(frame, state, area, ConversationPicker::ProjectThreads)
        }
        Some(ActiveOverlay::FollowUpQueue) => render_follow_up_queue(frame, state, area),
        Some(ActiveOverlay::AttentionInbox) => render_attention_inbox(frame, state, area),
        Some(ActiveOverlay::TranscriptSearch) => render_transcript_search(frame, state, area),
        Some(ActiveOverlay::CodeSearch) => render_code_search(frame, state, area),
        Some(ActiveOverlay::CodeAssist) => super::code_assist::render(frame, state, area),
        Some(ActiveOverlay::GitHistory) => render_git_history(frame, state, area),
        Some(ActiveOverlay::GitSigning) => super::git_signing::render(frame, state, area),
        Some(ActiveOverlay::SelectiveStash) => super::selective_stash::render(frame, state, area),
        Some(ActiveOverlay::GitResolve) => super::git_resolve::render(frame, state, area),
        Some(ActiveOverlay::DebugWorkflows) => super::debug_workflows::render(frame, state, area),
        Some(ActiveOverlay::Coverage) => super::coverage::render(frame, state, area),
        Some(ActiveOverlay::DebugConsole) => super::debug_console::render(frame, state, area),
        Some(ActiveOverlay::CodeStructure) => super::code_structure::overlay(frame, state, area),
        Some(ActiveOverlay::TestExplorer) => super::test_explorer::render(frame, state, area),
        Some(ActiveOverlay::RepositoryAssets) => {
            super::repository_assets::render(frame, state, area)
        }
        Some(ActiveOverlay::DebugAdvanced) => super::debug_advanced::render(frame, state, area),
        Some(ActiveOverlay::CodeHierarchy) => super::code_hierarchy::render(frame, state, area),
        Some(ActiveOverlay::PrReview) => super::pr_review::render(frame, state, area),
        Some(ActiveOverlay::RepoManager) => super::repository_manager::render(frame, state, area),
        Some(ActiveOverlay::GitTools) => super::git_tools::render(frame, state, area),
        Some(ActiveOverlay::GitRecovery) => render_git_recovery(frame, state, area),
        Some(ActiveOverlay::Problems) => render_problems(frame, state, area),
        Some(ActiveOverlay::RunMenu) => render_run_menu(frame, state, area),
        _ => {}
    }
}

fn theme_sample_line(index: usize, selected: bool) -> Line<'static> {
    let palette = glass_tui::theme::workspace::Palette::for_theme(index, false);
    let name = glass_tui::theme::workspace::NAMES[index];
    let base = if selected {
        Style::default().bg(palette.selection)
    } else {
        Style::default()
    };
    Line::from(vec![
        Span::styled(
            if selected { "▸ " } else { "  " },
            base.fg(palette.accent_bright),
        ),
        Span::styled(format!("{name} "), base.fg(palette.text)),
        Span::styled("fn", base.fg(palette.keyword)),
        Span::styled(" main", base.fg(palette.function)),
        Span::styled(" \"ok\"", base.fg(palette.string)),
        Span::styled(" +add", base.fg(palette.success)),
        Span::styled(" -del", base.fg(palette.error)),
        Span::styled(" agent", base.fg(palette.core)),
    ])
}

fn render_theme_preview(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let width = area.width.saturating_sub(2).clamp(20, 58);
    let height = area.height.saturating_sub(1).clamp(8, 12);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let Some(preview) = state.theme_preview else {
        return;
    };
    frame.render_widget(Clear, modal);
    let block = surface_block(" THEME PREVIEW ", colors().accent_bright).borders(Borders::ALL);
    let inner = block.inner(modal);
    frame.render_widget(block, modal);
    let mut lines = vec![
        Line::from(Span::styled(
            format!(
                "Original {} · active {}",
                glass_tui::theme::workspace::NAMES[preview.original],
                glass_tui::theme::workspace::NAMES[preview.selection]
            ),
            Style::default().fg(colors().muted),
        )),
        Line::from(Span::styled(
            "↑/↓ compare · Enter keep · Esc cancel",
            Style::default().fg(colors().accent_bright),
        )),
    ];
    let available = usize::from(inner.height).saturating_sub(3);
    let start = preview
        .selection
        .saturating_sub(available.saturating_sub(1));
    for index in start..(start + available).min(glass_tui::theme::workspace::NAMES.len()) {
        lines.push(theme_sample_line(index, index == preview.selection));
    }
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(colors().background)),
        inner,
    );
}

fn render_secret_prompt(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let width = area.width.min(76);
    let height = area.height.min(12);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let Some((_, request)) = state.pending_secret_prompt_metadata() else {
        return;
    };
    frame.render_widget(Clear, modal);
    let body = vec![
        Line::from(Span::styled(
            "Core requests a scoped secret",
            Style::default()
                .fg(colors().core)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(format!("Purpose: {}", request.purpose)),
        Line::from(format!("Destination: {}", request.destination)),
        Line::from(format!(
            "Consumer: {} · {}",
            request.tool, request.operation
        )),
        Line::from(
            "When submitted, the HTTPS tool sends this value to the displayed destination for this operation. It stays masked in this prompt.",
        ),
        Line::from(format!("Secret: {}", state.secret_prompt_input())),
        Line::from("Enter submits · Escape declines · value expires automatically"),
    ];
    frame.render_widget(
        Paragraph::new(body)
            .block(
                Block::default()
                    .title(" Secret input ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded),
            )
            .style(Style::default().fg(colors().text).bg(colors().background))
            .wrap(Wrap { trim: true }),
        modal,
    );
}

fn render_approval_prompt(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let width = area.width.min(96);
    let height = area.height.min(24);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let Some((agent, request)) = state.pending_approval_prompt_metadata() else {
        return;
    };
    frame.render_widget(Clear, modal);
    let category = request.category.as_deref().unwrap_or("uncategorized");
    let operation = serde_json::to_string_pretty(&request.operation)
        .unwrap_or_else(|_| "<operation could not be rendered>".into());
    let body = format!(
        "Agent {} · {}
Category: {}
Reason: {}

Exact operation:
{}

Review:
{}

Enter/Y/A approve once · Esc/N/D deny · ↑↓/PgUp/PgDn scroll",
        agent.as_str(),
        request.tool,
        category,
        request.reason,
        operation,
        request.review
    );
    frame.render_widget(
        Paragraph::new(body)
            .block(
                Block::default()
                    .title(" Approval required ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(colors().warning)),
            )
            .style(Style::default().fg(colors().text).bg(colors().background))
            .wrap(Wrap { trim: false })
            .scroll((state.approval_prompt_scroll_position(), 0)),
        modal,
    );
}

fn render_tool_output_inspector(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let Some(call_id) = state.tool_output_inspector_call_id.as_deref() else {
        return;
    };
    let mut owner = "CORE";
    let card_entry = state.conversation_entries_view().into_iter().find(|entry| {
        entry
            .tool_card
            .as_ref()
            .is_some_and(|card| card.call_id == call_id)
    });
    let mut lines = Vec::<Line<'static>>::new();
    let content = Rect {
        x: area.x,
        y: area.y.saturating_add(1),
        width: area.width,
        height: area.height.saturating_sub(3),
    };
    if let Some(entry) = card_entry {
        let mut card = entry.tool_card.expect("selected tool card");
        if card.command.starts_with("glass.") {
            owner = "GLASS";
        }
        card.expanded = true;
        let width = content.width.max(1);
        let cache_key = (card.clone(), entry.text.clone(), width);
        let mut layout = state.tool_output_layout.borrow_mut();
        if state.tool_output_card_cache.borrow().as_ref() != Some(&cache_key) {
            layout.set_entries(vec![(
                entry.text,
                if entry.tool_name.as_deref() == Some("bash") || card.command == "bash" {
                    glass_tui::Role::Bash
                } else {
                    glass_tui::Role::Tool
                },
                0,
            )]);
            layout.set_cards(std::collections::HashMap::from([(0, card)]));
            layout.set_glass_presentation(true);
            layout.set_width(width);
            *state.tool_output_card_cache.borrow_mut() = Some(cache_key);
        }
        let max_scroll = layout
            .total_lines()
            .saturating_sub(usize::from(content.height));
        let scroll = state.tool_output_scroll.min(max_scroll);
        lines.extend(
            layout
                .visible_lines(scroll, content)
                .into_iter()
                .map(|(_, line)| line),
        );
    } else {
        lines.push(Line::from(Span::styled(
            "This tool result is no longer available in the selected conversation.",
            Style::default().fg(colors().muted),
        )));
    }

    frame.render_widget(
        Block::default().style(Style::default().bg(colors().background)),
        area,
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                owner,
                Style::default()
                    .fg(if owner == "GLASS" {
                        colors().accent
                    } else {
                        colors().core
                    })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  Tool output", Style::default().fg(colors().text)),
        ]))
        .style(Style::default().bg(colors().background)),
        Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        },
    );
    frame.render_widget(
        Paragraph::new(Text::from(lines)).style(Style::default().bg(colors().background)),
        content,
    );
    let footer = if state.tool_output_find_input || !state.tool_output_query.is_empty() {
        format!(
            "Find {}{} · Enter/n next · N prev · y copy original",
            state.tool_output_query,
            if state.tool_output_find_input {
                "▌"
            } else {
                ""
            }
        )
    } else if state.status.starts_with("Match ")
        || state.status.starts_with("Original tool output")
        || state.status.starts_with("No tool output")
        || state.status.starts_with("Could not copy")
    {
        state.status.clone()
    } else {
        "↑/↓ or PgUp/PgDn scroll · / find · y copy original · Esc close".into()
    };
    frame.render_widget(
        Paragraph::new(footer).style(Style::default().fg(colors().muted).bg(colors().background)),
        Rect {
            x: area.x,
            y: area.bottom().saturating_sub(1),
            width: area.width,
            height: 1,
        },
    );
}

fn render_gc_command_menu(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let block = gc_command_menu_block();
    let width = area.width.saturating_sub(4).min(88);
    let content = gc_command_menu_content(
        state,
        gc_command_menu_row_limit(area),
        width.saturating_sub(4),
    );
    let geometry = gc_command_menu_geometry(area, &block, &content);
    frame.render_widget(Clear, geometry.modal);
    frame.render_widget(
        Paragraph::new(Text::from(content.lines))
            // Each command stays on one terminal row so pointer hit-testing
            // continues to match keyboard selection at narrow widths.
            .block(block),
        geometry.modal,
    );
}

fn gc_command_menu_block() -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(colors().core))
        .bg(colors().background)
        .padding(Padding::horizontal(1))
}

fn gc_command_menu_row_limit(area: Rect) -> usize {
    usize::from(area.height.saturating_sub(7).max(1))
}

fn gc_command_menu_content(
    state: &DevTuiState,
    row_limit: usize,
    row_width: u16,
) -> GcCommandMenuContent {
    let glass_actions = if state.gc_model_menu_open {
        Vec::new()
    } else {
        state.gc_command_glass_actions()
    };
    let core_commands = if state.gc_model_menu_open {
        Vec::new()
    } else {
        state.gc_palette_core_commands()
    };
    let mut search = vec![
        Span::styled(
            "/ ",
            Style::default()
                .fg(colors().core)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            state.gc_command_query.clone(),
            Style::default().fg(colors().text),
        ),
        Span::styled("▏", Style::default().fg(colors().core)),
    ];
    if state.gc_command_loading {
        search.push(Span::styled(
            "  CORE loading",
            Style::default().fg(colors().core),
        ));
    }
    let mut lines = vec![Line::from(search)];
    let mut command_for_line = vec![None];
    let mut items = Vec::<GcPaletteRow>::new();
    let mut selected_description = None::<String>;
    if state.gc_model_menu_open {
        if state.gc_settings_view {
            let settings = state.gc_session_settings.as_ref();
            let provider = settings
                .and_then(|settings| settings.provider.as_deref())
                .or(state.gc_model_provider.as_deref())
                .unwrap_or("unknown");
            let model = settings
                .and_then(|settings| settings.model.as_deref())
                .or(state.gc_model_current.as_deref())
                .unwrap_or("unknown");
            let mut details = vec![
                format!("provider {provider} · model {model}"),
                "Choose a model below".into(),
            ];
            if let Some(settings) = state.gc_session_settings.as_ref() {
                if let Some(error) = settings.error.as_deref() {
                    details.push(format!("Session details unavailable: {error}"));
                } else {
                    details.push(format!(
                        "tool mode: {} · {} tokens",
                        settings.tool_mode.as_deref().unwrap_or("unknown"),
                        settings
                            .max_tokens
                            .map_or_else(|| "—".into(), |value| value.to_string()),
                    ));
                    details.push(format!(
                        "image {} · reasoning {}",
                        settings
                            .image_input
                            .map_or_else(|| "—".into(), |value| value.to_string()),
                        settings
                            .reasoning_budget
                            .map_or_else(|| "—".into(), |value| value.to_string()),
                    ));
                }
            } else {
                details.push("Loading session details…".into());
            }
            for detail in details {
                for row in glass_tui::text::wrap_words(&detail, usize::from(row_width)) {
                    lines.push(Line::from(Span::styled(
                        row,
                        Style::default().fg(colors().muted),
                    )));
                    command_for_line.push(None);
                }
            }
        }
        if state.gc_command_loading {
            selected_description = Some("Loading provider models…".into());
        } else if let Some(error) = state.gc_model_error.as_deref() {
            selected_description = Some(format!("Could not load models: {error}"));
        }
        for (index, item) in state.gc_model_items.iter().enumerate() {
            let id = item
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            let label = item
                .get("label")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(id);
            let selected = index == state.gc_command_selected;
            let current = state.gc_model_current.as_deref() == Some(id);
            if selected && !state.gc_settings_view && selected_description.is_none() {
                selected_description = Some(if current {
                    format!(
                        "{} · current model for this session",
                        state
                            .gc_model_provider
                            .as_deref()
                            .unwrap_or("provider unknown")
                    )
                } else {
                    format!(
                        "{} · use {label} for this Core session",
                        state
                            .gc_model_provider
                            .as_deref()
                            .unwrap_or("provider unknown")
                    )
                });
            }
            items.push(GcPaletteRow {
                owner: GcPaletteOwner::Core,
                label: label.into(),
                hint: id.into(),
            });
        }
    } else {
        for (index, item) in core_commands.iter().enumerate() {
            let name = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            let description = item
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if index == state.gc_command_selected {
                selected_description = Some(description.into());
            }
            items.push(GcPaletteRow {
                owner: GcPaletteOwner::Core,
                label: format!("/{name}"),
                hint: item
                    .get("argumentsHint")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .into(),
            });
        }
        for (index, action) in glass_actions.iter().enumerate() {
            let selected_index = core_commands.len() + index;
            if selected_index == state.gc_command_selected {
                selected_description = Some(action.description.into());
            }
            items.push(GcPaletteRow {
                owner: GcPaletteOwner::Glass,
                label: action.label.into(),
                hint: String::new(),
            });
        }
    }

    let total = items.len();
    if total == 0 && state.gc_command_loading {
        selected_description = Some("Core commands are loading in the background".into());
    } else if total == 0 && selected_description.is_none() {
        selected_description = Some("No matches · keep typing to search all commands".into());
    }
    // Settings are pinned above the choices. Reserve their physical rows
    // before windowing models so the selected row and controls still fit.
    let row_limit = row_limit
        .saturating_sub(lines.len().saturating_sub(1))
        .clamp(1, 8);
    let first_item = state
        .gc_command_selected
        .saturating_add(1)
        .saturating_sub(row_limit)
        .min(total.saturating_sub(row_limit));
    for (visible_index, item) in items.iter().enumerate().skip(first_item).take(row_limit) {
        let command_index = first_item + visible_index.saturating_sub(first_item);
        let selected = command_index == state.gc_command_selected;
        let bg = if selected {
            colors().selection
        } else {
            colors().background
        };
        let marker = if selected { "› " } else { "  " };
        let (owner, owner_color) = match item.owner {
            GcPaletteOwner::Core => ("CORE", colors().core),
            GcPaletteOwner::Glass => ("GLASS", colors().accent_bright),
        };
        let suffix = if item.hint.is_empty() {
            String::new()
        } else {
            format!("  {}", item.hint)
        };
        let text = compact_line(
            &format!("{}{suffix}", item.label),
            row_width.saturating_sub(9),
        );
        lines.push(Line::from(vec![
            Span::styled(marker, Style::default().fg(colors().accent_bright).bg(bg)),
            Span::styled(
                format!("{owner} "),
                Style::default()
                    .fg(owner_color)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                text,
                Style::default()
                    .fg(if selected {
                        colors().text
                    } else {
                        colors().muted
                    })
                    .bg(bg)
                    .add_modifier(if selected {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
        ]));
        command_for_line.push(Some(command_index));
    }
    if !state.gc_settings_view || selected_description.is_some() {
        let description = selected_description.unwrap_or_else(|| {
            if state.gc_command_loading {
                "Core commands are loading in the background".into()
            } else {
                String::new()
            }
        });
        lines.push(Line::from(Span::styled(
            compact_line(&description, row_width),
            Style::default().fg(colors().muted),
        )));
        command_for_line.push(None);
    }
    lines.push(Line::from(Span::styled(
        if row_width < 48 {
            "↑↓ move · Enter run · Esc close"
        } else {
            "↑↓ move · Enter run · Tab complete · Esc close"
        },
        Style::default().fg(colors().muted),
    )));
    command_for_line.push(None);
    GcCommandMenuContent {
        lines,
        command_for_line,
    }
}

#[derive(Debug, Clone, Copy)]
enum GcPaletteOwner {
    Core,
    Glass,
}

#[derive(Debug)]
struct GcPaletteRow {
    owner: GcPaletteOwner,
    label: String,
    hint: String,
}

fn gc_command_menu_geometry(
    area: Rect,
    block: &Block<'static>,
    content: &GcCommandMenuContent,
) -> GcCommandMenuGeometry {
    let width = area.width.saturating_sub(4).min(88);
    let height = u16::try_from(content.lines.len().saturating_add(2))
        .unwrap_or(u16::MAX)
        .min(area.height.saturating_sub(2).max(1));
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height: height.min(area.height),
    };
    let inner = block.inner(modal);
    let visible_lines = usize::from(inner.height);
    let scroll_offset = 0;
    GcCommandMenuGeometry {
        modal,
        inner,
        visible_command_rows: content
            .command_for_line
            .iter()
            .skip(scroll_offset)
            .take(visible_lines)
            .filter(|command| command.is_some())
            .count(),
        scroll_offset,
        command_for_line: content.command_for_line.clone(),
    }
}

pub(super) fn gc_command_menu_geometry_for_screen(state: &DevTuiState) -> GcCommandMenuGeometry {
    let area = Rect::new(
        0,
        0,
        state.terminal_width.max(1),
        state.terminal_height.max(1),
    );
    let block = gc_command_menu_block();
    let width = area.width.saturating_sub(4).min(88);
    let content = gc_command_menu_content(
        state,
        gc_command_menu_row_limit(area),
        width.saturating_sub(4),
    );
    gc_command_menu_geometry(area, &block, &content)
}

pub(super) fn gc_command_menu_hit_index(
    state: &DevTuiState,
    column: u16,
    row: u16,
) -> Option<usize> {
    let geometry = gc_command_menu_geometry_for_screen(state);
    if column < geometry.inner.x
        || column >= geometry.inner.right()
        || row < geometry.inner.y
        || row >= geometry.inner.bottom()
    {
        return None;
    }
    let line_index = geometry
        .scroll_offset
        .checked_add(usize::from(row - geometry.inner.y))?;
    geometry.command_for_line.get(line_index).copied().flatten()
}

fn render_send_attempt_retry_confirmation(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let width = area.width.saturating_sub(4).min(92);
    let height = area.height.saturating_sub(2).clamp(1, 9);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let title = state
        .send_attempt_retry_confirmation
        .as_ref()
        .map(|target| match target.status {
            crate::thread_store::SendAttemptStatus::Failed => " RETRY FAILED CORE TURN ",
            _ => " RETRY UNCERTAIN DELIVERY ",
        })
        .unwrap_or(" RETRY MESSAGE DELIVERY ");
    let block = Block::default()
        .title(title)
        .title_style(
            Style::default()
                .fg(colors().warning)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(colors().warning))
        .bg(colors().background)
        .padding(Padding::horizontal(1));
    let inner = block.inner(modal);
    let preview = state
        .send_attempt_retry_confirmation
        .as_ref()
        .map(|target| format!("Saved message: {}", target.preview))
        .unwrap_or_else(|| "Saved message unavailable".into());
    let lines = vec![
        palette_fixed_line(
            "Core may have partly processed the previous request; retry can repeat work.",
            inner.width,
            Style::default().fg(colors().text),
        ),
        palette_fixed_line(
            "This resends the stored text with the same client message ID and a new attempt ID.",
            inner.width,
            Style::default().fg(colors().text),
        ),
        palette_fixed_line(&preview, inner.width, Style::default().fg(colors().muted)),
        palette_fixed_line(
            if state.send_attempt_retry_pending {
                "Checking conversation… · Esc or n cancels"
            } else {
                "Enter or y retry · Esc or n keep it for review"
            },
            inner.width,
            Style::default().fg(colors().muted),
        ),
    ];
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), modal);
}

fn render_attention_inbox(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let notice = [
        "Cannot verify this review",
        "That attention item",
        "Select an attention item",
    ]
    .iter()
    .any(|prefix| state.status.starts_with(prefix))
    .then_some(state.status.as_str());
    let width = area.width.saturating_sub(4).min(96);
    let height = area.height.saturating_sub(4).clamp(7, 20).min(area.height);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let block = Block::default()
        .title(" ATTENTION INBOX ")
        .title_style(
            Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(colors().accent_bright))
        .bg(colors().background)
        .padding(Padding::horizontal(1));
    let inner = block.inner(modal);
    if state.attention_detail_open {
        frame.render_widget(Clear, modal);
        frame.render_widget(block, modal);
        let rows = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
        let text = if let Some(item) = state.attention_items.get(state.attention_selection) {
            let mut details = format!(
                "{}\n\nOwner · {}\nNext · {}\n\n{}",
                item.title,
                state.attention_owner(item),
                item.action,
                item.reason
            );
            if item.owner_agent_id.is_some()
                && !matches!(
                    item.key,
                    super::state::AttentionItemKey::TaskRecovery { .. }
                )
            {
                details.push_str("\n\nMessage · ");
                details.push_str(&item.detail);
            }
            details
        } else {
            "This item has been resolved or changed.".into()
        };
        let text = notice.map_or_else(|| text.clone(), |notice| format!("{notice}\n\n{text}"));
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::default().fg(colors().text))
                .wrap(Wrap { trim: true })
                .scroll((state.attention_detail_scroll, 0)),
            rows[0],
        );
        frame.render_widget(
            Paragraph::new("↑↓ scroll · Enter inspect · Esc back")
                .style(Style::default().fg(colors().muted)),
            rows[1],
        );
        return;
    }
    let matches = state.attention_matches();
    let summary = match &state.attention_query {
        Some(query) => format!(
            "Filter {}/{} · {query}▏",
            matches.len(),
            state.attention_items.len()
        ),
        None => format!("{} items · / filter", state.attention_items.len()),
    };
    let mut lines = vec![palette_fixed_line(
        summary,
        inner.width,
        Style::default().fg(colors().accent_bright),
    )];
    if let Some(notice) = notice {
        lines.push(palette_fixed_line(
            notice,
            inner.width,
            Style::default().fg(colors().warning),
        ));
    }
    if matches.is_empty() {
        let message = if state.attention_items.is_empty() {
            "Nothing needs review"
        } else {
            "No matching attention items"
        };
        lines.push(palette_fixed_line(
            message,
            inner.width,
            Style::default().fg(colors().muted),
        ));
    } else {
        let visible = usize::from(inner.height.saturating_sub(2 + u16::from(notice.is_some()))) / 2;
        let selected_row = matches
            .iter()
            .position(|index| *index == state.attention_selection);
        let start = selected_row
            .unwrap_or(0)
            .saturating_sub(visible.saturating_sub(1));
        for index in matches.into_iter().skip(start).take(visible) {
            let item = &state.attention_items[index];
            let style = if index == state.attention_selection {
                Style::default()
                    .fg(colors().background)
                    .bg(colors().accent_bright)
            } else {
                Style::default().fg(colors().text)
            };
            lines.push(palette_fixed_line(&item.title, inner.width, style));
            lines.push(palette_fixed_line(
                format!("  {}", item.detail),
                inner.width,
                Style::default().fg(colors().muted),
            ));
        }
    }
    let hint = if state.attention_query.is_some() {
        "Tab details · Enter inspect · Esc clear"
    } else {
        "Tab details · Enter inspect · n next"
    };
    lines.push(palette_fixed_line(
        hint,
        inner.width,
        Style::default().fg(colors().muted),
    ));
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), modal);
}

fn byte_index_for_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

fn source_hit_match_range(
    hit: &super::code_search::SourceMatch,
    query: &str,
    regex_enabled: bool,
) -> (usize, usize) {
    let zero_based_column = (hit.column as usize).saturating_sub(1);
    let preview_skip = (hit.column as usize).saturating_sub(17);
    let expected_char = zero_based_column.saturating_sub(preview_skip);
    let expected = byte_index_for_char(&hit.text, expected_char);
    if regex_enabled {
        if let Ok(expression) = regex::Regex::new(query) {
            return expression
                .find_iter(&hit.text)
                .min_by_key(|matched| matched.start().abs_diff(expected))
                .map(|matched| (matched.start(), matched.end()))
                .unwrap_or((expected, expected));
        }
        return (expected, expected);
    }
    if query.is_empty() {
        return (expected, expected);
    }
    let query_chars = query.chars().count();
    let direct_end = byte_index_for_char(&hit.text, expected_char + query_chars);
    if hit
        .text
        .get(expected..direct_end)
        .is_some_and(|text| text.to_lowercase() == query.to_lowercase())
    {
        return (expected, direct_end);
    }
    let lowercase = hit.text.to_lowercase();
    let query_lower = query.to_lowercase();
    lowercase
        .match_indices(&query_lower)
        .min_by_key(|(start, _)| start.abs_diff(expected))
        .map(|(start, matched)| (start, start + matched.len()))
        .unwrap_or((expected, direct_end))
}

fn clip_text_around_range(
    text: &str,
    match_start: usize,
    match_end: usize,
    width: usize,
) -> (String, usize, usize) {
    if width == 0 {
        return (String::new(), 0, 0);
    }
    if glass_tui::text::width(text) <= width {
        return (text.to_string(), match_start, match_end);
    }
    let parts = glass_tui::text::grapheme_indices(text).collect::<Vec<_>>();
    if parts.is_empty() {
        return (String::new(), 0, 0);
    }
    let mut start_part = 0usize;
    let mut end_part = parts.len();
    for (index, (byte, cluster)) in parts.iter().enumerate() {
        if *byte <= match_start {
            start_part = index;
        }
        if *byte < match_end {
            end_part = index + 1;
        }
        if *byte >= match_end && index >= end_part {
            break;
        }
        let _ = cluster;
    }
    end_part = end_part.max(start_part + 1).min(parts.len());
    let mut used = parts[start_part..end_part]
        .iter()
        .map(|(_, cluster)| glass_tui::text::grapheme_width(cluster))
        .sum::<usize>();
    if used > width {
        let byte_start = parts[start_part].0;
        let clipped = glass_tui::text::clip(&text[byte_start..], width);
        return (
            clipped,
            match_start.saturating_sub(byte_start),
            match_end.saturating_sub(byte_start),
        );
    }
    let mut left = start_part;
    let mut right = end_part;
    let mut left_budget = (width - used) / 2;
    while left > 0 && left_budget > 0 {
        let cells = glass_tui::text::grapheme_width(parts[left - 1].1);
        if used + cells > width || cells > left_budget {
            break;
        }
        left -= 1;
        used += cells;
        left_budget = left_budget.saturating_sub(cells);
    }
    while right < parts.len() {
        let cells = glass_tui::text::grapheme_width(parts[right].1);
        if used + cells > width {
            break;
        }
        used += cells;
        right += 1;
    }
    while left > 0 {
        let cells = glass_tui::text::grapheme_width(parts[left - 1].1);
        if used + cells > width {
            break;
        }
        left -= 1;
        used += cells;
    }
    let byte_start = parts[left].0;
    let byte_end = parts
        .get(right)
        .map(|(byte, _)| *byte)
        .unwrap_or(text.len());
    (
        text[byte_start..byte_end].to_string(),
        match_start.saturating_sub(byte_start),
        match_end
            .saturating_sub(byte_start)
            .min(byte_end - byte_start),
    )
}

fn source_hit_snippet_spans(
    hit: &super::code_search::SourceMatch,
    query: &str,
    regex_enabled: bool,
    width: u16,
    selected: bool,
) -> Vec<Span<'static>> {
    let (start, end) = source_hit_match_range(hit, query, regex_enabled);
    let (text, start, end) =
        clip_text_around_range(&hit.text, start, end, usize::from(width).max(1));
    let muted = Style::default().fg(colors().muted);
    let mut matched = Style::default()
        .fg(colors().accent_bright)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    if selected {
        matched = matched.bg(colors().selection);
    }
    let mut spans = vec![Span::styled("  ", muted)];
    if start > 0 {
        spans.push(Span::styled(text[..start].to_string(), muted));
    }
    if end > start {
        spans.push(Span::styled(text[start..end].to_string(), matched));
    }
    if end < text.len() {
        spans.push(Span::styled(text[end..].to_string(), muted));
    }
    spans
}

fn palette_fixed_spans(spans: Vec<Span<'static>>, width: u16, style: Style) -> Line<'static> {
    let used = Line::from(spans.clone()).width();
    let mut spans = spans;
    let padding = usize::from(width).saturating_sub(used);
    if padding > 0 {
        spans.push(Span::styled(" ".repeat(padding), style));
    }
    Line::from(spans).style(style)
}

fn clip_cells_after(text: &str, column: usize, width: usize) -> String {
    let mut output = String::new();
    let mut position = 0usize;
    let mut used = 0usize;
    for (_, cluster) in glass_tui::text::grapheme_indices(text) {
        let cells = glass_tui::text::grapheme_width(cluster);
        let next = position + cells;
        if next <= column {
            position = next;
            continue;
        }
        if position < column {
            output.push(' ');
            used += 1;
        } else if used + cells <= width {
            output.push_str(if cluster.chars().any(char::is_control) {
                " "
            } else {
                cluster
            });
            used += cells;
        }
        if used >= width {
            break;
        }
        position = next;
    }
    output
}

fn pan_diff_line(line: &str, column: usize, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut chars = line.chars();
    let Some(sign) = chars.next() else {
        return String::new();
    };
    if matches!(sign, '+' | '-') && width > 1 {
        format!(
            "{}{}",
            sign,
            clip_cells_after(chars.as_str(), column, width - 1)
        )
    } else {
        clip_cells_after(line, column, width)
    }
}

fn render_code_search(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let search = &state.code_search;
    let desktop = area.width >= 72;
    let width = area
        .width
        .saturating_sub(4)
        .min(if desktop { 110 } else { 96 });
    let height = area
        .height
        .saturating_sub(4)
        .min(if desktop { 28 } else { 20 });
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    if let Some(preview) = &search.preview {
        let title = if search.rename_preview {
            " RENAME PREVIEW "
        } else if search.quick_fix_title.is_some() && state.problems.refactors {
            " REFACTOR PREVIEW "
        } else if search.quick_fix_title.is_some() {
            " QUICK FIX PREVIEW "
        } else {
            " REPLACE PREVIEW "
        };
        let block = floating_block(title, colors().accent_bright);
        let inner = block.inner(modal);
        let mut lines = vec![Line::from("←/→ files · ↑/↓ diff · a apply · Esc back")];
        if let Some(plan) = &preview.resource {
            lines.push(Line::from(
                "Apply writes reviewed file operations and text to disk",
            ));
            lines.push(Line::from(format!(
                "Recovery: .glass/resource-recovery/{}",
                plan.receipt
            )));
        }

        if let Some(title) = &search.quick_fix_title {
            lines.push(palette_fixed_line(
                title,
                inner.width,
                Style::default().fg(colors().text),
            ));
        }
        if preview.files_skipped > 0 {
            lines.push(Line::from(format!(
                "{} unreadable files skipped",
                preview.files_skipped
            )));
        }
        if let Some(error) = &search.error {
            lines.push(palette_fixed_line(
                error,
                inner.width,
                Style::default().fg(colors().warning),
            ));
        } else if search.apply_pending.is_some() {
            lines.push(Line::from("Applying reviewed replacements…"));
        }
        if let Some(file) = preview.files.get(search.replacement_file) {
            lines.push(palette_fixed_line(
                format!(
                    "{}/{}  {}",
                    search.replacement_file + 1,
                    preview.files.len(),
                    file.path
                ),
                inner.width,
                Style::default().fg(colors().accent_bright),
            ));
            lines.push(Line::from(format!(
                "h/l horizontal · column {}",
                search.replacement_column + 1
            )));
            lines.push(Line::from(if preview.resource.is_some() {
                "Apply writes files · original text stays in the recovery receipt"
            } else {
                "Apply updates buffers · save to write to disk"
            }));
            let visible = usize::from(inner.height).saturating_sub(lines.len());
            for line in file
                .diff
                .lines()
                .skip(search.replacement_scroll)
                .take(visible)
            {
                let color = match line.as_bytes().first() {
                    Some(b'+') => colors().success,
                    Some(b'-') => colors().warning,
                    _ => colors().muted,
                };
                lines.push(palette_fixed_line(
                    pan_diff_line(line, search.replacement_column, usize::from(inner.width)),
                    inner.width,
                    Style::default().fg(color),
                ));
            }
        } else {
            lines.push(Line::from("No replacements change the matching files"));
        }
        frame.render_widget(Clear, modal);
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::default().bg(colors().background))
                .block(block),
            modal,
        );
        return;
    }
    let block = floating_block(
        " FIND SOURCE · Tab scope · Ctrl-R regex · Ctrl-T replace ",
        colors().accent_bright,
    );
    let inner = block.inner(modal);
    let mut lines = Vec::new();
    let mode = if search.regex { "Regex" } else { "Text" };
    let scope = if search.scope.is_empty() {
        "entire project"
    } else {
        &search.scope
    };
    for (focused, field) in [
        (
            !search.editing_replacement && !search.editing_scope,
            format!("{mode} · {}", search.query),
        ),
        (
            !search.editing_replacement && search.editing_scope,
            format!("Scope · {scope}"),
        ),
    ] {
        let indicator = if focused { "▏" } else { "" };
        lines.push(palette_fixed_line(
            format!("{field}{indicator}"),
            inner.width,
            Style::default().fg(if focused {
                colors().accent_bright
            } else {
                colors().muted
            }),
        ));
    }
    if search.editing_replacement {
        lines.push(palette_fixed_line(
            format!("Replace · {}▏", search.replacement),
            inner.width,
            Style::default().fg(colors().accent_bright),
        ));
    }
    let detail = if let Some(error) = &search.error {
        error.lines().next().unwrap_or("Search failed").to_string()
    } else if search.pending.is_some() {
        "Searching project files…".into()
    } else if search.preview_pending.is_some() {
        "Building replacement preview…".into()
    } else if search.editing_replacement {
        "Enter previews literal replacement".into()
    } else if let Some(results) = &search.results {
        let suffix = if results.truncated { " · limited" } else { "" };
        let skipped = if results.files_skipped > 0 {
            format!(" · {} files skipped", results.files_skipped)
        } else {
            String::new()
        };
        format!(
            "{} matching lines{suffix}{skipped} · Enter opens",
            results.matches.len()
        )
    } else {
        "Enter searches · scope accepts a file or directory".into()
    };
    lines.push(palette_fixed_line(
        detail,
        inner.width,
        Style::default().fg(colors().muted),
    ));
    if let Some(results) = &search.results {
        let available_rows = usize::from(inner.height).saturating_sub(lines.len());
        let context_rows = if desktop {
            (available_rows / 3).min(8)
        } else {
            0
        };
        let result_rows =
            available_rows.saturating_sub(context_rows + usize::from(context_rows > 0));
        let visible = (result_rows / 2).max(1);
        let start = search.selection.saturating_sub(visible.saturating_sub(1));
        for (index, hit) in results.matches.iter().enumerate().skip(start).take(visible) {
            let selected = index == search.selection;
            let (prefix, style) = if selected {
                (
                    "▸ ",
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection),
                )
            } else {
                ("  ", Style::default().fg(colors().text))
            };
            lines.push(palette_fixed_line(
                format!("{prefix}{}:{}:{}", hit.path, hit.line, hit.column),
                inner.width,
                style,
            ));
            lines.push(palette_fixed_spans(
                source_hit_snippet_spans(hit, &search.query, search.regex, inner.width, selected),
                inner.width,
                style,
            ));
        }
        if context_rows > 0
            && let Some(hit) = results.matches.get(search.selection)
        {
            lines.push(palette_fixed_line(
                format!("Context · {}:{} · Enter opens", hit.path, hit.line),
                inner.width,
                Style::default().fg(colors().accent_bright),
            ));
            let first_before = hit.line as usize + 1 - hit.context_before.len();
            let mut context_lines = hit
                .context_before
                .iter()
                .enumerate()
                .map(|(offset, text)| {
                    (
                        format!(" {:>4} ", first_before + offset),
                        text.clone(),
                        false,
                    )
                })
                .collect::<Vec<_>>();
            context_lines.push((format!("›{:>4} ", hit.line), hit.text.clone(), true));
            context_lines.extend(hit.context_after.iter().enumerate().map(|(offset, text)| {
                (
                    format!(" {:>4} ", hit.line as usize + offset + 1),
                    text.clone(),
                    false,
                )
            }));
            for (number, text, target) in context_lines.into_iter().take(context_rows) {
                lines.push(
                    Line::from(vec![
                        Span::styled(
                            number,
                            Style::default().fg(if target {
                                colors().accent_bright
                            } else {
                                colors().muted
                            }),
                        ),
                        Span::styled(
                            glass_tui::text::clip(
                                &text,
                                usize::from(inner.width).saturating_sub(7),
                            ),
                            Style::default().fg(if target {
                                colors().text
                            } else {
                                colors().muted
                            }),
                        ),
                    ])
                    .style(if target {
                        Style::default().bg(colors().selection)
                    } else {
                        Style::default()
                    }),
                );
            }
        }
    }
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        modal,
    );
}

fn render_transcript_search(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let width = area.width.saturating_sub(4).min(88);
    let height = area.height.saturating_sub(4).clamp(7, 18).min(area.height);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let project = state.project_search.open;
    let title = if project {
        " FIND PROJECT MESSAGES · Enter jump · Esc "
    } else {
        " FIND IN TRANSCRIPT · Enter jump · Esc "
    };
    let block = Block::default()
        .title(title)
        .title_style(
            Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(colors().accent))
        .bg(colors().background)
        .padding(Padding::horizontal(1));
    let inner = block.inner(modal);
    let (query, selection, len) = if project {
        let search = &state.project_search;
        (&search.query, search.selection, search.hits.len())
    } else {
        let search = &state.transcript_search;
        (&search.query, search.selection, search.hits.len())
    };
    let mut lines = vec![palette_fixed_line(
        format!("Find · {query}▏"),
        inner.width,
        Style::default().fg(colors().accent_bright),
    )];
    let detail = if query.trim().is_empty() {
        if project {
            "Type to find messages in project threads".into()
        } else {
            "Type to find text in this conversation".into()
        }
    } else if len == 0 && project && state.project_search.pending.is_some() {
        "Reading saved conversations…".into()
    } else if len == 0 && project && state.project_search.error.is_some() {
        "Saved conversations unavailable · no live matches".into()
    } else if len == 0 {
        "No matching transcript entries".into()
    } else if selection >= len {
        "↑/↓ select a result".into()
    } else if project && len == super::project_search::MAX_RESULTS {
        format!("{}/{} matches · narrow to see more", selection + 1, len)
    } else {
        format!("{}/{} matches · ↑/↓ select", selection + 1, len)
    };
    lines.push(palette_fixed_line(
        detail,
        inner.width,
        Style::default().fg(colors().muted),
    ));
    let visible = usize::from(inner.height.saturating_sub(2)) / if project { 2 } else { 1 };
    let selected = if selection < len { selection } else { 0 };
    let start = selected.saturating_sub(visible.saturating_sub(1));
    for index in start..start.saturating_add(visible).min(len) {
        let (marker, style) = if index == selection {
            (
                "▸ ",
                Style::default()
                    .fg(colors().accent_bright)
                    .bg(colors().selection),
            )
        } else {
            ("  ", Style::default().fg(colors().text))
        };
        if project {
            let row = &state.project_search.hits[index];
            lines.push(palette_fixed_line(
                format!("{marker}{}", row.title),
                inner.width,
                style,
            ));
            lines.push(palette_fixed_line(
                format!("[{}] {}", row.hit.speaker, row.hit.preview),
                inner.width,
                Style::default().fg(colors().muted),
            ));
        } else {
            let hit = &state.transcript_search.hits[index];
            lines.push(palette_fixed_line(
                format!(
                    "{marker}{} · [{}] {}",
                    hit.entry + 1,
                    hit.speaker,
                    hit.preview
                ),
                inner.width,
                style,
            ));
        }
    }
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new(lines).block(block), modal);
}

fn render_follow_up_queue(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let width = area.width.saturating_sub(4).min(100);
    let height = area.height.saturating_sub(4).clamp(7, 18);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let block = Block::default()
        .title(" THREAD FOLLOW-UP QUEUE ")
        .title_style(
            Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(colors().accent_bright))
        .bg(colors().background)
        .padding(Padding::horizontal(1));
    let inner = block.inner(modal);
    let mut lines = Vec::new();
    let stale_destination = state.status.starts_with("This item targets an older run");
    if stale_destination {
        lines.push(palette_fixed_line(
            &state.status,
            inner.width,
            Style::default().fg(colors().warning),
        ));
    }
    if state.follow_up_queue_retry_confirmation.is_some() {
        lines.push(palette_fixed_line(
            "RETRY UNRESOLVED DELIVERY?",
            inner.width,
            Style::default()
                .fg(colors().warning)
                .add_modifier(Modifier::BOLD),
        ));
        lines.push(palette_fixed_line(
            "The runtime may already have accepted this message. Retrying can send it twice.",
            inner.width,
            Style::default().fg(colors().text),
        ));
        lines.push(palette_fixed_line(
            "Enter or y retry · Esc or n keep it for review",
            inner.width,
            Style::default().fg(colors().muted),
        ));
    } else if state.follow_up_queue_is_editing() {
        lines.push(palette_fixed_line(
            "EDIT FOLLOW-UP · Enter save · Esc cancel · Ctrl-A/E move cursor",
            inner.width,
            Style::default().fg(colors().muted),
        ));
        lines.push(palette_fixed_line(
            format!(
                "{} · {}",
                match state.follow_up_queue_edit_mode {
                    Some(crate::thread_store::FollowUpQueueMode::Steer) => "STEER",
                    _ => "FOLLOW-UP",
                },
                state.follow_up_queue_edit_text,
            ),
            inner.width,
            Style::default().fg(colors().text),
        ));
    } else {
        let Some((current_run, entries)) = state.follow_up_queue_view() else {
            lines.push(palette_fixed_line(
                "Loading thread queue…",
                inner.width,
                Style::default().fg(colors().muted),
            ));
            frame.render_widget(Clear, modal);
            frame.render_widget(Paragraph::new(Text::from(lines)).block(block), modal);
            return;
        };
        lines.push(palette_fixed_line(
            format!("Active destination · {}", short_run_id(current_run)),
            inner.width,
            Style::default().fg(colors().muted),
        ));
        if entries.is_empty() {
            lines.push(palette_fixed_line(
                "No queued follow-ups · a add · s add steer to the active run",
                inner.width,
                Style::default().fg(colors().muted),
            ));
        } else {
            let visible_entries = usize::from(
                inner
                    .height
                    .saturating_sub(2 + u16::from(stale_destination)),
            )
            .max(1);
            let (start, end) = follow_up_queue_window(
                entries.len(),
                state.follow_up_queue_selection,
                visible_entries,
            );
            for (index, entry) in entries.iter().enumerate().skip(start).take(end - start) {
                let mode = match entry.mode {
                    crate::thread_store::FollowUpQueueMode::Steer => "STEER",
                    crate::thread_store::FollowUpQueueMode::FollowUp => "FOLLOW-UP",
                };
                let state_label = match entry.state {
                    crate::thread_store::FollowUpQueueState::Ready => "ready",
                    crate::thread_store::FollowUpQueueState::Dispatching => "saving / sending",
                    crate::thread_store::FollowUpQueueState::NeedsReview => "needs review",
                    crate::thread_store::FollowUpQueueState::Accepted => "accepted",
                };
                let text = entry.text.replace('\n', " ↵ ");
                let label = format!(
                    "{mode} → {} · {state_label} · {text}",
                    short_run_id(&entry.target_run_id),
                );
                lines.push(palette_fixed_line(
                    label,
                    inner.width,
                    if index == state.follow_up_queue_selection {
                        Style::default()
                            .fg(colors().background)
                            .bg(colors().accent_bright)
                    } else {
                        Style::default().fg(colors().text)
                    },
                ));
            }
        }
        lines.push(palette_fixed_line(
            "a follow-up · s steer · e edit · < > order · d remove · t retarget · Enter send · Esc close",
            inner.width,
            Style::default().fg(colors().muted),
        ));
    }
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), modal);
}

fn follow_up_queue_window(len: usize, selection: usize, visible: usize) -> (usize, usize) {
    if len == 0 {
        return (0, 0);
    }
    let visible = visible.max(1);
    let selected = selection.min(len - 1);
    let latest_start = len.saturating_sub(visible);
    let start = selected
        .saturating_sub(visible.saturating_sub(1))
        .min(latest_start);
    (start, (start + visible).min(len))
}

fn short_run_id(run_id: &str) -> &str {
    run_id
        .strip_prefix("run-")
        .unwrap_or(run_id)
        .get(..8)
        .unwrap_or(run_id)
}
fn editor_footer_height(state: &DevTuiState, area: Rect) -> u16 {
    if overlay::active_overlay(state) == Some(ActiveOverlay::Composer) {
        footer_height(state, area)
    } else {
        3
    }
}

fn split_editor_outer_rows(state: &DevTuiState, area: Rect) -> [Rect; 2] {
    Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(5),
            Constraint::Length(editor_footer_height(state, area)),
        ])
        .split(area)
        .as_ref()
        .try_into()
        .expect("two editor outer rows")
}

fn render_fullscreen_editor(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let panes = super::editor_layout::areas(&state.editor_layout, area);
    if panes[1].is_empty() {
        render_fullscreen_editor_single(
            frame,
            state,
            super::editor_layout::active_area(state, area),
            true,
        );
        return;
    }
    let outer = split_editor_outer_rows(state, area);
    let panes = super::editor_layout::areas(&state.editor_layout, outer[0]);
    super::editor_layout::render_inactive(frame, state, panes[1 - state.editor_layout.active]);
    render_fullscreen_editor_single(frame, state, panes[state.editor_layout.active], false);
    render_editor_footer(frame, state, area, outer[1]);
}
fn duplicate_parent_detail(path: &str, paths: &[String]) -> Option<String> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    let duplicates = paths
        .iter()
        .filter(|other| other.rsplit('/').next() == Some(name))
        .count()
        > 1;
    if !duplicates || parent.is_empty() {
        return None;
    }
    let components = parent.split('/').collect::<Vec<_>>();
    let mut detail = parent.to_string();
    for count in 1..=components.len() {
        let candidate = components[components.len() - count..].join("/");
        let same = paths
            .iter()
            .filter(|other| {
                let (p, n) = other.rsplit_once('/').unwrap_or(("", other));
                n == name && (p == candidate || p.ends_with(&format!("/{candidate}")))
            })
            .count();
        if same == 1 {
            detail = candidate;
            break;
        }
    }
    Some(detail)
}

fn document_tab_label(path: &str, paths: &[String], width: usize) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some(detail) = duplicate_parent_detail(path, paths) else {
        return path_suffix(name, width);
    };
    if width < 8 {
        return path_suffix(name, width);
    }
    let detail_width = Line::raw(detail.as_str()).width().min(width / 2);
    let name_width = width.saturating_sub(detail_width + 3);
    format!(
        "{} · {}",
        path_suffix(name, name_width),
        path_suffix(&detail, detail_width)
    )
}

fn editor_document_tabs(
    state: &DevTuiState,
    width: u16,
) -> (Line<'static>, Vec<(u16, u16, Option<usize>)>) {
    let documents = &state.editor_layout.documents;
    let document_paths = documents
        .iter()
        .map(|document| document.path.clone())
        .collect::<Vec<_>>();
    let active = documents
        .iter()
        .position(|d| d.path == state.focused_editor_path)
        .unwrap_or(0);
    if width < 72 {
        let text = compact_line(
            &format!(
                "Files {}/{} · +{} other files",
                active + 1,
                documents.len(),
                documents.len().saturating_sub(1)
            ),
            width,
        );
        let len = Line::raw(text.as_str()).width() as u16;
        return (
            Line::styled(text, Style::default().fg(colors().muted)),
            vec![(0, len, None)],
        );
    }
    let mut spans = vec![Span::styled(" FILES ", Style::default().fg(colors().muted))];
    let mut used = 7u16;
    let mut targets = Vec::new();
    let total_width = documents
        .iter()
        .map(|document| {
            let dirty = if document.path == state.focused_editor_path {
                state.focused_editor_dirty
            } else {
                document.dirty
            };
            Line::raw(format!(
                " {}{} ",
                document_tab_label(&document.path, &document_paths, 21),
                if dirty { " ●" } else { "" }
            ))
            .width()
        })
        .sum::<usize>();
    let first = if total_width + usize::from(used) <= usize::from(width) {
        0
    } else {
        active
    };
    let mut shown = first;
    for (index, document) in documents.iter().enumerate().skip(first) {
        let dirty = if document.path == state.focused_editor_path {
            state.focused_editor_dirty
        } else {
            document.dirty
        };
        let label = format!(
            " {}{} ",
            document_tab_label(&document.path, &document_paths, 21),
            if dirty { " ●" } else { "" }
        );
        let len = Line::raw(label.as_str()).width() as u16;
        let overflow_width = if index + 1 < documents.len() { 7 } else { 0 };
        if used + len + overflow_width > width {
            break;
        }
        let style = if index == active {
            Style::default()
                .fg(colors().text)
                .bg(colors().selection)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(colors().muted)
        };
        spans.push(Span::styled(label, style));
        targets.push((used, used + len, Some(index)));
        used += len;
        shown = index + 1;
    }
    let hidden = first + documents.len().saturating_sub(shown);
    if hidden > 0 {
        let label = format!(" +{hidden} files");
        let len = Line::raw(label.as_str()).width() as u16;
        spans.push(Span::styled(
            label,
            Style::default().fg(colors().accent_bright),
        ));
        targets.push((used, used + len, None));
    }
    (Line::from(spans), targets)
}

pub(super) fn editor_document_at(
    state: &DevTuiState,
    screen: Rect,
    x: u16,
    y: u16,
) -> Option<Option<usize>> {
    let active = super::editor_layout::active_area(state, screen);
    let area = super::code_structure::areas(state, active).0;
    if area.height < 16 || state.editor_layout.documents.len() < 2 || y != area.y + 1 {
        return None;
    }
    editor_document_tabs(state, area.width)
        .1
        .into_iter()
        .find(|(start, end, _)| x >= area.x + start && x < area.x + end)
        .map(|(_, _, index)| index)
}

fn render_editor_footer(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect, footer_area: Rect) {
    if overlay::active_overlay(state) == Some(ActiveOverlay::Composer) {
        render_status(frame, state, footer_area);
        return;
    }
    let insert = matches!(
        state.editor_engine.mode,
        EditorMode::Insert | EditorMode::Select
    );
    let (editor_help, exit_help) = if area.width < 40 {
        (
            "i edit · Ctrl-S save",
            if insert {
                "Esc normal"
            } else {
                "Esc back · Ctrl-C quit"
            },
        )
    } else if insert {
        ("Type to edit · Ctrl-S save · Alt-A ask", "Esc normal")
    } else if area.width < 70 {
        ("hjkl move · i edit · Ctrl-S save", "Esc back · Ctrl-C quit")
    } else {
        (
            "Arrows/hjkl move · i edit · Ctrl-S save · Alt-A ask",
            "Esc back · unsaved changes ask first",
        )
    };
    let exit_help = if state.editor_engine.mode == EditorMode::Normal {
        if state.code_debug_stop().is_some() {
            "Paused · Space d Debug actions"
        } else {
            "Space d Debug actions · Esc back"
        }
    } else {
        exit_help
    };
    if overlay::active_overlay(state) == Some(ActiveOverlay::Composer) {
        render_status(frame, state, footer_area);
    } else {
        let mut footer = vec![
            Line::from(Span::styled(
                compact_line(&state.status, area.width.saturating_sub(2)),
                status_style(state),
            )),
            Line::from(Span::styled(
                editor_help,
                Style::default().fg(colors().muted),
            )),
            Line::from(Span::styled(
                exit_help,
                Style::default()
                    .fg(colors().accent_bright)
                    .add_modifier(Modifier::BOLD),
            )),
        ];
        if footer_area.height < 4 {
            let redundant = state.status.starts_with("NORMAL ·")
                || state.status.starts_with("INSERT ·")
                || state.status.starts_with("Language service ·")
                || state.status.starts_with("Command palette closed");
            footer.remove(if redundant { 0 } else { 1 });
        }
        frame.render_widget(
            Paragraph::new(footer)
                .style(Style::default().bg(colors().background))
                .block(
                    Block::default()
                        .borders(Borders::TOP)
                        .border_style(Style::default().fg(colors().border))
                        .padding(Padding::horizontal(1)),
                )
                .wrap(Wrap { trim: true }),
            footer_area,
        );
    }
}

fn render_fullscreen_editor_single(
    frame: &mut Frame<'_>,
    state: &DevTuiState,
    area: Rect,
    inline_footer: bool,
) {
    let (area, outline) = super::code_structure::areas(state, area);
    if !outline.is_empty() {
        super::code_structure::render(frame, state, outline);
    }
    let rows = fullscreen_editor_rows_single(state, area, inline_footer);
    let content = state.focused_editor_content.as_str();
    let line_count = content.split('\n').count().max(1);
    let dirty = if state.focused_editor_dirty {
        ("● UNSAVED", colors().warning)
    } else {
        ("○ saved", colors().muted)
    };
    let brand = if state.editor_layout.split {
        if state.editor_layout.active == 0 {
            " EDIT 1 "
        } else {
            " EDIT 2 "
        }
    } else {
        " EDITOR "
    };
    let mode = state.editor_engine.mode.label();
    let reserved = Span::raw(brand).width() + Span::raw(dirty.0).width() + mode.len() + 4;
    let path = path_suffix(
        &state.focused_editor_path,
        usize::from(area.width).saturating_sub(reserved),
    );
    let external = state
        .focused_editor_buffer
        .as_ref()
        .and_then(|b| b.external_change.as_ref())
        .is_some();
    let location = format!(
        "Ln {} · Col {} · {}",
        state.focused_editor_line,
        state.focused_editor_column,
        file_view::classify(&state.focused_editor_path).label(),
    );
    let health = state
        .language_route
        .health_label(&state.focused_editor_path);
    let mut details = if area.width < 72 {
        format!(
            "{location}{}",
            health.map_or(String::new(), |label| format!(" · {label}"))
        )
    } else {
        format!(
            "{}{location}",
            health.map_or(String::new(), |label| format!("{label} · "))
        )
    };
    if external {
        details.insert_str(0, "EXTERNAL CHANGE · ");
    }
    details.push_str(&format!(" · {line_count} lines"));
    if !state.editor_engine.hunks.is_empty() {
        details.push_str(&format!(" · {} hunks", state.editor_engine.hunks.len()));
    }
    let mut header = vec![
        Line::from(vec![
            Span::styled(
                brand,
                Style::default()
                    .fg(colors().muted)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {path} "),
                Style::default()
                    .fg(colors().text)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(dirty.0, Style::default().fg(dirty.1)),
            Span::styled(
                format!(" {} ", state.editor_engine.mode.label()),
                Style::default()
                    .fg(colors().accent_bright)
                    .bg(colors().selection),
            ),
        ]),
        Line::from(Span::styled(
            compact_line(&details, area.width.saturating_sub(2)),
            Style::default().fg(colors().muted),
        )),
    ];
    if state.editor_layout.documents.len() > 1 && area.height >= 16 {
        let (tabs, _) = editor_document_tabs(state, area.width);
        header.insert(1, tabs);
    }
    frame.render_widget(
        Paragraph::new(header).style(Style::default().bg(colors().background)),
        rows[0],
    );

    let editor_block = surface_block(" SOURCE ", colors().accent_bright)
        .title_style(Style::default().fg(colors().accent_bright));
    let editor_inner = editor_block.inner(rows[1]);
    let marks = editor_mark_glyphs(state);
    let notes = state.editor_source_notes();
    let decorations = file_view::EditorDecorations {
        marks: &marks,
        inlays: &notes,
        semantic: state.semantic_colors(),
        extra_selections: &state.editor_engine.extra_selections,
    };
    let wrapped_cursor = if state.editor_soft_wrap {
        let mut wrapped = file_view::render_editable_source_wrapped(
            &state.focused_editor_path,
            content,
            state.focused_editor_line,
            state.focused_editor_column,
            state.focused_editor_selection.as_ref(),
            editor_inner.width.max(1),
            &decorations,
        );
        if let Some(ghost) = state.visible_ghost_text() {
            file_view::insert_ghost_at_cursor(
                &mut wrapped,
                ghost,
                Style::default()
                    .fg(colors().muted)
                    .add_modifier(Modifier::ITALIC),
            );
        }
        super::coverage::highlight(state, &mut wrapped.text);
        super::code_structure::fold_wrapped(&mut wrapped, &state.collapsed_folds());
        let cursor = wrapped.cursor;
        frame.render_widget(
            Paragraph::new(wrapped.text)
                .style(Style::default().fg(colors().text).bg(colors().inset))
                .scroll((state.editor_scroll_line.min(u16::MAX as usize) as u16, 0))
                .block(editor_block),
            rows[1],
        );
        cursor
    } else {
        let mut text = file_view::render_editable_source(
            &state.focused_editor_path,
            content,
            state.focused_editor_line,
            state.focused_editor_column,
            state.focused_editor_selection.as_ref(),
            &decorations,
        );
        if let Some(ghost) = state.visible_ghost_text() {
            let index = state.focused_editor_line.saturating_sub(1) as usize;
            let source_length = content
                .split('\n')
                .nth(index)
                .unwrap_or_default()
                .chars()
                .count();
            file_view::insert_ghost_at_source_cursor(
                &mut text,
                index,
                state.focused_editor_column.saturating_sub(1) as usize,
                source_length,
                ghost,
                Style::default()
                    .fg(colors().muted)
                    .add_modifier(Modifier::ITALIC),
            );
        }
        super::coverage::highlight(state, &mut text);
        super::code_structure::project(&mut text, &state.collapsed_folds());
        file_view::expand_source_tabs(&mut text);
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::default().fg(colors().text).bg(colors().inset))
                .scroll((
                    state.editor_scroll_line.min(u16::MAX as usize) as u16,
                    state.editor_scroll_column.min(u16::MAX as usize) as u16,
                ))
                .block(editor_block),
            rows[1],
        );
        None
    };

    if inline_footer {
        render_editor_footer(frame, state, area, rows[2]);
    }

    if let Some(prompt) = state.editor_exit_prompt {
        render_editor_exit_prompt(frame, area, prompt);
        return;
    }
    if !state.focused_editor_path.is_empty() && editor_inner.width > 0 && editor_inner.height > 0 {
        let (x, y) = if let Some(cursor) = wrapped_cursor {
            let row = cursor.row.saturating_sub(state.editor_scroll_line);
            (
                editor_inner
                    .x
                    .saturating_add(cursor.column.min(u16::MAX as usize) as u16),
                editor_inner.y.saturating_add(
                    row.min(usize::from(editor_inner.height.saturating_sub(1))) as u16,
                ),
            )
        } else {
            let gutter_width = line_count.to_string().len().max(3);
            let line = state.focused_editor_line.saturating_sub(1) as usize;
            let row = super::code_structure::visual_line(line, &state.collapsed_folds())
                .saturating_sub(state.editor_scroll_line);
            let column = state.focused_editor_column.saturating_sub(1) as usize;
            (
                editor_inner.x.saturating_add(
                    (gutter_width + 4)
                        .saturating_add(column)
                        .saturating_sub(state.editor_scroll_column)
                        .min(u16::MAX as usize) as u16,
                ),
                editor_inner.y.saturating_add(
                    row.min(usize::from(editor_inner.height.saturating_sub(1))) as u16,
                ),
            )
        };
        if x < editor_inner.x.saturating_add(editor_inner.width)
            && y < editor_inner.y.saturating_add(editor_inner.height)
        {
            frame.set_cursor_position((x, y));
        }
    }
    if let Some(overlay) = &state.editor_engine.overlay {
        let modal = Rect {
            x: area.x + 2,
            y: area.y + area.height.saturating_sub(10).max(3),
            width: area.width.saturating_sub(4).min(80),
            height: 8,
        };
        frame.render_widget(Clear, modal);
        frame.render_widget(
            Paragraph::new(compact_multiline(overlay, modal.width.saturating_sub(2)))
                .wrap(Wrap { trim: false })
                .block(surface_block(" NOTE ", colors().accent)),
            modal,
        );
    }
}

pub(super) fn fullscreen_editor_rows(state: &DevTuiState, area: Rect) -> [Rect; 3] {
    if !super::editor_layout::areas(&state.editor_layout, area)[1].is_empty() {
        let outer = split_editor_outer_rows(state, area);
        let panes = super::editor_layout::areas(&state.editor_layout, outer[0]);
        let active = super::code_structure::areas(state, panes[state.editor_layout.active]).0;
        let mut rows = fullscreen_editor_rows_single(state, active, false);
        rows[2] = outer[1];
        return rows;
    }
    fullscreen_editor_rows_single(
        state,
        super::code_structure::areas(state, super::editor_layout::active_area(state, area)).0,
        true,
    )
}
fn fullscreen_editor_rows_single(
    state: &DevTuiState,
    area: Rect,
    inline_footer: bool,
) -> [Rect; 3] {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(if area.height < 16 {
                1
            } else if state.editor_layout.documents.len() > 1 {
                3
            } else {
                2
            }),
            Constraint::Min(4),
            Constraint::Length(if inline_footer {
                editor_footer_height(state, area)
            } else {
                0
            }),
        ])
        .split(area);
    [rows[0], rows[1], rows[2]]
}

pub(super) fn pointer_footer_area(state: &DevTuiState, area: Rect) -> Rect {
    if state.code_edit_mode && overlay::active_overlay(state) == Some(ActiveOverlay::Composer) {
        fullscreen_editor_rows(state, area)[2]
    } else {
        screen_geometry(state, area).footer
    }
}

fn render_editor_exit_prompt(
    frame: &mut Frame<'_>,
    area: Rect,
    prompt: super::state::EditorExitPrompt,
) {
    let unsaved = matches!(prompt, super::state::EditorExitPrompt::Unsaved);
    let width = area.width.saturating_sub(4).min(78);
    let height = area
        .height
        .saturating_sub(4)
        .min(if unsaved { 10 } else { 7 });
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let content = if unsaved {
        "UNSAVED CHANGES\n\nS  save and leave editor\nD  discard and leave editor\nQ  discard changes and quit Glass\nEsc stay in editor"
    } else {
        "LEAVE THIS FILE?\n\nEnter / Q  leave the editor\nEsc          stay in the editor"
    };
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(panel_text(content))
            .style(Style::default().fg(colors().text).bg(colors().background))
            .block(
                Block::default()
                    .title(if unsaved {
                        " EXIT · unsaved changes "
                    } else {
                        " EXIT EDITOR · confirm "
                    })
                    .title_style(
                        Style::default()
                            .fg(if unsaved {
                                colors().warning
                            } else {
                                colors().accent_bright
                            })
                            .add_modifier(Modifier::BOLD),
                    )
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(if unsaved {
                        colors().warning
                    } else {
                        colors().accent
                    }))
                    .bg(colors().background)
                    .padding(Padding::horizontal(1)),
            )
            .wrap(Wrap { trim: false }),
        modal,
    );
}
fn render_quit_confirmation(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let width = area.width.saturating_sub(4).min(64);
    let height = area.height.saturating_sub(4).min(7);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(panel_text(if state.quit_check_pending {
            "CHECKING EDITOR BUFFERS\n\nWaiting for workspace · Esc stay"
        } else if state.editor_exit_prompt == Some(EditorExitPrompt::Unsaved) {
            "UNSAVED EDITOR CHANGES\n\nEnter discard and quit · Esc keep editing"
        } else {
            "QUIT?\n\nEnter quit · Esc stay"
        }))
        .style(Style::default().fg(colors().text).bg(colors().background))
        .block(
            Block::default()
                .title(" EXIT · confirm ")
                .title_style(
                    Style::default()
                        .fg(colors().warning)
                        .add_modifier(Modifier::BOLD),
                )
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(colors().warning))
                .bg(colors().background)
                .padding(Padding::horizontal(1)),
        )
        .wrap(Wrap { trim: false }),
        modal,
    );
}

fn render_file_picker(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let matches = state.file_picker_matches();
    let width = area.width.saturating_sub(4).min(104);
    let selected_path = state
        .file_picker_matches()
        .get(state.file_picker_selection)
        .and_then(|index| state.files.get(*index))
        .cloned();
    let detail_rows = if state.file_picker_details {
        selected_path.as_deref().map_or(1, |path| {
            glass_tui::text::wrap(path, usize::from(width.saturating_sub(5)).max(1))
                .len()
                .max(1)
                + 1
        })
    } else {
        1
    };
    let height = (matches.len() + 3 + detail_rows)
        .max(5)
        .min(usize::from(area.height.saturating_sub(4).max(1))) as u16;
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + 1,
        width,
        height,
    };
    let block = Block::default()
        .title(if state.file_picker_buffers {
            " OPEN FILES · Enter · Esc "
        } else if area.width < 72 {
            " OPEN FILE · Enter · ^Y path · Esc "
        } else {
            " OPEN FILE · type to filter · Enter open · Ctrl-Y full path · Esc close "
        })
        .title_style(
            Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(colors().accent))
        .bg(colors().background)
        .padding(Padding::horizontal(1));
    let inner = block.inner(modal);

    let mut query = input_spans(
        "Find ",
        Style::default().fg(colors().muted),
        &state.file_picker_query,
        state.file_picker_cursor,
        inner.width.saturating_sub(6),
    );
    if inner.width >= 54 {
        let total = if state.file_picker_buffers {
            state.editor_layout.documents.len()
        } else {
            state.files.len()
        };
        query.push(Span::styled(
            format!("  {}/{}", matches.len(), total),
            Style::default().fg(colors().muted),
        ));
    }
    let mut lines = vec![Line::from(query)];
    if matches.is_empty() {
        lines.push(palette_fixed_line(
            "No matching files",
            inner.width,
            Style::default().fg(colors().muted),
        ));
    } else {
        let visible = inner
            .height
            .saturating_sub((detail_rows + 1).min(u16::MAX as usize) as u16)
            as usize;
        let start = state
            .file_picker_selection
            .saturating_sub(visible.saturating_sub(1));
        for (offset, index) in matches.into_iter().enumerate().skip(start).take(visible) {
            let selected = offset == state.file_picker_selection;
            let path = state.files.get(index).map(String::as_str).unwrap_or("");
            let marker = if selected { "▸ " } else { "  " };
            let style = if selected {
                Style::default()
                    .fg(colors().accent_bright)
                    .bg(colors().selection)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(colors().text).bg(colors().background)
            };
            let mut spans = vec![Span::styled(marker, style)];
            spans.extend(file_search_spans(
                path,
                inner.width.saturating_sub(2),
                selected,
                &state.files,
                &state.file_picker_query,
            ));
            lines.push(Line::from(spans).style(style));
        }
    }
    if let Some(path) = selected_path.as_deref() {
        if state.file_picker_details {
            lines.push(palette_fixed_line(
                "Full path · Ctrl-Y compact",
                inner.width,
                Style::default().fg(colors().accent_bright),
            ));
            for row in
                glass_tui::text::wrap(path, usize::from(inner.width.saturating_sub(1)).max(1))
            {
                lines.push(palette_fixed_line(
                    row,
                    inner.width,
                    Style::default().fg(colors().muted),
                ));
            }
        } else {
            lines.push(palette_fixed_line(
                format!(
                    "{} · Ctrl-Y full path",
                    path_suffix(path, usize::from(inner.width).saturating_sub(18))
                ),
                inner.width,
                Style::default().fg(colors().muted),
            ));
        }
    }
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().fg(colors().text).bg(colors().background))
            .block(block),
        modal,
    );
}

fn render_conversation_picker(
    frame: &mut Frame<'_>,
    state: &DevTuiState,
    area: Rect,
    picker: ConversationPicker,
) {
    let (title, max_width, height, total, selected, empty) = match picker {
        ConversationPicker::ProjectThreads => (
            "PROJECT THREADS",
            84,
            area.height.saturating_sub(4).clamp(7, 20),
            state.thread_picker_items.len(),
            state.thread_picker_selection,
            if state.snapshot_ready {
                "No project conversations yet"
            } else {
                "Loading project conversations…"
            },
        ),
        ConversationPicker::SavedSessions => (
            "CONVERSATIONS",
            104,
            area.height.saturating_sub(6).max(5),
            state.session_picker_items.len(),
            state.session_picker_selection,
            "No persisted conversations",
        ),
    };
    let width = area.width.saturating_sub(4).min(max_width);
    let height = height.min((total + 5).max(6) as u16).min(area.height);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let block = Block::default()
        .title(format!(" {title} · Enter open · Esc "))
        .title_style(
            Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(colors().accent))
        .bg(colors().background)
        .padding(Padding::horizontal(1));
    let inner = block.inner(modal);
    let matches = state.conversation_picker_matches(picker);
    let heading = match state.conversation_picker_query(picker) {
        Some(query) => format!("Filter {}/{} · {query}▏", matches.len(), total),
        None => format!("{total} conversations · / filter"),
    };
    let mut lines = vec![palette_fixed_line(
        heading,
        inner.width,
        Style::default()
            .fg(colors().accent_bright)
            .add_modifier(Modifier::BOLD),
    )];
    let footer = if !matches.is_empty() && !matches.contains(&selected) {
        Some("↑/↓ select a conversation")
    } else if matches!(picker, ConversationPicker::SavedSessions) {
        Some(state.status.as_str())
    } else {
        None
    }
    .filter(|_| inner.height >= 3);
    if matches.is_empty() {
        lines.push(palette_fixed_line(
            if total == 0 {
                empty
            } else {
                "No matching conversations"
            },
            inner.width,
            Style::default().fg(colors().muted),
        ));
    } else {
        let visible = usize::from(inner.height.saturating_sub(1 + u16::from(footer.is_some())));
        let selected_row = matches
            .iter()
            .position(|index| *index == selected)
            .unwrap_or(0);
        let start = selected_row.saturating_sub(visible.saturating_sub(1));
        for index in matches.into_iter().skip(start).take(visible) {
            let (label, detail) = match picker {
                ConversationPicker::ProjectThreads => {
                    let item = &state.thread_picker_items[index];
                    (item.title.clone(), item.status.clone())
                }
                ConversationPicker::SavedSessions => {
                    let item = &state.session_picker_items[index];
                    (
                        item.label.clone(),
                        format!("{} · {} · {}", item.recency, item.preview, item.origin),
                    )
                }
            };
            let (marker, style) = if index == selected {
                (
                    "▸ ",
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                (
                    "  ",
                    Style::default().fg(colors().text).bg(colors().background),
                )
            };
            lines.push(palette_fixed_line(
                format!("{marker}{label} · {detail}"),
                inner.width,
                style,
            ));
        }
    }
    if let Some(footer) = footer {
        lines.push(palette_fixed_line(
            footer,
            inner.width,
            Style::default().fg(colors().muted),
        ));
    }
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().fg(colors().text).bg(colors().background))
            .block(block),
        modal,
    );
}

fn render_command_palette(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let width = area.width.saturating_sub(4).min(88);
    let row_limit = usize::from((area.height.saturating_sub(7) / 2).clamp(1, 8));
    let navigation = navigation_value(state);
    let indices = if navigation.is_some() {
        Vec::new()
    } else {
        state.palette_action_indices()
    };
    let first = state
        .palette_selection
        .saturating_add(1)
        .saturating_sub(row_limit)
        .min(indices.len().saturating_sub(row_limit));
    let visible = indices
        .iter()
        .skip(first)
        .take(row_limit)
        .copied()
        .collect::<Vec<_>>();
    let selected = if navigation.is_some() {
        "Enter navigate · Esc close"
    } else {
        state
            .palette_error
            .as_deref()
            .or_else(|| {
                state
                    .selected_palette_action()
                    .map(|action| action.description)
            })
            .unwrap_or(if indices.is_empty() {
                "No matches · keep typing to search every Glass action"
            } else {
                ""
            })
    };
    let mut lines = vec![Line::from(vec![
        Span::styled(
            if navigation.is_some() { "URL" } else { "GLASS" },
            Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ", Style::default().fg(colors().muted)),
        Span::styled(
            navigation
                .unwrap_or(state.command_input.as_str())
                .to_string(),
            Style::default().fg(colors().text),
        ),
        Span::styled("▏", Style::default().fg(colors().accent_bright)),
    ])];
    let mut previous_group = "";
    for (offset, action_index) in visible.iter().enumerate() {
        let action = &state.surface_actions()[*action_index];
        let group = command::action_group(action);
        if group != previous_group {
            let context = if previous_group.is_empty() && !state.focused_editor_path.is_empty() {
                format!(
                    " · {}",
                    state
                        .focused_editor_path
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                )
            } else {
                String::new()
            };
            lines.push(palette_fixed_line(
                format!("{group}{context}"),
                width.saturating_sub(6),
                Style::default().fg(colors().muted),
            ));
            previous_group = group;
        }
        let selected_row = first + offset == state.palette_selection;
        let background = if selected_row {
            colors().selection
        } else {
            colors().background
        };
        let marker = if selected_row { "› " } else { "  " };
        let key = if matches!(action.key, "" | "/" | ":") {
            ""
        } else {
            action.key
        };
        let label_width = width.saturating_sub(8 + key.len() as u16);
        let row = compact_line(action.label, label_width);
        let padding = usize::from(label_width).saturating_sub(Line::raw(row.as_str()).width());
        lines.push(
            Line::from(vec![
                Span::styled(marker, Style::default().fg(colors().accent_bright)),
                Span::styled(
                    format!("{row}{}", " ".repeat(padding)),
                    Style::default()
                        .fg(if selected_row {
                            colors().text
                        } else {
                            colors().muted
                        })
                        .add_modifier(if selected_row {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(key.to_owned(), Style::default().fg(colors().muted)),
            ])
            .style(Style::default().bg(background)),
        );
    }
    if navigation.is_none() && visible.is_empty() {
        lines.push(Line::from(Span::styled(
            "No matching actions",
            Style::default().fg(colors().muted),
        )));
    }
    lines.push(Line::from(Span::styled(
        compact_line(selected, width.saturating_sub(6)),
        Style::default().fg(colors().muted),
    )));
    lines.push(Line::from(Span::styled(
        "↑↓ move · Enter run · Esc close",
        Style::default().fg(colors().muted),
    )));
    let height = u16::try_from(lines.len().saturating_add(2))
        .unwrap_or(u16::MAX)
        .min(area.height.saturating_sub(2).max(1));
    let modal = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(colors().accent))
        .bg(colors().background)
        .padding(Padding::horizontal(1));
    frame.render_widget(Clear, modal);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), modal);
}

#[cfg(test)]
fn command_palette_content(state: &DevTuiState) -> String {
    let indices = state.palette_action_indices();
    let mut lines = vec![format!("GLASS  {}", state.command_input)];
    if let Some(address) = navigation_value(state) {
        lines.push(format!("URL  {address}"));
        lines.push("Enter navigate · Esc close".into());
    } else {
        for (visible_index, action_index) in indices.into_iter().enumerate() {
            let action = &state.surface_actions()[action_index];
            let marker = if visible_index == state.palette_selection {
                "›"
            } else {
                " "
            };
            lines.push(format!("{marker} GLASS  {} · {}", action.label, action.key));
        }
        lines.push(
            state
                .selected_palette_action()
                .map_or_else(|| "No matches".into(), |action| action.description.into()),
        );
        lines.push("↑↓ move · Enter run · Esc close".into());
    }
    lines.join("\n")
}
const BROWSER_NAVIGATE_PREFIX: &str = "browser navigate ";

fn navigation_value(state: &DevTuiState) -> Option<&str> {
    state.command_input.strip_prefix(BROWSER_NAVIGATE_PREFIX)
}

fn navigation_cursor(state: &DevTuiState, address: &str) -> usize {
    state
        .command_cursor
        .saturating_sub(BROWSER_NAVIGATE_PREFIX.len())
        .min(address.len())
}
fn palette_fixed_line(content: impl Into<String>, width: u16, style: Style) -> Line<'static> {
    let content = content.into();
    let mut padded_content = String::with_capacity(content.len() + 1);
    padded_content.push(' ');
    padded_content.push_str(&content);
    Line::from(Span::styled(
        palette_row_text(&padded_content, width),
        style,
    ))
}

fn palette_row_text(content: &str, width: u16) -> String {
    let mut row = compact_line(content, width);
    let padding = usize::from(width).saturating_sub(glass_tui::text::width(&row));
    if padding > 0 {
        row.push_str(&" ".repeat(padding));
    }
    row
}

fn help_content(surface: DevSurface) -> String {
    super::bindings::curriculum_help(surface)
}

fn render_help(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let content = help_content(state.surface);
    frame.render_widget(
        Paragraph::new(panel_text(&content))
            .style(Style::default().fg(colors().text))
            .scroll((state.help_scroll, 0))
            .block(
                Block::default()
                    .title(" HELP · ↑↓ scroll · ?/Esc ")
                    .title_style(
                        Style::default()
                            .fg(colors().accent_bright)
                            .add_modifier(Modifier::BOLD),
                    )
                    .borders(Borders::ALL)
                    .border_type(BorderType::Plain)
                    .border_style(Style::default().fg(colors().border))
                    .bg(colors().background)
                    .padding(Padding::horizontal(1)),
            )
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn render_native_gc_ui_panel(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let Some(panel) = state.native_gc_ui_panel.as_ref() else {
        return;
    };
    let title = format!(" CORE · /{} ", panel.command);
    let query = if panel.searching {
        format!("Search /{}▏ · Enter done · Esc close", panel.query)
    } else {
        format!(
            "/ search · j/k or ↑/↓ scroll · Esc close{}",
            if panel.pending { " · loading" } else { "" }
        )
    };
    let lines = panel
        .visible_lines()
        .into_iter()
        .map(|line| {
            line.chars()
                .filter(|character| !character.is_control() || *character == '\t')
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    let available_width = area.width.saturating_sub(2).max(1);
    let content_width = lines
        .iter()
        .map(|line| u16::try_from(line.chars().count()).unwrap_or(u16::MAX))
        .chain([
            u16::try_from(glass_tui::text::width(&title)).unwrap_or(u16::MAX),
            u16::try_from(glass_tui::text::width(&query)).unwrap_or(u16::MAX),
        ])
        .max()
        .unwrap_or(0)
        .saturating_add(4);
    let modal_width = content_width.clamp(36, 100).min(available_width);
    let inner_width = modal_width.saturating_sub(4).max(1);
    let content_rows = lines
        .iter()
        .map(|line| {
            line.chars()
                .count()
                .div_ceil(usize::from(inner_width))
                .max(1)
        })
        .sum::<usize>()
        .max(1);
    let available_height = area.height.saturating_sub(2).max(1);
    let modal_height = u16::try_from(content_rows.saturating_add(3))
        .unwrap_or(u16::MAX)
        .min(available_height);
    let modal = Rect {
        x: area.x + area.width.saturating_sub(modal_width) / 2,
        y: area.y + area.height.saturating_sub(modal_height) / 2,
        width: modal_width,
        height: modal_height,
    };
    frame.render_widget(Clear, modal);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(modal);
    let block = Block::default()
        .title(title)
        .title_style(
            Style::default()
                .fg(colors().core)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(colors().core))
        .bg(colors().background)
        .padding(Padding::horizontal(1));
    frame.render_widget(
        Paragraph::new(query)
            .style(Style::default().fg(colors().muted))
            .block(
                Block::default()
                    .bg(colors().background)
                    .padding(Padding::horizontal(1)),
            ),
        rows[0],
    );
    frame.render_widget(
        Paragraph::new(Text::from(
            lines.into_iter().map(Line::from).collect::<Vec<_>>(),
        ))
        .style(Style::default().fg(colors().text))
        .scroll((panel.scroll, 0))
        .block(block)
        .wrap(Wrap { trim: false }),
        rows[1],
    );
}

fn render_subagents_viewer(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let Some(viewer) = state.subagents_viewer.as_ref() else {
        return;
    };
    frame.render_widget(Clear, area);
    let watching = viewer.watching_child;
    let title = if watching {
        viewer
            .children
            .get(viewer.selected_child)
            .and_then(|child| child["taskId"].as_str())
            .map(|task_id| format!(" SUBAGENTS · {task_id} · READ ONLY "))
            .unwrap_or_else(|| " SUBAGENT · READ ONLY ".into())
    } else {
        " SUBAGENTS · READ ONLY ".into()
    };
    if let Some(inspector) = viewer.output_inspector.as_ref() {
        let header = format!(
            "{} [{}] · {} · {}/{} bytes{}",
            inspector.tool_name,
            inspector.call_id,
            inspector.field,
            inspector.text.len(),
            inspector.field_bytes,
            if viewer.output_request_id.is_some() {
                " · loading"
            } else {
                ""
            }
        );
        let footer = if inspector.next_offset.is_some() {
            "↑/↓ scroll · n load next chunk · Esc transcript · m Main"
        } else {
            "↑/↓ scroll · Esc transcript · m Main"
        };
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
        frame.render_widget(
            Paragraph::new(format!(
                "Watching {} · read only",
                viewer.parent_agent.as_str()
            ))
            .style(Style::default().fg(colors().muted).bg(colors().background))
            .alignment(ratatui::layout::Alignment::Center),
            rows[0],
        );
        let output = if inspector.text.is_empty() && viewer.output_request_id.is_some() {
            "Loading tool output…".into()
        } else {
            subagent_control_text(&inspector.text)
        };
        frame.render_widget(
            Paragraph::new(output)
                .style(Style::default().fg(colors().text).bg(colors().background))
                .scroll((u16::try_from(inspector.scroll).unwrap_or(u16::MAX), 0))
                .block(
                    Block::default()
                        .title(format!(" {header} "))
                        .title_style(
                            Style::default()
                                .fg(colors().core)
                                .add_modifier(Modifier::BOLD),
                        )
                        .borders(Borders::ALL)
                        .border_type(BorderType::Plain)
                        .border_style(Style::default().fg(colors().core))
                        .bg(colors().background)
                        .padding(Padding::horizontal(1)),
                )
                .wrap(Wrap { trim: false }),
            rows[1],
        );
        if let Some(error) = viewer.error.as_deref() {
            frame.render_widget(
                Paragraph::new(error).style(Style::default().fg(colors().error)),
                rows[2],
            );
        } else {
            frame.render_widget(
                Paragraph::new(footer)
                    .style(Style::default().fg(colors().muted).bg(colors().background))
                    .alignment(ratatui::layout::Alignment::Center),
                rows[2],
            );
        }
        return;
    }
    let instructions = if watching {
        format!(
            "↑/↓ scroll · Tab select · Enter inspect · n next page{} · Esc back · m Main",
            if viewer.entries_has_more {
                " · more available"
            } else {
                ""
            }
        )
    } else {
        "↑/↓ select · Enter watch · Esc close · m Main".into()
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);
    frame.render_widget(
        Paragraph::new(format!(
            "Watching {} · main draft is preserved",
            viewer.parent_agent.as_str()
        ))
        .style(Style::default().fg(colors().muted).bg(colors().background))
        .alignment(ratatui::layout::Alignment::Center),
        chunks[0],
    );
    let mut lines = Vec::<Line<'static>>::new();
    if watching {
        if let Some(child) = viewer.children.get(viewer.selected_child) {
            let label = child["state"].as_str().unwrap_or("unknown");
            let scope = format!(
                "Task {} · call {} · child {} · {}",
                child["taskId"].as_str().unwrap_or("unknown"),
                child["parentCallId"].as_str().unwrap_or("unknown"),
                child["childSessionId"].as_str().unwrap_or("unknown"),
                label
            );
            lines.push(Line::from(Span::styled(
                scope,
                Style::default().fg(colors().core),
            )));
            let handoff = super::projection::ChildHandoff::from_row(child);
            for (label, detail) in handoff.lines() {
                let color = if label == "Blocker" {
                    colors().error
                } else {
                    colors().text
                };
                lines.push(Line::from(Span::styled(
                    format!("{label} · {}", subagent_display_text(detail)),
                    Style::default().fg(color),
                )));
            }
        }
        for (entry_index, entry) in viewer.child_entries.iter().enumerate() {
            let Some(record) = entry.get("record").and_then(serde_json::Value::as_object) else {
                continue;
            };
            let kind = record
                .get("k")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("entry");
            let label = match kind {
                "user" => "YOU",
                "assistant" => "AGENT",
                "call" => "TOOL CALL",
                "bash" => "TERMINAL",
                "tool" => "TOOL RESULT",
                "reasoning" | "custom" => continue,
                _ => "SYSTEM",
            };
            let detail = match kind {
                "user" | "assistant" => record
                    .get("t")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                "call" => format!(
                    "{} [{}] {}",
                    record
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("tool"),
                    record
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("call id unavailable"),
                    record
                        .get("args")
                        .map(serde_json::Value::to_string)
                        .unwrap_or_default()
                ),
                "tool" => format!(
                    "{} [{}] {}",
                    record
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("tool"),
                    record
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("call id unavailable"),
                    record
                        .get("t")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                ),
                "bash" => format!(
                    "{} [{}] · exit {}\n{}\n{}",
                    record
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("bash"),
                    record
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("call id unavailable"),
                    record
                        .get("code")
                        .and_then(serde_json::Value::as_i64)
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "running".into()),
                    record
                        .get("cmd")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default(),
                    record
                        .get("out")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                ),
                _ => record
                    .get("t")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            };
            let selected = entry_index == viewer.selected_entry;
            let output_field = if kind == "bash" { "out" } else { "t" };
            let output_is_truncated = entry
                .get("truncatedFields")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|fields| {
                    fields.iter().any(|field| {
                        field.get("field").and_then(serde_json::Value::as_str) == Some(output_field)
                    })
                });
            let suffix = if output_is_truncated && matches!(kind, "bash" | "tool") {
                " · output preview truncated; Enter opens full output"
            } else {
                ""
            };
            lines.push(Line::from(vec![
                Span::styled(
                    if selected { "› " } else { "  " },
                    Style::default().fg(if selected {
                        colors().accent_bright
                    } else {
                        colors().muted
                    }),
                ),
                Span::styled(
                    format!("{label} · {}{suffix}", subagent_display_text(&detail)),
                    Style::default().fg(if kind == "bash" {
                        colors().accent_bright
                    } else {
                        colors().text
                    }),
                ),
            ]));
        }
        for event in &viewer.live_events {
            let kind = event
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let (label, detail, color) = match kind {
                "text" => (
                    "AGENT",
                    event
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    colors().text,
                ),
                "tool_start" => (
                    "TOOL",
                    format!(
                        "{} [{}] running",
                        event
                            .get("toolName")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("tool"),
                        event
                            .get("callId")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("call id unavailable")
                    ),
                    colors().accent_bright,
                ),
                "tool_end" => (
                    if event.get("isError").and_then(serde_json::Value::as_bool) == Some(true) {
                        "TOOL ERROR"
                    } else {
                        "TOOL"
                    },
                    format!(
                        "{} [{}] · {}",
                        event
                            .get("toolName")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("tool"),
                        event
                            .get("callId")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("call id unavailable"),
                        event
                            .get("text")
                            .or_else(|| event.get("summary"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                    ),
                    if event.get("isError").and_then(serde_json::Value::as_bool) == Some(true) {
                        colors().error
                    } else {
                        colors().text
                    },
                ),
                "finished" => (
                    "STATUS",
                    event
                        .get("state")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("finished")
                        .to_string(),
                    colors().muted,
                ),
                _ => continue,
            };
            lines.push(Line::from(Span::styled(
                format!("{label} · {}", subagent_display_text(&detail)),
                Style::default().fg(color),
            )));
        }
        if viewer.child_entries.is_empty() && viewer.entries_request_id.is_some() {
            lines.push(Line::from(Span::styled(
                "Loading child transcript…",
                Style::default().fg(colors().muted),
            )));
        } else if viewer.child_entries.is_empty() && viewer.error.is_none() {
            lines.push(Line::from(Span::styled(
                "This child session has no visible transcript entries yet.",
                Style::default().fg(colors().muted),
            )));
        }
    } else if viewer.list_request_id.is_empty()
        && viewer.children.is_empty()
        && viewer.error.is_none()
    {
        lines.push(Line::from(Span::styled(
            "No linked child sessions for this parent conversation.",
            Style::default().fg(colors().muted),
        )));
    } else {
        for (index, child) in viewer.children.iter().enumerate() {
            let task_id = child["taskId"].as_str().unwrap_or("unknown");
            let state = child["state"].as_str().unwrap_or("unknown");
            let task_position = format!(
                "{}/{}",
                child["taskIndex"].as_u64().unwrap_or(index as u64 + 1),
                child["taskCount"]
                    .as_u64()
                    .unwrap_or(viewer.children.len() as u64)
            );
            let prefix = if index == viewer.selected_child {
                "› "
            } else {
                "  "
            };
            lines.push(Line::from(vec![
                Span::styled(
                    prefix,
                    Style::default()
                        .fg(colors().accent_bright)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{task_position}  {state:<12} "),
                    Style::default().fg(if state == "failed" {
                        colors().error
                    } else {
                        colors().muted
                    }),
                ),
                Span::styled(
                    format!(
                        "{}{}",
                        "  ".repeat(
                            child["depth"]
                                .as_u64()
                                .unwrap_or(1)
                                .saturating_sub(1)
                                .min(3) as usize
                        ),
                        child["taskText"].as_str().unwrap_or(task_id)
                    ),
                    Style::default().fg(colors().text),
                ),
            ]));
        }
        if !viewer.list_request_id.is_empty() {
            lines.push(Line::from(Span::styled(
                "Loading linked child sessions…",
                Style::default().fg(colors().muted),
            )));
        }
    }
    if let Some(error) = viewer.error.as_deref() {
        lines.push(Line::from(Span::styled(
            error,
            Style::default().fg(colors().error),
        )));
    }
    let body = Paragraph::new(Text::from(lines))
        .style(Style::default().fg(colors().text).bg(colors().background))
        .scroll((u16::try_from(viewer.entries_scroll).unwrap_or(u16::MAX), 0))
        .block(
            Block::default()
                .title(title)
                .title_style(
                    Style::default()
                        .fg(colors().core)
                        .add_modifier(Modifier::BOLD),
                )
                .borders(Borders::ALL)
                .border_type(BorderType::Plain)
                .border_style(Style::default().fg(colors().core))
                .bg(colors().background)
                .padding(Padding::horizontal(1)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(body, chunks[1]);
    frame.render_widget(
        Paragraph::new(instructions)
            .style(Style::default().fg(colors().muted).bg(colors().background))
            .alignment(ratatui::layout::Alignment::Center),
        chunks[2],
    );
}

fn subagent_display_text(text: &str) -> String {
    const LIMIT: usize = 8 * 1024;
    let clean = subagent_control_text(text);
    let mut output = String::with_capacity(clean.len().min(LIMIT));
    for character in clean.chars() {
        if output.len().saturating_add(character.len_utf8()) > LIMIT {
            output.push_str("… [entry truncated]");
            break;
        }
        output.push(character);
    }
    output
}

fn subagent_control_text(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect()
}

fn render_factory_home(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height(area)),
            Constraint::Min(8),
            Constraint::Length(footer_height(state, area)),
        ])
        .split(area);
    render_header(frame, state, rows[0], "factory");
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Min(36)])
        .split(rows[1]);
    if state.surface == DevSurface::Code {
        render_agent_conversation_panel(
            frame,
            state,
            "Agent dock · Ctrl-L dock · comments stay on this buffer",
            columns[0],
        );
    } else {
        render_surface(frame, state, columns[0]);
    }
    let marks = editor_mark_glyphs(state);
    let notes = state.editor_source_notes();
    let decorations = file_view::EditorDecorations {
        marks: &marks,
        inlays: &notes,
        semantic: &[],
        extra_selections: &state.editor_engine.extra_selections,
    };
    let source = file_view::render_editable_source(
        &state.focused_editor_path,
        if state.focused_editor_content.is_empty() {
            "No buffer · Ctrl-P open file"
        } else {
            &state.focused_editor_content
        },
        state.focused_editor_line,
        state.focused_editor_column,
        state.focused_editor_selection.as_ref(),
        &decorations,
    );
    frame.render_widget(
        Paragraph::new(source)
            .style(Style::default().fg(colors().text).bg(colors().inset))
            .block(surface_block(
                format!(" SOURCE · {} ", state.editor_engine.mode.label()),
                colors().accent_bright,
            )),
        columns[1],
    );
    render_status(frame, state, rows[2]);
}

fn render_desktop(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let geometry = screen_geometry(state, area);
    render_header(frame, state, geometry.header, "desktop");
    if let Some(navigation) = geometry.navigation {
        render_navigation(frame, state, navigation);
    }
    render_surface(frame, state, geometry.surface);
    if let Some(context) = geometry.context {
        render_context(frame, state, context);
    }
    render_status(frame, state, geometry.footer);
}

fn render_compact(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let geometry = screen_geometry(state, area);
    render_header(frame, state, geometry.header, "compact");
    if let Some(navigation) = geometry.navigation {
        render_navigation(frame, state, navigation);
    }
    render_surface(frame, state, geometry.surface);
    render_status(frame, state, geometry.footer);
}
fn render_phone(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let geometry = screen_geometry(state, area);
    render_header(frame, state, geometry.header, "phone cockpit");
    render_surface(frame, state, geometry.body);
    let active = overlay::active_overlay(state);
    let footer_lines = if active == Some(ActiveOverlay::Composer) {
        let mut lines = composer_input_lines(
            state,
            geometry.footer.width.saturating_sub(2),
            geometry.footer.height.saturating_sub(2),
        );
        lines.push(status_line(state, geometry.footer.width.saturating_sub(2)));
        lines
    } else if active == Some(ActiveOverlay::FilePicker) {
        vec![
            Line::from(input_spans(
                " file: ",
                Style::default()
                    .fg(colors().accent_bright)
                    .add_modifier(Modifier::BOLD),
                &state.file_picker_query,
                state.file_picker_cursor,
                geometry.footer.width.saturating_sub(8),
            )),
            status_line(state, geometry.footer.width.saturating_sub(2)),
        ]
    } else if active == Some(ActiveOverlay::CommandPalette) {
        let (prefix, input, cursor) = match navigation_value(state) {
            Some(address) => (" URL: ", address, navigation_cursor(state, address)),
            None => (" : ", state.command_input.as_str(), state.command_cursor),
        };
        vec![
            Line::from(input_spans(
                prefix,
                Style::default()
                    .fg(colors().accent_bright)
                    .add_modifier(Modifier::BOLD),
                input,
                cursor,
                geometry.footer.width.saturating_sub(6),
            )),
            status_line(state, geometry.footer.width.saturating_sub(2)),
        ]
    } else if geometry.footer.height <= 2 {
        vec![status_line(state, geometry.footer.width.saturating_sub(2))]
    } else {
        vec![
            Line::from(Span::styled(
                compact_line(
                    "Ctrl-Tab surfaces · Ctrl-K actions · ? help",
                    geometry.footer.width.saturating_sub(2),
                ),
                Style::default().fg(colors().muted),
            )),
            status_line(state, geometry.footer.width.saturating_sub(2)),
        ]
    };
    frame.render_widget(
        Paragraph::new(footer_lines)
            .style(Style::default().bg(colors().background))
            .block(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(Style::default().fg(colors().border))
                    .padding(Padding::horizontal(1)),
            )
            .wrap(Wrap { trim: true }),
        geometry.footer,
    );
}

fn render_header(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect, _mode: &str) {
    let workspace = state
        .snapshot_root
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(&state.snapshot_root);
    let mut top = vec![
        Span::styled(" GLASS DEV ", Style::default().fg(colors().muted)),
        Span::styled(
            format!(" / {}", state.surface.label()),
            Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let mut metadata = vec![Span::styled(
        format!(" {workspace}"),
        Style::default().fg(colors().muted),
    )];
    if let Some(branch) = git_header_label(state) {
        metadata.push(Span::styled(
            format!(" · {branch}"),
            Style::default().fg(colors().muted),
        ));
    }
    let metadata = Line::from(metadata);
    let lines = if area.height == 1 {
        let budget = usize::from(area.width).saturating_sub(Line::from(top.clone()).width() + 2);
        let detail = if area.width < 104 {
            path_suffix(
                &git_header_label(state).unwrap_or_else(|| workspace.to_owned()),
                budget,
            )
        } else {
            compact_line(&metadata.to_string(), budget as u16)
        };
        let gap = usize::from(area.width).saturating_sub(
            Line::from(top.clone()).width() + Line::raw(detail.as_str()).width() + 1,
        );
        top.push(Span::raw(" ".repeat(gap)));
        top.push(Span::styled(detail, Style::default().fg(colors().muted)));
        vec![Line::from(top)]
    } else {
        vec![Line::from(top), metadata]
    };
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().fg(colors().text).bg(colors().background)),
        area,
    );
}

fn editor_mark_glyphs(state: &DevTuiState) -> Vec<(u32, String)> {
    file_view::coalesce_editor_marks(state.editor_gutter_marks())
}

// Keep distinguishing file suffixes while reserving cells for editor state.
fn file_search_spans(
    path: &str,
    width: u16,
    selected: bool,
    paths: &[String],
    query: &str,
) -> Vec<Span<'static>> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    let duplicate_detail = duplicate_parent_detail(path, paths);
    let mut spans =
        if let Some(detail) = duplicate_detail.filter(|_| !parent.is_empty() && width >= 12) {
            let detail_width = Line::raw(detail.as_str())
                .width()
                .min(usize::from(width) / 2);
            vec![
                Span::styled(
                    path_suffix(name, usize::from(width).saturating_sub(detail_width + 2)),
                    Style::default()
                        .fg(colors().text)
                        .add_modifier(if selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(
                    format!("  {}", path_suffix(&detail, detail_width)),
                    Style::default().fg(colors().muted),
                ),
            ]
        } else {
            file_path_spans(path, width, selected)
        };
    let query = query.trim().rsplit('/').next().unwrap_or("").to_lowercase();
    if !query.is_empty() {
        spans = spans
            .into_iter()
            .flat_map(|span| {
                let folded = span.content.to_lowercase();
                let matched = folded.find(&query).map(|start| start..start + query.len());
                let mut offset = 0;
                let line = Line::raw(span.content.as_ref());
                line.styled_graphemes(span.style)
                    .map(|grapheme| {
                        let g = grapheme.symbol;
                        let end = offset + g.to_lowercase().len();
                        let hit = matched
                            .as_ref()
                            .is_some_and(|r| offset < r.end && end > r.start);
                        offset = end;
                        Span::styled(
                            g.to_owned(),
                            if hit {
                                span.style
                                    .fg(colors().accent_bright)
                                    .add_modifier(Modifier::UNDERLINED)
                            } else {
                                span.style
                            },
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    spans
}

fn path_suffix(path: &str, width: usize) -> String {
    let line = Line::raw(path);
    if line.width() <= width {
        return path.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let graphemes: Vec<_> = line.styled_graphemes(Style::default()).collect();
    let mut used = 1;
    let mut tail = Vec::new();
    for g in graphemes.iter().rev() {
        let cells = Span::raw(g.symbol).width();
        if used + cells > width {
            break;
        }
        tail.push(g.symbol);
        used += cells;
    }
    format!("…{}", tail.into_iter().rev().collect::<String>())
}

/// Keep filenames readable; parent paths remain secondary and cell bounded.
fn file_path_spans(path: &str, width: u16, selected: bool) -> Vec<Span<'static>> {
    let (parent, basename) = path.rsplit_once('/').unwrap_or(("", path));
    let width = usize::from(width);
    let filename = path_suffix(basename, width);
    let used = Line::raw(filename.as_str()).width();
    let mut spans = vec![Span::styled(
        filename,
        Style::default()
            .fg(colors().text)
            .add_modifier(if selected {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
    )];
    if !parent.is_empty() && width >= used + 4 {
        let room = width - used - 2;
        let leaf = parent.rsplit('/').next().unwrap_or(parent);
        let detail = if Line::raw(parent).width() <= room {
            parent.to_owned()
        } else {
            compact_line(leaf, room as u16)
        };
        spans.push(Span::styled(
            format!("  {detail}"),
            Style::default().fg(colors().muted),
        ));
    }
    spans
}

fn compact_path(path: &str, width: u16) -> String {
    path_suffix(path, usize::from(width.max(8)))
}
fn compact_line(text: &str, width: u16) -> String {
    let width = usize::from(width);
    if width == 0 {
        return String::new();
    }
    if glass_tui::text::width(text) <= width {
        return text.to_string();
    }
    if width == 1 {
        return "…".into();
    }
    let mut compact = glass_tui::text::clip(text, width - 1);
    compact.push('…');
    compact
}
fn compact_multiline(text: &str, width: u16) -> String {
    text.lines()
        .map(|line| compact_line(line, width))
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_navigation(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let items = navigation_surfaces(state)
        .into_iter()
        .map(|surface| {
            let selected = surface == state.surface;
            let style = if selected {
                Style::default()
                    .fg(colors().accent_bright)
                    .bg(colors().selection)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(colors().text)
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if selected { " › " } else { "   " },
                    Style::default()
                        .fg(colors().accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
                Span::styled(surface.label(), style),
            ]))
            .style(style)
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        List::new(items)
            .style(Style::default().bg(colors().background))
            .block(navigation_block()),
        area,
    );
}

fn surface_block(title: impl Into<String>, title_color: Color) -> Block<'static> {
    let title_color = if title_color == colors().error || title_color == colors().warning {
        title_color
    } else {
        colors().muted
    };
    glass_tui::theme::workspace::pane(title).title_style(
        Style::default()
            .fg(title_color)
            .add_modifier(Modifier::BOLD),
    )
}

fn floating_block(title: impl Into<String>, color: Color) -> Block<'static> {
    surface_block(title, color).borders(Borders::ALL)
}

pub(super) fn panel_content_area(area: Rect) -> Rect {
    surface_block("", colors().accent_bright).inner(area)
}

#[derive(Debug, Clone, Copy)]
struct IndexedListGeometry {
    content: Rect,
    item_count: usize,
    first_item: usize,
    selected: Option<usize>,
}

fn indexed_list_geometry(area: Rect, item_count: usize, selected: usize) -> IndexedListGeometry {
    let content = panel_content_area(area);
    let selected = (selected < item_count).then_some(selected);
    let visible_rows = usize::from(content.height);
    let first_item = match selected {
        Some(selected) if visible_rows > 0 => {
            selected.saturating_add(1).saturating_sub(visible_rows)
        }
        _ => 0,
    };
    IndexedListGeometry {
        content,
        item_count,
        first_item,
        selected,
    }
}

impl IndexedListGeometry {
    fn hit(&self, column: u16, row: u16) -> Option<usize> {
        if self.item_count == 0
            || self.content.width == 0
            || self.content.height == 0
            || column < self.content.x
            || column >= self.content.right()
            || row < self.content.y
            || row >= self.content.bottom()
        {
            return None;
        }
        let index = self
            .first_item
            .saturating_add(usize::from(row - self.content.y));
        (index < self.item_count).then_some(index)
    }

    fn apply_to_list_state(self, state: &mut ListState) {
        *state.offset_mut() = self.first_item;
        state.select(self.selected);
    }
}

fn indexed_list_hit(
    area: Rect,
    item_count: usize,
    selected: usize,
    column: u16,
    row: u16,
) -> Option<usize> {
    indexed_list_geometry(area, item_count, selected).hit(column, row)
}

fn render_panel(
    frame: &mut Frame<'_>,
    area: Rect,
    title: impl Into<String>,
    content: impl Into<String>,
    title_color: Color,
) {
    if area.width < 2 || area.height < 2 {
        return;
    }
    frame.render_widget(
        Paragraph::new(panel_text(&content.into()))
            .style(Style::default().fg(colors().text).bg(colors().background))
            .block(surface_block(title, title_color))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn render_scrolled_panel(
    frame: &mut Frame<'_>,
    area: Rect,
    title: impl Into<String>,
    content: impl Into<String>,
    title_color: Color,
    scroll: usize,
) {
    if area.width < 2 || area.height < 2 {
        return;
    }
    frame.render_widget(
        Paragraph::new(panel_text(&content.into()))
            .style(Style::default().fg(colors().text).bg(colors().background))
            .scroll((scroll.min(u16::MAX as usize) as u16, 0))
            .block(surface_block(title, title_color))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn stack_for_phone(state: &DevTuiState, area: Rect) -> bool {
    match state.responsive_class(
        state.terminal_width.max(area.width),
        state.terminal_height.max(area.height),
    ) {
        ResponsiveClass::Phone => true,
        ResponsiveClass::Compact => area.width < 70,
        ResponsiveClass::Desktop => false,
    }
}

fn status_color(line: &str) -> Color {
    let lower = line.to_ascii_lowercase();
    if lower.starts_with('✓') || lower.contains("ready") || lower.contains("connected") {
        colors().success
    } else if lower.starts_with('×') || lower.contains("failed") || lower.contains("error") {
        colors().error
    } else if lower.starts_with('!') || lower.contains("blocked") || lower.contains("required") {
        colors().warning
    } else if lower.starts_with('●') || lower.contains("running") || lower.contains("working") {
        colors().accent_bright
    } else {
        colors().text
    }
}

fn render_status_list(
    frame: &mut Frame<'_>,
    area: Rect,
    title: impl Into<String>,
    content: &str,
    empty: &str,
) {
    let content = if content.trim().is_empty() {
        empty
    } else {
        content
    };
    let lines = content
        .lines()
        .map(|line| {
            Line::from(Span::styled(
                line.to_string(),
                Style::default().fg(status_color(line)),
            ))
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().fg(colors().text).bg(colors().background))
            .block(surface_block(title, colors().accent_bright))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn activity_summary(state: &DevTuiState) -> String {
    let mut activities = Vec::new();
    if state.agent_send_job.is_some() {
        activities.push("AGENT sending");
    }
    if state.running_tool_job.is_some() {
        activities.push("TOOL running");
    }
    if state.browser_observe_pending {
        activities.push("BROWSER observing");
    }
    if state.pending_confirmation.is_some() {
        activities.push("CONFIRMATION waiting");
    }
    if activities.is_empty() {
        "idle".into()
    } else {
        activities.join(" · ")
    }
}

fn agent_progress(state: &DevTuiState) -> String {
    let phase = if state.agent_send_job.is_some() {
        "sending prompt"
    } else if state.running_tool_job.is_some() {
        "Glass tool running"
    } else if state.composer_mode && !state.composer_input.trim().is_empty() {
        "drafting prompt"
    } else if let Some(status) = state.selected_agent_status() {
        match status {
            crate::AgentStatus::Queued => "agent queued",
            crate::AgentStatus::Starting => "agent starting",
            crate::AgentStatus::RecoveryPending => "agent recovery pending",
            crate::AgentStatus::Unavailable => "agent unavailable",
            crate::AgentStatus::Idle => "agent ready for a prompt",
            crate::AgentStatus::Working => "agent working",
            crate::AgentStatus::Waiting => "agent waiting",
            crate::AgentStatus::Completed => "agent completed",
            crate::AgentStatus::Failed => "agent failed",
            crate::AgentStatus::Cancelled => "agent cancelled",
        }
    } else if state.agent_readiness.starts_with("✓ Ready") {
        "Core available"
    } else {
        "setup required"
    };
    let queued = state
        .pending_chat_messages
        .iter()
        .filter(|message| matches!(message.state, super::state::ChatMessageState::Sending))
        .count();
    if queued == 0 {
        phase.into()
    } else {
        format!("{phase} · {queued} queued")
    }
}

fn browser_progress(
    state: &DevTuiState,
    browser: &glass_browser::browser_workspace::BrowserWorkspaceState,
) -> String {
    let phase = if browser.loading {
        "loading page"
    } else if state.browser_observe_pending {
        "observing semantic page"
    } else if state.browser_visual_live {
        "live presentation"
    } else if browser.selected().is_some() {
        "ready for guarded action"
    } else {
        "select a target"
    };
    format!(
        "target {} · rev {} · {phase}",
        browser
            .selected()
            .map(|entity| entity.name.as_str())
            .unwrap_or("none"),
        browser
            .browser_revision
            .map_or_else(|| "—".into(), |revision| revision.to_string())
    )
}

pub(super) fn agent_conversation_text(
    state: &DevTuiState,
    landing: &str,
    width: u16,
    height: u16,
) -> Text<'static> {
    if state.reasoning_view_open {
        let reasoning = state
            .selected_agent
            .as_ref()
            .and_then(|agent| state.agent_conversations.get(agent))
            .map(|conversation| conversation.reasoning.as_str())
            .filter(|reasoning| !reasoning.is_empty());
        let mut lines = vec![
            Line::from(Span::styled(
                "CORE REASONING · Ctrl-T or Esc to return",
                Style::default().fg(colors().warning),
            )),
            Line::from(""),
        ];
        if let Some(reasoning) = reasoning {
            lines.extend(reasoning.lines().map(|line| Line::from(line.to_string())));
        } else {
            lines.push(Line::from(Span::styled(
                "No provider reasoning is available for this thread.",
                Style::default().fg(colors().muted),
            )));
        }
        return Text::from(lines);
    }

    let entries = state.conversation_entries_cow();
    let mut transcript = state.sync_core_transcript(&entries);
    if entries.is_empty() {
        let mut lines = panel_text(landing).lines;
        lines.truncate(usize::from(height.max(1)));
        return Text::from(lines);
    }
    let mut lines = transcript.visible_lines(
        usize::from(width),
        usize::from(height.max(1)),
        if state.transcript_navigation_focus {
            state.transcript_selection
        } else {
            usize::MAX
        },
    );
    style_glass_transcript_lines(&mut lines);
    Text::from(lines)
}

/// Apply Glass-only speaker and lifecycle labels over Core's shared Markdown
/// and viewport output. The standalone Core transcript keeps its own styling.
fn style_glass_transcript_lines(lines: &mut [Line<'static>]) {
    let mut lifecycle_tone = None;
    let mut user_block = false;
    for index in 0..lines.len() {
        let raw = lines[index].to_string();
        let trimmed = raw.trim_start();
        if matches!(trimmed, "ERROR" | "⚠ ALERT")
            && index > 0
            && lines[index - 1].to_string().trim() == "SYSTEM ·"
        {
            lines[index - 1] = Line::default();
        }
        let line = &mut lines[index];
        if matches!(trimmed, "Notice" | "ERROR" | "⚠ ALERT") {
            let (label, tone) = match trimmed {
                "ERROR" => ("ERROR ·", colors().error),
                "⚠ ALERT" => ("ACTION ·", colors().warning),
                _ => ("SYSTEM ·", colors().muted),
            };
            let leading = raw.len().saturating_sub(trimmed.len());
            *line = Line::from(Span::styled(
                format!("{}{label}", " ".repeat(leading)),
                Style::default().fg(tone).add_modifier(Modifier::BOLD),
            ));
            user_block = false;
            lifecycle_tone = Some(tone);
            continue;
        }
        if trimmed.is_empty() {
            lifecycle_tone = None;
            user_block = false;
            continue;
        }

        if trimmed.starts_with("GLASS AGENT")
            || trimmed.starts_with("❯ YOU")
            || trimmed.starts_with("system ")
        {
            user_block = false;
            lifecycle_tone = None;
        }

        if let Some(body) = trimmed.strip_prefix("system ") {
            let (label, tone, cleaned) = if let Some(error) = body.strip_prefix("ERROR") {
                (
                    "ERROR ·",
                    colors().error,
                    error.trim_start_matches([' ', '×', '·']),
                )
            } else if let Some(alert) = body.strip_prefix("⚠ ALERT") {
                (
                    "ACTION ·",
                    colors().warning,
                    alert.trim_start_matches([' ', '·']),
                )
            } else {
                let body = body.strip_prefix("SYSTEM").unwrap_or(body);
                let body = body.trim_start_matches([' ', '·', ':']);
                let failed = body.starts_with("× ");
                let body = body
                    .strip_prefix("✓ ")
                    .or_else(|| body.strip_prefix("× "))
                    .unwrap_or(body);
                if let Some(rest) = body.strip_prefix("CORE · ") {
                    (
                        "CORE ·",
                        if failed {
                            colors().error
                        } else {
                            colors().core
                        },
                        rest,
                    )
                } else if let Some(rest) = body.strip_prefix("GLASS · ") {
                    (
                        "GLASS ·",
                        if failed {
                            colors().error
                        } else {
                            colors().accent_bright
                        },
                        rest,
                    )
                } else if body.contains("glass.") {
                    (
                        "GLASS ·",
                        if failed {
                            colors().error
                        } else {
                            colors().accent_bright
                        },
                        body,
                    )
                } else if body.contains("coreCommand") || body.contains("models/list") {
                    (
                        "CORE ·",
                        if failed {
                            colors().error
                        } else {
                            colors().core
                        },
                        body,
                    )
                } else {
                    ("SYSTEM ·", colors().muted, body)
                }
            };
            let leading = raw.len().saturating_sub(trimmed.len());
            let text = if cleaned.is_empty() {
                label.to_string()
            } else {
                format!("{label} {cleaned}")
            };
            let selected = line
                .spans
                .iter()
                .any(|span| span.style.add_modifier.contains(Modifier::REVERSED));
            let mut style = Style::default().fg(tone).add_modifier(Modifier::BOLD);
            if selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let mut spans = Vec::with_capacity(2);
            if leading > 0 {
                spans.push(Span::raw(" ".repeat(leading)));
            }
            spans.push(Span::styled(text, style));
            *line = Line::from(spans);
            lifecycle_tone = Some(tone);
            continue;
        }

        if let Some(tone) = lifecycle_tone {
            for span in &mut line.spans {
                span.style = span
                    .style
                    .fg(if tone == colors().error || tone == colors().warning {
                        colors().text
                    } else {
                        tone
                    });
            }
            continue;
        }

        if trimmed.starts_with("❯ YOU") {
            let selected = line
                .spans
                .iter()
                .any(|span| span.style.add_modifier.contains(Modifier::REVERSED));
            let mut style = Style::default()
                .fg(colors().accent_bright)
                .add_modifier(Modifier::BOLD);
            if selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            *line = Line::from(Span::styled("You", style));
            user_block = true;
            for span in &mut line.spans {
                span.style = span
                    .style
                    .fg(colors().accent_bright)
                    .bg(colors().background)
                    .add_modifier(Modifier::BOLD);
            }
        } else if user_block {
            for span in &mut line.spans {
                span.style = span.style.fg(colors().text).bg(colors().background);
            }
        } else if trimmed.starts_with("GLASS AGENT") {
            let leading = raw.len().saturating_sub(trimmed.len());
            let selected = line
                .spans
                .iter()
                .any(|span| span.style.add_modifier.contains(Modifier::REVERSED));
            let mut style = Style::default()
                .fg(colors().core)
                .add_modifier(Modifier::BOLD);
            if selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let mut spans = Vec::with_capacity(2);
            if leading > 0 {
                spans.push(Span::raw(" ".repeat(leading)));
            }
            spans.push(Span::styled("Glass", style));
            *line = Line::from(spans);
        } else if trimmed.starts_with("Thinking…") {
            for span in &mut line.spans {
                span.style = span.style.fg(colors().muted).add_modifier(Modifier::ITALIC);
            }
        }
    }
}

fn agent_landing(state: &DevTuiState) -> String {
    let conversation = state.conversation_view();
    if !conversation.starts_with("No conversation yet.") {
        return conversation;
    }
    if state.agent_readiness.starts_with("✓ Ready") {
        return "START HERE\nDescribe a coding task.\nType a message or / for commands.\nGlass can inspect, edit, run, and verify.\nOpen the browser for UI work.".into();
    }
    "SETUP\nConfigure Glass Core with a provider and credentials.\nUse / to inspect Glass workspace actions.\nYour conversation draft is ready while setup finishes.".into()
}

fn agent_conversation_panel_rect(state: &DevTuiState) -> Rect {
    let screen = Rect::new(0, 0, state.terminal_width, state.terminal_height);
    let area = surface_area(state, screen);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);
    rows[1]
}

pub(super) fn agent_conversation_viewport_size(state: &DevTuiState) -> (u16, u16) {
    let area = agent_conversation_panel_rect(state);
    (
        area.width.saturating_sub(2).max(1),
        area.height.saturating_sub(1).max(1),
    )
}

pub(super) fn agent_conversation_scroll_end(state: &DevTuiState) -> usize {
    let (width, height) = agent_conversation_viewport_size(state);
    let entries = state.conversation_entries_cow();
    let mut transcript = state.sync_core_transcript(&entries);
    transcript.set_width(width);
    transcript.total_lines().saturating_sub(usize::from(height))
}

fn render_agent_conversation_panel(
    frame: &mut Frame<'_>,
    state: &DevTuiState,
    landing: &str,
    area: Rect,
) {
    if area.width < 2 || area.height < 2 {
        return;
    }
    frame.render_widget(
        Paragraph::new(agent_conversation_text(
            state,
            landing,
            area.width.saturating_sub(2).max(1),
            area.height.max(1),
        ))
        .style(Style::default().fg(colors().text).bg(colors().background))
        .wrap(Wrap { trim: false }),
        area,
    );
}

fn render_agent_surface(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);
    let (presence, approval) = agent_presence(state);
    let mut header = vec![
        Span::styled(
            "CORE",
            Style::default()
                .fg(colors().core)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ", Style::default().fg(colors().muted)),
        Span::styled(
            presence,
            Style::default().fg(if presence == "Working" {
                colors().accent_bright
            } else {
                colors().muted
            }),
        ),
    ];
    if let Some(item) = state
        .thread_picker_items
        .iter()
        .find(|item| Some(&item.agent_id) == state.selected_agent.as_ref())
        && let Some((_, origin)) = item.status.split_once(" · ")
    {
        header.push(Span::styled(
            format!(" · {origin}"),
            Style::default().fg(colors().muted),
        ));
    }
    if approval {
        header.push(Span::styled(
            " · approval needed",
            Style::default().fg(colors().warning),
        ));
    } else if !state.agent_readiness.starts_with("✓ Ready") {
        header.push(Span::styled(
            " · setup required",
            Style::default().fg(colors().warning),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(header))
            .style(Style::default().bg(colors().background))
            .wrap(Wrap { trim: false }),
        rows[0],
    );

    let landing = agent_landing(state);
    render_agent_conversation_panel(frame, state, &landing, rows[1]);
}

fn agent_presence(state: &DevTuiState) -> (&'static str, bool) {
    let lifecycle = state.selected_agent_status();
    let working = state.agent_send_job.is_some()
        || state.running_tool_job.is_some()
        || matches!(
            lifecycle,
            Some(
                crate::AgentStatus::Queued
                    | crate::AgentStatus::Starting
                    | crate::AgentStatus::RecoveryPending
                    | crate::AgentStatus::Working
                    | crate::AgentStatus::Waiting
            )
        );
    // Waiting includes provider/tool work. Only a real confirmation owns
    // the approval indicator; lifecycle labels and old status text do not.
    let approval = state.pending_confirmation.is_some();
    (if working { "Working" } else { "Idle" }, approval)
}
fn render_agent_workspace_context(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7),
            Constraint::Min(8),
            Constraint::Length(8),
        ])
        .split(area);
    let workspace_content = if !state.snapshot_ready {
        "Loading workspace snapshot…\nGit, checks, and service counts will appear after refresh."
            .to_string()
    } else {
        let branch = state.git.lines().next().unwrap_or("branch unavailable");
        let branch = branch.strip_prefix("branch ").unwrap_or(branch);
        let check = state
            .tests
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("No checks run yet");
        format!(
            "BRANCH {branch}\n{} changed · rev {}\nGITHUB {}\n{}\n{}\n{}",
            state.git_entries.len(),
            state.snapshot_project_revision,
            state.github.summary(),
            activity_summary(state),
            check,
            state
                .session_todos
                .items
                .iter()
                .take(3)
                .map(|item| format!("{} {}", item.status.label(), item.title))
                .collect::<Vec<_>>()
                .join(" · ")
        )
    };
    render_panel(
        frame,
        rows[0],
        " WORKSPACE ",
        workspace_content,
        colors().accent_bright,
    );
    if state.git_diff_open {
        render_git_diff_panel(frame, state, rows[1]);
    } else {
        render_git_file_list(frame, state, rows[1]);
    }
    let browser = state.browser_workspace.state();
    render_browser_visual(frame, state, rows[2], browser);
}
fn render_file_tree(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let inner = panel_content_area(area);
    let rows = super::file_browser::file_tree_rows(
        &state.files,
        &state.file_browser.collapsed_dirs,
        state.selected_file,
    );
    let selected_row = rows.iter().position(|row| match row {
        super::file_browser::FileTreeRow::File { index, .. } => *index == state.selected_file,
        super::file_browser::FileTreeRow::Directory {
            contains_selection,
            expanded: false,
            ..
        } => *contains_selection,
        super::file_browser::FileTreeRow::Directory { .. } => false,
    });
    let items = if rows.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            if state.snapshot_ready {
                "No project files found · create or open a file"
            } else {
                "Loading workspace snapshot…"
            },
            Style::default().fg(colors().muted),
        )))]
    } else {
        rows.iter()
            .enumerate()
            .map(|(row_index, row)| {
                let row_selected = Some(row_index) == selected_row;
                let depth_indent = |depth: usize| "  ".repeat(depth.min(5));
                let mut spans = Vec::new();
                match row {
                    super::file_browser::FileTreeRow::Directory {
                        path,
                        depth,
                        file_count,
                        expanded,
                        ..
                    } => {
                        let name = path.rsplit('/').next().unwrap_or(path);
                        spans.push(Span::styled(
                            if row_selected { "› " } else { "  " },
                            Style::default().fg(colors().accent_bright),
                        ));
                        spans.push(Span::styled(
                            if *expanded { "▾ " } else { "▸ " },
                            Style::default().fg(colors().accent_bright),
                        ));
                        spans.push(Span::styled(
                            glass_tui::text::clip(
                                &format!("{}{name} · {file_count} files", depth_indent(*depth)),
                                usize::from(inner.width.saturating_sub(4)),
                            ),
                            Style::default()
                                .fg(colors().text)
                                .add_modifier(Modifier::BOLD),
                        ));
                    }
                    super::file_browser::FileTreeRow::File { index, path, depth } => {
                        let selected = *index == state.selected_file;
                        let focused = path == &state.focused_editor_path;
                        let marker = if selected {
                            "›"
                        } else if focused && state.focused_editor_dirty {
                            "●"
                        } else {
                            " "
                        };
                        let git = state.git_entries.iter().find(|entry| entry.path == *path);
                        let icon = if let Some(entry) = git {
                            if entry.untracked {
                                "?? ".into()
                            } else {
                                format!("{}{} ", entry.index_status, entry.worktree_status)
                            }
                        } else if focused {
                            " ▸ ".into()
                        } else {
                            "   ".into()
                        };
                        spans.push(Span::styled(
                            format!("{marker} "),
                            Style::default().fg(if selected {
                                colors().accent_bright
                            } else {
                                colors().warning
                            }),
                        ));
                        spans.push(Span::styled(
                            icon,
                            Style::default().fg(git.map_or(colors().muted, git_entry_status_color)),
                        ));
                        let name = path.rsplit('/').next().unwrap_or(path);
                        spans.extend(file_path_spans(
                            &format!("{}{name}", depth_indent(*depth)),
                            inner.width.saturating_sub(5),
                            selected,
                        ));
                    }
                }
                let style = if row_selected {
                    Style::default().bg(colors().selection)
                } else {
                    Style::default()
                };
                ListItem::new(Line::from(spans)).style(style)
            })
            .collect::<Vec<_>>()
    };
    let geometry = indexed_list_geometry(area, rows.len().max(1), selected_row.unwrap_or(0));
    let mut selection = ListState::default();
    geometry.apply_to_list_state(&mut selection);
    let title = format!(
        " FILES{} · {} · h collapse ",
        if state.file_browser.show_ignored {
            " + ignored"
        } else {
            ""
        },
        state.files.len()
    );
    frame.render_stateful_widget(
        List::new(items)
            .style(Style::default().bg(colors().background))
            .block(surface_block(title, colors().accent_bright)),
        area,
        &mut selection,
    );
}

fn render_code_editor(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let panes = super::editor_layout::areas(&state.editor_layout, area);
    if !panes[1].is_empty() {
        super::editor_layout::render_inactive(frame, state, panes[1 - state.editor_layout.active]);
    }
    render_code_editor_single(frame, state, super::editor_layout::active_area(state, area));
}
fn render_code_editor_single(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let (area, outline) = super::code_structure::areas(state, area);
    if !outline.is_empty() {
        super::code_structure::render(frame, state, outline);
    }
    let title = code_editor_title(state, area.width);
    let content = if state.focused_editor_path.is_empty() {
        "No file open\n↑/↓ select a file\nEnter full-screen\ni edits"
    } else {
        state.focused_editor_content.as_str()
    };
    let marks = editor_mark_glyphs(state);
    let notes = state.editor_source_notes();
    let decorations = file_view::EditorDecorations {
        marks: &marks,
        inlays: &notes,
        semantic: state.semantic_colors(),
        extra_selections: &state.editor_engine.extra_selections,
    };
    let mut source = file_view::render_editable_source_wrapped(
        &state.focused_editor_path,
        content,
        state.focused_editor_line,
        state.focused_editor_column,
        state.focused_editor_selection.as_ref(),
        panel_content_area(area).width.max(1),
        &decorations,
    );
    super::coverage::highlight(state, &mut source.text);
    super::code_structure::fold_wrapped(&mut source, &state.collapsed_folds());
    frame.render_widget(
        Paragraph::new(source.text)
            .style(Style::default().bg(colors().inset))
            .scroll((state.current_scroll(), 0))
            .block(surface_block(title, colors().accent_bright)),
        area,
    );
}

fn code_editor_title(state: &DevTuiState, width: u16) -> String {
    if state.focused_editor_path.is_empty() {
        return " CODE · choose a file ".to_string();
    }
    let language = file_view::classify(&state.focused_editor_path).label();
    let edit_state = if state.focused_editor_dirty {
        "edited"
    } else {
        "preview"
    };
    let suffix = format!(
        " · {language} · {edit_state} · Ln {} Col {} ",
        state.focused_editor_line, state.focused_editor_column,
    );
    let path_width = usize::from(width).saturating_sub(glass_tui::text::width(&suffix) + 2);
    format!(
        " {}{} ",
        compact_path(&state.focused_editor_path, path_width as u16),
        suffix
    )
}
fn render_editor_collaboration(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let width = area.width.saturating_sub(4);
    let open_comments = state
        .editor_comments
        .iter()
        .filter(|comment| comment.state == crate::development::EditorCommentState::Open)
        .count();
    let pending_proposals = state
        .editor_proposals
        .iter()
        .filter(|proposal| proposal.state == crate::development::EditorProposalState::Pending)
        .count();
    let mut lines = vec![
        format!("comments {open_comments} open · proposals {pending_proposals} pending",),
        format!("checkpoints {}", state.editor_checkpoints.len()),
    ];
    if !state.focused_editor_path.is_empty() {
        lines.push(format!(
            "FILE {}",
            compact_path(&state.focused_editor_path, width.saturating_sub(5)),
        ));
        lines.push(format!(
            "CURSOR {}:{}{}",
            state.focused_editor_line,
            state.focused_editor_column,
            if state.focused_editor_dirty {
                " · unsaved"
            } else {
                ""
            }
        ));
        if let Some(selection) = state
            .focused_editor_selection
            .as_ref()
            .filter(|selection| !selection.is_empty())
        {
            let (start, end) = selection.ordered();
            lines.push(format!(
                "SELECT {}:{}–{}:{}",
                start.line, start.column, end.line, end.column
            ));
        }
    }
    if open_comments > 0 {
        lines.push("COMMENTS".into());
        lines.extend(
            state
                .editor_comments
                .iter()
                .filter(|comment| comment.state == crate::development::EditorCommentState::Open)
                .take(3)
                .map(|comment| {
                    compact_line(
                        &format!(
                            "L{}-{} {}",
                            comment.start_line, comment.end_line, comment.text
                        ),
                        width,
                    )
                }),
        );
    }
    if pending_proposals > 0 {
        lines.push("PROPOSALS".into());
        lines.extend(
            state
                .editor_proposals
                .iter()
                .filter(|proposal| {
                    proposal.state == crate::development::EditorProposalState::Pending
                })
                .take(3)
                .map(|proposal| {
                    compact_line(&format!("{} · {}", proposal.id, proposal.summary), width)
                }),
        );
    }
    render_panel(
        frame,
        area,
        " REVIEW ",
        lines.join("\n"),
        colors().accent_bright,
    );
}

fn render_editor_lsp(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    render_panel(
        frame,
        area,
        " LSP ",
        if state.lsp.trim().is_empty() {
            "No diagnostics".into()
        } else {
            state.lsp.clone()
        },
        colors().warning,
    );
}

#[derive(Debug, Clone, Copy)]
struct CodeSurfaceGeometry {
    files: Rect,
    editor: Rect,
    collaboration: Option<Rect>,
    lsp: Option<Rect>,
}

fn code_surface_geometry(state: &DevTuiState, area: Rect) -> CodeSurfaceGeometry {
    let has_review = !state.editor_comments.is_empty()
        || !state.editor_proposals.is_empty()
        || !state.editor_checkpoints.is_empty();
    if stack_for_phone(state, area) {
        let review_height = if has_review && area.height >= 16 {
            4
        } else {
            0
        };
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length((area.height / 4).clamp(3, 5)),
                Constraint::Min(4),
                Constraint::Length(review_height),
            ])
            .split(area);
        return CodeSurfaceGeometry {
            files: rows[0],
            editor: rows[1],
            collaboration: (review_height > 0).then_some(rows[2]),
            lsp: None,
        };
    }
    // Keep the explorer width stable. Additional terminal columns belong to
    // source; incidental LSP readiness must not introduce another sidebar.
    let columns = Layout::horizontal([Constraint::Length(24), Constraint::Min(28)]).split(area);
    let review_height = if has_review && area.height >= 18 {
        6
    } else {
        0
    };
    let editor_rows =
        Layout::vertical([Constraint::Min(8), Constraint::Length(review_height)]).split(columns[1]);
    CodeSurfaceGeometry {
        files: columns[0],
        editor: editor_rows[0],
        collaboration: (review_height > 0).then_some(editor_rows[1]),
        lsp: None,
    }
}

pub(super) fn code_file_list_area(state: &DevTuiState, area: Rect) -> Rect {
    code_surface_geometry(state, area).files
}

pub(super) fn code_editor_area(state: &DevTuiState, area: Rect) -> Rect {
    code_surface_geometry(state, area).editor
}

pub(super) fn file_hit_at(state: &DevTuiState, area: Rect, column: u16, row: u16) -> Option<usize> {
    let rows = super::file_browser::file_tree_rows(
        &state.files,
        &state.file_browser.collapsed_dirs,
        state.selected_file,
    );
    let selected_row = rows.iter().position(|tree_row| match tree_row {
        super::file_browser::FileTreeRow::File { index, .. } => *index == state.selected_file,
        super::file_browser::FileTreeRow::Directory {
            contains_selection,
            expanded: false,
            ..
        } => *contains_selection,
        super::file_browser::FileTreeRow::Directory { .. } => false,
    });
    let row_index = indexed_list_hit(
        code_file_list_area(state, area),
        rows.len(),
        selected_row.unwrap_or(0),
        column,
        row,
    )?;
    match rows.get(row_index) {
        Some(super::file_browser::FileTreeRow::File { index, .. }) => Some(*index),
        _ => None,
    }
}

fn render_code_surface(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let geometry = code_surface_geometry(state, area);
    render_file_tree(frame, state, geometry.files);
    render_code_editor(frame, state, geometry.editor);
    if let Some(collaboration) = geometry.collaboration {
        render_editor_collaboration(frame, state, collaboration);
    }
    if let Some(lsp) = geometry.lsp {
        render_editor_lsp(frame, state, lsp);
    }
}

fn render_browser_visual(
    frame: &mut Frame<'_>,
    state: &DevTuiState,
    area: Rect,
    browser: &glass_browser::browser_workspace::BrowserWorkspaceState,
) {
    if browser
        .presentation_reason
        .as_deref()
        .is_some_and(|reason| {
            reason.starts_with("Live view paused") || reason.starts_with("Live view resuming")
        })
    {
        let reason = browser.presentation_reason.as_deref().unwrap_or_default();
        render_panel(
            frame,
            area,
            " LIVE VIEW · PAUSED ",
            format!("{}\n{}", browser_progress(state, browser), reason),
            colors().warning,
        );
        return;
    }
    if state.browser_visual_live {
        if let Some(pane) = state.browser_pane.as_ref() {
            draw_ansi_pane(frame, area, pane);
            return;
        }
        if matches!(
            browser.presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::Herdr
                | glass_browser::browser_workspace::BrowserPresentationPath::Kitty
        ) {
            render_panel(
                frame,
                area,
                " LIVE VIEW ",
                "Live browser view is active",
                colors().success,
            );
            return;
        }
    }
    let reason = browser
        .presentation_reason
        .as_deref()
        .unwrap_or("Connect a browser to inspect the page.");
    let mut content = format!(
        "{}\n{}\nCtrl-K → Browser actions · Start / Navigate / Observe",
        browser_progress(state, browser),
        reason,
    );
    if browser.url.is_empty()
        && let Some(hint) = state
            .process_urls
            .iter()
            .find_map(|url| ssh_forward_hint(url))
    {
        content.push_str(&format!("\n\nLocal browser from SSH client:\n{hint}"));
    }
    render_panel(
        frame,
        area,
        format!(" VISUAL PLANE · {} ", browser.presentation_label()),
        content,
        colors().warning,
    );
}

fn ssh_forward_hint(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host()?;
    let remote_host = match host {
        url::Host::Domain(domain)
            if domain.eq_ignore_ascii_case("localhost")
                || domain.to_ascii_lowercase().ends_with(".localhost") =>
        {
            domain.to_string()
        }
        url::Host::Ipv4(address) if address.is_loopback() => address.to_string(),
        url::Host::Ipv6(address) if address.is_loopback() => format!("[{address}]"),
        _ => return None,
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let port = parsed.port_or_known_default()?;
    Some(format!("ssh -L {port}:{remote_host}:{port} <user>@<host>"))
}

fn render_browser_inspector(
    frame: &mut Frame<'_>,
    state: &DevTuiState,
    area: Rect,
    browser: &glass_browser::browser_workspace::BrowserWorkspaceState,
) {
    let content = browser_inspector_content(state, area, browser);
    render_panel(
        frame,
        area,
        " INSPECTOR ",
        content.rendered,
        colors().accent_bright,
    );
}

struct BrowserInspectorContent {
    prefix: String,
    entity_lines: Vec<(usize, String)>,
    rendered: String,
}

fn browser_inspector_content(
    state: &DevTuiState,
    area: Rect,
    browser: &glass_browser::browser_workspace::BrowserWorkspaceState,
) -> BrowserInspectorContent {
    let entity_lines = browser
        .entities
        .iter()
        .enumerate()
        .skip(browser.semantic_scroll)
        .take(18)
        .map(|(index, entity)| {
            (
                index,
                format!(
                    "{} [{}] {} · {}",
                    if Some(index) == browser.selected_entity {
                        "›"
                    } else {
                        " "
                    },
                    index + 1,
                    entity.name,
                    entity.role
                ),
            )
        })
        .collect::<Vec<_>>();
    let prefix = format!(
        "{}\n{}\n\n{} · rev {}\n{} · focus {}\n\n",
        browser.title,
        compact_path(&browser.url, area.width.saturating_sub(6)),
        browser.connection_label(),
        browser
            .browser_revision
            .map_or_else(|| "—".into(), |revision| revision.to_string()),
        browser.input_owner_label(),
        browser.focus_label(),
    );
    let entities = if entity_lines.is_empty() {
        "No semantic entities".into()
    } else {
        entity_lines
            .iter()
            .map(|(_, line)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    BrowserInspectorContent {
        rendered: format!("{prefix}{entities}\n\n{}", state.browser_detail),
        prefix,
        entity_lines,
    }
}

#[derive(Debug, Clone, Copy)]
struct AppSurfaceGeometry {
    toolbar: Rect,
    visual: Rect,
    inspector: Option<Rect>,
    workflow: Rect,
}

fn app_surface_geometry(state: &DevTuiState, area: Rect) -> AppSurfaceGeometry {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(6),
            Constraint::Length(4),
        ])
        .split(area);
    if stack_for_phone(state, rows[1]) {
        return AppSurfaceGeometry {
            toolbar: rows[0],
            visual: rows[1],
            inspector: None,
            workflow: rows[2],
        };
    }
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(68), Constraint::Min(30)])
        .split(rows[1]);
    AppSurfaceGeometry {
        toolbar: rows[0],
        visual: columns[0],
        inspector: Some(columns[1]),
        workflow: rows[2],
    }
}

pub(super) fn browser_inspector_area(state: &DevTuiState, area: Rect) -> Option<Rect> {
    app_surface_geometry(state, area).inspector
}

pub(super) fn browser_entity_at(
    state: &DevTuiState,
    area: Rect,
    column: u16,
    row: u16,
) -> Option<usize> {
    let browser = state.browser_workspace.state();
    let inspector = browser_inspector_area(state, area)?;
    if browser.entities.is_empty() || inspector.width < 2 || inspector.height < 2 {
        return None;
    }
    let inner = panel_content_area(inspector);
    if inner.width == 0 || inner.height == 0 || column < inner.x || column >= inner.right() {
        return None;
    }
    let content = browser_inspector_content(state, inspector, browser);
    let prefix_lines = panel_text(&content.prefix).lines;
    if prefix_lines
        .iter()
        .any(|line| line.width() > usize::from(inner.width))
    {
        return None;
    }
    let mut item_row = inner
        .y
        .saturating_add(prefix_lines.len().min(u16::MAX as usize) as u16);
    for (entity_index, entity) in &content.entity_lines {
        let lines = panel_text(entity).lines;
        if lines.len() != 1 || lines[0].width() > usize::from(inner.width) {
            return None;
        }
        if row == item_row && row < inner.bottom() {
            return Some(*entity_index);
        }
        item_row = item_row.saturating_add(1);
    }
    None
}

fn render_app_surface(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let browser = state.browser_workspace.state();
    if browser.url.is_empty()
        && browser.targets.is_empty()
        && matches!(
            browser.connection,
            glass_browser::browser_workspace::BrowserConnectionPhase::Detached
        )
        && browser.transient_errors.is_empty()
        && browser.recovery_reason.is_none()
        && !browser.loading
        && browser.presentation_reason.as_deref().is_none_or(|reason| {
            !reason.starts_with("Live view paused") && !reason.starts_with("Live view resuming")
        })
        && !state.browser_visual_live
        && state.workflow_recording.is_none()
    {
        let mut detail = "Open a URL or preview your running app.".to_string();
        if let Some(hint) = state
            .process_urls
            .iter()
            .find_map(|url| ssh_forward_hint(url))
        {
            detail.push_str(&format!("\n\nLocal browser from SSH client:\n{hint}"));
        }
        render_empty_surface(
            frame,
            area,
            " BROWSER ",
            "No page open",
            "Browser actions · Ctrl-K",
            &detail,
        );
        return;
    }
    let geometry = app_surface_geometry(state, area);
    let address = if browser.url.is_empty() {
        "No page · Ctrl-K → Navigate to a URL".into()
    } else {
        compact_path(&browser.url, geometry.toolbar.width.saturating_sub(18))
    };
    let toolbar = format!(
        "{} · {}\n{}",
        if browser.loading { "loading" } else { "ready" },
        browser.connection_label(),
        address,
    );
    render_panel(
        frame,
        geometry.toolbar,
        " BROWSER ",
        toolbar,
        colors().accent_bright,
    );

    render_browser_visual(frame, state, geometry.visual, browser);
    if let Some(inspector) = geometry.inspector {
        render_browser_inspector(frame, state, inspector, browser);
    }
    render_panel(
        frame,
        geometry.workflow,
        " WORKFLOW ",
        &state.workflow,
        colors().core,
    );
}

fn status_line_count(content: &str) -> usize {
    content
        .lines()
        .filter(|line| {
            matches!(
                line.chars().next(),
                Some('●') | Some('○') | Some('×') | Some('!') | Some('✓')
            )
        })
        .count()
}

#[derive(Debug, Clone, Copy)]
struct TerminalSurfaceGeometry {
    summary: Rect,
    processes: Rect,
    logs: Rect,
}

fn terminal_panel_heights(height: u16, process_count: usize) -> (u16, u16, u16) {
    if height == 0 {
        return (0, 0, 0);
    }
    let summary = if height >= 18 {
        3
    } else if height >= 10 {
        2
    } else {
        1
    }
    .min(height);
    let remaining = height.saturating_sub(summary);
    if remaining == 0 {
        return (summary, 0, 0);
    }
    let minimum_logs = if height >= 18 {
        6
    } else if height >= 8 {
        3
    } else {
        2
    }
    .min(remaining);
    let process_cap = if height >= 18 { 10 } else { 5 };
    let desired_process = (process_count.max(1) as u16 + 2).min(process_cap).max(3);
    let maximum_process = remaining.saturating_sub(minimum_logs);
    let processes = if maximum_process >= 3 {
        desired_process.clamp(3, maximum_process)
    } else {
        maximum_process
    }
    .min(remaining);
    (summary, processes, remaining - processes)
}

fn terminal_surface_geometry(area: Rect, process_count: usize) -> TerminalSurfaceGeometry {
    let (summary, processes, logs) = terminal_panel_heights(area.height, process_count);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(summary),
            Constraint::Length(processes),
            Constraint::Length(logs),
        ])
        .split(area);
    TerminalSurfaceGeometry {
        summary: rows[0],
        processes: rows[1],
        logs: rows[2],
    }
}

fn terminal_log_window(content: &str, width: usize, rows: usize, scrollback: usize) -> String {
    let mut visual = Vec::new();
    for line in content.lines() {
        visual.extend(glass_tui::text::wrap(line, width.max(1)));
    }
    if visual.is_empty() {
        return String::new();
    }
    let scrollback = scrollback.min(visual.len().saturating_sub(1));
    let end = visual.len() - scrollback;
    let start = end.saturating_sub(rows.max(1));
    visual[start..end].join("\n")
}

pub(super) fn terminal_process_list_area(area: Rect, process_count: usize) -> Rect {
    terminal_surface_geometry(area, process_count).processes
}

pub(super) fn process_hit_at(
    state: &DevTuiState,
    area: Rect,
    column: u16,
    row: u16,
) -> Option<usize> {
    let item_count = if state.snapshot_ready {
        state.process_entries.len()
    } else {
        0
    };
    indexed_list_hit(
        terminal_process_list_area(area, item_count),
        item_count,
        state.selected_process,
        column,
        row,
    )
}

fn watch_value_label(
    value: Option<&super::code_debug::WatchValue>,
    evaluating: bool,
    stopped: bool,
) -> (&'static str, String) {
    match value {
        Some(value) => match &value.value {
            Ok(value) => ("OK", value.clone()),
            Err(error) => ("ERR", format!("Error: {error}")),
        },
        None if !stopped => ("UNAVAIL", "no stopped frame".into()),
        None if evaluating => ("EVAL", "evaluating…".into()),
        None => ("UNAVAIL", "no value for this frame".into()),
    }
}

fn render_terminal_surface(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    if state.snapshot_ready && state.process_entries.is_empty() {
        render_empty_surface(
            frame,
            area,
            " TERMINAL ",
            "No managed processes yet",
            "Run the detected suite · s",
            "Choose a project command from Ctrl-K actions.",
        );
        return;
    }
    let process_count = state.process_entries.len();
    let geometry = terminal_surface_geometry(area, process_count);
    let healthy_count = state
        .process_entries
        .iter()
        .filter(|entry| matches!(entry.health, crate::development::ProcessHealth::Healthy))
        .count();
    let process_count_label = if state.snapshot_ready {
        process_count.to_string()
    } else {
        "…".into()
    };
    let healthy_count_label = if state.snapshot_ready {
        healthy_count.to_string()
    } else {
        "…".into()
    };
    let selected = if !state.snapshot_ready {
        "waiting for workspace snapshot".into()
    } else {
        state
            .selected_process_entry()
            .map(|entry| format!("selected {}", entry.name))
            .unwrap_or_else(|| "j/k choose a process".into())
    };
    render_panel(
        frame,
        geometry.summary,
        " TERMINAL ",
        format!("{process_count_label} processes · {healthy_count_label} healthy · {selected}"),
        colors().accent_bright,
    );
    if !state.snapshot_ready {
        render_panel(
            frame,
            geometry.processes,
            " PROCESSES ",
            "Loading workspace snapshot…",
            colors().accent_bright,
        );
    } else if state.process_entries.is_empty() {
        let empty_state = if state.processes.trim().is_empty()
            || state.processes.contains("No managed terminals")
        {
            "No managed processes yet\ns starts the detected suite · Ctrl-K opens actions\nGLASS process actions run and inspect named project services".to_string()
        } else {
            format!("No managed processes yet\n{}", state.processes.trim())
        };
        render_panel(
            frame,
            geometry.processes,
            " PROCESSES ",
            empty_state,
            colors().accent_bright,
        );
    } else {
        let items = state
            .process_entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let selected = index == state.selected_process;
                let marker = if selected { "›" } else { " " };
                let health = match entry.health {
                    crate::development::ProcessHealth::Healthy => "●",
                    crate::development::ProcessHealth::Failed => "×",
                    _ => "○",
                };
                let pid = entry
                    .pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "—".into());
                let detail = entry.url.clone().unwrap_or_else(|| entry.command.clone());
                let style = if selected {
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(colors().text)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{marker} {health} "),
                        Style::default().fg(status_color(health)),
                    ),
                    Span::styled(
                        format!(
                            "{} · {} · pid {pid} · {detail}",
                            entry.name,
                            entry.health.label()
                        ),
                        style,
                    ),
                ]))
                .style(style)
            })
            .collect::<Vec<_>>();
        let list_geometry = indexed_list_geometry(
            geometry.processes,
            state.process_entries.len(),
            state.selected_process,
        );
        let mut list_state = ListState::default();
        list_geometry.apply_to_list_state(&mut list_state);
        frame.render_stateful_widget(
            List::new(items)
                .style(Style::default().bg(colors().background))
                .block(surface_block(
                    format!(" PROCESSES · {} ", process_count),
                    colors().accent_bright,
                )),
            geometry.processes,
            &mut list_state,
        );
    }
    let logs = if state.process_logs.trim().is_empty() {
        "Logs follow the selected process · Enter refreshes · Space restart · u Browser · x stop"
            .to_string()
    } else {
        state.process_logs.clone()
    };
    let log_content = panel_content_area(geometry.logs);
    let scrollback = usize::from(state.current_scroll());
    let logs = terminal_log_window(
        &logs,
        usize::from(log_content.width.max(1)),
        usize::from(log_content.height.max(1)),
        scrollback,
    );
    let log_title = if scrollback == 0 {
        " LOGS · follow ".to_string()
    } else {
        format!(" LOGS · {scrollback} back · End tail ")
    };
    render_panel(frame, geometry.logs, log_title, logs, colors().core);
}

fn render_task_list(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let task_count = status_line_count(&state.tasks);
    let task_count_label = if state.snapshot_ready {
        task_count.to_string()
    } else {
        "…".into()
    };
    let guided_empty = state.tasks.trim().is_empty()
        || state
            .tasks
            .trim_start()
            .starts_with("No Core conversations yet.");
    let items = if !state.snapshot_ready {
        vec![ListItem::new(panel_text("Loading workspace snapshot…"))]
    } else if guided_empty {
        vec![ListItem::new(panel_text(
            "No Core conversations yet.\nType in Agent to start one · Ctrl-K for Glass flows",
        ))]
    } else {
        state
            .tasks
            .split("\n\n")
            .take(24)
            .map(|task| {
                let first = task.lines().next().unwrap_or(task);
                let style = Style::default().fg(status_color(first));
                ListItem::new(panel_text(task)).style(style)
            })
            .collect::<Vec<_>>()
    };
    frame.render_widget(
        List::new(items)
            .style(Style::default().bg(colors().background))
            .block(surface_block(
                format!(" TASKS · {task_count_label} "),
                colors().accent_bright,
            )),
        area,
    );
}

fn render_tasks_surface(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    if matches!(
        state.responsive_class(area.width, area.height),
        ResponsiveClass::Compact | ResponsiveClass::Phone
    ) {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(64), Constraint::Min(4)])
            .split(area);
        render_task_list(frame, state, rows[0]);
        render_core_task_graph(frame, state, rows[1]);
        return;
    }
    let rows = if stack_for_phone(state, area) {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(66), Constraint::Percentage(34)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(64), Constraint::Min(46)])
            .split(area)
    };
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(rows[0]);
    render_todo_list(frame, state, split[0]);
    render_task_list(frame, state, split[1]);
    let summary = if !state.snapshot_ready {
        "Loading workspace snapshot…\nTask and todo counts appear after refresh.".into()
    } else {
        let (running, queued, failed) = task_counts(state);
        let wake = state
            .last_crew_wake
            .as_deref()
            .and_then(|wake| wake.lines().next())
            .unwrap_or("no crew wake");
        format!("{running} running\n{queued} queued\n{failed} failed\n{wake}")
    };
    let summary_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(34), Constraint::Min(5)])
        .split(rows[1]);
    render_panel(
        frame,
        summary_rows[0],
        " SUMMARY · GLASS ",
        summary,
        colors().core,
    );
    render_core_task_graph(frame, state, summary_rows[1]);
}

fn core_task_status_by_id<'a>(
    tasks: &'a [super::snapshot::CoreTaskRow],
    id: &str,
) -> Option<&'a str> {
    tasks
        .iter()
        .find(|task| task.id == id)
        .map(|task| task.status.as_str())
}

struct CoreTaskTree<'a> {
    tasks: &'a [super::snapshot::CoreTaskRow],
    children: &'a std::collections::BTreeMap<String, Vec<usize>>,
    selected: usize,
}

fn append_core_task_tree_lines(
    lines: &mut Vec<String>,
    tree: &CoreTaskTree<'_>,
    position: usize,
    prefix: &str,
    connector: &str,
    visiting: &mut Vec<bool>,
) {
    if visiting[position] {
        return;
    }
    visiting[position] = true;
    let task = &tree.tasks[position];
    let marker = if position == tree.selected {
        "›"
    } else {
        " "
    };
    let dependencies = if task.dependencies.is_empty() {
        if task.dependency_count > 0 {
            format!(
                " · waiting on {} {}",
                task.dependency_count,
                if task.dependency_count == 1 {
                    "dependency"
                } else {
                    "dependencies"
                }
            )
        } else {
            String::new()
        }
    } else {
        let labels = task
            .dependencies
            .iter()
            .map(|dependency| {
                core_task_status_by_id(tree.tasks, dependency).map_or_else(
                    || dependency.clone(),
                    |status| format!("{dependency} ({status})"),
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let verb = if task.status.contains("blocked") {
            "BLOCKED BY"
        } else {
            "waiting on"
        };
        format!(" · {verb} {labels}")
    };
    let background = if task.background {
        " · background"
    } else {
        ""
    };
    lines.push(format!(
        "{marker}{prefix}{connector}{} · {} · {}{background}{dependencies}",
        task.id, task.kind, task.status
    ));
    let child_prefix = format!(
        "{prefix}{}",
        if connector == "├─" {
            "│  "
        } else if connector == "└─" {
            "   "
        } else {
            ""
        }
    );
    if let Some(child_positions) = tree.children.get(&task.id) {
        for (child_index, child_position) in child_positions.iter().enumerate() {
            let child_connector = if child_index + 1 == child_positions.len() {
                "└─"
            } else {
                "├─"
            };
            append_core_task_tree_lines(
                lines,
                tree,
                *child_position,
                &child_prefix,
                child_connector,
                visiting,
            );
        }
    }
}

fn core_task_dependency_lines(
    graph: &super::snapshot::CoreTaskGraph,
    selected: usize,
) -> Vec<String> {
    let positions = graph
        .tasks
        .iter()
        .enumerate()
        .map(|(position, task)| (task.id.clone(), position))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut children = std::collections::BTreeMap::<String, Vec<usize>>::new();
    let mut roots = Vec::new();
    for (position, task) in graph.tasks.iter().enumerate() {
        if let Some(parent) = task
            .parent
            .as_ref()
            .filter(|parent| positions.contains_key(*parent))
        {
            children.entry(parent.clone()).or_default().push(position);
        } else {
            roots.push(position);
        }
    }
    let mut lines = Vec::new();
    let mut visiting = vec![false; graph.tasks.len()];
    let tree = CoreTaskTree {
        tasks: &graph.tasks,
        children: &children,
        selected,
    };
    for position in roots {
        append_core_task_tree_lines(&mut lines, &tree, position, "", "", &mut visiting);
    }
    for position in 0..graph.tasks.len() {
        if !visiting[position] {
            append_core_task_tree_lines(&mut lines, &tree, position, "", "", &mut visiting);
        }
    }
    if let Some(task) = graph
        .tasks
        .get(selected.min(graph.tasks.len().saturating_sub(1)))
    {
        let dependencies = if task.dependencies.is_empty() {
            if task.dependency_count > 0 {
                format!(
                    "{} dependency IDs not supplied by Core",
                    task.dependency_count
                )
            } else {
                "none".into()
            }
        } else {
            task.dependencies.join(", ")
        };
        lines.push(format!(
            "Detail selected task · id {} · parent {} · dependencies {}",
            task.id,
            task.parent.as_deref().unwrap_or("none"),
            dependencies
        ));
    }
    lines
}

fn render_core_task_graph(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let graph = state
        .selected_agent
        .as_ref()
        .and_then(|agent| state.agent_conversations.get(agent))
        .and_then(|conversation| conversation.core_task_graph.as_ref());
    let (title, body) = match graph {
        Some(graph) if graph.error.is_some() => (
            " CORE · GC TASKS ".to_string(),
            format!(
                "Refresh failed · {}",
                graph.error.as_deref().unwrap_or("Core request failed")
            ),
        ),
        Some(graph) => {
            let sequence = graph
                .sequence
                .map_or_else(|| "?".into(), |sequence| sequence.to_string());
            let title = format!(
                " CORE · GC TASKS · {}{} ",
                graph.tasks.len(),
                if graph.has_more { "+" } else { "" }
            );
            let mut lines = vec![format!("sequence {sequence} · [/] select durable task")];
            if graph.tasks.is_empty() {
                lines.push("No live durable tasks · / Refresh GC task graph".into());
            } else {
                lines.extend(core_task_dependency_lines(graph, state.core_task_selection));
                if graph.tasks.len() > 32 {
                    lines.push(format!(
                        "… graph input capped at 128 rows; {} shown in this panel",
                        graph.tasks.len().min(32)
                    ));
                }
            }
            (title, lines.join("\n"))
        }
        None => (
            " CORE · GC TASKS ".into(),
            "Not loaded · / Refresh GC task graph".into(),
        ),
    };
    render_panel(frame, area, title, body, colors().accent_bright);
}

fn task_counts(state: &DevTuiState) -> (usize, usize, usize) {
    let running = state
        .tasks
        .lines()
        .filter(|line| line.starts_with("●"))
        .count();
    let queued = state
        .tasks
        .lines()
        .filter(|line| line.starts_with("○"))
        .count();
    let failed = state
        .tasks
        .lines()
        .filter(|line| line.starts_with("×"))
        .count();
    (running, queued, failed)
}

fn render_todo_list(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let items = if !state.snapshot_ready {
        vec![ListItem::new(panel_text("Loading workspace snapshot…"))]
    } else if state.session_todos.items.is_empty() {
        vec![ListItem::new(panel_text(
            "No session todos\nPlan accept or glass.todo.write",
        ))]
    } else {
        state
            .session_todos
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let selected = index == state.selected_todo;
                let mark = match item.status {
                    crate::TodoStatus::Done => "✓",
                    crate::TodoStatus::Active => "●",
                    crate::TodoStatus::Pending => "○",
                };
                let marker = if selected { "›" } else { " " };
                let style = if selected {
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(colors().text)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{marker} {mark} "),
                        Style::default().fg(status_color(mark)),
                    ),
                    Span::styled(format!("{}  {}", item.id, item.title), style),
                ]))
                .style(style)
            })
            .collect()
    };
    let mut list_state = ListState::default();
    if !state.session_todos.items.is_empty() {
        list_state.select(Some(state.selected_todo));
    }
    frame.render_stateful_widget(
        List::new(items)
            .style(Style::default().bg(colors().background))
            .block(surface_block(" TODOS ", colors().accent_bright)),
        area,
        &mut list_state,
    );
}

fn git_entry_status(entry: &crate::git::GitStatusEntry) -> String {
    if entry.untracked {
        "??".into()
    } else {
        format!("{}{}", entry.index_status, entry.worktree_status)
    }
}

fn git_entry_status_color(entry: &crate::git::GitStatusEntry) -> Color {
    if entry.untracked {
        colors().warning
    } else if entry.index_status == 'U' || entry.worktree_status == 'U' {
        colors().error
    } else if entry.index_status != ' ' && entry.worktree_status != ' ' {
        colors().core
    } else if entry.index_status != ' ' {
        colors().success
    } else if entry.worktree_status != ' ' {
        colors().error
    } else {
        colors().muted
    }
}

fn git_change_group(state: &DevTuiState, index: usize) -> &'static str {
    let entry = &state.git_entries[index];
    if state.git_conflicts.contains(&entry.path)
        || entry.index_status == 'U'
        || entry.worktree_status == 'U'
    {
        "Conflicts"
    } else if entry.untracked {
        "Untracked"
    } else if entry.worktree_status != ' ' {
        "Unstaged"
    } else {
        "Staged"
    }
}

fn git_display_rows_for_width(state: &DevTuiState, width: u16) -> Vec<Option<usize>> {
    let mut rows = Vec::new();
    let mut group = "";
    for index in 0..state.git_entries.len() {
        let current = git_change_group(state, index);
        if current != group {
            rows.push(None);
            group = current;
        }
        rows.push(Some(index));
        if width < 56 && state.git_entries[index].original_path.is_some() {
            rows.push(Some(index));
        }
    }
    rows
}

#[cfg(test)]
fn git_display_rows(state: &DevTuiState) -> Vec<Option<usize>> {
    git_display_rows_for_width(state, u16::MAX)
}

fn render_git_file_list(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let rows = git_display_rows_for_width(state, panel_content_area(area).width);
    let mut items = Vec::new();
    if !state.snapshot_ready || rows.is_empty() {
        items.push(ListItem::new(Line::styled(
            if state.snapshot_ready {
                "Working tree clean"
            } else {
                "Loading changes…"
            },
            Style::default().fg(colors().muted),
        )));
    } else {
        for (row, index) in rows.iter().enumerate() {
            let Some(index) = index else {
                let next = rows.get(row + 1).and_then(|i| *i).unwrap_or(0);
                let group = git_change_group(state, next);
                let count = (0..state.git_entries.len())
                    .filter(|i| git_change_group(state, *i) == group)
                    .count();
                items.push(ListItem::new(Line::styled(
                    format!("{group} · {count}"),
                    Style::default()
                        .fg(colors().muted)
                        .add_modifier(Modifier::BOLD),
                )));
                continue;
            };
            let entry = &state.git_entries[*index];
            let selected = *index == state.selected_git_file;
            let continuation = row > 0 && rows[row - 1] == Some(*index);
            if continuation && let Some(original) = &entry.original_path {
                let mut spans = vec![Span::styled("    ← ", Style::default().fg(colors().muted))];
                spans.extend(file_path_spans(
                    original,
                    panel_content_area(area).width.saturating_sub(6),
                    false,
                ));
                items.push(ListItem::new(Line::from(spans)).style(if selected {
                    Style::default().bg(colors().selection)
                } else {
                    Style::default()
                }));
                continue;
            }
            let mixed =
                entry.index_status != ' ' && entry.worktree_status != ' ' && !entry.untracked;
            let mut spans = vec![
                Span::styled(
                    format!("{} ", if selected { "›" } else { " " }),
                    Style::default().fg(colors().accent_bright),
                ),
                Span::styled(
                    format!("{:<2} ", git_entry_status(entry)),
                    Style::default().fg(git_entry_status_color(entry)),
                ),
            ];
            let available = panel_content_area(area).width.saturating_sub(5);
            let badge = if mixed && available > 26 {
                " · staged too"
            } else {
                ""
            };
            spans.extend(file_path_spans(
                &entry.path,
                available.saturating_sub(badge.len() as u16),
                selected,
            ));
            if !badge.is_empty() {
                spans.push(Span::styled(badge, Style::default().fg(colors().core)));
            }
            if panel_content_area(area).width >= 56
                && let Some(original) = &entry.original_path
            {
                let used = Line::from(spans.clone()).width() as u16;
                let room = panel_content_area(area).width.saturating_sub(used);
                if room > 4 {
                    spans.push(Span::styled(
                        format!(" ← {}", path_suffix(original, usize::from(room - 3))),
                        Style::default().fg(colors().muted),
                    ));
                }
            }
            items.push(ListItem::new(Line::from(spans)).style(if selected {
                Style::default().bg(colors().selection)
            } else {
                Style::default()
            }));
        }
    }
    let selected = rows
        .iter()
        .position(|row| *row == Some(state.selected_git_file))
        .unwrap_or(0);
    let geometry = indexed_list_geometry(area, rows.len(), selected);
    let mut selection = ListState::default();
    geometry.apply_to_list_state(&mut selection);
    frame.render_stateful_widget(
        List::new(items)
            .style(Style::default().bg(colors().background))
            .block(surface_block(
                format!(" CHANGES · {} ", state.git_entries.len()),
                colors().accent_bright,
            )),
        area,
        &mut selection,
    );
}

fn render_code_debug(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    use super::code_debug::Panel;
    let debug = &state.code_debug;
    let title = if debug.panel == Some(Panel::Breakpoint) {
        " BREAKPOINT CONDITIONS "
    } else if debug.panel == Some(Panel::Watches) {
        " WATCH EXPRESSIONS "
    } else if debug.panel == Some(Panel::Inspect) {
        " DEBUG INSPECTOR "
    } else {
        " DEBUG ACTIONS "
    };
    let block = surface_block(title, colors().accent_bright);
    let inner = block.inner(area);
    let mut lines = Vec::new();
    if debug.panel == Some(Panel::Breakpoint) {
        lines.push(Line::from(format!(
            "{}:{}",
            debug.condition_path, debug.condition_line
        )));
        lines.push(Line::from("Tab field · Enter save · Esc back"));
        lines.push(Line::from("Ctrl-U clears the selected field"));
        lines.push(Line::from("Condition (empty = always)"));
        lines.push(palette_fixed_line(
            format!(
                "{} {}",
                if debug.hit_field { " " } else { "›" },
                if debug.hit_field {
                    debug.condition.clone()
                } else {
                    super::code_debug::caret_window(
                        &debug.condition,
                        debug.condition_cursor,
                        usize::from(inner.width.saturating_sub(2)).max(1),
                    )
                }
            ),
            inner.width,
            Style::default().fg(colors().accent_bright),
        ));
        lines.push(Line::from("Hit condition (empty = every hit)"));
        lines.push(palette_fixed_line(
            format!(
                "{} {}",
                if debug.hit_field { "›" } else { " " },
                if debug.hit_field {
                    super::code_debug::caret_window(
                        &debug.hit_condition,
                        debug.hit_cursor,
                        usize::from(inner.width.saturating_sub(2)).max(1),
                    )
                } else {
                    debug.hit_condition.clone()
                }
            ),
            inner.width,
            Style::default().fg(colors().accent_bright),
        ));
        if debug.settings_load || debug.settings_pending.is_some() {
            lines.push(Line::from("Working…"));
        }
        if let Some(notice) = &debug.notice {
            let characters: Vec<_> = notice.chars().filter(|c| !c.is_control()).collect();
            for chunk in characters.chunks(usize::from(inner.width).max(1)).take(6) {
                lines.push(
                    Line::from(chunk.iter().collect::<String>())
                        .style(Style::default().fg(colors().muted)),
                );
            }
        }
    } else if debug.panel == Some(Panel::Watches) {
        lines.push(Line::from("a add · Enter edit · x remove"));
        lines.push(Line::from("u/d watch · j/k frame · v locals"));
        lines.push(Line::from("q / Esc back"));
        if let Some(frame) = debug.frames.get(debug.selection) {
            lines.push(palette_fixed_line(
                format!("Frame {}: {}", debug.selection + 1, frame.name),
                inner.width,
                Style::default().fg(colors().accent_bright),
            ));
        }
        if state.code_debug_stop().is_none() {
            lines.push(Line::from(
                "Stop a debug profile to evaluate saved expressions",
            ));
        }
        if let Some(input) = &debug.watch_input {
            lines.push(palette_fixed_line(
                format!("Expression: {input}▏"),
                inner.width,
                Style::default().fg(colors().accent_bright),
            ));
        }
        if debug.settings_load || debug.settings_pending.is_some() || debug.request.is_some() {
            lines.push(Line::from("Working…"));
        }
        if let Some(notice) = &debug.notice {
            lines.push(palette_fixed_line(
                notice,
                inner.width,
                Style::default().fg(colors().muted),
            ));
        }
        let visible = inner.height.saturating_sub(lines.len() as u16) as usize;
        let start = debug
            .watch_selection
            .saturating_sub(visible.saturating_sub(1));
        for (index, expression) in debug
            .options
            .watches
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
        {
            let (state_label, value) = watch_value_label(
                debug
                    .watch_values
                    .iter()
                    .find(|value| &value.expression == expression),
                debug.request.is_some(),
                state.code_debug_stop().is_some(),
            );
            lines.push(palette_fixed_line(
                format!(
                    "{} [{state_label}] {expression} = {value}",
                    if index == debug.watch_selection {
                        "›"
                    } else {
                        " "
                    }
                ),
                inner.width,
                Style::default().fg(if index == debug.watch_selection {
                    colors().accent_bright
                } else {
                    colors().text
                }),
            ));
        }
        if debug.options.watches.is_empty() {
            lines.push(Line::from("No watches · a adds an expression"));
        }
    } else if debug.panel == Some(Panel::Actions) {
        lines.extend([
            Line::from("b  Toggle breakpoint"),
            Line::from("t  Breakpoint conditions"),
            Line::from("w  Watch expressions"),
            Line::from("r  Run and Debug"),
        ]);
        if state.code_debug_stop().is_some() {
            lines.extend([
                Line::from("c  Continue"),
                Line::from("n  Step over"),
                Line::from("i  Step into"),
                Line::from("o  Step out"),
                Line::from("v  Inspect stack and locals"),
            ]);
        }
        lines.push(Line::from("q / Esc  Back"));
    } else {
        lines.push(Line::from(
            "j/k frames · Enter source · w watches · c console · q back",
        ));
        lines.push(Line::from("CALL STACK"));
        let stack_rows = (inner.height / 3).max(1) as usize;
        let start = debug.selection.saturating_sub(stack_rows.saturating_sub(1));
        for (index, row) in debug.frames.iter().enumerate().skip(start).take(stack_rows) {
            let selected = index == debug.selection;
            let style = if selected {
                Style::default()
                    .fg(colors().accent_bright)
                    .bg(colors().selection)
            } else {
                Style::default().fg(colors().text)
            };
            let label = match row.line {
                Some(line) => format!("{} {} · {line}", if selected { "▸" } else { " " }, row.name),
                None => format!("{} {}", if selected { "▸" } else { " " }, row.name),
            };
            lines.push(palette_fixed_line(label, inner.width, style));
        }
        lines.push(Line::from("u/d value · l open · h parent"));
        let heading = debug
            .variable_levels
            .last()
            .map_or("LOCALS", |level| &level.name);
        lines.push(palette_fixed_line(
            heading,
            inner.width,
            Style::default().fg(colors().accent_bright),
        ));
        if let Some(notice) = &debug.notice {
            lines.push(palette_fixed_line(
                notice,
                inner.width,
                Style::default().fg(colors().muted),
            ));
        } else if debug.locals.is_empty() {
            lines.push(Line::from(if debug.variable_levels.is_empty() {
                "No locals reported for this frame"
            } else {
                "No children reported"
            }));
        }
        let visible = usize::from(inner.height).saturating_sub(lines.len());
        let start = debug
            .locals_offset
            .saturating_sub(visible.saturating_sub(1));
        for (index, local) in debug.locals.iter().enumerate().skip(start).take(visible) {
            let selected = index == debug.locals_offset;
            let marker = if local.reference.is_some() { "+" } else { " " };
            let label: String = format!("{marker} {} = {}", local.name, local.value)
                .chars()
                .map(|character| {
                    if character.is_control() {
                        ' '
                    } else {
                        character
                    }
                })
                .collect();
            lines.push(palette_fixed_line(
                label,
                inner.width,
                if selected {
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                } else {
                    Style::default().fg(colors().text)
                },
            ));
        }
    }
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        area,
    );
}

fn render_run_menu(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let menu = &state.run_menu;
    let width = area.width.saturating_sub(4).min(90);
    let supplemental = usize::from(state.focused_editor_dirty)
        + usize::from(
            !menu
                .rows
                .iter()
                .any(|r| matches!(r, super::run_menu::RunTarget::Debug(_))),
        )
        + usize::from(menu.rows.is_empty());
    let height = (menu.rows.len() + supplemental + 2).clamp(4, 18) as u16;
    let height = height.min(area.height.saturating_sub(4).max(1));
    let modal = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let block = glass_tui::theme::workspace::floating(if area.width < 70 {
        " RUN AND DEBUG · Enter · Esc "
    } else {
        " RUN AND DEBUG · Enter select · Esc close "
    });
    let inner = block.inner(modal);
    let mut lines = Vec::new();
    if state.focused_editor_dirty {
        lines.push(palette_fixed_line(
            "Save to run a test at the cursor",
            inner.width,
            Style::default().fg(colors().muted),
        ));
    }
    if !menu
        .rows
        .iter()
        .any(|row| matches!(row, super::run_menu::RunTarget::Debug(_)))
    {
        lines.push(palette_fixed_line(
            "Debug profiles use [dap.NAME.launch] in glass.toml",
            inner.width,
            Style::default().fg(colors().muted),
        ));
    }
    if menu.rows.is_empty() {
        lines.push(Line::from("No project commands or test suites available"));
    }
    let visible = usize::from(inner.height).saturating_sub(lines.len());
    let start = menu.selection.saturating_sub(visible.saturating_sub(1));
    for (index, row) in menu.rows.iter().enumerate().skip(start).take(visible) {
        let selected = index == menu.selection;
        let style = if selected {
            Style::default()
                .fg(colors().accent_bright)
                .bg(colors().selection)
        } else {
            Style::default().fg(colors().text)
        };
        lines.push(palette_fixed_line(
            format!("{} {}", if selected { "▸" } else { " " }, row.label()),
            inner.width,
            style,
        ));
    }
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        modal,
    );
}

fn render_problems(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let view = &state.problems;
    let width = area.width.saturating_sub(4).min(110);
    let height = area.height.saturating_sub(4);
    let modal = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let title = if area.width < 72 {
        if view.refactors {
            " REFACTOR ACTIONS · Esc back "
        } else if view.fixes.is_some() {
            " QUICK FIXES · Esc back "
        } else {
            " PROBLEMS · Esc back "
        }
    } else if view.refactors {
        " REFACTOR ACTIONS · Enter preview · Esc close "
    } else if view.fixes.is_some() {
        " QUICK FIXES · Enter preview · Esc back "
    } else {
        " PROBLEMS · Enter source · a quick fixes · r rerun suite · Esc close "
    };
    let block = floating_block(title, colors().accent_bright);
    let inner = block.inner(modal);
    let mut lines = Vec::new();
    if let Some(notice) = &view.fix_notice {
        lines.push(palette_fixed_line(
            notice,
            inner.width,
            Style::default().fg(colors().warning),
        ));
    }
    if view.fix_pending.is_some() {
        lines.push(Line::from(if view.refactors {
            "Requesting refactor actions from the language server…"
        } else {
            "Requesting quick fixes from the language server…"
        }));
    }
    if let Some(fixes) = &view.fixes {
        lines.push(palette_fixed_line(
            &fixes.path,
            inner.width,
            Style::default().fg(colors().muted),
        ));
        let visible = usize::from(inner.height).saturating_sub(lines.len());
        let start = view.fix_selection.saturating_sub(visible.saturating_sub(1));
        for (index, fix) in fixes.rows.iter().enumerate().skip(start).take(visible) {
            let selected = view.fix_selection == index;
            lines.push(palette_fixed_line(
                format!(
                    "{} {}{}",
                    if selected { "▸" } else { " " },
                    fix.title,
                    match &fix.edit {
                        super::problems::QuickFixEdit::Workspace(preview) =>
                            format!(" · {} files", preview.files.len()),
                        super::problems::QuickFixEdit::File(_) => String::new(),
                    }
                ),
                inner.width,
                if selected {
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                } else {
                    Style::default().fg(colors().text)
                },
            ));
        }
    } else if view.rows.is_empty() {
        lines.push(Line::from(
            "No reported diagnostics or recent test failures",
        ));
    } else {
        let visible = usize::from(inner.height).saturating_sub(lines.len()) / 2;
        let start = view.selection.saturating_sub(visible.saturating_sub(1));
        for (index, row) in view.rows.iter().enumerate().skip(start).take(visible) {
            let is_selected = view.selection == index;
            let color = match row.label {
                "Warning" => colors().muted,
                "Info" => colors().text,
                _ => colors().error,
            };
            let marker = if is_selected { "▸" } else { " " };
            let style = if is_selected {
                Style::default()
                    .fg(colors().accent_bright)
                    .bg(colors().selection)
            } else {
                Style::default().fg(color)
            };
            lines.push(palette_fixed_line(
                format!("{marker} {} · {}", row.label, row.message),
                inner.width,
                style,
            ));
            let location = row
                .location
                .as_ref()
                .map(|(path, line)| format!("{path}:{line}"))
                .or_else(|| row.suite.clone())
                .unwrap_or_default();
            lines.push(palette_fixed_line(
                format!("  {location}"),
                inner.width,
                Style::default().fg(colors().muted),
            ));
        }
    }
    lines.push(palette_fixed_line(
        &state.status,
        inner.width,
        Style::default().fg(colors().muted),
    ));
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        modal,
    );
}

fn render_git_recovery(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let recovery = &state.git_recovery;
    let modal = Rect::new(
        area.x.saturating_add(2),
        area.y.saturating_add(2),
        area.width.saturating_sub(4),
        area.height.saturating_sub(4),
    );
    let block = floating_block(
        if area.width < 72 {
            " GIT RECOVERY · r refresh · Esc "
        } else {
            " GIT RECOVERY · Esc close · F5 refresh "
        },
        colors().accent_bright,
    );
    let inner = block.inner(modal);
    let mut lines = Vec::new();
    if let Some(error) = &recovery.error {
        lines.push(palette_fixed_line(
            error,
            inner.width,
            Style::default().fg(colors().error),
        ));
    }
    let mut content_area = None;
    if recovery.pending.is_some() {
        lines.push(Line::from("Reading Git recovery state…"));
    } else if let Some(data) = &recovery.data {
        let operation = data.operation.map_or(
            "No active merge, rebase, cherry-pick, or revert",
            |operation| operation.command(),
        );
        let actions = if data.operation.is_some() {
            if data.conflicts.is_empty() {
                " · c continue · a abort"
            } else {
                " · a abort"
            }
        } else {
            ""
        };
        lines.push(palette_fixed_line(
            format!("{operation} · {} unresolved{actions}", data.conflicts.len()),
            inner.width,
            Style::default().fg(colors().accent_bright),
        ));
        if let Some(path) = &data.path {
            let index = data
                .conflicts
                .iter()
                .position(|entry| entry == path)
                .unwrap_or(0);
            let prefix = format!("{}/{} ", index + 1, data.conflicts.len());
            if inner.width < 80 {
                lines.push(palette_fixed_line(
                    format!(
                        "{prefix}{}",
                        path_suffix(path, usize::from(inner.width).saturating_sub(prefix.len()))
                    ),
                    inner.width,
                    Style::default().fg(colors().text),
                ));
                lines.push(palette_fixed_line(
                    "f whole file · Enter edit · ↑↓ file",
                    inner.width,
                    Style::default().fg(colors().accent_bright),
                ));
                if data.result.is_some() {
                    lines.push(palette_fixed_line(
                        "w save · s stage saved · Tab version",
                        inner.width,
                        Style::default().fg(colors().muted),
                    ));
                }
            } else {
                lines.push(palette_fixed_line(
                    format!("{prefix}{path} · f whole file · Enter edit · w save · s stage saved"),
                    inner.width,
                    Style::default().fg(colors().text),
                ));
            }
            let regions = data
                .result
                .as_deref()
                .map(crate::git::conflict::conflict_regions);
            let region_text = match &regions {
                Some(Ok(regions)) if !regions.is_empty() => format!(
                    "Conflict {}/{} · [/] region · 2 ours · 3 theirs · b both",
                    recovery.region + 1,
                    regions.len()
                ),
                Some(Ok(_)) => "No conflict regions · review and save the merged result".into(),
                Some(Err(error)) => error.clone(),
                None if inner.width < 80 => "Text unavailable · f whole file".into(),
                None => "Text resolution unavailable for this file".into(),
            };
            lines.push(palette_fixed_line(
                region_text,
                inner.width,
                Style::default().fg(colors().muted),
            ));
            let saved = if data.result.is_none() {
                "unavailable"
            } else if data.result_dirty {
                "UNSAVED"
            } else {
                "saved"
            };
            if inner.width >= 80 || data.result.is_some() {
                lines.push(palette_fixed_line(
                    format!("Merged result {saved} · PgUp/PgDn scroll"),
                    inner.width,
                    Style::default().fg(if data.result_dirty {
                        colors().warning
                    } else {
                        colors().muted
                    }),
                ));
            }
            let top = lines.len().min(usize::from(inner.height)) as u16;
            content_area = Some(Rect::new(
                inner.x,
                inner.y + top,
                inner.width,
                inner.height.saturating_sub(top),
            ));
        }
    }
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        modal,
    );
    if let (Some(data), Some(content)) = (&recovery.data, content_area) {
        let versions = [
            ("Base", data.stages[0].as_deref()),
            ("Ours · current stage 2", data.stages[1].as_deref()),
            ("Theirs · incoming stage 3", data.stages[2].as_deref()),
            ("Merged result", data.result.as_deref()),
        ];
        if inner.width >= 112 && content.height >= 14 {
            let rows = Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(content);
            for (index, (title, text)) in versions.iter().enumerate() {
                let columns =
                    Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                        .split(rows[index / 2]);
                let pane = columns[index % 2];
                let selected = recovery.stage == index;
                let scroll = if selected { recovery.scroll } else { 0 };
                let source = text.unwrap_or("This version has no text file");
                let sanitized: String = source
                    .chars()
                    .map(|ch| {
                        if ch.is_control() && ch != '\n' && ch != '\t' {
                            ' '
                        } else {
                            ch
                        }
                    })
                    .collect();
                frame.render_widget(
                    Paragraph::new(sanitized)
                        .scroll((scroll, 0))
                        .style(Style::default().bg(colors().background))
                        .block(floating_block(
                            format!(" {title} "),
                            if selected {
                                colors().accent_bright
                            } else {
                                colors().muted
                            },
                        )),
                    pane,
                );
            }
        } else {
            let (name, text) = versions[recovery.stage];
            let source = text.unwrap_or("This version has no text file");
            let sanitized: String = source
                .chars()
                .map(|ch| {
                    if ch.is_control() && ch != '\n' && ch != '\t' {
                        ' '
                    } else {
                        ch
                    }
                })
                .collect();
            frame.render_widget(
                Paragraph::new(sanitized)
                    .scroll((recovery.scroll, 0))
                    .style(Style::default().bg(colors().background))
                    .block(floating_block(format!(" {name} "), colors().accent_bright)),
                content,
            );
        }
    }
}

fn blame_group_key(row: &crate::git::blame::BlameLine) -> (Option<&str>, &str, &str) {
    (row.commit.as_deref(), &row.author, &row.summary)
}

fn blame_group_label(row: &crate::git::blame::BlameLine, width: usize) -> String {
    let commit = row.commit.as_deref().map_or("working", |id| &id[..8]);
    let label = if row.summary.is_empty() {
        format!("{commit} {}", row.author)
    } else {
        format!("{commit} {} · {}", row.author, row.summary)
    };
    compact_line(&label, width.max(1) as u16)
}

fn clip_styled_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut remaining = width;
    let mut clipped = Vec::new();
    for span in spans {
        if remaining == 0 {
            break;
        }
        let content = glass_tui::text::clip(&span.content, remaining);
        if content.is_empty() {
            continue;
        }
        remaining = remaining.saturating_sub(glass_tui::text::width(&content));
        clipped.push(Span::styled(content, span.style));
    }
    clipped
}

fn render_git_blame(frame: &mut Frame<'_>, view: &super::git_blame::BlameView, area: Rect) {
    let block = surface_block(
        " GIT BLAME · Enter commit · o source · Esc back ",
        colors().accent_bright,
    );
    let inner = block.inner(area);
    let mut lines = vec![palette_fixed_line(
        &view.path,
        inner.width,
        Style::default().fg(colors().accent_bright),
    )];
    if view.pending.is_some() || view.read_requested {
        lines.push(Line::from("Reading line attribution…"));
    } else if let Some(data) = &view.data {
        lines.push(palette_fixed_line(
            format!(
                "Lines {}–{} of {} · [/] page · r refresh · includes unsaved edits",
                data.start,
                data.start + data.lines.len().saturating_sub(1),
                data.total
            ),
            inner.width,
            Style::default().fg(colors().muted),
        ));
        if let Some(row) = data.lines.get(view.selection) {
            let author = if row.commit.is_none() {
                "Uncommitted"
            } else {
                &row.author
            };
            lines.push(palette_fixed_line(
                format!("Line {} · {author} · {}", row.line, row.summary),
                inner.width,
                Style::default().fg(colors().text),
            ));
        }
        if data.lines.is_empty() {
            lines.push(Line::from("No lines in this file"));
        }
    }
    if let Some(error) = &view.error {
        lines.push(palette_fixed_line(
            error,
            inner.width,
            Style::default().fg(colors().error),
        ));
    }
    if view.pending.is_none()
        && let Some(data) = &view.data
    {
        let count = usize::from(inner.height).saturating_sub(lines.len());
        let start = view.selection.saturating_sub(count.saturating_sub(1));
        let attribution_width = if inner.width >= 96 {
            30
        } else if inner.width >= 72 {
            22
        } else if inner.width >= 48 {
            15
        } else {
            9
        };
        let mut highlighter = super::syntax::SyntaxHighlighter::for_path(&data.path);
        for row in data.lines.iter().take(start) {
            let _ = highlighter.highlight(&row.text, None);
        }
        let mut previous_group = None;
        for (index, row) in data.lines.iter().enumerate().skip(start).take(count) {
            let selected = index == view.selection;
            let group = blame_group_key(row);
            let group_start = previous_group != Some(group);
            previous_group = Some(group);
            let attribution = if group_start {
                blame_group_label(row, attribution_width)
            } else {
                "│".into()
            };
            let prefix = format!("{} {:>5} ", if selected { "▸" } else { " " }, row.line);
            let attribution = format!(
                "{attribution:<attribution_width$} ",
                attribution_width = attribution_width
            );
            let prefix_width = glass_tui::text::width(&(prefix.clone() + &attribution));
            let source_width = usize::from(inner.width).saturating_sub(prefix_width);
            let background = selected.then_some(colors().selection);
            let mut spans = vec![
                Span::styled(
                    prefix,
                    if selected {
                        Style::default().fg(colors().accent_bright)
                    } else {
                        Style::default().fg(colors().muted)
                    },
                ),
                Span::styled(
                    attribution,
                    if group_start {
                        Style::default().fg(colors().accent)
                    } else {
                        Style::default().fg(colors().muted)
                    },
                ),
            ];
            let source = highlighter
                .highlight(&row.text, background)
                .unwrap_or_else(|| {
                    vec![Span::styled(
                        row.text.clone(),
                        Style::default().fg(colors().text),
                    )]
                });
            spans.extend(clip_styled_spans(source, source_width));
            lines.push(palette_fixed_spans(
                spans,
                inner.width,
                if selected {
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                } else {
                    Style::default().fg(colors().text)
                },
            ));
        }
    }
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        area,
    );
}

fn rebase_visual_groups(
    entries: &[crate::git::rebase_plan::RebaseEntry],
) -> (Vec<Option<usize>>, Vec<usize>) {
    let mut targets = vec![None; entries.len()];
    let mut counts = vec![0; entries.len()];
    let mut target = None;
    for (index, entry) in entries.iter().enumerate() {
        match entry.action {
            crate::git::rebase_plan::RebaseAction::Pick
            | crate::git::rebase_plan::RebaseAction::Reword => target = Some(index),
            crate::git::rebase_plan::RebaseAction::Squash
            | crate::git::rebase_plan::RebaseAction::Fixup => {
                targets[index] = target;
                if let Some(target) = target {
                    counts[target] += 1;
                }
            }
            crate::git::rebase_plan::RebaseAction::Drop => {}
        }
    }
    (targets, counts)
}

fn render_git_commit_action(
    frame: &mut Frame<'_>,
    view: &super::git_actions::ActionView,
    area: Rect,
) {
    if let Some(plan) = &view.plan {
        let block = surface_block(
            " REBASE PLAN · selected commit is the base, excluded from the plan ",
            colors().accent_bright,
        );
        let inner = block.inner(area);
        let mut lines = vec![
            palette_fixed_line(
                format!("Base {} · HEAD {}", &plan.base[..12], &plan.head[..12]),
                inner.width,
                Style::default().fg(colors().accent_bright),
            ),
            palette_fixed_line(
                format!("Undo ref {}", plan.backup),
                inner.width,
                Style::default().fg(colors().muted),
            ),
            palette_fixed_line(
                "j/k select · J/K reorder · p pick · s squash · f fixup · r reword · d drop",
                inner.width,
                Style::default().fg(colors().text),
            ),
            Line::from(
                "Enter reviews confirmation · Esc cancels · reword: Ctrl-U clear, Enter finish",
            ),
        ];
        if let Some(error) = &view.notice {
            lines.push(palette_fixed_line(
                error,
                inner.width,
                Style::default().fg(colors().error),
            ));
        }
        if view.pending.is_some() {
            lines.push(Line::from("Applying reviewed rebase plan…"));
        }
        if view.confirming {
            lines.push(Line::from(
                "Rewrite this local history? Y/Enter apply · N/Esc back",
            ));
        }
        if view.editing {
            lines.push(palette_fixed_line(
                format!("Message {}", plan.entries[view.selection].message),
                inner.width,
                Style::default().fg(colors().warning),
            ));
        }
        let visible = usize::from(inner.height).saturating_sub(lines.len());
        let start = view.selection.saturating_sub(visible.saturating_sub(1));
        let (targets, target_counts) = rebase_visual_groups(&plan.entries);
        for (index, entry) in plan.entries.iter().enumerate().skip(start).take(visible) {
            let selected = view.selection == index;
            use crate::git::rebase_plan::RebaseAction;
            let glyph = match entry.action {
                RebaseAction::Pick => "●",
                RebaseAction::Squash => "↧",
                RebaseAction::Fixup => "↧",
                RebaseAction::Reword => "✎",
                RebaseAction::Drop => "×",
            };
            let mut detail = if entry.action == RebaseAction::Reword {
                entry.message.clone()
            } else {
                entry.subject.clone()
            };
            if let Some(target) = targets[index] {
                detail.push_str(&format!(" · into {}", &plan.entries[target].id[..8]));
            }
            if target_counts[index] > 0 {
                detail.push_str(&format!(" · target +{}", target_counts[index]));
            }
            if entry.action == RebaseAction::Drop {
                detail.push_str(" · removed");
            }
            lines.push(palette_fixed_line(
                format!(
                    "{} {} {:<6} {} {}",
                    if selected { "▸" } else { " " },
                    glyph,
                    entry.action.label(),
                    &entry.id[..8],
                    detail
                ),
                inner.width,
                if selected {
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                } else if entry.action == RebaseAction::Drop {
                    Style::default()
                        .fg(colors().muted)
                        .add_modifier(Modifier::CROSSED_OUT)
                } else if matches!(entry.action, RebaseAction::Squash | RebaseAction::Fixup) {
                    Style::default().fg(colors().core)
                } else {
                    Style::default().fg(colors().text)
                },
            ));
        }
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::default().bg(colors().background))
                .block(block),
            area,
        );
        return;
    }
    let block = surface_block(
        " COMMIT ACTION · Enter review confirmation · Esc back ",
        colors().accent_bright,
    );
    let inner = block.inner(area);
    let mut lines = Vec::new();
    if let Some(error) = &view.notice {
        lines.push(palette_fixed_line(
            error,
            inner.width,
            Style::default().fg(colors().error),
        ));
    }
    if view.pending.is_some() {
        lines.push(Line::from(
            "Reading or applying the reviewed Git operation…",
        ));
    }
    if let Some(review) = &view.review {
        lines.push(palette_fixed_line(
            format!(
                "{} {} · HEAD {}",
                review.action.label(),
                &review.commit[..12],
                &review.head[..12]
            ),
            inner.width,
            Style::default().fg(colors().accent_bright),
        ));
        if review.action == crate::git::actions::CommitAction::Amend {
            lines.push(Line::from(
                "Rewrites HEAD with the staged patch below · Tab edits message · Ctrl-U clears",
            ));
        } else if review.action == crate::git::actions::CommitAction::Revert {
            lines.push(Line::from("Creates a new commit reversing the patch below"));
        } else {
            lines.push(Line::from("Applies the patch below as a new commit"));
        }
        lines.push(palette_fixed_line(
            format!(
                "{}Message {}",
                if view.editing { "EDIT " } else { "" },
                view.message
            ),
            inner.width,
            Style::default().fg(colors().text),
        ));
        if view.confirming {
            lines.push(Line::from(
                "Apply this reviewed operation? Y/Enter apply · N/Esc back",
            ));
        }
        let count = usize::from(inner.height).saturating_sub(lines.len());
        for line in review
            .patch
            .lines()
            .skip(usize::from(view.scroll))
            .take(count)
        {
            lines.push(palette_fixed_line(
                line,
                inner.width,
                Style::default().fg(colors().text),
            ));
        }
    }
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        area,
    );
}

fn render_git_sync(frame: &mut Frame<'_>, view: &super::git_sync::View, area: Rect) {
    let block = surface_block(
        " REMOTES · Enter review · f fetch · l pull · p push · u publish · r refresh · Esc back ",
        colors().accent_bright,
    );
    let inner = block.inner(area);
    let mut lines = Vec::new();
    if let Some(snapshot) = &view.snapshot {
        lines.push(Line::from(format!(
            "{} · upstream {} · {}",
            snapshot.branch,
            snapshot.upstream.as_deref().unwrap_or("not set"),
            &snapshot.head[..12]
        )));
        if let Some(target) = snapshot.targets.get(view.selection) {
            lines.push(Line::from(format!(
                "Source {} → destination {}/{}",
                snapshot.branch, target.remote, target.branch
            )));
        }
        lines.push(Line::from(
            "Incoming = remote only · Outgoing = current branch only",
        ));
        if snapshot.truncated {
            lines.push(Line::from(
                "Showing first 128 branches across up to 32 remotes",
            ));
        }
        if snapshot.targets.is_empty() {
            lines.push(Line::from("No remotes configured"));
        }
        let visible = inner.height.saturating_sub(8) as usize;
        let start = view.selection.saturating_sub(visible.saturating_sub(1));
        for (index, target) in snapshot
            .targets
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
        {
            let counts = if target.tip.is_some() {
                format!(
                    "{} incoming · {} outgoing",
                    target.incoming, target.outgoing
                )
            } else {
                "unpublished · u to publish".into()
            };
            let line = Line::from(format!(
                "{} {}/{} · {counts}",
                if index == view.selection { "›" } else { " " },
                target.remote,
                target.branch
            ));
            lines.push(if index == view.selection {
                line.style(Style::default().fg(colors().accent_bright))
            } else {
                line
            });
        }
    }
    if view.pending.is_some() {
        lines.push(Line::from("Working…"));
    }
    if let Some(operation) = view.confirmation {
        lines.push(
            Line::from(format!(
                "{} to the selected destination? y confirm · n cancel",
                operation.label()
            ))
            .style(Style::default().fg(colors().accent_bright)),
        );
    }
    if let Some(notice) = &view.notice {
        lines.push(Line::from(notice.as_str()));
    }
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_git_history(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let history = &state.git_history;
    let width = area.width.saturating_sub(4).min(110);
    let height = area.height.saturating_sub(4);
    let modal = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    if let Some(view) = &history.blame {
        render_git_blame(frame, view, modal);
        return;
    }
    if let Some(view) = &history.actions {
        render_git_commit_action(frame, view, modal);
        return;
    }
    if let Some(stashes) = &history.stashes {
        render_git_stashes(frame, stashes, modal);
        return;
    }
    if let Some(view) = &history.worktrees {
        render_git_worktrees(frame, view, modal, &state.snapshot_root);
        return;
    }
    if let Some(review) = &history.comparison {
        render_git_branch_comparison(frame, history, review, modal);
        return;
    }
    if let Some(view) = &history.sync {
        render_git_sync(frame, view, modal);
        return;
    }
    let title = if area.width < 72 {
        if history.branch_pane {
            " BRANCHES · Esc back "
        } else {
            " HISTORY · Esc back "
        }
    } else if history.branch_pane {
        " GIT BRANCHES · b base · v compare · s stashes · w worktrees "
    } else {
        " GIT HISTORY · Ctrl-U remotes · Ctrl-P pick · Ctrl-R revert · Tab branches "
    };
    let block = floating_block(title, colors().accent_bright);
    let inner = block.inner(modal);
    let mut lines = Vec::new();
    let scope = history.tip.as_deref().unwrap_or("HEAD");
    let heading = if history.branch_pane {
        format!(
            "Base {} · Enter history · c diff against HEAD",
            history.comparison_base.as_deref().unwrap_or("HEAD")
        )
    } else {
        let path = history.path.as_deref().unwrap_or("Repository");
        format!("{scope} · {path} · Filter {}", history.filter)
    };
    lines.push(palette_fixed_line(
        heading,
        inner.width,
        Style::default().fg(colors().accent_bright),
    ));
    let notice_rows = if let Some(notice) = &history.notice {
        let rows = glass_tui::text::wrap_words(notice, usize::from(inner.width));
        let limit = usize::from(inner.height.saturating_sub(4).clamp(1, 3));
        let count = rows.len().min(limit);
        lines.extend(
            rows.into_iter()
                .take(limit)
                .map(|row| Line::styled(row, Style::default().fg(colors().accent_bright))),
        );
        count as u16
    } else {
        0
    };
    let push_row = |lines: &mut Vec<Line<'static>>, row: String, selected: bool| {
        let style = if selected {
            Style::default()
                .fg(colors().accent_bright)
                .bg(colors().selection)
        } else {
            Style::default().fg(colors().text)
        };
        lines.push(palette_fixed_line(
            format!("{}{row}", if selected { "▸ " } else { "  " }),
            inner.width,
            style,
        ));
    };
    if let Some(error) = &history.error {
        lines.push(palette_fixed_line(
            error.lines().next().unwrap_or("History unavailable"),
            inner.width,
            Style::default().fg(colors().error),
        ));
    } else if history.pending.is_some() {
        lines.push(Line::from("Loading Git history…"));
    } else if let Some(data) = &history.data {
        let visible = usize::from(inner.height.saturating_sub(2 + notice_rows));
        if history.branch_pane {
            let start = history.branch.saturating_sub(visible.saturating_sub(1));
            if start == 0 && visible > 0 {
                push_row(
                    &mut lines,
                    "HEAD · current checkout".into(),
                    history.branch == 0,
                );
            }
            for (index, branch) in data
                .branches
                .iter()
                .enumerate()
                .skip(start.saturating_sub(1))
                .take(visible.saturating_sub(usize::from(start == 0)))
            {
                let current = if branch.current { " · current" } else { "" };
                let upstream = branch
                    .upstream
                    .as_ref()
                    .map_or_else(String::new, |name| format!(" · {name}"));
                push_row(
                    &mut lines,
                    format!(
                        "{}  {}{current}{upstream}",
                        &branch.commit[..12],
                        branch.name
                    ),
                    history.branch == index + 1,
                );
            }
        } else {
            let indices = history.commit_indices();
            let limit = if data.truncated { " · latest 200" } else { "" };
            lines.push(Line::from(format!("{} commits{limit}", indices.len())));
            if indices.is_empty() {
                lines.push(Line::from("No matching commits"));
            }
            let narrow = inner.width < 56;
            let detail_rows = if narrow
                && let Some(commit) = indices
                    .get(history.selection)
                    .and_then(|index| data.commits.get(*index))
            {
                let mut added = 0;
                for row in glass_tui::text::wrap(
                    &commit.subject,
                    usize::from(inner.width).saturating_sub(2),
                )
                .into_iter()
                .take(3)
                {
                    lines.push(Line::styled(
                        format!("  {row}"),
                        Style::default().fg(colors().accent_bright),
                    ));
                    added += 1;
                }
                added
            } else {
                0
            };
            let visible = visible.saturating_sub(detail_rows);
            let show_graph = history.filter.is_empty();
            let mut rows = Vec::new();
            let mut selected_row = 0;
            for (row, index) in indices.iter().enumerate() {
                let commit = &data.commits[*index];
                let graph = if show_graph {
                    for lane in commit
                        .graph
                        .iter()
                        .take(commit.graph.len().saturating_sub(1))
                        .take(4)
                    {
                        rows.push(palette_fixed_line(
                            format!("  {lane}"),
                            inner.width,
                            Style::default().fg(colors().muted),
                        ));
                    }
                    commit.graph.last().map_or("", String::as_str)
                } else {
                    ""
                };
                if history.selection == row {
                    selected_row = rows.len();
                }
                let selected = history.selection == row;
                let graph = if narrow {
                    compact_line(graph, 4)
                } else {
                    graph.to_string()
                };
                let prefix = format!("{} {graph} ", if selected { "▸" } else { " " });
                let hash_length = if narrow { 5 } else { 8 };
                let hash = format!("{} ", &commit.id[..commit.id.len().min(hash_length)]);
                let subject = format!(
                    "{}{}",
                    commit.subject,
                    state
                        .git_signing
                        .verified
                        .get(&commit.id)
                        .map_or(String::new(), |label| format!(" · {label}"))
                );
                let room = inner
                    .width
                    .saturating_sub(Line::raw(prefix.as_str()).width() as u16 + hash.len() as u16);
                rows.push(
                    Line::from(vec![
                        Span::styled(prefix, Style::default().fg(colors().accent_bright)),
                        Span::styled(hash, Style::default().fg(colors().muted)),
                        Span::styled(
                            compact_line(&subject, room),
                            Style::default().fg(colors().text),
                        ),
                    ])
                    .style(if selected {
                        Style::default().bg(colors().selection)
                    } else {
                        Style::default()
                    }),
                );
            }
            let start = selected_row
                .saturating_sub(visible / 2)
                .min(rows.len().saturating_sub(visible));
            lines.extend(rows.into_iter().skip(start).take(visible));
        }
    }
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        modal,
    );
}

fn checkout_path_label(root: &str, path: &std::path::Path) -> String {
    let root_path = std::path::Path::new(root);
    if let Ok(relative) = path.strip_prefix(root_path) {
        let relative = relative.display().to_string();
        if !relative.is_empty() {
            return relative;
        }
    }
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

fn render_git_worktrees(
    frame: &mut Frame<'_>,
    view: &super::git_worktrees::WorktreeView,
    area: Rect,
    root: &str,
) {
    let block = surface_block(" GIT WORKTREES ", colors().accent_bright);
    let inner = block.inner(area);
    let mut lines = vec![Line::from(
        "Enter open Glass · n create · d remove · r refresh · Esc back",
    )];
    if let Some(notice) = &view.notice {
        lines.push(palette_fixed_line(
            notice,
            inner.width,
            Style::default().fg(colors().warning),
        ));
    }
    if view.pending.is_some() {
        lines.push(Line::from("Loading worktree operation…"));
    }
    if let Some((_, message)) = &view.confirmation {
        lines.push(palette_fixed_line(
            message,
            inner.width,
            Style::default().fg(colors().warning),
        ));
        lines.push(Line::from("Enter/Y approve · Esc/N cancel"));
    } else if let Some(form) = &view.form {
        lines.push(Line::from("Create in .glass/worktrees · Tab selects field"));
        lines.push(palette_fixed_line(
            format!(
                "Folder · {}{}",
                form.folder,
                if form.branch_field { "" } else { "▏" }
            ),
            inner.width,
            Style::default().fg(if form.branch_field {
                colors().muted
            } else {
                colors().accent_bright
            }),
        ));
        lines.push(palette_fixed_line(
            format!(
                "Branch · {}{}",
                form.branch,
                if form.branch_field { "▏" } else { "" }
            ),
            inner.width,
            Style::default().fg(if form.branch_field {
                colors().accent_bright
            } else {
                colors().muted
            }),
        ));
        lines.push(Line::from(if form.existing_branch {
            "Existing branch · Ctrl-B new branch · Enter review"
        } else {
            "New branch from HEAD · Ctrl-B existing · Enter review"
        }));
    } else if let Some(data) = &view.data {
        if data.truncated {
            lines.push(Line::from("Showing first 64 worktrees"));
        }
        let selected_detail_rows = data
            .rows
            .get(view.selection)
            .map(|row| {
                glass_tui::text::wrap(
                    &row.tree.path.display().to_string(),
                    usize::from(inner.width.saturating_sub(1)).max(1),
                )
                .len()
                .max(1)
            })
            .unwrap_or(1);
        let row_height = 3 + selected_detail_rows;
        let visible = (usize::from(inner.height).saturating_sub(lines.len()) / row_height).max(1);
        let start = view.selection.saturating_sub(visible.saturating_sub(1));
        for (index, row) in data.rows.iter().enumerate().skip(start).take(visible) {
            let selected = view.selection == index;
            let status = if row.tree.locked { " · locked" } else { "" };
            let current = row.tree.path == std::path::Path::new(root);
            let branch = row.tree.branch.as_deref().unwrap_or(if row.tree.bare {
                "bare"
            } else {
                "detached HEAD"
            });
            let style = if selected {
                Style::default()
                    .fg(colors().accent_bright)
                    .bg(colors().selection)
            } else {
                Style::default().fg(colors().text)
            };
            lines.push(palette_fixed_line(
                format!(
                    "{} {branch}{}{}",
                    if selected { "▸" } else { " " },
                    if current { " · current" } else { "" },
                    status
                ),
                inner.width,
                style,
            ));
            let path: String = row
                .tree
                .path
                .display()
                .to_string()
                .chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect();
            let label = checkout_path_label(root, &row.tree.path);
            if selected {
                lines.push(palette_fixed_line(
                    format!("path · {label}"),
                    inner.width,
                    Style::default().fg(colors().muted),
                ));
                for part in
                    glass_tui::text::wrap(&path, usize::from(inner.width.saturating_sub(1)).max(1))
                {
                    lines.push(palette_fixed_line(
                        part,
                        inner.width,
                        Style::default().fg(colors().muted),
                    ));
                }
            } else {
                lines.push(palette_fixed_line(
                    format!("{label} · {path}"),
                    inner.width,
                    Style::default().fg(colors().muted),
                ));
            }
            lines.push(palette_fixed_line(
                &row.status,
                inner.width,
                Style::default().fg(colors().muted),
            ));
        }
    }
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        area,
    );
}

fn render_git_stashes(frame: &mut Frame<'_>, view: &super::git_history::StashView, area: Rect) {
    let title = if view.diff.is_some() {
        format!(
            " STASH DIFF · {} · Esc back ",
            view.entries
                .get(view.selection)
                .map_or("", |entry| entry.reference.as_str())
        )
    } else {
        " GIT STASHES ".into()
    };
    let block = surface_block(title, colors().accent_bright);
    let inner = block.inner(area);
    let mut lines = vec![Line::from(if view.diff.is_some() {
        "↑/↓ scroll · a apply · Esc back"
    } else {
        "Enter diff · a apply · n stash · u include untracked"
    })];
    if let Some((_, message)) = &view.confirmation {
        lines.push(palette_fixed_line(
            message,
            inner.width,
            Style::default().fg(colors().warning),
        ));
        lines.push(Line::from("Enter/Y approve · Esc/N cancel"));
    }
    if let Some(notice) = &view.notice {
        lines.push(palette_fixed_line(
            notice.lines().next().unwrap_or(notice),
            inner.width,
            Style::default().fg(colors().warning),
        ));
    }
    if view.pending.is_some() {
        lines.push(Line::from("Working with Git stashes…"));
    }
    if let Some(diff) = &view.diff {
        let available = usize::from(inner.height).saturating_sub(lines.len());
        lines.extend(
            file_view::render_diff("Stash changes", diff)
                .lines
                .into_iter()
                .skip(usize::from(view.scroll))
                .take(available),
        );
    } else {
        if view.entries.is_empty() && view.pending.is_none() {
            lines.push(Line::from("No stashes"));
        }
        if let Some(stash) = view.entries.get(view.selection) {
            lines.push(palette_fixed_line(
                format!(
                    "Selected {} · {} · {}{}",
                    stash.reference,
                    stash.branch.as_deref().unwrap_or("detached/unknown branch"),
                    stash.created,
                    if stash.includes_untracked {
                        " · includes untracked"
                    } else {
                        ""
                    }
                ),
                inner.width,
                Style::default().fg(colors().accent_bright),
            ));
            lines.push(palette_fixed_line(
                format!("object {} · {}", stash.id, stash.change_summary),
                inner.width,
                Style::default().fg(colors().muted),
            ));
        }
        let visible = usize::from(inner.height).saturating_sub(lines.len());
        let start = view.selection.saturating_sub(visible.saturating_sub(1));
        for (index, stash) in view.entries.iter().enumerate().skip(start).take(visible) {
            let selected = index == view.selection;
            lines.push(palette_fixed_line(
                format!(
                    "{} {}  {}  {}  {}{}  {}",
                    if selected { "▸" } else { " " },
                    stash.reference,
                    stash.created,
                    stash.branch.as_deref().unwrap_or("detached"),
                    stash.change_summary,
                    if stash.includes_untracked {
                        " +untracked"
                    } else {
                        ""
                    },
                    stash.subject
                ),
                inner.width,
                if selected {
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                } else {
                    Style::default().fg(colors().text)
                },
            ));
        }
    }
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(block),
        area,
    );
}

fn render_git_branch_comparison(
    frame: &mut Frame<'_>,
    history: &super::git_history::HistoryBrowser,
    review: &super::git_history::BranchReview,
    modal: Rect,
) {
    use super::git_history::ComparisonPane::*;
    if let Some(source) = &review.source {
        let title = format!(" COMMITTED SOURCE · {} · Esc back ", &source.commit[..12]);
        let body = match &source.result {
            Some(Ok(text)) => file_view::render_editor(&source.path, text, None),
            Some(Err(error)) => Text::from(format!("Could not open {}: {error}", source.path)),
            None => Text::from("Loading committed source…"),
        };
        frame.render_widget(Clear, modal);
        frame.render_widget(
            Paragraph::new(body)
                .scroll((source.scroll, 0))
                .style(Style::default().bg(colors().background))
                .block(surface_block(title, colors().accent_bright)),
            modal,
        );
        return;
    }
    let block = surface_block(" BRANCH COMPARISON ", colors().accent_bright);
    let inner = block.inner(modal);
    let label = format!("{} ← {}", review.base_label, review.target_label);
    let mut lines = vec![palette_fixed_line(
        label,
        inner.width,
        Style::default().fg(colors().accent_bright),
    )];
    match &review.result {
        None => lines.push(Line::from("Loading branch comparison…")),
        Some(Err(error)) => lines.push(palette_fixed_line(
            error,
            inner.width,
            Style::default().fg(colors().error),
        )),
        Some(Ok(result)) => {
            lines.push(Line::from(format!(
                "Base only {} · Target only {}",
                result.base_count, result.target_count
            )));
            let title = match review.pane {
                Files => format!(
                    "Changed files{} · Enter diff · o checkout · s committed source",
                    if result.files_truncated {
                        " (first 500)"
                    } else {
                        ""
                    }
                ),
                Target => format!(
                    "Target commits · showing {} · Enter diff",
                    result.target_commits.len()
                ),
                Base => format!(
                    "Base commits · showing {} · Enter diff",
                    result.base_commits.len()
                ),
            };
            lines.push(Line::from(title));
            lines.push(Line::from("Tab switches files and commits · Esc back"));
            if review.open_checkout.is_some() {
                lines.push(Line::from("Opening checked-out source…"));
            }
            if let Some(error) = &history.error {
                lines.push(palette_fixed_line(
                    error,
                    inner.width,
                    Style::default().fg(colors().error),
                ));
            }
            let rows: Vec<String> = match review.pane {
                Files => {
                    let paths = result
                        .files
                        .iter()
                        .map(|file| file.path.clone())
                        .collect::<Vec<_>>();
                    std::iter::once("All files · cumulative diff from merge base".into())
                        .chain(result.files.iter().map(|file| {
                            let magnitude = match (file.added, file.deleted) {
                                (Some(added), Some(deleted)) => format!("+{added}/-{deleted}"),
                                _ => "binary".into(),
                            };
                            let fixed = file.status.len() + magnitude.len() + 8;
                            let label_width = usize::from(inner.width).saturating_sub(fixed);
                            let path = document_tab_label(&file.path, &paths, label_width.max(8));
                            if let Some(old) = &file.old_path {
                                format!(
                                    "{}  {}  {} ← {}",
                                    file.status,
                                    magnitude,
                                    path,
                                    path_suffix(old, label_width.max(8) / 2)
                                )
                            } else {
                                format!("{}  {}  {}", file.status, magnitude, path)
                            }
                        }))
                        .collect()
                }
                pane => (if pane == Target {
                    &result.target_commits
                } else {
                    &result.base_commits
                })
                .iter()
                .map(|commit| format!("{}  {}", &commit.id[..12], commit.subject))
                .collect(),
            };
            if rows.is_empty() {
                lines.push(Line::from("No unique commits on this side"));
            }
            let visible = usize::from(inner.height).saturating_sub(lines.len());
            let start = review.selection.saturating_sub(visible.saturating_sub(1));
            for (index, row) in rows.into_iter().enumerate().skip(start).take(visible) {
                let row: String = row
                    .chars()
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .collect();
                let selected = index == review.selection;
                lines.push(palette_fixed_line(
                    format!("{} {row}", if selected { "▸" } else { " " }),
                    inner.width,
                    if selected {
                        Style::default()
                            .fg(colors().accent_bright)
                            .bg(colors().selection)
                    } else {
                        Style::default().fg(colors().text)
                    },
                ));
            }
        }
    }
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .style(Style::default().bg(colors().background)),
        modal,
    );
}

fn render_git_diff_panel(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    if let Some(review) = &state.thread_git_review {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(area);
        let head = &review.head[..12];
        let title = if review.comparison {
            " BRANCH DIFF · Esc return "
        } else if state.git_history.open {
            " COMMIT DIFF · Esc return "
        } else {
            " THREAD DIFF · Esc return "
        };
        let (base, diff) = match &review.result {
            Some(Ok(result)) => (
                result.base.as_deref().map_or("empty tree", |id| &id[..12]),
                if result.diff.is_empty() {
                    Text::from(if review.comparison {
                        "Branch tips have identical trees"
                    } else {
                        "This commit has no changes"
                    })
                } else {
                    let label = if review.comparison {
                        "Branch changes"
                    } else {
                        "Commit changes"
                    };
                    file_view::render_diff(label, &result.diff)
                },
            ),
            Some(Err(error)) => (
                "unavailable",
                Text::from(format!("Could not load commit: {error}")),
            ),
            None => ("…", Text::from("Loading Git diff…")),
        };
        frame.render_widget(
            Paragraph::new(format!("Base {base} · Head {head}"))
                .style(Style::default().fg(colors().accent_bright)),
            rows[0],
        );
        let scroll = review
            .scroll
            .min(diff.lines.len().saturating_sub(1).min(u16::MAX as usize) as u16);
        frame.render_widget(
            Paragraph::new(diff)
                .style(Style::default().bg(colors().inset))
                .scroll((scroll, 0))
                .block(surface_block(title, colors().accent_bright))
                .wrap(Wrap { trim: false }),
            rows[1],
        );
        return;
    }
    if !state.snapshot_ready {
        render_panel(
            frame,
            area,
            " DIFF ",
            "Loading workspace snapshot…",
            colors().core,
        );
        return;
    }
    if state.git_diff_open {
        if state.git_diff.starts_with("REVIEW") {
            render_panel(
                frame,
                area,
                " REVIEW ",
                &state.git_diff,
                colors().accent_bright,
            );
            return;
        }
        let path = state.git_diff_path.as_deref().unwrap_or("WORKTREE");
        let side = if state.git_diff_is_staged() {
            "Staged"
        } else {
            "Unstaged"
        };
        if let Some(view) = &state.git_lines {
            let block = surface_block(
                format!(" {side} LINES · Space select · a apply · * all · Esc back "),
                colors().accent_bright,
            );
            let inner = block.inner(area);
            let mut lines = vec![Line::from(format!(
                "{} selected · o old/n new · {path}",
                view.selected.len()
            ))];
            let visible = inner.height.saturating_sub(1) as usize;
            let start = view.cursor.saturating_sub(visible.saturating_sub(1));
            for (index, row) in view.rows.iter().enumerate().skip(start).take(visible) {
                let label = super::git_lines::row_label(
                    row,
                    index == view.cursor,
                    view.selected.contains(&row.row),
                );
                lines.push(palette_fixed_line(
                    label,
                    inner.width,
                    Style::default().fg(if index == view.cursor {
                        colors().accent_bright
                    } else {
                        colors().text
                    }),
                ));
            }
            frame.render_widget(Paragraph::new(lines).block(block), area);
            return;
        }
        let hunks = crate::git::git_hunks(&state.git_diff);
        let (diff, heading) = match state
            .git_hunk
            .and_then(|index| hunks.get(index).map(|range| (index, range)))
        {
            Some((index, range)) => (
                &state.git_diff[range.clone()],
                format!(
                    " {side} · {}/{} · [/] hunk · v lines · a apply · s side ",
                    index + 1,
                    hunks.len()
                ),
            ),
            None => (
                state.git_diff.as_str(),
                if state.git_diff_expanded && area.width < 96 {
                    format!(
                        " {side} · {} · Esc back ",
                        path_suffix(
                            path,
                            usize::from(area.width).saturating_sub(side.len() + 18)
                        )
                    )
                } else {
                    format!(" {side} · {path} · [/] hunk · v lines · s side ")
                },
            ),
        };
        let diff = if diff.is_empty() {
            "No changes on this side"
        } else if area.width < 96 && state.git_hunk.is_none() {
            // The selected path already lives in the title. Start a narrow
            // review at the hunk rather than spending its first screen on
            // repeated diff/index/path metadata. Every hunk remains present.
            diff.find("\n@@").map_or(diff, |start| &diff[start + 1..])
        } else {
            diff
        };
        frame.render_widget(
            Paragraph::new(file_view::render_diff_wrapped(
                path,
                diff,
                panel_content_area(area).width,
            ))
            .style(Style::default().bg(colors().inset))
            .scroll((state.current_scroll(), 0))
            .block(surface_block(heading, colors().accent_bright)),
            area,
        );
        return;
    }
    let Some(path) = state.selected_git_entry().map(|entry| entry.path.as_str()) else {
        render_panel(
            frame,
            area,
            " DIFF ",
            "j/k choose a file\nEnter/d diff · Space stage · c commit · o open",
            colors().core,
        );
        return;
    };
    render_panel(
        frame,
        area,
        " DIFF ",
        format!("{path}\nEnter/d loads the diff · Space stages"),
        colors().core,
    );
}

#[derive(Debug, Clone, Copy)]
struct GitSurfaceGeometry {
    summary: Rect,
    files: Rect,
    diff: Rect,
}

fn git_surface_geometry(state: &DevTuiState, area: Rect) -> GitSurfaceGeometry {
    if state.git_diff_open && state.git_diff_expanded && area.width < 96 {
        return GitSurfaceGeometry {
            summary: Rect::default(),
            files: Rect::default(),
            diff: area,
        };
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(5)])
        .split(area);
    let columns = if stack_for_phone(state, rows[1]) {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
            .split(rows[1])
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(38), Constraint::Min(40)])
            .split(rows[1])
    };
    GitSurfaceGeometry {
        summary: rows[0],
        files: columns[0],
        diff: columns[1],
    }
}

pub(super) fn git_file_list_area(state: &DevTuiState, area: Rect) -> Rect {
    git_surface_geometry(state, area).files
}

pub(super) fn git_file_hit_at(
    state: &DevTuiState,
    area: Rect,
    column: u16,
    row: u16,
) -> Option<usize> {
    if !state.snapshot_ready {
        return None;
    }
    let files = git_file_list_area(state, area);
    let rows = git_display_rows_for_width(state, panel_content_area(files).width);
    let selected = rows
        .iter()
        .position(|row| *row == Some(state.selected_git_file))
        .unwrap_or(0);
    indexed_list_hit(files, rows.len(), selected, column, row)
        .and_then(|index| rows.get(index).copied().flatten())
}

fn render_git_surface(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    if state.thread_git_review.is_some() {
        render_git_diff_panel(frame, state, area);
        return;
    }
    if state.git_diff_open && state.git_diff_expanded && area.width < 96 {
        render_git_diff_panel(frame, state, area);
        return;
    }
    let geometry = git_surface_geometry(state, area);
    let (staged, unstaged, untracked) = state.git_entries.iter().fold(
        (0usize, 0usize, 0usize),
        |(staged, unstaged, untracked), entry| {
            if entry.untracked {
                (staged, unstaged, untracked + 1)
            } else {
                (
                    staged + usize::from(entry.index_status != ' '),
                    unstaged + usize::from(entry.worktree_status != ' '),
                    untracked,
                )
            }
        },
    );
    let change_summary = if !state.snapshot_ready {
        "Loading changes…".into()
    } else if state.git_entries.is_empty() {
        "Working tree clean".into()
    } else {
        let count = state.git_entries.len();
        let mut parts = vec![format!(
            "{count} {}",
            if count == 1 { "file" } else { "files" }
        )];
        for (count, label, compact) in [
            (staged, "staged", "S"),
            (unstaged, "unstaged", "U"),
            (untracked, "untracked", "?"),
            (state.git_conflicts.len(), "conflicts", "!"),
        ] {
            if count > 0 {
                parts.push(if geometry.summary.width < 64 {
                    format!("{compact}:{count}")
                } else {
                    format!("{count} {label}")
                });
            }
        }
        parts.join(" · ")
    };
    let sync = if state.git_ahead > 0 || state.git_behind > 0 {
        format!(" · ↑{} ↓{}", state.git_ahead, state.git_behind)
    } else {
        String::new()
    };
    render_panel(
        frame,
        geometry.summary,
        format!(" GIT{sync} "),
        change_summary,
        colors().core,
    );
    render_git_file_list(frame, state, geometry.files);
    render_git_diff_panel(frame, state, geometry.diff);
}

fn render_debug_surface(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let geometry = debug_surface_geometry(state, area);
    let session_count = state.debug_sessions.len();
    if session_count == 0 {
        render_panel(
            frame,
            geometry.sessions,
            if state.snapshot_ready {
                " DEBUG · 0 ".to_string()
            } else {
                " DEBUG · … ".to_string()
            },
            if state.snapshot_ready {
                "No debugger sessions\nCtrl-K opens Debug actions\nConfigure a DAP adapter before attaching a debuggee".to_string()
            } else {
                "Loading workspace snapshot…".to_string()
            },
            colors().accent_bright,
        );
        render_panel(
            frame,
            geometry.variables,
            " VARIABLES ",
            "Starts after a session is selected",
            colors().accent_bright,
        );
        render_status_list(
            frame,
            geometry.tests,
            " TESTS ",
            &state.tests,
            "No test runs",
        );
        return;
    }
    render_debug_list(
        frame,
        geometry.sessions,
        format!(" DEBUG · {session_count} "),
        &debug_session_lines(state),
        state.debug_pane == super::state::DebugPane::Sessions,
    );
    if let Some(threads) = geometry.threads {
        render_debug_list(
            frame,
            threads,
            " THREADS ",
            &debug_thread_lines(state),
            state.debug_pane == super::state::DebugPane::Threads,
        );
    }
    render_debug_list(
        frame,
        geometry.frames.expect("debug frame panel geometry"),
        " FRAMES ",
        &debug_frame_lines(state),
        state.debug_pane == super::state::DebugPane::Frames,
    );
    if let Some(source) = geometry.source {
        render_panel(
            frame,
            source,
            " SOURCE ",
            debug_source_lines(state).join("\n"),
            colors().accent_bright,
        );
    }
    render_panel(
        frame,
        geometry.variables,
        " VARIABLES ",
        debug_variable_lines(
            state,
            usize::from(panel_content_area(geometry.variables).width),
        )
        .join("\n"),
        colors().accent_bright,
    );
    render_status_list(
        frame,
        geometry.tests,
        " TESTS ",
        &state.tests,
        "No test runs",
    );
}

fn debug_source_lines(state: &DevTuiState) -> Vec<String> {
    let Some(frame) = state.selected_debug_frame() else {
        return vec!["Select a stack frame to inspect source".into()];
    };
    let (Some(path), Some(target)) = (frame.path.as_deref(), frame.line) else {
        return vec![format!("{} · no source location", frame.name)];
    };
    let mut lines = vec![format!("{path}:{target}")];
    let relative = std::path::Path::new(path)
        .strip_prefix(&state.snapshot_root)
        .ok()
        .and_then(|path| path.to_str())
        .unwrap_or(path)
        .to_string();
    let content = if relative == state.focused_editor_path {
        Some(state.focused_editor_content.clone())
    } else {
        match state.ws() {
            Ok(ws) => ws.project().buffer_or_file_content(&relative).ok(),
            Err(error) if error.contains("workspace busy") => {
                lines.push("Loading source · workspace is busy".into());
                return lines;
            }
            Err(_) => None,
        }
    };
    let Some(content) = content else {
        lines.push("Source is unavailable in the workspace".into());
        return lines;
    };
    let first = target.saturating_sub(2).max(1);
    let last = target + 2;
    for (index, text) in content.lines().enumerate() {
        let number = index as u64 + 1;
        if !(first..=last).contains(&number) {
            continue;
        }
        let text: String = text.chars().filter(|c| !c.is_control()).take(240).collect();
        lines.push(format!(
            "{} {:>4} {}",
            if number == target { '›' } else { ' ' },
            number,
            text
        ));
    }
    lines
}

fn debug_variable_lines(state: &DevTuiState, width: usize) -> Vec<String> {
    if let Some(notice) = &state.debug_variables_notice {
        vec![notice.clone()]
    } else if state.debug_variables.is_empty() {
        if state.debug_scopes.is_empty() {
            vec!["Enter a frame to load scopes".into()]
        } else {
            state
                .debug_scopes
                .iter()
                .map(|scope| format!("◆ {}", scope.name))
                .collect()
        }
    } else {
        state
            .debug_variables
            .iter()
            .take(24)
            .flat_map(|variable| {
                glass_tui::text::wrap_words(
                    &format!("{} = {}", variable.name, variable.value),
                    width.max(1),
                )
            })
            .take(96)
            .collect()
    }
}

fn debug_session_lines(state: &DevTuiState) -> Vec<String> {
    if state.debug_sessions.is_empty() {
        return vec![
            "No debugger sessions".into(),
            "Ctrl-K opens Debug actions".into(),
        ];
    }
    state
        .debug_sessions
        .iter()
        .enumerate()
        .map(|(index, session)| {
            let marker = if index == state.selected_debug_session {
                "›"
            } else {
                " "
            };
            format!(
                "{marker} {} · {} · pid {} · {} bp · {} watch",
                session.name,
                session.state.label(),
                session.pid,
                session.breakpoints,
                session.watches
            )
        })
        .collect()
}

fn debug_thread_lines(state: &DevTuiState) -> Vec<String> {
    if state.debug_threads.is_empty() {
        return vec!["Enter a session to load threads".into()];
    }
    state
        .debug_threads
        .iter()
        .enumerate()
        .map(|(index, thread)| {
            let marker = if index == state.selected_debug_thread {
                "›"
            } else {
                " "
            };
            format!("{marker} {} · id {}", thread.name, thread.id)
        })
        .collect()
}

fn debug_frame_lines(state: &DevTuiState) -> Vec<String> {
    if state.debug_frames.is_empty() {
        return vec!["Enter a thread to load frames".into()];
    }
    state
        .debug_frames
        .iter()
        .enumerate()
        .map(|(index, frame)| {
            let marker = if index == state.selected_debug_frame {
                "›"
            } else {
                " "
            };
            format!(
                "{marker} {}{}",
                frame.name,
                frame
                    .path
                    .as_deref()
                    .map(|path| {
                        format!(
                            " · {path}{}",
                            frame
                                .line
                                .map(|line| format!(":{line}"))
                                .unwrap_or_default()
                        )
                    })
                    .unwrap_or_default()
            )
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
struct DebugSurfaceGeometry {
    sessions: Rect,
    threads: Option<Rect>,
    frames: Option<Rect>,
    source: Option<Rect>,
    variables: Rect,
    tests: Rect,
}

fn debug_surface_geometry(state: &DevTuiState, area: Rect) -> DebugSurfaceGeometry {
    if state.debug_sessions.is_empty() {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(8), Constraint::Min(6)])
            .split(area);
        let bottom = if stack_for_phone(state, area) {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(rows[1])
        } else {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(58), Constraint::Min(18)])
                .split(rows[1])
        };
        return DebugSurfaceGeometry {
            sessions: rows[0],
            threads: None,
            frames: None,
            source: None,
            variables: bottom[0],
            tests: bottom[1],
        };
    }
    if stack_for_phone(state, area) {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(15),
                Constraint::Percentage(18),
                Constraint::Percentage(27),
                Constraint::Percentage(30),
                Constraint::Percentage(10),
            ])
            .split(area);
        return DebugSurfaceGeometry {
            sessions: rows[0],
            threads: None,
            frames: Some(rows[1]),
            source: Some(rows[2]),
            variables: rows[3],
            tests: rows[4],
        };
    }
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(30),
            Constraint::Percentage(44),
            Constraint::Percentage(26),
        ])
        .split(area);
    let navigation = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(34),
            Constraint::Percentage(33),
            Constraint::Percentage(33),
        ])
        .split(columns[0]);
    let inspection = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(70), Constraint::Percentage(30)])
        .split(columns[2]);
    DebugSurfaceGeometry {
        sessions: navigation[0],
        threads: Some(navigation[1]),
        frames: Some(navigation[2]),
        source: Some(columns[1]),
        variables: inspection[0],
        tests: inspection[1],
    }
}

pub(super) fn debug_session_area(state: &DevTuiState, area: Rect) -> Rect {
    debug_surface_geometry(state, area).sessions
}

pub(super) fn debug_session_hit_at(
    state: &DevTuiState,
    area: Rect,
    column: u16,
    row: u16,
) -> Option<usize> {
    if state.debug_sessions.is_empty() {
        return None;
    }
    let panel = debug_session_area(state, area);
    let inner = panel_content_area(panel);
    if inner.width == 0 || inner.height == 0 || column < inner.x || column >= inner.right() {
        return None;
    }
    let rendered_lines = panel_text(&debug_session_lines(state).join("\n")).lines;
    if rendered_lines
        .iter()
        .any(|line| line.width() > usize::from(inner.width))
    {
        return None;
    }
    let index = usize::from(row.checked_sub(inner.y)?);
    (row < inner.bottom() && index < state.debug_sessions.len()).then_some(index)
}

fn render_debug_list(
    frame: &mut Frame<'_>,
    area: Rect,
    title: impl Into<String>,
    lines: &[String],
    focused: bool,
) {
    let color = if focused {
        colors().accent_bright
    } else {
        colors().muted
    };
    render_panel(frame, area, title, lines.join("\n"), color);
}

fn more_phone_layout(state: &DevTuiState, area: Rect) -> bool {
    matches!(
        state.responsive_class(area.width, area.height),
        ResponsiveClass::Phone
    ) && area.width < 80
}

#[derive(Debug, Clone, Copy)]
struct MoreSurfaceGeometry {
    phone: bool,
    narrow: bool,
    summary: Rect,
    core: Rect,
    experiments: Option<Rect>,
    routes: Rect,
}

fn more_surface_geometry(state: &DevTuiState, area: Rect) -> MoreSurfaceGeometry {
    let phone = more_phone_layout(state, area);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(if phone { 3 } else { 5 }),
            Constraint::Min(5),
        ])
        .split(area);
    if phone {
        let columns = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(7)])
            .split(rows[1]);
        MoreSurfaceGeometry {
            phone,
            narrow: true,
            summary: rows[0],
            core: columns[0],
            experiments: None,
            routes: columns[1],
        }
    } else {
        let narrow = area.width < 60;
        let columns = if narrow {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Percentage(38),
                    Constraint::Percentage(31),
                    Constraint::Percentage(31),
                ])
                .split(rows[1])
        } else {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(34),
                    Constraint::Percentage(33),
                    Constraint::Min(24),
                ])
                .split(rows[1])
        };
        MoreSurfaceGeometry {
            phone,
            narrow,
            summary: rows[0],
            core: columns[0],
            experiments: Some(columns[1]),
            routes: columns[2],
        }
    }
}

fn more_route_scroll(selected: usize, viewport_height: usize) -> usize {
    let viewport_height = viewport_height.max(1);
    selected.saturating_sub(viewport_height.saturating_sub(1))
}

#[derive(Debug, Clone, Copy)]
pub(super) struct MoreRouteGeometry {
    pub panel: Rect,
    pub content: Rect,
    pub scroll_offset: usize,
}

fn more_route_geometry(state: &DevTuiState, panel: Rect) -> MoreRouteGeometry {
    let content = panel_content_area(panel);
    let scroll_offset = more_route_scroll(state.selected_more, usize::from(content.height));
    MoreRouteGeometry {
        panel,
        content,
        scroll_offset,
    }
}

pub(super) fn more_route_hit_geometry(state: &DevTuiState, screen: Rect) -> MoreRouteGeometry {
    let surface = surface_area(state, screen);
    more_route_geometry(state, more_surface_geometry(state, surface).routes)
}

pub(crate) fn more_route_at(state: &DevTuiState, column: u16, row: u16) -> Option<usize> {
    if state.surface != DevSurface::More {
        return None;
    }
    let area = Rect::new(
        0,
        0,
        state.terminal_width.max(1),
        state.terminal_height.max(1),
    );
    let route = more_route_hit_geometry(state, area);
    if column < route.content.x
        || column >= route.content.right()
        || row < route.content.y
        || row >= route.content.bottom()
    {
        return None;
    }
    let index = usize::from(row - route.content.y).saturating_add(route.scroll_offset);
    (index < DevTuiState::more_route_actions().len()).then_some(index)
}

fn render_more_surface(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let geometry = more_surface_geometry(state, area);
    let route_geometry = more_route_geometry(state, geometry.routes);
    let phone = geometry.phone;
    let narrow = geometry.narrow;
    let kernel_count = status_line_count(&state.kernels);
    let latest_result = state
        .more_result
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(str::trim);
    let summary = if !state.snapshot_ready {
        "Loading workspace snapshot…".to_string()
    } else if phone {
        latest_result.map_or_else(
            || {
                format!(
                    "{} skills · {} tools · {kernel_count} kernels",
                    state.snapshot_skills_count, state.snapshot_tools_count
                )
            },
            |result| format!("LAST {result}"),
        )
    } else {
        format!(
            "{} skills · {} tools · {kernel_count} kernels\n{}\nCOCKPIT {}",
            state.snapshot_skills_count,
            state.snapshot_tools_count,
            latest_result
                .map(|result| format!("LAST {result}"))
                .unwrap_or_else(|| activity_summary(state)),
            state.private_cockpit_status(),
        )
    };
    let summary = compact_multiline(&summary, geometry.summary.width.saturating_sub(4));
    render_panel(
        frame,
        geometry.summary,
        " SERVICES ",
        summary,
        colors().accent_bright,
    );
    if phone {
        let core_content = compact_multiline(
            &if state.snapshot_ready {
                format!(
                    "{}\n{}\n{}\n{}",
                    state
                        .agent_readiness
                        .lines()
                        .next()
                        .unwrap_or("Glass Core unavailable"),
                    agent_progress(state),
                    state.experiments.lines().next().unwrap_or("No experiments"),
                    state.replay.lines().next().unwrap_or("No replay"),
                )
            } else {
                "Loading workspace snapshot…".to_string()
            },
            geometry.core.width.saturating_sub(4),
        );
        render_panel(
            frame,
            geometry.core,
            " CORE · WORKSPACE ",
            core_content,
            colors().core,
        );
        let route_content = compact_multiline(
            &more_route_lines(state).join("\n"),
            route_geometry.content.width,
        );
        let route_title = format!(
            " ROUTES · {}/{} ",
            state.selected_more + 1,
            DevTuiState::more_route_actions().len()
        );
        render_scrolled_panel(
            frame,
            route_geometry.panel,
            route_title,
            route_content,
            colors().warning,
            route_geometry.scroll_offset,
        );
        return;
    }
    let core_content = compact_multiline(
        &if state.snapshot_ready {
            format!(
                "{}\n{}\n{kernel_count} kernels",
                state
                    .agent_readiness
                    .lines()
                    .next()
                    .unwrap_or("Glass Core unavailable"),
                agent_progress(state),
            )
        } else {
            "Loading workspace snapshot…".to_string()
        },
        geometry.core.width.saturating_sub(4),
    );
    render_panel(frame, geometry.core, " CORE ", core_content, colors().core);
    let experiments_content = compact_multiline(
        &more_experiment_content(state),
        geometry
            .experiments
            .expect("non-phone More layout has an experiments panel")
            .width
            .saturating_sub(4),
    );
    let experiments_area = geometry
        .experiments
        .expect("non-phone More layout has an experiments panel");
    render_panel(
        frame,
        experiments_area,
        " EXPERIMENTS ",
        experiments_content,
        colors().accent_bright,
    );
    let installed_harnesses = state
        .harnesses
        .lines()
        .filter(|line| line.starts_with("●"))
        .take(4)
        .collect::<Vec<_>>()
        .join("\n");
    let mut routes = more_route_lines(state);
    if !narrow {
        routes.push(String::new());
        routes.push("Harness catalog".into());
        routes.push(if installed_harnesses.is_empty() {
            "none detected".into()
        } else {
            installed_harnesses
        });
    }
    let routes_content = compact_multiline(&routes.join("\n"), route_geometry.content.width);
    render_scrolled_panel(
        frame,
        route_geometry.panel,
        " ROUTES ",
        routes_content,
        colors().warning,
        route_geometry.scroll_offset,
    );
}

fn more_experiment_content(state: &DevTuiState) -> String {
    let mut lines = state
        .experiments
        .lines()
        .take(6)
        .map(str::to_string)
        .collect::<Vec<_>>();
    if lines.is_empty() {
        lines.push("No experiments".into());
    }
    if let Some(recommended) = state
        .experiment_comparison
        .as_ref()
        .and_then(|comparison| comparison.recommended.as_deref())
    {
        lines.push(format!("recommended {recommended}"));
    }
    lines.push(format!(
        "replay {}",
        state.replay.lines().next().unwrap_or("idle")
    ));
    lines.join("\n")
}

fn more_route_lines(state: &DevTuiState) -> Vec<String> {
    DevTuiState::more_route_actions()
        .iter()
        .enumerate()
        .map(|(index, action)| {
            let marker = if index == state.selected_more {
                "›"
            } else {
                " "
            };
            format!("{marker} {}", action.label)
        })
        .collect()
}

fn render_surface(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let active = overlay::active_overlay(state);
    if active == Some(ActiveOverlay::CommandCenterMenu) {
        let search_index = state.surface_actions().len();
        let quit_index = state.quit_menu_index();
        let items = state
            .surface_actions()
            .iter()
            .enumerate()
            .map(|(index, action)| {
                let selected = index == state.menu_selection;
                let unavailable = !state.surface_action_available(*action);
                let item_style = if unavailable {
                    Style::default().fg(colors().muted).bg(if selected {
                        colors().selection
                    } else {
                        colors().background
                    })
                } else if selected {
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(colors().text)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        if unavailable {
                            "× "
                        } else if selected {
                            "› "
                        } else {
                            "  "
                        },
                        Style::default()
                            .fg(if unavailable {
                                colors().muted
                            } else {
                                colors().accent
                            })
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(action.label, item_style),
                ]))
                .style(item_style)
            })
            .chain(std::iter::once({
                let selected = state.menu_selection == search_index;
                let item_style = if selected {
                    Style::default()
                        .fg(colors().accent_bright)
                        .bg(colors().selection)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(colors().text)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        if selected { "› " } else { "  " },
                        Style::default()
                            .fg(colors().accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("Search commands", item_style),
                ]))
                .style(item_style)
            }))
            .chain(std::iter::once({
                let selected = state.menu_selection == quit_index;
                let item_style = if selected {
                    Style::default()
                        .fg(colors().on_accent)
                        .bg(colors().warning)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(colors().warning)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        if selected { "› " } else { "  " },
                        Style::default()
                            .fg(colors().warning)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("Quit", item_style),
                ]))
                .style(item_style)
            }))
            .collect::<Vec<_>>();
        let selected_description = if state.menu_selection == search_index {
            "Search every Glass route by root command.".to_string()
        } else if state.menu_selection == quit_index {
            "Close the TUI after an explicit quit confirmation.".to_string()
        } else {
            state
                .surface_actions()
                .get(state.menu_selection)
                .map(|action| {
                    state
                        .surface_action_unavailable_reason(*action)
                        .map(|reason| format!("Unavailable · {reason}"))
                        .unwrap_or_else(|| action.description.to_string())
                })
                .unwrap_or_else(|| "Choose an action.".to_string())
        };
        let selected_available = state
            .surface_actions()
            .get(state.menu_selection)
            .is_none_or(|action| state.surface_action_available(*action));
        let run_hint = if selected_available {
            "Enter run · Esc close"
        } else {
            "Unavailable · Esc close"
        };
        let example = command::palette_example(state.surface);
        let geometry = command_menu_geometry(state, area);
        let mut menu_state = ListState::default()
            .with_offset(geometry.scroll_offset)
            .with_selected(Some(state.menu_selection));
        frame.render_stateful_widget(
            List::new(items)
                .style(Style::default().bg(colors().background))
                .block(command_menu_list_block(state.surface)),
            geometry.list_area,
            &mut menu_state,
        );
        if geometry.details_area.height > 0 {
            frame.render_widget(
                Paragraph::new(panel_text(&format!(
                    "{}\n{}\n{}",
                    selected_description, example, run_hint,
                )))
                .style(Style::default().fg(colors().text))
                .block(
                    Block::default()
                        .title(" DETAILS ")
                        .title_style(
                            Style::default()
                                .fg(colors().accent)
                                .add_modifier(Modifier::BOLD),
                        )
                        .borders(Borders::ALL)
                        .border_type(BorderType::Plain)
                        .border_style(Style::default().fg(colors().border))
                        .bg(colors().background)
                        .padding(Padding::horizontal(1)),
                )
                .wrap(Wrap { trim: false }),
                geometry.details_area,
            );
        }
        return;
    }
    if active == Some(ActiveOverlay::BrowserTargetPicker) {
        frame.render_widget(
            Paragraph::new(panel_text(&state.browser_target_picker_view()))
                .style(Style::default().fg(colors().text))
                .block(
                    Block::default()
                        .title(" TARGETS ")
                        .title_style(
                            Style::default()
                                .fg(colors().accent_bright)
                                .add_modifier(Modifier::BOLD),
                        )
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(Style::default().fg(colors().accent))
                        .bg(colors().background)
                        .padding(Padding::horizontal(1)),
                )
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }
    if let Some(offer) = state
        .browser_recovery
        .as_ref()
        .filter(|_| active == Some(ActiveOverlay::BrowserRecovery))
    {
        let actions = offer
            .actions()
            .iter()
            .map(|(key, description)| format!("[{key}] {description}"))
            .collect::<Vec<_>>()
            .join("\n");
        frame.render_widget(
            Paragraph::new(panel_text(&format!(
                "RECOVER\nport {}\n{}\n{}\n{}",
                offer.port,
                offer.guidance(),
                offer.reason,
                actions
            )))
            .style(Style::default().fg(colors().text))
            .block(
                Block::default()
                    .title(" RECOVERY ")
                    .title_style(
                        Style::default()
                            .fg(colors().warning)
                            .add_modifier(Modifier::BOLD),
                    )
                    .borders(Borders::ALL)
                    .border_type(BorderType::Plain)
                    .border_style(Style::default().fg(colors().warning))
                    .bg(colors().background)
                    .padding(Padding::horizontal(1)),
            )
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }
    if let Some(pending) = state
        .pending_confirmation
        .as_ref()
        .filter(|_| active == Some(ActiveOverlay::MutationConfirmation))
    {
        let card = confirmation_card_area(area, &pending.summary);
        frame.render_widget(Clear, card);
        frame.render_widget(
            Paragraph::new(panel_text(&format!(
                "DECISION\n{}\n\nEnter/Y approve · Esc/N deny",
                pending.summary
            )))
            .style(Style::default().fg(colors().text))
            .block(
                Block::default()
                    .title(" REVIEW MUTATION ")
                    .title_style(
                        Style::default()
                            .fg(colors().warning)
                            .add_modifier(Modifier::BOLD),
                    )
                    .borders(Borders::ALL)
                    .border_type(BorderType::Plain)
                    .border_style(Style::default().fg(colors().warning))
                    .bg(colors().background)
                    .padding(Padding::horizontal(1)),
            )
            .wrap(Wrap { trim: false })
            .scroll((pending.scroll, 0)),
            card,
        );
        return;
    }
    match state.surface {
        DevSurface::Agent => render_agent_surface(frame, state, area),
        DevSurface::Code => render_code_surface(frame, state, area),
        DevSurface::App => render_app_surface(frame, state, area),
        DevSurface::Terminal => render_terminal_surface(frame, state, area),
        DevSurface::Tasks => render_tasks_surface(frame, state, area),
        DevSurface::Git => render_git_surface(frame, state, area),
        DevSurface::Debug => render_debug_surface(frame, state, area),
        DevSurface::More => render_more_surface(frame, state, area),
    }
}

/// Paint an ANSI half-block browser frame into a bounded visual plane.
fn draw_ansi_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    pane: &glass_browser::tui::live_view::AnsiPane,
) {
    if pane.columns == 0 || pane.rows == 0 || area.width < 2 || area.height < 2 {
        return;
    }
    let frame_block = surface_block(" VISUAL PLANE · live pixels ", colors().accent_bright);
    frame.render_widget(frame_block, area);
    let inner = visual_pixel_area(area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    for (row_index, row_cells) in pane.cells.chunks(pane.columns as usize).enumerate() {
        let y = inner.y + row_index as u16;
        if y >= inner.bottom() {
            break;
        }
        for (column_index, cell) in row_cells.iter().enumerate() {
            let x = inner.x + column_index as u16;
            if x >= inner.right() {
                break;
            }
            if let Some(target) = frame.buffer_mut().cell_mut((x, y)) {
                target.set_char('▀');
                target.set_fg(Color::Rgb(cell.top.red, cell.top.green, cell.top.blue));
                target.set_bg(Color::Rgb(
                    cell.bottom.red,
                    cell.bottom.green,
                    cell.bottom.blue,
                ));
            }
        }
    }
}
fn last_conversation_preview(state: &DevTuiState) -> String {
    state
        .conversation_entries_view()
        .into_iter()
        .rev()
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|entry| {
            let label = match entry.kind {
                super::projection::ConversationKind::User => "YOU",
                super::projection::ConversationKind::Assistant => "AGENT",
                super::projection::ConversationKind::Alert => "ALERT",
                super::projection::ConversationKind::Error => "ERR",
                super::projection::ConversationKind::System => "SYS",
            };
            format!("{label} {}", entry.text.lines().next().unwrap_or_default())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_context(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    if state.surface == DevSurface::Agent {
        render_agent_workspace_context(frame, state, area);
        return;
    }
    let (label, content) = match state.surface {
        DevSurface::Agent => ("WORKSPACE", "Use the workspace".into()),
        DevSurface::Code => {
            let chat = if state.composer_mode {
                last_conversation_preview(state)
            } else {
                String::new()
            };
            let content = if state.focused_editor_path.is_empty() {
                format!("{} files\nCtrl-L ask", state.files.len())
            } else {
                format!(
                    "{}{}\nline {}\nCtrl-L ask{}",
                    if state.focused_editor_dirty {
                        "● "
                    } else {
                        ""
                    },
                    state.focused_editor_path,
                    state.focused_editor_line,
                    if chat.is_empty() {
                        String::new()
                    } else {
                        format!("\n{chat}")
                    }
                )
            };
            ("CODE", content)
        }
        DevSurface::App => {
            let browser = state.browser_workspace.state();
            let selected = browser.selected().map(|entity| {
                let index = browser
                    .entities
                    .iter()
                    .position(|candidate| candidate.reference == entity.reference)
                    .map_or(0, |index| index + 1);
                if index == 0 {
                    format!("{} · {}", entity.name, entity.role)
                } else {
                    format!("[{index}] {} · {}", entity.name, entity.role)
                }
            });
            (
                "BROWSER",
                format!(
                    "{}\n{}\n{}\nCtrl-L ask · C comment",
                    selected.unwrap_or_else(|| "no selection".into()),
                    browser.connection_label(),
                    browser.focus_label()
                ),
            )
        }
        DevSurface::Terminal => (
            "TERMINAL",
            state
                .processes
                .lines()
                .next()
                .unwrap_or("no processes")
                .to_string(),
        ),
        DevSurface::Tasks => {
            let (running, queued, failed) = task_counts(state);
            (
                "TASKS",
                format!("{running} running\n{queued} queued\n{failed} failed"),
            )
        }
        DevSurface::Git => (
            "GIT",
            state
                .selected_git_entry()
                .map(|entry| entry.path.clone())
                .unwrap_or_else(|| "no changed files".into()),
        ),
        DevSurface::More => (
            "SERVICES",
            format!(
                "{} skills\n{} tools\n{} kernels",
                state.snapshot_skills_count,
                state.snapshot_tools_count,
                status_line_count(&state.kernels)
            ),
        ),
        DevSurface::Debug => (
            "DEBUG",
            state
                .selected_debug_session()
                .map(|session| format!("{} · {}", session.name, session.state.label()))
                .unwrap_or_else(|| "no session · a starts".into()),
        ),
    };
    frame.render_widget(
        Paragraph::new(panel_text(&content))
            .style(Style::default().fg(colors().text).bg(colors().background))
            .block(surface_block(
                format!(" CONTEXT · {label} "),
                colors().accent,
            ))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn input_spans(
    prefix: &str,
    prefix_style: Style,
    input: &str,
    cursor: usize,
    width: u16,
) -> Vec<Span<'static>> {
    let (before, after) = input_preview(input, cursor, width);
    vec![
        Span::styled(prefix.to_string(), prefix_style),
        Span::styled(before, Style::default().fg(colors().text)),
        Span::styled("▌", Style::default().fg(colors().accent_bright)),
        Span::styled(after, Style::default().fg(colors().text)),
    ]
}

fn input_preview(input: &str, cursor: usize, width: u16) -> (String, String) {
    let cursor = cursor.min(input.len());
    let cursor = if glass_tui::text::is_grapheme_boundary(input, cursor) {
        cursor
    } else {
        glass_tui::text::prev_grapheme_boundary(input, cursor)
    };
    let max_input = usize::from(width.max(8)).saturating_sub(1);
    if glass_tui::text::width(input) <= max_input {
        return (input[..cursor].to_string(), input[cursor..].to_string());
    }

    // Reserve the two viewport ellipses, then allocate terminal cells rather
    // than scalar characters. Rebalancing keeps cursor context useful when the
    // caret is near either end without ever cutting a grapheme.
    let window = max_input.saturating_sub(2).max(1);
    let mut before_capacity = window / 2;
    let mut after_capacity = window - before_capacity;
    let before_source = &input[..cursor];
    let after_source = &input[cursor..];
    let mut before_text = grapheme_suffix_cells(before_source, before_capacity);
    let mut after_text = glass_tui::text::clip(after_source, after_capacity);
    let before_used = glass_tui::text::width(&before_text);
    if before_used < before_capacity {
        after_capacity += before_capacity - before_used;
        after_text = glass_tui::text::clip(after_source, after_capacity);
    }
    let after_used = glass_tui::text::width(&after_text);
    if after_used < after_capacity {
        before_capacity += after_capacity - after_used;
        before_text = grapheme_suffix_cells(before_source, before_capacity);
    }

    let truncated_before = before_text.len() < before_source.len();
    let truncated_after = after_text.len() < after_source.len();
    if truncated_before {
        before_text.insert(0, '…');
    }
    if truncated_after {
        after_text.push('…');
    }
    (before_text, after_text)
}

fn grapheme_suffix_cells(text: &str, limit: usize) -> String {
    let clusters = glass_tui::text::graphemes(text).collect::<Vec<_>>();
    let mut used = 0usize;
    let mut suffix = Vec::new();
    for cluster in clusters.into_iter().rev() {
        if cluster.chars().all(char::is_control) {
            continue;
        }
        let cells = glass_tui::text::grapheme_width(cluster);
        if used.saturating_add(cells) > limit {
            break;
        }
        used += cells;
        suffix.push(cluster);
    }
    suffix.reverse();
    suffix.concat()
}

fn status_style(state: &DevTuiState) -> Style {
    let status = state.status.to_ascii_lowercase();
    if status.contains("error")
        || status.contains("failed")
        || status.contains("denied")
        || status.contains("cancelled")
    {
        Style::default().fg(colors().error)
    } else if status.contains("confirm")
        || status.contains("approval")
        || status.contains("required")
    {
        Style::default().fg(colors().warning)
    } else if status.contains("working")
        || status.contains("loading")
        || status.contains("running")
        || status.contains("sending")
        || status.contains("opening")
        || status.contains("pending")
        || matches!(
            overlay::active_overlay(state),
            Some(ActiveOverlay::Composer | ActiveOverlay::CommandPalette)
        )
    {
        Style::default().fg(colors().accent_bright)
    } else {
        Style::default().fg(colors().muted)
    }
}

// Build the exact visual rows once per projection. Explicit wrapping keeps the
// cursor and row budget consistent with wide graphemes and multiline pastes.
fn composer_visual_rows(state: &DevTuiState, width: u16) -> (Vec<Line<'static>>, usize) {
    let capacity = usize::from(width.saturating_sub(2)).max(1);
    let mut rows = vec![Line::default()];
    let mut used = 0;
    let mut offset = 0;
    let cursor = state.composer_cursor.min(state.composer_input.len());
    let mut cursor_row = 0;
    let mut marked = false;
    for (index, part) in state.composer_input.split('\n').enumerate() {
        if index > 0 {
            rows.push(Line::default());
            used = 0;
            offset += 1;
        }
        let mut push = |symbol: &str, is_cursor: bool| {
            let cells = Span::raw(symbol).width();
            if used + cells > capacity && used > 0 {
                rows.push(Line::default());
                used = 0;
            }
            if is_cursor {
                cursor_row = rows.len() - 1;
            }
            let style = Style::default().fg(if is_cursor {
                colors().accent_bright
            } else {
                colors().text
            });
            let row = rows.last_mut().expect("composer row");
            if let Some(span) = row.spans.last_mut().filter(|s| s.style == style) {
                span.content.to_mut().push_str(symbol);
            } else {
                row.spans.push(Span::styled(symbol.to_owned(), style));
            }
            used += cells;
        };
        let line = Line::raw(part);
        for grapheme in line.styled_graphemes(Style::default()) {
            if !marked && cursor >= offset && cursor < offset + grapheme.symbol.len() {
                push("▌", true);
                marked = true;
            }
            push(grapheme.symbol, false);
            offset += grapheme.symbol.len();
        }
        if !marked && cursor == offset {
            push("▌", true);
            marked = true;
        }
    }
    (rows, cursor_row)
}

fn composer_input_lines(state: &DevTuiState, width: u16, height: u16) -> Vec<Line<'static>> {
    let (rows, cursor_row) = composer_visual_rows(state, width);
    let visible = usize::from(height).max(1);
    let start = cursor_row.saturating_sub(visible.saturating_sub(1));
    rows.into_iter()
        .skip(start)
        .take(visible)
        .enumerate()
        .map(|(i, mut row)| {
            let prefix = if i == 0 {
                if start > 0 { "… " } else { "> " }
            } else {
                "  "
            };
            row.spans.insert(
                0,
                Span::styled(
                    prefix,
                    Style::default()
                        .fg(colors().accent_bright)
                        .add_modifier(Modifier::BOLD),
                ),
            );
            row
        })
        .collect()
}

fn agent_status_line(state: &DevTuiState, width: u16) -> Line<'static> {
    let (presence, approval) = agent_presence(state);
    let failed = matches!(status_glyph(state).0, "×");
    let glyph = if failed {
        "×"
    } else if presence == "Working" {
        "◐"
    } else {
        "●"
    };
    let glyph_color = if failed {
        colors().error
    } else if presence == "Working" {
        colors().accent_bright
    } else {
        colors().success
    };
    let default_status = matches!(
        state.status.as_str(),
        "Glass Agent idle"
            | "Ready · describe a coding task"
            | "Workspace ready · type to chat · / commands · Ctrl-P files"
            | "Agent ready for a prompt"
            | "agent ready for a prompt"
            | "Glass Agent working"
            | "Glass Agent waiting"
    ) || state.status.starts_with("Core available · type to chat")
        || state
            .status
            .starts_with("Core setup required · type / for Core commands");
    let mut label = match (presence, approval) {
        ("Working", true) => "Working · approval needed",
        ("Working", false) => "Working · follow-up ready",
        ("Idle", true) => "Idle · approval needed",
        _ => "Idle · Enter sends",
    }
    .to_string();
    if !default_status && !state.status.trim().is_empty() {
        let available = width.saturating_sub(3);
        if !approval
            && glass_tui::text::width(&format!("{label} · {}", state.status))
                > usize::from(available)
        {
            label = presence.into();
        }
        let detail_width = available
            .saturating_sub(glass_tui::text::width(&label) as u16)
            .saturating_sub(3);
        label.push_str(" · ");
        label.push_str(&compact_line(&state.status, detail_width));
    }

    Line::from(vec![
        Span::styled(
            format!(" {glyph} "),
            Style::default()
                .fg(glyph_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            compact_line(&label, width.saturating_sub(3)),
            Style::default().fg(if approval {
                colors().warning
            } else {
                colors().muted
            }),
        ),
    ])
}

fn render_status(frame: &mut Frame<'_>, state: &DevTuiState, area: Rect) {
    let (glyph, glyph_color) = status_glyph(state);
    let active = overlay::active_overlay(state);
    let lines = if active == Some(ActiveOverlay::Composer) {
        let mut lines = composer_input_lines(
            state,
            area.width.saturating_sub(2),
            area.height.saturating_sub(2),
        );
        if state.surface == DevSurface::Agent {
            for line in &mut lines {
                for span in &mut line.spans {
                    span.style = span.style.bg(colors().current_line);
                }
            }
            lines.push(agent_status_line(state, area.width.saturating_sub(2)));
        } else {
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {glyph} "),
                    Style::default()
                        .fg(glyph_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    compact_line(&state.status, area.width.saturating_sub(5)),
                    status_style(state),
                ),
            ]));
        }
        lines
    } else if active == Some(ActiveOverlay::FilePicker) {
        vec![
            Line::from(input_spans(
                " file: ",
                Style::default()
                    .fg(colors().accent_bright)
                    .add_modifier(Modifier::BOLD),
                &state.file_picker_query,
                state.file_picker_cursor,
                area.width.saturating_sub(8),
            )),
            status_line(state, area.width.saturating_sub(2)),
        ]
    } else if active == Some(ActiveOverlay::CommandPalette) {
        let (prefix, input, cursor, hint) = match navigation_value(state) {
            Some(address) => (
                "URL: ",
                address,
                navigation_cursor(state, address),
                "  Enter navigate · Esc cancel",
            ),
            None => (
                ": ",
                state.command_input.as_str(),
                state.command_cursor,
                if state.command_input.trim().is_empty() {
                    "  ↑↓ select · Enter run · type only to filter"
                } else {
                    "  Enter runs typed command · Esc cancel"
                },
            ),
        };
        let mut spans = input_spans(
            prefix,
            Style::default().fg(colors().accent_bright),
            input,
            cursor,
            area.width.saturating_sub(8),
        );
        spans.push(Span::styled(hint, Style::default().fg(colors().muted)));
        vec![Line::from(spans)]
    } else {
        vec![status_line(state, area.width.saturating_sub(2))]
    };

    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(colors().background))
            .block(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(Style::default().fg(colors().border))
                    .padding(Padding::horizontal(1)),
            )
            .wrap(Wrap { trim: true }),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::state::BrowserDialogPrompt;
    use glass_browser::cli::args::TuiLayout;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn file_labels_keep_distinguishing_names_and_unicode_within_cell_budget() {
        let path = "src/日本語/reporting/customer_invoice_batch_07.py";
        for width in 1..=90 {
            let spans = file_path_spans(path, width, true);
            let line = Line::from(spans.clone());
            assert!(line.width() <= usize::from(width));
            if width >= 12 {
                assert!(line.to_string().contains("batch_07.py"));
            }
            assert_eq!(spans[0].style.fg, Some(colors().text));
            if spans.len() > 1 {
                assert_eq!(spans[1].style.fg, Some(colors().muted));
            }
        }
    }

    #[test]
    fn short_editor_chrome_preserves_source_space_and_visible_state() {
        let mut state = state(TuiLayout::Auto);
        state.surface = DevSurface::Code;
        state.code_edit_mode = true;
        state.focused_editor_path = "src/customer_invoice_batch_07.py".into();
        state.focused_editor_content = "def subtotal(items):\n    return sum(items)\n".into();
        state.focused_editor_dirty = true;
        state.editor_engine.mode = EditorMode::Insert;
        for (width, height) in [(42, 12), (42, 20), (80, 24), (110, 34)] {
            let rows = fullscreen_editor_rows_single(&state, Rect::new(0, 0, width, height), true);
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(output.contains("batch_07.py"), "{output}");
            assert!(output.contains("UNSAVED"), "{output}");
            assert!(output.contains("INSERT"), "{output}");
            assert!(output.contains("subtotal"), "{output}");
            if height == 12 {
                assert!(rows[1].height >= 8);
            }
            assert!(
                !output.contains('┌') && !output.contains('└'),
                "panes should use dividers: {output}"
            );
        }
    }

    #[test]
    fn compact_document_tabs_leave_cursor_coordinates_visible() {
        let mut state = state(TuiLayout::Auto);
        state.surface = DevSurface::Code;
        state.code_edit_mode = true;
        state.focused_editor_path = "src/main.rs".into();
        state.focused_editor_content = "fn main() {}\n".into();
        state.focused_editor_line = 1;
        state.focused_editor_column = 4;
        state.editor_layout.documents = vec![
            super::super::editor_layout::Document::test("src/helper.rs", false),
            super::super::editor_layout::Document::test("src/main.rs", false),
        ];
        for (width, height) in [(42, 20), (58, 24), (80, 24)] {
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(output.contains("Ln 1 · Col 4"), "{output}");
            assert!(output.contains("main.rs"), "{output}");
            assert!(output.contains("fn main()"), "{output}");
            if width < 72 {
                assert!(output.contains("Files 2/2"), "{output}");
            }
        }
        let rows = fullscreen_editor_rows_single(&state, Rect::new(0, 0, 42, 12), true);
        assert_eq!(rows[0].height, 1);
        assert!(rows[1].height >= 8);
    }

    #[test]
    fn phone_git_history_prioritizes_and_reveals_the_selected_subject() {
        let mut state = state(TuiLayout::Mobile);
        state.git_history.open = true;
        let subject = "Fix invoice tax exemption rules";
        state.git_history.data = Some(crate::git::GitHistory {
            branches: Vec::new(),
            head: None,
            branch: None,
            commits: vec![
                crate::git::GitHistoryCommit {
                    id: "abcdef1234567890abcdef1234567890abcdef12".into(),
                    graph: vec!["*".into()],
                    subject: "unselected baseline".into(),
                },
                crate::git::GitHistoryCommit {
                    id: "1234567890abcdef1234567890abcdef12345678".into(),
                    graph: vec!["*".into()],
                    subject: subject.into(),
                },
            ],
            truncated: false,
        });
        state.git_history.selection = 1;
        let output = rendered_lines(&state, 42, 20).join("\n");
        let compact: String = output.chars().filter(|c| !c.is_whitespace()).collect();
        let wanted: String = subject.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(compact.contains(&wanted), "{output}");
        assert!(output.contains("12345"), "{output}");
        assert_eq!(state.git_history.selection, 1);
    }

    #[test]
    fn debugger_keeps_stopped_source_beside_frame_locals() {
        let (mut state, root) = overlay_state();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/invoice_service.py"),
            "one\ntwo\nthree\ntotal = sum(items)\nfive\n",
        )
        .unwrap();
        state
            .ws_mut()
            .unwrap()
            .project_mut()
            .open_buffer("src/invoice_service.py", crate::development::Actor::local())
            .unwrap();
        state.refresh_editor_projection();
        state.surface = DevSurface::Debug;
        state.debug_sessions = vec![crate::tui::state::DebugSessionRow {
            name: "debugpy".into(),
            state: crate::debugger::DebugSessionState::Stopped,
            pid: 9,
            breakpoints: 1,
            watches: 0,
        }];
        state.debug_threads = vec![crate::tui::state::DebugThreadRow {
            id: 1,
            name: "main".into(),
        }];
        state.debug_frames = vec![crate::tui::state::DebugFrameRow {
            id: 12,
            name: "invoice_service".into(),
            path: Some("src/invoice_service.py".into()),
            line: Some(4),
        }];
        state.debug_variables = vec![crate::tui::state::DebugVariableRow {
            name: "items".into(),
            value: "[alpha, beta, omega]".into(),
            reference: None,
        }];
        let desktop = rendered_lines(&state, 110, 34).join("\n");
        assert!(desktop.contains("SOURCE"), "{desktop}");
        assert!(desktop.contains("src/invoice_service.py"), "{desktop}");
        assert!(desktop.contains(":4"), "{desktop}");
        assert!(desktop.contains("total ="), "{desktop}");
        assert!(desktop.contains("sum(items)"), "{desktop}");
        assert!(desktop.contains("VARIABLES"), "{desktop}");
        assert!(desktop.contains("alpha"), "{desktop}");

        let workspace_handle = state.workspace.clone();
        let guard = workspace_handle.try_lock().unwrap();
        let busy = rendered_lines(&state, 110, 34).join("\n");
        assert!(busy.contains("sum(items)"), "{busy}");
        assert!(busy.contains("alpha"), "{busy}");
        assert!(!busy.contains("Source is unavailable"), "{busy}");
        drop(guard);

        state.layout = TuiLayout::Auto;
        let narrow = rendered_lines(&state, 42, 20).join("\n");
        assert!(narrow.contains("src/invoice_service.py"), "{narrow}");
        assert!(narrow.contains(":4"), "{narrow}");
        for token in ["alpha", "beta", "omega"] {
            assert!(narrow.contains(token), "{token} missing: {narrow}");
        }
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mutation_confirmation_is_a_bounded_decision_card_with_scrolling() {
        let mut state = state(TuiLayout::Desktop);
        let (call, context) = state
            .tool_request(
                "glass.process.start",
                serde_json::json!({"name":"invoice-preview","command":["python","-u","tools/preview.py"]}),
                true,
            )
            .unwrap();
        state.pending_confirmation = Some(crate::tui::state::PendingConfirmation {
            call,
            context,
            summary: "Tool: glass.process.start
name: invoice-preview
command: python -u tools/preview.py"
                .into(),
            scroll: 0,
        });
        let desktop = rendered_lines(&state, 110, 34);
        let text = desktop.join("\n");
        assert!(text.contains("REVIEW MUTATION"), "{text}");
        assert!(text.contains("invoice-preview"), "{text}");
        assert!(text.contains("python -u tools/preview.py"), "{text}");
        assert_eq!(text.matches("REVIEW MUTATION").count(), 1, "{text}");
        assert!(!desktop[0].trim().is_empty(), "{text}");
        assert!(!desktop[33].trim().is_empty(), "{text}");

        let narrow = rendered_lines(&state, 42, 20).join("\n");
        assert!(narrow.contains("invoice-preview"), "{narrow}");
        assert!(narrow.contains("Enter/Y approve"), "{narrow}");

        let pending = state.pending_confirmation.as_mut().unwrap();
        pending.summary = (0..30)
            .map(|n| format!("detail {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        pending.scroll = 12;
        let scrolled = rendered_lines(&state, 110, 34).join("\n");
        assert!(!scrolled.contains("detail 0"), "{scrolled}");
        assert!(scrolled.contains("detail 12"), "{scrolled}");
    }

    #[test]
    fn language_results_keep_completions_and_selected_grouped_locations_visible() {
        use super::super::code_assist::Candidate;
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Code;
        state.focused_editor_path = "src/invoice.rs".into();
        state.code_assist.open = true;
        state.code_assist.rows = ["format", "foo(value)"]
            .into_iter()
            .map(|label| Candidate {
                label: label.into(),
                detail: String::new(),
                item: serde_json::json!({}),
                group: None,
            })
            .collect();
        for (width, height) in [(42, 12), (42, 20), (100, 30)] {
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(output.contains("format"), "{output}");
            assert!(output.contains("foo(value)"), "{output}");
        }
        state.code_assist.selection = 1;
        state.code_assist.rows[1].detail = "Call foo with a value.".into();
        for (width, height) in [(42, 12), (42, 20), (100, 30)] {
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(output.contains("foo(value)"), "{output}");
            if height >= 20 {
                assert!(output.contains("Call foo with a value."), "{output}");
            }
        }
        state.code_assist.rows = (1..=8)
            .map(|line| Candidate {
                label: format!("{line}:4 · target_{line}"),
                detail: "Selected source context".into(),
                item: serde_json::json!({}),
                group: Some("src/helper.rs".into()),
            })
            .collect();
        state.code_assist.selection = 7;
        for (width, height) in [(42, 12), (42, 20), (100, 30)] {
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(output.contains("8:4 · target_8"), "{output}");
            assert!(output.contains("src/helper.rs"), "{output}");
        }
    }

    #[test]
    fn language_assistance_is_bounded_and_leaves_source_context_visible() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Code;
        state.focused_editor_path = "src/invoice.rs".into();
        state.focused_editor_content = "fn invoice_total() {\n    subtotal()\n}\n".into();
        state.code_assist.open = true;
        state.code_assist.rows = vec![crate::tui::code_assist::Candidate {
            label: "sum".into(),
            detail: String::new(),
            item: serde_json::json!({}),
            group: None,
        }];
        let desktop = rendered_lines(&state, 110, 34);
        let desktop_text = desktop.join("\n");
        assert!(desktop_text.contains("sum"), "{desktop_text}");
        assert!(!desktop_text.contains("Documentation"), "{desktop_text}");
        assert!(
            !desktop[0].trim().is_empty(),
            "top context missing: {desktop_text}"
        );
        assert!(
            !desktop[33].trim().is_empty(),
            "bottom context missing: {desktop_text}"
        );

        let narrow = rendered_lines(&state, 42, 20).join("\n");
        assert!(narrow.contains("LANGUAGE"), "{narrow}");
        assert!(narrow.contains("Esc"), "{narrow}");
        assert!(narrow.contains("sum"), "{narrow}");

        state.code_assist.rows[0].detail = (0..30)
            .map(|n| format!("documentation line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let bounded = rendered_lines(&state, 110, 34).join("\n");
        assert!(bounded.contains("documentation line 0"), "{bounded}");
        assert!(!bounded.contains("documentation line 29"), "{bounded}");
    }

    fn state(layout: TuiLayout) -> DevTuiState {
        let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("glass-dev-tui-{}-{sequence}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='x'\nversion='0.1.0'\n",
        )
        .unwrap();
        let mut state = DevTuiState::open(root, layout).unwrap();
        // Render tests use a deterministic resident runtime status.
        state.agent_readiness = "✓ Ready · test runtime".into();
        state.status = "Ready · describe a coding task".into();
        state
    }

    #[test]
    fn growing_code_workspace_preserves_source_width_and_hides_empty_review() {
        let (mut state, root) = overlay_state();
        state.layout = TuiLayout::Auto;
        state.surface = DevSurface::Code;
        state.lsp = "python · ready".into();
        let mut previous = 0;
        for width in 72..=180 {
            let screen = Rect::new(0, 0, width, 36);
            let body = screen_geometry(&state, screen);
            let code = code_surface_geometry(&state, body.surface);
            assert!(code.editor.width >= previous, "source shrank at {width}");
            assert!(code.collaboration.is_none());
            previous = code.editor.width;
        }
        state.code_structure.outline = true;
        let screen = Rect::new(0, 0, 124, 36);
        let editor = code_editor_area(&state, surface_area(&state, screen));
        let (_, dock) = super::super::code_structure::areas(&state, editor);
        assert!(dock.y > screen.y);
        assert!(dock.bottom() < screen.bottom());
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn document_tabs_distinguish_duplicate_parents_and_keep_unique_names_compact() {
        let mut state = state(TuiLayout::Desktop);
        state.editor_layout.documents = vec![
            super::super::editor_layout::Document::test("src/payments/service.py", false),
            super::super::editor_layout::Document::test("src/refunds/service.py", false),
            super::super::editor_layout::Document::test("src/payments/invoice.py", false),
        ];
        state.focused_editor_path = "src/payments/service.py".into();
        let (tabs, _) = editor_document_tabs(&state, 110);
        let text = tabs
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(text.contains("service.py · payments"), "{text}");
        assert!(text.contains("service.py · refunds"), "{text}");
        assert!(text.contains("invoice.py"), "{text}");
        assert!(!text.contains("invoice.py · payments"), "{text}");
    }

    #[test]
    fn document_tab_overflow_includes_the_active_document() {
        let mut state = state(TuiLayout::Desktop);
        state.editor_layout.documents = std::iter::once(
            super::super::editor_layout::Document::test("src/payments/service.py", false),
        )
        .chain((0..6).map(|index| {
            super::super::editor_layout::Document::test(
                &format!("src/payments/invoice_batch_{index}.py"),
                false,
            )
        }))
        .chain(std::iter::once(
            super::super::editor_layout::Document::test("src/refunds/service.py", true),
        ))
        .collect();
        let active = state.editor_layout.documents.len() - 1;
        state.focused_editor_path = "src/refunds/service.py".into();
        state.focused_editor_dirty = true;
        let (tabs, targets) = editor_document_tabs(&state, 78);
        let text = tabs
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(text.contains("service.py · refunds"), "{text}");
        assert!(text.contains('●'), "{text}");
        assert!(
            targets.iter().any(|(_, _, index)| *index == Some(active)),
            "active document missing from targets: {targets:?}"
        );
    }

    #[test]
    fn file_search_distinguishes_duplicates_and_highlights_unicode_matches() {
        let paths: Vec<String> = vec![
            "src/payments/service.py".into(),
            "src/refunds/service.py".into(),
            "東京/課金.py".into(),
        ];
        for path in &paths {
            let spans = file_search_spans(
                path,
                32,
                true,
                &paths,
                if path.ends_with(".py") && path.contains("service") {
                    "service.py"
                } else {
                    "課金"
                },
            );
            let line = Line::from(spans);
            assert!(line.width() <= 32);
            assert!(
                line.spans
                    .iter()
                    .any(|s| s.style.add_modifier.contains(Modifier::UNDERLINED))
            );
            let text = line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>();
            if path.contains("payments") {
                assert!(text.contains("payments"));
            }
            if path.contains("refunds") {
                assert!(text.contains("refunds"));
            }
        }
    }

    #[test]
    fn collapsed_file_tree_shows_one_directory_row_and_keeps_siblings_visible() {
        let mut state = state(TuiLayout::Mobile);
        state.snapshot_ready = true;
        state.surface = DevSurface::Code;
        state.files = vec![
            "billing/invoice.py".into(),
            "billing/refund.py".into(),
            "reporting/daily.py".into(),
            "reporting/monthly.py".into(),
            "src/main.rs".into(),
        ];
        state.selected_file = 2;
        state.file_browser.collapsed_dirs.insert("reporting".into());
        let output = rendered(&state, 42, 20);
        assert!(output.contains("reporting · 2 files"), "{output}");
        assert!(
            output.contains("invoice.py") || output.contains("refund.py"),
            "billing remains expanded: {output}"
        );
        assert!(!output.contains("daily.py"), "{output}");
        assert!(!output.contains("monthly.py"), "{output}");
    }

    #[test]
    fn idle_surfaces_have_one_next_action_and_routine_status_is_stable() {
        let (mut state, root) = overlay_state();
        state.layout = TuiLayout::Auto;
        state.snapshot_ready = true;
        state.surface = DevSurface::Terminal;
        state.process_entries.clear();
        let output = rendered(&state, 42, 20);
        assert!(output.contains("No managed processes yet"));
        assert!(!output.contains(" LOGS "));
        state.surface = DevSurface::App;
        let output = rendered(&state, 42, 20);
        assert!(output.contains("No page open"));
        assert!(!output.contains("--tui-live"));
        state.surface = DevSurface::Code;
        state.focused_editor_path = "a.py".into();
        state.status = "Language service · python".into();
        let stable = workspace_status_label(&state);
        state.refresh_latency_ms = 999;
        assert_eq!(workspace_status_label(&state), stable);
        state.status = "Error: could not save buffer".into();
        assert_eq!(workspace_status_label(&state), state.status);
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn git_group_headers_do_not_select_files_and_file_rows_keep_their_identity() {
        let (mut state, root) = overlay_state();
        state.snapshot_ready = true;
        state.surface = DevSurface::Git;
        state.git_entries = vec![
            crate::git::GitStatusEntry {
                path: "a.rs".into(),
                original_path: None,
                index_status: ' ',
                worktree_status: 'M',
                untracked: false,
            },
            crate::git::GitStatusEntry {
                path: "b.rs".into(),
                original_path: None,
                index_status: 'M',
                worktree_status: ' ',
                untracked: false,
            },
            crate::git::GitStatusEntry {
                path: "c.rs".into(),
                original_path: None,
                index_status: '?',
                worktree_status: '?',
                untracked: true,
            },
        ];
        let area = Rect::new(0, 0, 80, 24);
        let files = git_file_list_area(&state, area);
        let inner = panel_content_area(files);
        let rows = git_display_rows(&state);
        for (row, index) in rows.iter().enumerate() {
            assert_eq!(
                git_file_hit_at(&state, area, inner.x, inner.y + row as u16),
                *index
            );
        }
        let output = rendered(&state, 80, 24);
        for label in ["Unstaged · 1", "Staged · 1", "Untracked · 1"] {
            assert!(output.contains(label), "{output}");
        }
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn narrow_branch_comparison_files_show_magnitude_status_and_directory_identity() {
        let commit = |id: char| crate::git::GitHistoryCommit {
            id: id.to_string().repeat(40),
            graph: Vec::new(),
            subject: "fixture".into(),
        };
        let file = |path: &str, added, deleted| crate::git::GitBranchChange {
            status: "M".into(),
            path: path.into(),
            old_path: None,
            added,
            deleted,
        };
        let mut state = state(TuiLayout::Mobile);
        state.git_history.open = true;
        state.git_history.comparison = Some(super::super::git_history::BranchReview {
            base_label: "main".into(),
            target_label: "feature".into(),
            target: "b".repeat(40),
            pane: super::super::git_history::ComparisonPane::Files,
            selection: 1,
            pending: None,
            result: Some(Ok(crate::git::GitBranchComparison {
                merge_base: "c".repeat(40),
                base_count: 0,
                target_count: 2,
                base_commits: Vec::new(),
                target_commits: vec![commit('a'), commit('b')],
                files: vec![
                    file("src/billing/service.py", Some(1), Some(0)),
                    file("src/customer/service.py", Some(240), Some(180)),
                ],
                files_truncated: false,
            })),
            source: None,
            open_checkout: None,
        });
        let output = rendered_lines(&state, 42, 20).join("\n");
        for expected in ["+1/-0", "+240/-180", "M", "billing", "customer"] {
            assert!(output.contains(expected), "{expected}: {output}");
        }
        drop(state);
    }

    #[test]
    fn stash_rows_distinguish_branch_time_content_and_keep_exact_identity() {
        let stash = |id: &str, reference: &str, branch: &str, created: &str, summary: &str| {
            crate::git::GitStash {
                id: id.into(),
                reference: reference.into(),
                subject: format!("On {branch}: invoice wording"),
                branch: Some(branch.into()),
                created: created.into(),
                includes_untracked: reference == "stash@{1}",
                change_summary: summary.into(),
            }
        };
        let first_id = "1111111111111111111111111111111111111111";
        let second_id = "2222222222222222222222222222222222222222";
        let mut state = state(TuiLayout::Desktop);
        state.git_history.open = true;
        state.git_history.stashes = Some(super::super::git_history::StashView {
            entries: vec![
                stash(
                    first_id,
                    "stash@{0}",
                    "feature/invoice-a",
                    "2 hours ago",
                    "1 file changed, 1 insertion(+)",
                ),
                stash(
                    second_id,
                    "stash@{1}",
                    "feature/invoice-b",
                    "3 days ago",
                    "14 files changed, 900 insertions(+)",
                ),
            ],
            selection: 1,
            ..Default::default()
        });
        let output = rendered_lines(&state, 110, 28).join("\n");
        for expected in [
            "feature/invoice-a",
            "feature/invoice-b",
            "2 hours ago",
            "3 days ago",
            "1 file changed, 1 insertion(+)",
            "14 files changed, 900 insertions(+)",
            "+untracked",
            second_id,
        ] {
            assert!(output.contains(expected), "{expected}: {output}");
        }
        drop(state);
    }

    #[test]
    fn rebase_plan_marks_drops_and_updates_squash_targets_after_reordering() {
        use crate::git::rebase_plan::{RebaseAction, RebaseEntry, RebasePlan};
        let ids = [
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "cccccccccccccccccccccccccccccccccccccccc",
        ];
        let entry = |index: usize, action| RebaseEntry {
            id: ids[index].into(),
            subject: format!("Invoice change {}", index + 1),
            action,
            message: format!("Invoice change {}", index + 1),
        };
        let plan = |entries: Vec<RebaseEntry>| RebasePlan {
            head: ids[0].into(),
            base: "dddddddddddddddddddddddddddddddddddddddd".into(),
            backup: "refs/glass/undo/test".into(),
            original: ids.iter().map(|id| (*id).to_owned()).collect(),
            entries,
        };
        let mut state = state(TuiLayout::Desktop);
        state.git_history.open = true;
        state.git_history.actions = Some(super::super::git_actions::ActionView {
            plan: Some(plan(vec![
                entry(0, RebaseAction::Pick),
                entry(1, RebaseAction::Pick),
                entry(2, RebaseAction::Squash),
            ])),
            selection: 1,
            ..Default::default()
        });
        let output = rendered_lines(&state, 100, 28).join("\n");
        assert!(output.contains("● pick"), "{output}");
        assert!(output.contains("↧ squash"), "{output}");
        assert!(output.contains("into bbbbbbbb"), "{output}");
        assert!(output.contains("target +1"), "{output}");

        let view = state.git_history.actions.as_mut().unwrap();
        view.plan = Some(plan(vec![
            entry(0, RebaseAction::Pick),
            entry(2, RebaseAction::Squash),
            entry(1, RebaseAction::Drop),
        ]));
        let output = rendered_lines(&state, 100, 28).join("\n");
        assert!(output.contains("into aaaaaaaa"), "{output}");
        assert!(output.contains("× drop"), "{output}");
        assert!(output.contains("removed"), "{output}");
        drop(state);
    }

    #[test]
    fn repeated_blame_attribution_reads_as_one_group_with_syntax_source() {
        let mut state = state(TuiLayout::Desktop);
        state.git_history.open = true;
        let commit = "0123456789abcdef0123456789abcdef01234567".to_string();
        let rows = (1..=10)
            .map(|line| crate::git::blame::BlameLine {
                commit: Some(commit.clone()),
                line,
                author: "Ada Lovelace".into(),
                summary: "Group invoice attribution".into(),
                text: format!("let invoice_total_{line} = calculate();"),
            })
            .collect();
        state.git_history.blame = Some(super::super::git_blame::BlameView {
            path: "src/invoice.rs".into(),
            line: 1,
            selection: 4,
            from_history: false,
            pending: None,
            data: Some(crate::git::blame::BlameSnapshot {
                path: "src/invoice.rs".into(),
                fingerprint: "fixture".into(),
                start: 1,
                total: 10,
                lines: rows,
            }),
            error: None,
            open_source: false,
            read_requested: false,
        });

        let output = rendered_lines(&state, 110, 30).join("\n");
        assert_eq!(output.matches("01234567").count(), 1, "{output}");
        assert!(output.contains('│'), "{output}");
        assert!(output.contains("Ada Lovelace"), "{output}");
        assert!(output.contains("let invoice_total_5"), "{output}");
        let mut probe = super::super::syntax::SyntaxHighlighter::for_path("src/invoice.rs");
        let highlighted = probe
            .highlight("let invoice_total = calculate();", None)
            .expect("Rust source highlighting");
        if glass_tui::theme::no_color() {
            assert!(
                highlighted.iter().any(|span| span.content == "let"),
                "Rust source should remain syntax-segmented without color: {highlighted:?}"
            );
        } else {
            assert!(
                highlighted
                    .iter()
                    .any(|span| span.content == "let" && span.style.fg != Some(colors().text)),
                "Rust source should retain syntax color: {highlighted:?}"
            );
        }
        drop(state);
    }

    #[test]
    fn narrow_rename_rows_keep_status_and_both_path_identities_visible() {
        let (mut state, root) = overlay_state();
        state.snapshot_ready = true;
        state.surface = DevSurface::Git;
        state.layout = TuiLayout::Auto;
        state.git_entries = vec![crate::git::GitStatusEntry {
            path: "src/invoice/very_long_destination_filename.rs".into(),
            original_path: Some("src/billing/very_long_original_filename.rs".into()),
            index_status: 'R',
            worktree_status: ' ',
            untracked: false,
        }];
        let output = rendered_lines(&state, 42, 20).join("\n");
        assert!(output.contains('R'), "{output}");
        assert!(output.contains("destination_filename.rs"), "{output}");
        assert!(output.contains("original_filename.rs"), "{output}");
        assert!(output.contains('←'), "{output}");
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn split_panes_keep_inactive_editor_structure_and_shared_footer_at_edge() {
        let root =
            std::env::temp_dir().join(format!("glass-dev-split-render-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='x'\nversion='0.1.0'\n",
        )
        .unwrap();
        std::fs::write(root.join("a.rs"), "alpha\nbeta\ngamma\n").unwrap();
        std::fs::write(root.join("b.rs"), "one\ntwo\nthree\n").unwrap();
        let mut state = DevTuiState::open(root.clone(), TuiLayout::Desktop).unwrap();
        state.open_path("a.rs").unwrap();
        state.editor_layout_action("split").unwrap();
        state.open_path("b.rs").unwrap();
        for (width, height) in [(124, 36), (80, 24)] {
            let lines = rendered_lines(&state, width, height);
            let output = lines.join("\n");
            assert!(output.contains("INACTIVE"), "{output}");
            assert!(output.contains("a.rs"), "{output}");
            assert!(output.contains("b.rs"), "{output}");
            assert!(output.contains("1 │ "), "{output}");
            assert!(
                lines[usize::from(height) - 1].contains("Esc back")
                    || lines[usize::from(height) - 2].contains("Esc back"),
                "shared footer remains at screen edge: {lines:?}"
            );
        }
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn code_preview_title_identifies_path_language_and_edit_state() {
        let mut state = state(TuiLayout::Desktop);
        state.focused_editor_path = "src/lib.rs".into();
        state.focused_editor_line = 12;
        state.focused_editor_column = 4;
        let preview = code_editor_title(&state, 100);
        assert!(preview.contains("src/lib.rs"));
        assert!(preview.contains("Rust"));
        assert!(preview.contains("preview"));
        assert!(preview.contains("Ln 12 Col 4"));

        state.focused_editor_dirty = true;
        let edited = code_editor_title(&state, 100);
        assert!(edited.contains("edited"));
        assert!(!edited.contains(" preview "));
    }

    #[test]
    fn code_preview_title_compacts_paths_for_narrow_terminals() {
        let mut state = state(TuiLayout::Desktop);
        state.focused_editor_path = "crates/a/very/long/path/to/module.rs".into();
        let title = code_editor_title(&state, 44);
        assert!(title.contains("Rust"));
        assert!(title.contains("preview"));
        assert!(title.chars().count() <= 44);
    }

    #[test]
    fn code_preview_uses_the_selected_buffer_not_the_buffer_summary() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Code;
        state.files = vec!["src/first.rs".into(), "src/selected.rs".into()];
        state.selected_file = 1;
        state.focused_editor_path = "src/selected.rs".into();
        state.focused_editor_content = "fn selected_preview_marker() {}".into();
        state.editor = "fn unrelated_buffer_summary_marker() {}".into();
        let screen = rendered(&state, 120, 36);
        assert!(screen.contains("selected_preview_marker"));
        assert!(!screen.contains("unrelated_buffer_summary_marker"));
    }

    #[test]
    fn browser_remote_preview_shows_a_safe_loopback_forward_hint() {
        assert_eq!(
            ssh_forward_hint("http://127.0.0.1:3000/"),
            Some("ssh -L 3000:127.0.0.1:3000 <user>@<host>".into())
        );
        assert_eq!(
            ssh_forward_hint("http://[::1]:4173/"),
            Some("ssh -L 4173:[::1]:4173 <user>@<host>".into())
        );
        assert_eq!(ssh_forward_hint("https://example.com"), None);
        assert_eq!(ssh_forward_hint("not a URL"), None);

        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::App;
        state.process_urls = vec!["http://localhost:3000/".into()];
        let screen = rendered(&state, 120, 36);
        assert!(screen.contains("Local browser from SSH client"));
        assert!(screen.contains("ssh -L 3000"));
        assert!(screen.contains("<user>@<host>"));
        assert!(screen.contains("Browser actions"));
    }

    #[test]
    fn resident_secret_prompt_masks_input_and_keeps_it_out_of_chat_state() {
        let mut state = state(TuiLayout::Desktop);
        let agent_id = crate::AgentId::parse("agent-secret-prompt-test").unwrap();
        let request = crate::resident_harness::ResidentSecretInputRequest {
            request_id: "human-1".into(),
            session_id: "session-1".into(),
            turn_id: "turn-1".into(),
            purpose: "Sign in to the test service".into(),
            destination: "https://example.test".into(),
            tool: "web_secret_request".into(),
            operation: "create a read-only token".into(),
            expires_at_ms: u128::MAX,
            max_bytes: 4096,
        };
        state.apply_snapshot(&super::super::snapshot::DisplaySnapshot {
            pending_secret_inputs: vec![(agent_id, request)],
            ..Default::default()
        });
        let sentinel = "private-value-73";
        state.secret_prompt_insert(sentinel);
        assert_eq!(
            state.secret_prompt_input(),
            "•".repeat(sentinel.chars().count())
        );
        assert_eq!(
            super::super::overlay::active_overlay(&state),
            Some(ActiveOverlay::SecretPrompt)
        );
        let screen = rendered(&state, 100, 30);
        assert!(screen.contains("https://example.test"));
        assert!(screen.contains("HTTPS tool sends this value"));
        assert!(screen.contains("••••••••••••••••"));
        assert!(!screen.contains(sentinel));
        assert!(state.composer_input.is_empty());
        assert!(state.composer_history.is_empty());
        assert!(state.conversation_items.is_empty());

        state.secret_prompt_insert("   ");
        state.secret_prompt_submit();
        assert!(
            state.secret_prompt_active(),
            "whitespace-only input stays editable"
        );
        state.apply_snapshot(&super::super::snapshot::DisplaySnapshot::default());
        assert!(
            !state.secret_prompt_active(),
            "Core cancellation clears the prompt"
        );
        assert!(state.composer_input.is_empty());
        drop(state);
    }

    #[test]
    fn resident_approval_prompt_shows_the_exact_operation_and_cancellation_clears_it() {
        let mut state = state(TuiLayout::Desktop);
        let agent_id = crate::AgentId::parse("agent-approval-prompt-test").unwrap();
        let request = crate::resident_harness::ResidentApprovalInputRequest {
            request_id: "human-approval-1".into(),
            session_id: "session-1".into(),
            turn_id: "turn-1".into(),
            tool: "bash".into(),
            operation: serde_json::json!({"command":"git push origin fixture-branch"}),
            reason: "This command writes outside the checkout.".into(),
            category: Some("send_as_user".into()),
            review: "Review the exact bash operation before allowing it.".into(),
            expires_at_ms: u128::MAX,
        };
        state.apply_snapshot(&super::super::snapshot::DisplaySnapshot {
            pending_approval_inputs: vec![(agent_id, request)],
            ..Default::default()
        });
        assert_eq!(
            super::super::overlay::active_overlay(&state),
            Some(ActiveOverlay::ApprovalPrompt)
        );
        let screen = rendered(&state, 100, 30);
        assert!(screen.contains("Approval required"));
        assert!(screen.contains("send_as_user"));
        assert!(screen.contains("Exact operation"));
        assert!(screen.contains("git push origin fixture-branch"));
        assert!(screen.contains("approve once"));
        assert!(state.conversation_items.is_empty());

        state.apply_snapshot(&super::super::snapshot::DisplaySnapshot::default());
        assert!(
            !state.approval_prompt_active(),
            "Core cancellation or settlement clears the approval prompt"
        );
    }

    fn overlay_state() -> (DevTuiState, std::path::PathBuf) {
        let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "glass-dev-tui-overlay-{}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let state = DevTuiState::open(&root, TuiLayout::Desktop).unwrap();
        (state, root)
    }

    fn rendered(state: &DevTuiState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, state)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    }

    fn rendered_lines(state: &DevTuiState, width: u16, height: u16) -> Vec<String> {
        let buffer = rendered_buffer(state, width, height);
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn glass_agent_palette_and_chat_review_frames_cover_phone_and_desktop() {
        let mut chat_state = state(TuiLayout::Desktop);
        chat_state.surface = DevSurface::Agent;
        chat_state.status = "Glass Agent idle".into();
        chat_state.conversation_items = vec![
            super::super::projection::ConversationEntry::user(
                "Please check the parser tests for the missing token case.",
                Some("snapshot-user-1".into()),
                None,
            ),
            super::super::projection::ConversationEntry::assistant(
                "I’ll inspect the parser tests and report the exact failing assertion.",
                false,
                Some("snapshot-assistant-1".into()),
            ),
        ];
        chat_state.open_composer();
        chat_state.insert_composer_text("Inspect the parser tests");
        let chat_buffer = rendered_buffer(&chat_state, 80, 24);
        let user_arrow = chat_buffer
            .content()
            .iter()
            .position(|cell| {
                cell.symbol() == "Y"
                    && cell.fg == colors().accent_bright
                    && cell.bg == colors().background
            })
            .expect("user speaker label") as u16;
        let user_x = user_arrow % 80;
        let user_y = user_arrow / 80;
        let user_label = &chat_buffer[(user_x, user_y)];
        assert_eq!(user_label.fg, colors().accent_bright);
        assert_eq!(user_label.bg, colors().background);
        assert!(user_label.modifier.contains(Modifier::BOLD));
        let user_body = &chat_buffer[(0, user_y + 1)];
        assert_eq!(user_body.bg, colors().background);
        assert_eq!(user_body.fg, colors().text);
        for (width, height) in [(80, 24), (120, 40)] {
            let lines = rendered_lines(&chat_state, width, height);
            let output = lines.join("\n");
            assert!(output.contains("CORE"));
            assert!(output.contains("Please check the parser tests"));
            assert!(output.contains("I’ll inspect the parser tests"));
            assert!(output.contains("Inspect the parser tests"));
            assert!(output.contains("Idle · Enter sends"));
            assert!(!output.contains("Message on Agent"));
            assert!(!output.contains("Tab mention"));
            assert!(!output.contains("CODING AGENT"));
            assert!(!output.contains("CONVERSATION"));
            if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("create snapshot output directory");
                std::fs::write(
                    directory.join(format!("chat-{width}x{height}.txt")),
                    lines.join("\n") + "\n",
                )
                .expect("write chat snapshot");
            }
        }

        let mut actions = state(TuiLayout::Desktop);
        actions.surface = DevSurface::Agent;
        actions.open_palette();
        for (width, height) in [(80, 24), (120, 40)] {
            let lines = rendered_lines(&actions, width, height);
            let output = lines.join("\n");
            assert!(output.contains("GLASS"));
            assert!(output.contains("↑↓ move · Enter run · Esc close"));
            assert!(!output.contains("· /"));
            assert!(!output.contains("GLASS DEV"));
            assert!(!output.contains("SELECT AN ACTION"));
            if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("create snapshot output directory");
                std::fs::write(
                    directory.join(format!("actions-{width}x{height}.txt")),
                    lines.join("\n") + "\n",
                )
                .expect("write action palette snapshot");
            }
        }

        let mut commands = state(TuiLayout::Desktop);
        commands.surface = DevSurface::Agent;
        commands.composer_mode = true;
        commands.gc_command_menu_open = true;
        commands.gc_command_items = vec![serde_json::json!({
            "name":"status",
            "description":"View session status",
            "runtimeMode":"runtime"
        })];
        for (width, height) in [(80, 24), (120, 40)] {
            let lines = rendered_lines(&commands, width, height);
            let output = lines.join("\n");
            assert!(output.contains("CORE"));
            assert!(output.contains("GLASS"));
            assert!(output.contains("GLASS Glass session status"));
            assert!(output.contains("View session status"));
            assert!(output.contains("↑↓ move · Enter run · Tab complete · Esc close"));
            assert!(!output.contains("shown ·"));
            if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("create snapshot output directory");
                std::fs::write(
                    directory.join(format!("commands-{width}x{height}.txt")),
                    lines.join("\n") + "\n",
                )
                .expect("write command palette snapshot");
            }
        }
    }

    #[test]
    fn glass_agent_tool_cards_and_full_output_inspector_review_frames() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Agent;
        state.status = "Glass Agent idle".into();
        let mut tool = super::super::projection::ConversationEntry {
            kind: super::super::projection::ConversationKind::System,
            text: "✓ apply_patch · completed".into(),
            streaming: false,
            entry_id: Some("tool-entry-1".into()),
            client_message_id: None,
            tool_name: Some("apply_patch".into()),
            tool_card: Some(glass_tui::ToolCard {
                expanded: false,
                call_id: "patch-call-1".into(),
                command: "apply_patch".into(),
                output: format!(
                    "[file src/parser.rs]\n- old token\n+ new token\n{}",
                    (1..=24)
                        .map(|line| format!("context line {line}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                ),
                status: "exit 0".into(),
                elapsed_ms: Some(1_240),
                spill: None,
                truncated: true,
            }),
            core_ui: None,
            subagent_activity: None,
        };
        state.conversation_items = vec![
            super::super::projection::ConversationEntry::user(
                "Please update the parser token handling.",
                Some("tool-review-user".into()),
                None,
            ),
            super::super::projection::ConversationEntry::assistant(
                "I’ll make the small parser edit and summarize it.",
                false,
                Some("tool-review-assistant".into()),
            ),
            tool.clone(),
            super::super::projection::ConversationEntry {
                kind: super::super::projection::ConversationKind::System,
                text: "× glass.browser.navigate · failed".into(),
                streaming: false,
                entry_id: Some("tool-entry-2".into()),
                client_message_id: None,
                tool_name: Some("glass.browser.navigate".into()),
                tool_card: Some(glass_tui::ToolCard {
                    expanded: false,
                    call_id: "browser-call-2".into(),
                    command: "glass.browser.navigate https://example.test".into(),
                    output: "Navigation deadline exceeded".into(),
                    status: "failed · navigation deadline exceeded".into(),
                    elapsed_ms: None,
                    spill: None,
                    truncated: false,
                }),
                core_ui: None,
                subagent_activity: None,
            },
            super::super::projection::ConversationEntry::system(
                "Rust tests completed · 18 passed",
                None,
            ),
            super::super::projection::ConversationEntry::error(
                "One optional check could not start.",
                None,
            ),
        ];
        for (width, height) in [(80, 24), (120, 40)] {
            let lines = rendered_lines(&state, width, height);
            let output = lines.join("\n");
            if width >= 120 {
                assert!(output.contains("Please update the parser token handling."));
            }
            assert!(!output.contains("GLASS AGENT"));
            assert!(output.contains("CORE"));
            assert!(
                output.contains("CORE · Edit · completed · 1.2s · src/parser.rs (+1 −1)"),
                "tool edit header missing at {width}x{height}: {output}"
            );
            assert!(output.contains("GLASS · Browser · failed"));
            assert!(output.contains("Activity ·"));
            assert!(
                !output.contains("context line 1"),
                "completed output stays collapsed: {output}"
            );
            assert!(output.contains("Rust tests completed"));
            assert!(output.contains("One optional check could not start."));
            if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("create snapshot output directory");
                std::fs::write(
                    directory.join(format!("output-{width}x{height}.txt")),
                    lines.join("\n") + "\n",
                )
                .expect("write output snapshot");
            }
        }

        tool.tool_card.as_mut().expect("tool card").expanded = true;
        state.conversation_items[2] = tool;
        state.tool_output_inspector_call_id = Some("patch-call-1".into());
        for (width, height) in [(80, 24), (120, 40)] {
            let lines = rendered_lines(&state, width, height);
            let output = lines.join("\n");
            assert!(output.contains("CORE  Tool output"));
            assert!(output.contains("[file src/parser.rs]"));
            assert!(output.contains("context line 1"));
            if height >= 32 {
                assert!(output.contains("Output truncated in the event"));
            }
            assert!(
                output.contains("↑/↓ or PgUp/PgDn scroll · / find · y copy original · Esc close")
            );
            if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("create snapshot output directory");
                std::fs::write(
                    directory.join(format!("tool-output-{width}x{height}.txt")),
                    lines.join("\n") + "\n",
                )
                .expect("write full tool output snapshot");
            }
        }
        state.tool_output_scroll = usize::MAX;
        let bottom = rendered_lines(&state, 80, 24).join("\n");
        assert!(bottom.contains("Output truncated in the event"));
        state.tool_output_scroll = 8;
        let scrolled = rendered_lines(&state, 80, 24).join("\n");
        assert!(scrolled.lines().any(|line| line.trim() == "context line 8"));
        assert!(!scrolled.lines().any(|line| line.trim() == "context line 1"));
    }

    #[test]
    fn subagent_activity_cards_render_compactly_and_expand_the_actual_exchange() {
        let agent_id = crate::AgentId::parse("agent-0002").unwrap();
        let activity_event = |sequence, kind: &str, extra: serde_json::Value| {
            let mut data = serde_json::json!({
                "kind": kind,
                "taskId": "task-card-1",
                "parentCallId": "call-delegation-1",
                "taskIndex": 0,
                "taskCount": 1,
                "childSessionId": "child-card-1",
                "seq": sequence,
            });
            for (key, value) in extra.as_object().unwrap() {
                data[key] = value.clone();
            }
            crate::AgentEvent {
                sequence,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "subagent_event".into(),
                payload: serde_json::json!({
                    "parentSessionId": "parent-card-1",
                    "parentTurnId": "turn-card-1",
                    "data": data,
                }),
            }
        };
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Agent;
        state.conversation_items = super::super::projection::conversation_entries(&[
            crate::AgentEvent {
                sequence: 0,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "tool_execution_start".into(),
                payload: serde_json::json!({
                    "name":"run_subagents",
                    "callId":"call-delegation-1",
                    "parentSessionId":"parent-card-1",
                    "parentTurnId":"turn-card-1",
                }),
            },
            activity_event(
                1,
                "started",
                serde_json::json!({
                    "taskText": "Inspect the exact parser contract and report the result.",
                }),
            ),
            activity_event(
                2,
                "text",
                serde_json::json!({"text":"The parser branch preserves the contract."}),
            ),
            activity_event(
                3,
                "tool_end",
                serde_json::json!({
                    "toolName":"cargo test",
                    "summary":"1 focused check passed",
                    "text":"No regressions found.",
                    "isError":false,
                }),
            ),
            activity_event(
                4,
                "finished",
                serde_json::json!({
                    "state":"completed",
                    "result":"The parser contract is preserved and the focused check passed.",
                }),
            ),
        ]);
        state.transcript_selection = 0;
        state.status =
            "Child activity 1/1 · Ctrl+↑/↓ select · e exchange · Enter watch read-only child"
                .into();

        for (width, height) in [(80, 24), (120, 40)] {
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(
                output.contains("Delegated")
                    && output.contains("1/1")
                    && output.contains("completed"),
                "{width}x{height}: {output}"
            );
            assert!(
                output.contains("Assigned task"),
                "{width}x{height}: {output}"
            );
            assert!(
                output.contains("The parser branch preserves"),
                "{width}x{height}: {output}"
            );
            assert!(!output.contains("reasoning"));
            if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("create snapshot output directory");
                std::fs::write(
                    directory.join(format!("subagents-collapsed-{width}x{height}.txt")),
                    output.clone() + "\n",
                )
                .expect("write collapsed subagent snapshot");
            }
        }

        state.toggle_selected_subagent_exchange();
        for (width, height) in [(80, 24), (120, 40)] {
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(
                output.contains("Inspect the exact parser contract"),
                "{width}x{height}: {output}"
            );
            assert!(
                output.contains("e collapse · Enter watch"),
                "{width}x{height}: {output}"
            );
            if height >= 32 {
                assert!(
                    output.contains("No regressions found."),
                    "{width}x{height}: {output}"
                );
                assert!(
                    output.contains("Child report"),
                    "{width}x{height}: {output}"
                );
                assert!(
                    output.contains("The parser contract is preserved"),
                    "{width}x{height}: {output}"
                );
            }
            if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("create snapshot output directory");
                std::fs::write(
                    directory.join(format!("subagents-expanded-{width}x{height}.txt")),
                    output + "\n",
                )
                .expect("write expanded subagent snapshot");
            }
        }
    }

    #[test]
    fn gc_slash_menu_renders_compact_owner_groups_without_runtime_handoff_claims() {
        let (mut state, root) = overlay_state();
        state.composer_mode = true;
        state.gc_command_menu_open = true;
        state.gc_command_query.clear();
        state.gc_command_items = vec![serde_json::json!({
            "name": "status",
            "description": "View session status",
            "runtimeMode": "runtime"
        })];

        let output = rendered(&state, 100, 30);
        assert!(!output.contains("/ COMMANDS"));
        assert!(!output.contains("shown ·"));
        assert!(output.contains("GLASS"));
        assert!(output.contains("/status"));
        assert!(output.contains("View session status"));
        assert!(!output.contains("native GC UI"));
        assert!(!output.contains("GLASS · workspace and host actions"));
        assert!(output.contains("Glass session status"));
        let host_actions = state.gc_command_glass_actions();
        assert!(
            host_actions
                .iter()
                .any(|action| action.command == "view Agent")
        );
        assert!(
            !host_actions
                .iter()
                .any(|action| action.command == "view More")
        );
        assert!(
            !host_actions
                .iter()
                .any(|action| action.command == "agent command-ui"),
            "normal Glass discovery must not switch to the standalone Core TUI"
        );
        state.gc_command_query = "view More".into();
        assert!(
            state
                .gc_command_glass_actions()
                .iter()
                .any(|action| action.command == "view More")
        );
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn core_settings_keep_session_details_and_model_hit_targets_visible() {
        let (mut state, root) = overlay_state();
        state.composer_mode = true;
        state.gc_command_menu_open = true;
        state.gc_model_menu_open = true;
        state.gc_settings_view = true;
        state.gc_model_provider = Some("anthropic".into());
        state.gc_model_current = Some("claude-opus-4".into());
        state.gc_model_items = (0..20)
            .map(|index| serde_json::json!({"id":format!("model-{index}"), "label":format!("Model {index}")}))
            .collect();
        state.gc_command_selected = 19;
        state.gc_session_settings = Some(super::super::snapshot::CoreSessionSettings {
            provider: Some("anthropic".into()),
            model: Some("claude-opus-4".into()),
            tool_mode: Some("mixed".into()),
            max_tokens: Some(8192),
            image_input: Some(true),
            reasoning_budget: Some(2048),
            error: None,
        });

        for (width, height) in [(42, 12), (42, 20), (58, 24), (80, 24), (120, 36)] {
            state.terminal_width = width;
            state.terminal_height = height;
            let output = rendered(&state, width, height);
            for detail in [
                "provider anthropic",
                "claude-opus-4",
                "Choose a model below",
                "tool mode: mixed",
                "8192 tokens",
                "Model 19",
                "Esc close",
            ] {
                assert!(
                    output.contains(detail),
                    "{width}x{height}: {detail}\n{output}"
                );
            }
            let geometry = gc_command_menu_geometry_for_screen(&state);
            let selected_row = geometry
                .command_for_line
                .iter()
                .position(|item| *item == Some(19))
                .expect("selected model has a row");
            assert!(selected_row < usize::from(geometry.inner.height));
            assert_eq!(
                gc_command_menu_hit_index(
                    &state,
                    geometry.inner.x,
                    geometry.inner.y + selected_row as u16,
                ),
                Some(19),
                "header rows must not shift model selection"
            );
        }
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gc_model_picker_is_in_glass_and_shows_core_selected_model() {
        let (mut state, root) = overlay_state();
        state.composer_mode = true;
        state.gc_command_menu_open = true;
        state.gc_model_menu_open = true;
        state.gc_model_provider = Some("openai".into());
        state.gc_model_current = Some("gpt-current".into());
        state.gc_model_items = vec![
            serde_json::json!({"id":"gpt-current","label":"Current"}),
            serde_json::json!({"id":"gpt-next","label":"Next"}),
        ];
        let output = rendered(&state, 80, 24);
        assert!(output.contains("CORE"));
        assert!(output.contains("openai"));
        assert!(output.contains("gpt-current"));
        assert!(output.contains("current"));
        assert!(!output.contains("native GC UI"));
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gc_command_selection_uses_physical_rows_at_phone_and_desktop_sizes() {
        let (mut state, root) = overlay_state();
        state.composer_mode = true;
        state.gc_command_menu_open = true;
        state.gc_command_items = (0..24)
            .map(|index| {
                serde_json::json!({
                    "name": format!("cmd{index:02}"),
                    "description": format!(
                        "command {index} with a deliberately long description that wraps across multiple terminal rows and used to offset the selection"
                    ),
                    "runtimeMode": "runtime"
                })
            })
            .collect();
        state.gc_command_query = "cmd".into();
        state.gc_command_selected = 20;

        for (width, height) in [(48, 16), (80, 24), (120, 40)] {
            state.terminal_width = width;
            state.terminal_height = height;
            let geometry = gc_command_menu_geometry_for_screen(&state);
            assert!(geometry.inner.height > 0, "{width}x{height}");
            assert_eq!(geometry.scroll_offset, 0, "rows are windowed before render");
            assert!(geometry.visible_command_rows <= 8, "{width}x{height}");

            let buffer = rendered_buffer(&state, width, height);
            let selected_row = (geometry.inner.y..geometry.inner.bottom())
                .find(|row| {
                    let line = (0..width)
                        .map(|column| buffer[(column, *row)].symbol())
                        .collect::<String>();
                    line.contains("/cmd20")
                })
                .unwrap_or_else(|| panic!("selected command missing from {width}x{height}"));
            assert_eq!(
                gc_command_menu_hit_index(&state, geometry.inner.x, selected_row),
                Some(20),
                "visible selected row must hit the same catalogue item at {width}x{height}"
            );
            let line = (0..width)
                .map(|column| buffer[(column, selected_row)].symbol())
                .collect::<String>();
            assert!(line.contains("/cmd20"), "{width}x{height}: {line:?}");
        }

        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gc_model_picker_sizes_to_its_visible_content() {
        let (mut state, root) = overlay_state();
        state.composer_mode = true;
        state.gc_command_menu_open = true;
        state.gc_model_menu_open = true;
        state.gc_model_current = Some("fixture-model".into());
        state.gc_model_provider = Some("fixture".into());
        state.gc_model_items = vec![serde_json::json!({
            "id":"fixture-model",
            "label":"Fixture Model"
        })];
        state.terminal_width = 80;
        state.terminal_height = 24;
        let geometry = gc_command_menu_geometry_for_screen(&state);
        assert!(geometry.modal.height < 16);
        assert!(geometry.inner.height >= 4);
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn rendered_buffer(state: &DevTuiState, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, state)).unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn help_rendering_suppresses_a_lower_priority_command_center_menu() {
        let (mut state, root) = overlay_state();
        state.help_open = true;
        state.menu_open = true;

        let output = rendered(&state, 100, 30);
        assert!(output.contains("HELP ·"));
        assert!(!output.contains("ACTIONS ·"));
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn core_help_panel_renders_search_and_scroll_at_phone_and_desktop_sizes() {
        let (mut state, root) = overlay_state();
        let owner = crate::AgentId::parse("agent-0001").unwrap();
        state.open_native_gc_ui_pending(owner, "help");
        if let Some(panel) = state.native_gc_ui_panel.as_mut() {
            panel.pending = false;
            panel.content = (0..40)
                .map(|index| format!("/command-{index:02}  Native Core command"))
                .collect::<Vec<_>>()
                .join("\n");
        }

        for (width, height) in [(58, 24), (80, 24), (120, 36)] {
            state.terminal_width = width;
            state.terminal_height = height;
            let first_page = rendered(&state, width, height);
            assert!(first_page.contains("CORE · /help"), "{width}x{height}");
            assert!(first_page.contains("/command-00"), "{width}x{height}");
            assert!(!first_page.contains("/command-39"), "{width}x{height}");

            state.scroll_native_gc_ui(i32::MAX);
            let later_page = rendered(&state, width, height);
            let expected_first_line = format!(
                "/command-{:02}",
                state.native_gc_ui_panel.as_ref().unwrap().scroll
            );
            assert!(
                later_page.contains(&expected_first_line),
                "{width}x{height} scroll {}: {later_page:?}",
                state.native_gc_ui_panel.as_ref().unwrap().scroll
            );
            assert!(!later_page.contains("/command-00"), "{width}x{height}");
            state.scroll_native_gc_ui(i32::MIN);

            state.native_gc_ui_search_start();
            for character in "command-39".chars() {
                state.native_gc_ui_search_char(character);
            }
            let search = rendered(&state, width, height);
            assert!(search.contains("/command-39"), "{width}x{height}");
            assert!(!search.contains("/command-00"), "{width}x{height}");
            state.native_gc_ui_search_clear();
        }

        state.close_native_gc_ui_panel();
        let closed = rendered(&state, 80, 24);
        assert!(!closed.contains("CORE · /help"));
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn install_native_dialog(state: &mut DevTuiState, dialog_type: &str) {
        let prompt = dialog_type == "prompt";
        let prompt_input = if prompt { "Ada" } else { "" };
        state.browser_dialog = Some(BrowserDialogPrompt {
            pending: glass_browser::browser::NativePendingDialog {
                id: "native-dialog-render-test".into(),
                context_id: "native-context-render-test".into(),
                frame_id: "native-frame-render-test".into(),
                dialog: glass_browser::browser::session::PendingDialog {
                    dialog_type: dialog_type.into(),
                    message: "Confirm the checkout details before continuing".into(),
                    default_value: prompt.then(|| prompt_input.to_string()),
                    url: "https://example.test/checkout?token=secret#receipt".into(),
                },
            },
            prompt_input: prompt_input.into(),
            prompt_cursor: prompt_input.chars().count(),
            error: None,
        });
    }

    #[test]
    fn native_browser_dialog_overlay_covers_live_view_at_desktop_and_phone_sizes() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::App;
        state.browser_visual_live = true;
        install_native_dialog(&mut state, "confirm");

        let desktop = rendered(&state, 120, 32);
        assert!(desktop.contains("JAVASCRIPT CONFIRM"));
        assert!(desktop.contains("Confirm the checkout details"));
        assert!(desktop.contains("https://example.test/checkout"));
        assert!(!desktop.contains("secret"));
        assert!(browser_visual_area(&state, Rect::new(0, 0, 120, 32)).is_none());

        let phone = rendered(&state, 48, 18);
        assert!(phone.contains("JAVASCRIPT CONFIRM"));
        assert!(phone.contains("Confirm"));
        assert!(phone.contains("https://example.test/checkout"));
    }

    #[test]
    fn composer_keeps_live_browser_pixels_while_pickers_occlude_them() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::App;
        state.browser_visual_live = true;
        let area = Rect::new(0, 0, 120, 32);
        assert!(browser_visual_area(&state, area).is_some());

        state.composer_mode = true;
        assert_eq!(
            overlay::active_overlay(&state),
            Some(ActiveOverlay::Composer)
        );
        assert!(browser_visual_area(&state, area).is_some());

        state.file_picker_open = true;
        assert_eq!(
            overlay::active_overlay(&state),
            Some(ActiveOverlay::FilePicker)
        );
        assert!(browser_visual_area(&state, area).is_none());

        state.file_picker_open = false;
        state.session_picker_open = true;
        assert_eq!(
            overlay::active_overlay(&state),
            Some(ActiveOverlay::SessionPicker)
        );
        assert!(browser_visual_area(&state, area).is_none());
    }

    #[test]
    fn browser_visual_area_uses_the_rendered_workflow_aware_app_geometry() {
        let (mut state, root) = overlay_state();
        let area = Rect::new(0, 0, 120, 32);
        state.surface = DevSurface::App;
        state.browser_visual_live = true;

        let rendered = app_surface_geometry(&state, surface_area(&state, area));
        assert_eq!(
            browser_visual_area(&state, area),
            Some(visual_pixel_area(rendered.visual))
        );
        assert!(
            browser_visual_area(&state, area)
                .is_some_and(|visual| visual.bottom() <= rendered.workflow.y)
        );

        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paused_visual_reason_overrides_selected_backend_active_placeholder() {
        let (mut state, root) = overlay_state();
        state.surface = DevSurface::App;
        state.browser_visual_live = true;
        let browser = state.browser_workspace.state_mut();
        browser.presentation = glass_browser::browser_workspace::BrowserPresentationPath::Kitty;
        browser.presentation_reason =
            Some("Live view paused while the browser pane is hidden".into());
        browser.frame_revision = None;

        let output = rendered(&state, 120, 32);
        assert!(output.contains("LIVE VIEW · PAUSED"));
        let buffer = rendered_buffer(&state, 120, 32);
        let geometry = app_surface_geometry(&state, surface_area(&state, Rect::new(0, 0, 120, 32)));
        let content = panel_content_area(geometry.visual);
        let text = (content.y..content.bottom())
            .map(|y| {
                (content.x..content.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join(" ");
        let visible = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            visible.contains("Live view paused while the browser pane is hidden"),
            "{visible}"
        );
        assert!(!output.contains("Live browser view is active"));

        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_browser_prompt_renders_default_text_cursor_and_resolution_error() {
        let mut state = state(TuiLayout::Mobile);
        install_native_dialog(&mut state, "prompt");
        let dialog = state.browser_dialog.as_mut().unwrap();
        dialog.prompt_cursor = 1;
        dialog.error = Some("stale dialog identity".into());

        let output = rendered(&state, 48, 18);
        assert!(output.contains("JAVASCRIPT PROMPT"));
        assert!(output.contains("A▏da"));
        assert!(output.contains("stale dialog identity"));
        assert!(output.contains("UTF-8 bytes"));
    }

    #[test]
    fn native_beforeunload_overlay_uses_browser_copy_not_page_text() {
        let mut state = state(TuiLayout::Desktop);
        install_native_dialog(&mut state, "beforeunload");

        let output = rendered(&state, 120, 32);
        assert!(output.contains("LEAVE PAGE?"));
        assert!(output.contains(NATIVE_BEFOREUNLOAD_MESSAGE));
        assert!(output.contains("Enter/Y leave"));
        assert!(output.contains("Esc/N stay"));
        assert!(!output.contains("Confirm the checkout details"));
    }

    #[test]
    fn command_palette_keeps_bottom_selection_visible_and_highlighted() {
        let mut palette_state = state(TuiLayout::Desktop);
        palette_state.open_palette();
        let last = palette_state.surface_actions().len().saturating_sub(1);
        while palette_state.palette_selection < last {
            palette_state.move_palette_selection(1);
        }

        let buffer = rendered_buffer(&palette_state, 120, 32);
        let selected_row = (0..32)
            .find(|row| {
                let row_text = (0..120)
                    .map(|column| {
                        buffer
                            .cell((column, *row))
                            .expect("cell in buffer")
                            .symbol()
                    })
                    .collect::<String>();
                row_text.contains(
                    palette_state
                        .selected_palette_action()
                        .expect("agent action catalog is nonempty")
                        .label,
                ) && (0..120).any(|column| {
                    buffer
                        .cell((column, *row))
                        .expect("cell in buffer")
                        .symbol()
                        == "›"
                })
            })
            .expect("selected bottom palette row must remain visible");
        let row_text = (0..120)
            .map(|column| {
                buffer
                    .cell((column, selected_row))
                    .expect("cell in buffer")
                    .symbol()
            })
            .collect::<String>();
        assert!(
            row_text.contains(
                palette_state
                    .selected_palette_action()
                    .expect("agent action catalog is nonempty")
                    .label
            )
        );
        assert!(
            (0..120).any(|column| {
                buffer
                    .cell((column, selected_row))
                    .expect("cell in buffer")
                    .bg
                    == colors().selection
            }),
            "selected palette row must use the active background"
        );
    }

    #[test]
    fn desktop_and_phone_prioritize_resident_workspace_state() {
        for (width, height, layout) in [(140, 40, TuiLayout::Desktop), (48, 18, TuiLayout::Mobile)]
        {
            let mut state = state(layout);
            state.status = "ASYNC STATUS VISIBLE".into();
            let rendered = rendered(&state, width, height);
            assert!(rendered.contains("GLASS DEV"));
            if width < 72 {
                assert!(rendered.contains("ASYNC STATUS VISIBLE"));
            }
            assert!(rendered.contains("Agent"));
            assert!(rendered.contains("CORE"));
            assert!(!rendered.contains("CONVERSATION"));
        }
    }

    #[test]
    fn agent_landing_and_status_markers_are_scannable() {
        let mut state = state(TuiLayout::Mobile);
        let output = rendered(&state, 48, 18);
        if state.agent_readiness.starts_with("✓ Ready") {
            assert!(output.contains("START HERE"));
            assert!(output.contains("Type a message or / for commands"));
        } else {
            assert!(output.contains("SETUP"));
            assert!(output.contains("setup required"));
        }
        assert!(!output.contains("optional"));
        assert!(output.contains("● Idle · Enter sends"));

        state.status = "browser failed".into();
        let failure = rendered(&state, 48, 18);
        assert!(failure.contains("×"));
        assert!(failure.contains("browser failed"));
    }
    #[test]
    fn setup_landing_explains_in_tui_recovery() {
        let mut state = state(TuiLayout::Mobile);
        state.surface = DevSurface::Agent;
        state.agent_readiness = "○ Needs setup".into();
        let output = agent_landing(&state);

        assert!(output.contains("SETUP"));
        assert!(output.contains("Configure Glass Core with a provider and credentials"));
        assert!(output.contains("Use / to inspect Glass workspace actions"));
        assert!(output.contains("conversation draft is ready"));
    }

    #[test]
    fn header_shows_dirty_git_branch_and_help_is_surface_local() {
        let mut state = state(TuiLayout::Desktop);
        state.git_branch = "main".into();
        state.git_dirty = true;
        let output = rendered(&state, 120, 32);
        assert!(output.contains("main*"));
        assert!(output.contains("GLASS DEV"));

        state.help_open = true;
        state.surface = DevSurface::Code;
        let help = rendered(&state, 100, 28);
        assert!(help.contains("START"));
        assert!(help.contains("CODE"));
        assert!(help.contains("Enter opens"));
        assert!(help.contains("Ctrl-L"));
        assert!(help.contains("MOVE AROUND"));
        assert!(help.contains("Ctrl-Tab next surface"));
        assert!(help.contains("Ctrl-O symbols"));
        assert!(!help.contains("Ctrl-O back"));
        assert!(!help.contains("▎   AGENT"));
        assert!(!help.contains("Alt-←/→"));
        assert!(!help.contains("[native GC UI]"));
        assert!(help.lines().count() < 18);
    }

    fn condensed_ascii(screen: &str) -> String {
        screen
            .chars()
            .filter(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '/' | '_' | '.' | '-')
            })
            .collect()
    }

    #[test]
    fn file_picker_full_path_details_survive_narrow_wrapping() {
        let mut state = state(TuiLayout::Mobile);
        let path = "src/billing/invoice_pipeline/customer_invoice_reconciliation/invoice_023.rs";
        state.files = vec![path.into(), "src/other.rs".into()];
        state.open_file_picker();
        state.toggle_file_picker_details();
        assert!(state.file_picker_open);
        assert!(state.file_picker_details);

        let screen = rendered(&state, 42, 20);
        let condensed = condensed_ascii(&screen);
        assert!(screen.contains("Full path"), "{screen}");
        assert!(
            condensed.contains(path),
            "{condensed}
{screen}"
        );
        assert!(state.focused_editor_path.is_empty());
    }

    #[test]
    fn worktree_rows_show_distinct_labels_and_selected_full_path() {
        let mut state = state(TuiLayout::Mobile);
        let parent = "/tmp/very_long_shared_checkout_parent_for_glass";
        let first = format!("{parent}/feature-invoice-023");
        let second = format!("{parent}/feature-refund-024");
        let tree = |path: &str, branch: &str| crate::git::GitWorktree {
            path: path.into(),
            head: Some("0123456789abcdef".into()),
            branch: Some(branch.into()),
            bare: false,
            detached: false,
            locked: false,
            prunable: false,
        };
        state.git_history.open = true;
        state.git_history.worktrees = Some(super::super::git_worktrees::WorktreeView {
            data: Some(super::super::git_worktrees::WorktreeList {
                rows: vec![
                    super::super::git_worktrees::WorktreeRow {
                        tree: tree(&first, "invoice-023"),
                        status: "Clean".into(),
                    },
                    super::super::git_worktrees::WorktreeRow {
                        tree: tree(&second, "refund-024"),
                        status: "Clean".into(),
                    },
                ],
                truncated: false,
                head: None,
            }),
            selection: 0,
            ..Default::default()
        });

        let screen = rendered(&state, 42, 20);
        let condensed = condensed_ascii(&screen);
        assert!(screen.contains("feature-invoice-023"), "{screen}");
        assert!(screen.contains("feature-refund-024"), "{screen}");
        assert!(
            condensed.contains(&first),
            "{condensed}
{screen}"
        );
    }

    #[test]
    fn file_picker_overlay_lists_filtered_paths() {
        let mut state = state(TuiLayout::Desktop);
        state.files = vec!["src/lib.rs".into(), "src/main.rs".into()];
        state.open_file_picker();
        state.insert_file_picker_char('l');
        state.insert_file_picker_char('i');
        state.insert_file_picker_char('b');
        let output = rendered(&state, 100, 28);
        assert!(output.contains("OPEN FILE"));
        assert!(output.contains("src/lib.rs"));
        assert!(!output.contains("src/main.rs"));
    }

    #[test]
    fn agent_surface_uses_a_single_wide_chat_without_repeated_titles() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Agent;
        state.git = "branch main".into();
        state.git_entries = vec![crate::git::GitStatusEntry {
            path: "src/lib.rs".into(),
            original_path: None,
            index_status: ' ',
            worktree_status: 'M',
            untracked: false,
        }];
        let output = rendered(&state, 140, 40);
        assert!(output.contains("/ Agent"));
        assert!(!output.contains("CODING WORKSPACE"));
        assert!(output.contains("CORE"));
        assert!(output.contains("Idle"));
        assert!(!output.contains("CODING AGENT"));
        assert!(!output.contains("CONVERSATION"));
        assert!(!output.contains("SESSION"));
        if state.agent_readiness.starts_with("✓ Ready") {
            assert!(output.contains("Describe a coding task"));
            assert!(output.contains("Open the browser for UI work"));
        }
    }

    #[test]
    fn selected_agent_header_uses_cached_lifecycle_during_workspace_contention() {
        let mut state = state(TuiLayout::Desktop);
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        state.selected_agent = Some(agent_id.clone());
        let mut snapshot = super::super::snapshot::DisplaySnapshot {
            agents: "agent snapshot".into(),
            ..Default::default()
        };
        snapshot
            .agent_states
            .push((agent_id.clone(), crate::AgentStatus::Idle));
        snapshot
            .agent_chrome
            .push(super::super::snapshot::AgentChrome {
                id: agent_id,
                status: crate::AgentStatus::Idle,
                model: None,
                thinking: None,
                session_file: None,
            });
        state.apply_snapshot(&snapshot);

        let _workspace_guard = state.workspace.lock().unwrap();
        assert_eq!(agent_progress(&state), "agent ready for a prompt");
        assert_eq!(agent_presence(&state), ("Idle", false));
    }

    #[test]
    fn agent_transcript_uses_distinct_role_bubbles() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Agent;
        use super::super::projection::{ConversationEntry, ConversationKind};
        state.conversation_items = [
            (ConversationKind::User, "Inspect the failing test."),
            (
                ConversationKind::Assistant,
                "I found the failing assertion.",
            ),
            (ConversationKind::System, "workspace revision 4"),
            (ConversationKind::Alert, "approval required"),
            (ConversationKind::Error, "command failed"),
        ]
        .into_iter()
        .map(|(kind, text)| ConversationEntry {
            kind,
            text: text.into(),
            streaming: false,
            entry_id: None,
            client_message_id: None,
            tool_name: None,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        })
        .collect();

        state.composer_mode = false;
        for (width, height) in [(58, 24), (80, 24), (120, 36)] {
            state.layout = if width < 72 {
                TuiLayout::Mobile
            } else {
                TuiLayout::Desktop
            };
            state.scroll_end();
            let tail = rendered(&state, width, height);
            assert!(!tail.contains("CONVERSATION"));
            assert!(
                tail.contains("ERROR ·"),
                "tail error role missing at {width}x{height}: {tail}"
            );
            assert!(!tail.contains("system SYSTEM"));
            assert!(!tail.contains("ALERT\nALERT"));

            state.scroll_home();
            let top = rendered(&state, width, height);
            assert!(
                top.contains("You"),
                "user role missing at {width}x{height}: {top}"
            );
            assert!(
                top.contains("Glass"),
                "assistant role missing at {width}x{height}: {top}"
            );
            if width >= 120 {
                for marker in ["SYSTEM ·", "ACTION ·", "ERROR ·"] {
                    assert!(
                        top.contains(marker),
                        "missing {marker} at {width}x{height}: {top}"
                    );
                }
            }
        }
    }

    #[test]
    fn glass_transcript_labels_lifecycle_and_tool_evidence_once() {
        let mut lines = vec![
            Line::from("system SYSTEM · workspace revision 4"),
            Line::from("system ✓ glass.browser.navigate · done"),
            Line::from("system ERROR × glass.browser.observe · page unavailable"),
            Line::from("system coreCommand · /status completed"),
        ];
        style_glass_transcript_lines(&mut lines);
        let rendered = lines
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("SYSTEM · workspace revision 4"));
        assert!(rendered.contains("GLASS · glass.browser.navigate · done"));
        assert!(rendered.contains("ERROR · glass.browser.observe · page unavailable"));
        assert!(rendered.contains("CORE · coreCommand · /status completed"));
        assert!(!rendered.contains("system SYSTEM"));
        assert!(!rendered.contains("ERROR ×"));
        assert_eq!(lines[0].spans[0].style.fg, Some(colors().muted));
        assert_eq!(lines[1].spans[0].style.fg, Some(colors().accent_bright));
        assert_eq!(lines[2].spans[0].style.fg, Some(colors().error));
        assert_eq!(lines[3].spans[0].style.fg, Some(colors().core));
    }

    #[test]
    fn glass_transcript_speaker_and_thinking_labels_have_distinct_tones() {
        let mut lines = vec![
            Line::from("❯ YOU"),
            Line::from("GLASS AGENT"),
            Line::from("Thinking…"),
        ];
        style_glass_transcript_lines(&mut lines);
        assert_eq!(lines[0].to_string(), "You");
        assert_eq!(lines[0].spans[0].style.fg, Some(colors().accent_bright));
        assert_eq!(lines[1].to_string(), "Glass");
        assert_eq!(lines[1].spans[0].style.fg, Some(colors().core));
        assert_eq!(lines[2].spans[0].style.fg, Some(colors().muted));
        assert!(
            lines[2].spans[0]
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );
    }

    #[test]
    fn glass_transcript_attributes_native_and_host_tool_cards_at_terminal_widths() {
        use super::super::projection::{ConversationEntry, ConversationKind};

        let cards: Vec<ConversationEntry> = [
            ("bash", "running", "Compiling fixture"),
            (
                "glass.browser.navigate https://example.test",
                "completed",
                "Fixture page loaded",
            ),
            (
                "glass.browser.act click #missing",
                "failed · element not found",
                "Element not found",
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (command, status, output))| ConversationEntry {
            kind: ConversationKind::System,
            text: String::new(),
            streaming: false,
            entry_id: Some(format!("tool-{index}")),
            client_message_id: None,
            tool_name: None,
            tool_card: Some(glass_tui::ToolCard {
                expanded: false,
                call_id: format!("call-{index}"),
                command: command.into(),
                output: output.into(),
                status: status.into(),
                elapsed_ms: Some(1_200),
                spill: None,
                truncated: false,
            }),
            core_ui: None,
            subagent_activity: None,
        })
        .collect();

        for (width, height) in [(80, 24), (112, 32), (160, 48)] {
            for (index, ((card, origin), status)) in cards
                .iter()
                .zip([
                    "✓ CORE · Terminal ·",
                    "✓ GLASS · Browser ·",
                    "× GLASS · Browser ·",
                ])
                .zip(["running", "glass.browser.navigate", "fail"])
                .enumerate()
            {
                let mut state = state(TuiLayout::Desktop);
                state.surface = DevSurface::Agent;
                state.conversation_items = vec![card.clone()];
                let output = rendered(&state, width, height);
                assert!(
                    output.contains(origin) && output.contains(status),
                    "missing {origin} {status} at {width}x{height}, card {index}: {output:?}"
                );
                if index == 0 {
                    assert!(output.contains("Compiling fixture"), "{width}x{height}");
                }
            }
        }
    }

    #[test]
    fn inline_transcript_preserves_shared_markdown_styles_and_viewport_bound() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Agent;
        state.conversation_items = vec![super::super::projection::ConversationEntry {
            kind: super::super::projection::ConversationKind::Assistant,
            text: "A **bold** response.".into(),
            streaming: false,
            entry_id: Some("entry-1".into()),
            client_message_id: None,
            tool_name: None,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        }];
        let text = agent_conversation_text(&state, "", 32, 4);
        assert!(
            !text
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .any(|span| span.style.add_modifier.contains(Modifier::REVERSED)),
            "Reading chat should not highlight the first message as selected"
        );
        state.transcript_navigation_focus = true;
        let focused = agent_conversation_text(&state, "", 32, 4);
        assert!(
            focused
                .lines
                .iter()
                .flat_map(|line| &line.spans)
                .any(|span| span.style.add_modifier.contains(Modifier::REVERSED)),
            "Explicit message navigation must remain visible"
        );
        assert!(text.lines.len() <= 4);
        let lines = text.lines;
        assert!(lines.iter().flat_map(|line| &line.spans).any(|span| {
            span.content.contains("bold") && span.style.add_modifier.contains(Modifier::BOLD)
        }));
    }

    #[test]
    fn agent_transcript_keeps_navigation_keys_out_of_message_text() {
        let mut state = state(TuiLayout::Compact);
        state.surface = DevSurface::Agent;
        state.conversation_items = vec![super::super::projection::ConversationEntry {
            kind: super::super::projection::ConversationKind::Assistant,
            text: "A settled response.".into(),
            streaming: false,
            entry_id: Some("settled-1".into()),
            client_message_id: None,
            tool_name: None,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        }];
        let text = agent_conversation_text(&state, "", 72, 8).to_string();
        assert!(text.contains("A settled response."));
        assert!(!text.contains("PgUp/PgDn"));
        assert!(!text.contains("Home/End"));
        assert!(!text.contains("↓ live"));
        assert!(!text.contains("Ctrl-X abort"));
        assert!(!text.contains("Ctrl-D follow-up"));

        state.composer_steer = true;
        let idle_steer = agent_conversation_text(&state, "", 72, 8).to_string();
        assert!(!idle_steer.contains("Ctrl-X abort"));
        assert!(!idle_steer.contains("Ctrl-D follow-up"));
    }

    #[test]
    fn agent_presence_collapses_activity_and_keeps_approval_as_a_detail() {
        let mut state = state(TuiLayout::Desktop);
        assert_eq!(agent_presence(&state), ("Idle", false));
        state.running_tool_job = Some(9);
        assert_eq!(agent_presence(&state), ("Working", false));
        state.status = "approval required".into();
        assert_eq!(agent_presence(&state), ("Working", false));
        let id = crate::AgentId::parse("agent-0002").unwrap();
        state.selected_agent = Some(id.clone());
        let mut snapshot = super::super::snapshot::DisplaySnapshot::default();
        snapshot
            .agent_states
            .push((id, crate::AgentStatus::Waiting));
        state.apply_snapshot(&snapshot);
        assert_eq!(agent_presence(&state), ("Working", false));
        state.surface = DevSurface::Agent;
        let screen = rendered(&state, 80, 24);
        assert!(!screen.contains("approval needed"), "{screen}");
    }

    #[test]
    fn agent_header_and_footer_agree_across_layouts_and_composer_modes() {
        for layout in [TuiLayout::Desktop, TuiLayout::Mobile] {
            for composer in [false, true] {
                let mut state = state(layout);
                state.surface = DevSurface::Agent;
                state.composer_mode = composer;
                state.agent_readiness = "✓ Ready".into();
                for working in [true, false] {
                    // The last lifecycle message may lag behind the current job.
                    state.running_tool_job = working.then_some(9);
                    state.status = if working {
                        "Glass Agent idle"
                    } else {
                        "Glass Agent working"
                    }
                    .into();
                    let (width, height) = if layout == TuiLayout::Mobile {
                        (48, 24)
                    } else {
                        (100, 35)
                    };
                    let lines = rendered_lines(&state, width, height);
                    let header = lines
                        .iter()
                        .find(|line| line.contains("CORE  "))
                        .expect("agent header");
                    let footer = lines
                        .iter()
                        .rev()
                        .find(|line| {
                            line.contains("follow-up ready") || line.contains("Enter sends")
                        })
                        .expect("agent status footer");
                    let (expected, stale) = if working {
                        ("Working", "Idle")
                    } else {
                        ("Idle", "working")
                    };
                    assert!(header.contains(expected), "{header}");
                    assert!(footer.contains(expected), "{footer}");
                    assert!(!footer.contains(stale), "{footer}");
                }
            }
        }
    }

    #[test]
    fn attention_inbox_keeps_busy_review_feedback_visible() {
        let mut state = state(TuiLayout::Auto);
        state.attention_inbox_open = true;
        state.status = "Cannot verify this review · press Enter to retry".into();
        for detail in [false, true] {
            state.attention_detail_open = detail;
            for (width, height) in [(42, 12), (80, 24)] {
                let output = rendered_lines(&state, width, height).join("\n");
                assert!(output.contains("Cannot verify this review"), "{output}");
                assert!(output.contains("Enter inspect"), "{output}");
            }
        }
    }

    #[test]
    fn quit_confirmation_renders_a_clear_modal() {
        let mut state = state(TuiLayout::Desktop);
        state.request_quit();
        let output = rendered(&state, 80, 24);
        assert!(output.contains("QUIT?"));
        assert!(output.contains("Enter quit"));
        assert!(output.contains("Esc stay"));

        state.quit_check_pending = true;
        let waiting = rendered(&state, 42, 12);
        assert!(waiting.contains("CHECKING EDITOR BUFFERS"), "{waiting}");
        assert!(waiting.contains("Esc stay"), "{waiting}");
        assert!(!waiting.contains("Enter quit"), "{waiting}");
        state.quit_check_pending = false;

        state.editor_exit_prompt = Some(EditorExitPrompt::Unsaved);
        state.quit_confirmation = true;
        let unsaved_output = rendered(&state, 80, 24);
        assert!(unsaved_output.contains("UNSAVED EDITOR CHANGES"));
        assert!(unsaved_output.contains("Enter discard and quit"));
        assert!(unsaved_output.contains("Esc keep editing"));
    }

    #[test]
    fn browser_header_omits_redundant_empty_page_title() {
        let state = state(TuiLayout::Desktop);
        let header = state.browser_chat_header();
        assert_eq!(header.matches("no page").count(), 1);
        assert!(!header.contains("No page · no page"));
    }

    #[test]
    fn browser_inspector_scrolls_selection_into_view_and_hit_tests_entities() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::App;
        state.browser_workspace.state_mut().url = "https://example.test".into();
        state.browser_workspace.replace_entities(
            7,
            (0..40)
                .map(
                    |index| glass_browser::browser_workspace::BrowserWorkspaceEntity {
                        reference: format!("r7:e{index}"),
                        role: "button".into(),
                        name: format!("Entity {index}"),
                        actionable: true,
                        revision: 7,
                    },
                )
                .collect(),
        );
        for _ in 0..24 {
            let _ = state.browser_workspace.reduce(
                glass_browser::browser_workspace::BrowserWorkspaceIntent::MoveSelection {
                    delta: 1,
                },
            );
        }
        assert_eq!(state.browser_workspace.state().selected_entity, Some(24));
        let screen = rendered(&state, 140, 40);
        assert!(screen.contains("[25] Entity 24"), "{screen}");
        assert!(!screen.contains("[1] Entity 0"), "{screen}");

        let area = Rect::new(0, 0, 140, 40);
        let hit = (0..40)
            .flat_map(|row| (0..140).map(move |column| (column, row)))
            .find_map(|(column, row)| {
                browser_entity_at(&state, area, column, row)
                    .and_then(|index| (index == 24).then_some((index, column, row)))
            });
        assert!(
            matches!(hit, Some((24, _, _))),
            "visible selected row hit-tests to entity 24: {hit:?}"
        );
    }

    #[test]
    fn browser_inspector_uses_compact_local_refs() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::App;
        state.browser_workspace.replace_entities(
            7,
            vec![glass_browser::browser_workspace::BrowserWorkspaceEntity {
                reference: "r7:b42".into(),
                role: "button".into(),
                name: "Save".into(),
                actionable: true,
                revision: 7,
            }],
        );
        let output = rendered(&state, 140, 40);
        assert!(output.contains("[1] Save · button"));
        assert!(!output.contains("r7:b42"));
    }

    #[test]
    fn empty_surface_counts_ignore_placeholder_copy() {
        let mut state = state(TuiLayout::Desktop);

        state.surface = DevSurface::Tasks;
        assert!(rendered(&state, 140, 40).contains("TASKS · 0"));

        state.surface = DevSurface::Debug;
        assert!(rendered(&state, 140, 40).contains("DEBUG · 0"));

        state.surface = DevSurface::Terminal;
        state.composer_mode = false;
        let terminal = rendered(&state, 140, 40);
        assert!(terminal.contains("0 running processes"));
        assert!(terminal.contains("No managed processes yet"));
    }

    #[test]
    fn async_startup_shows_loading_instead_of_empty_workspace_claims() {
        let mut state = state(TuiLayout::Desktop);
        state.snapshot_ready = false;
        state.surface = DevSurface::Agent;
        state.git.clear();
        state.git_entries.clear();
        state.tests.clear();

        state.status = "Loading workspace snapshot · first refresh pending · ? help".into();
        let output = rendered(&state, 140, 40);
        assert!(output.contains("Loading workspace snapshot"));
        assert!(!output.contains("branch unavailable"));
        assert!(!output.contains("0 changed"));
    }

    #[test]
    fn history_overlay_has_clean_backdrop_and_phone_bounds() {
        let (mut state, root) = overlay_state();
        state.surface = DevSurface::Git;
        state.git_history.open = true;
        for (width, height) in [(42, 12), (42, 20), (80, 24), (124, 36)] {
            let buffer = rendered_buffer(&state, width, height);
            let output = buffer
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(!output.contains("GLASS DEV"));
            assert!(output.contains('┌') && output.contains('└'));
            assert!(output.contains("HISTORY"));
            if width == 42 {
                assert!(output.contains("Esc back"));
            }
            for row in 0..height {
                for column in [0, 1, width - 2, width - 1] {
                    assert!(buffer[(column, row)].symbol().trim().is_empty());
                }
            }
        }
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn completed_git_actions_remain_visible_inside_history() {
        let (mut state, root) = overlay_state();
        state.surface = DevSurface::Git;
        state.git_history.open = true;
        state.git_history.notice =
            Some("Rebase completed · undo ref refs/glass/undo/123456".into());
        for (width, height) in [(42, 12), (58, 24), (110, 34)] {
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(output.contains("Rebase completed"), "{output}");
            assert!(output.contains("Esc back") || output.contains("GIT HISTORY"));
        }
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn narrow_agent_feedback_takes_priority_over_repeated_send_hint() {
        let mut state = state(TuiLayout::Mobile);
        state.status = "Second thread · completed".into();
        for (width, height) in [(42, 12), (50, 16), (80, 24)] {
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(output.contains("Second thread · completed"), "{output}");
            assert!(output.contains("Idle"), "{output}");
        }
    }

    #[test]
    fn run_picker_clears_source_chrome_and_keeps_floating_bounds_on_small_screens() {
        let (mut state, root) = overlay_state();
        state.surface = DevSurface::Code;
        state.run_menu.open = true;
        state.run_menu.rows = vec![super::super::run_menu::RunTarget::Debug("python".into())];

        for (width, height) in [(42, 12), (42, 20), (80, 24), (124, 36)] {
            let buffer = rendered_buffer(&state, width, height);
            let output = buffer
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(output.contains("RUN AND DEBUG"), "{output}");
            assert!(output.contains("Debug python"), "{output}");
            assert!(output.contains('┌') && output.contains('└'), "{output}");
            assert!(!output.contains("GLASS DEV"), "{output}");
            for row in 0..height {
                for column in [0, 1, width - 2, width - 1] {
                    assert!(buffer[(column, row)].symbol().trim().is_empty(), "{output}");
                }
            }
        }

        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn action_menu_marks_unavailable_rows_and_rejects_execution() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Terminal;
        state.process_entries.clear();
        state.snapshot_ready = true;
        state.open_menu();
        state.menu_selection = 2;

        let output = rendered(&state, 118, 32);
        assert!(output.contains("× View logs"));
        assert!(output.contains("Unavailable"));

        state.run_menu_action();
        assert!(state.menu_open);
        assert!(state.status.contains("unavailable"));
    }

    #[test]
    fn phone_more_route_selection_reports_position_and_keeps_marker_visible() {
        let mut state = state(TuiLayout::Mobile);
        state.surface = DevSurface::More;
        state.selected_more = DevTuiState::more_route_actions().len() - 1;

        let output = rendered(&state, 48, 18);
        let total = DevTuiState::more_route_actions().len();
        assert!(output.contains(&format!("ROUTES · {total}/{total}")));
        assert!(output.contains("› Cockpit status"));
    }

    #[test]
    fn compact_more_surface_keeps_service_routes_reachable() {
        let mut state = state(TuiLayout::Mobile);
        state.surface = DevSurface::More;
        let output = rendered(&state, 48, 18);
        assert!(output.contains("0 kernels"));
        assert!(output.contains("CORE"));
        assert!(output.contains("ROUTES"));
    }

    #[test]
    fn more_phone_surface_shows_every_route_and_the_latest_result() {
        let mut state = state(TuiLayout::Mobile);
        state.surface = DevSurface::More;
        for (index, action) in DevTuiState::more_route_actions().iter().enumerate() {
            state.selected_more = index;
            let output = rendered(&state, 48, 18);
            assert!(
                output.contains(action.label),
                "missing phone route {}",
                action.label
            );
        }

        state.selected_more = 0;
        state.more_result = "External harnesses · ● installed · ○ unavailable".into();
        let output = rendered(&state, 48, 18);
        assert!(output.contains("LAST External harnesses"));
    }

    #[test]
    fn panel_headings_ignore_title_case_catalog_labels() {
        assert!(is_panel_heading("START HERE"));
        assert!(is_panel_heading("HARNESS CATALOG"));
        assert!(!is_panel_heading("Harness catalog"));
        assert!(!is_panel_heading("  ROUTES"));
    }

    #[test]
    fn tasks_and_more_context_keep_counts_on_their_own_lines() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Tasks;
        let tasks = rendered(&state, 120, 32);
        assert!(tasks.contains("0 running"));
        assert!(tasks.contains("0 queued"));
        assert!(tasks.contains("0 failed"));
        assert!(!tasks.contains("0 running · 0 queued · 0"));

        state.surface = DevSurface::More;
        state.harnesses = "● claude    Claude Code".into();
        let more = rendered(&state, 220, 40);
        assert!(more.contains("Harness catalog"));
        assert!(!more.contains("HARNESS CATALOG"));
        assert!(more.contains("0 skills"));
        assert!(more.contains("0 tools"));
    }

    #[test]
    fn empty_debug_workbench_uses_a_single_start_panel() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Debug;
        let output = rendered(&state, 140, 40);
        assert!(output.contains("DEBUG · 0"));
        assert!(output.contains("No debugger sessions"));
        assert!(output.contains("Ctrl-K opens Debug actions"));
        assert!(!output.contains("THREADS"));
        assert!(output.contains("VARIABLES"));
        assert!(output.contains("TESTS"));
    }

    #[test]
    fn guided_task_empty_state_keeps_creation_command_visible() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Tasks;
        let output = rendered(&state, 140, 40);
        assert!(output.contains("No Core conversations yet."));
        assert!(output.contains("Type in Agent to start one"), "{output}");
    }

    #[test]
    fn task_surface_separates_core_thread_state_from_glass_workspace_flows() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Tasks;
        state.snapshot_ready = true;
        state.tasks = "CORE CONVERSATIONS\nCORE · Working · implementer · agent-0001\n\nGLASS WORKSPACE FLOWS\n● task-1  running  build verification".into();
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        state.selected_agent = Some(agent_id.clone());
        state.agent_conversations.insert(
            agent_id,
            super::super::snapshot::AgentConversation {
                core_task_graph: Some(super::super::snapshot::CoreTaskGraph {
                    sequence: Some(11),
                    tasks: vec![super::super::snapshot::CoreTaskRow {
                        id: "generation-11".into(),
                        kind: "gc.generation".into(),
                        status: "running".into(),
                        parent: None,
                        background: false,
                        dependency_count: 0,
                        dependencies: Vec::new(),
                    }],
                    has_more: true,
                    error: None,
                }),
                ..Default::default()
            },
        );
        let output = rendered(&state, 140, 40);
        assert!(output.contains("CORE CONVERSATIONS"));
        assert!(output.contains("CORE · Working"));
        assert!(output.contains("GLASS WORKSPACE FLOWS"));
        assert!(output.contains("task-1  running"));
        assert!(output.contains("CORE · GC TASKS · 1+"));
        assert!(
            output.contains("generation-11 · gc.generation · running"),
            "{output}"
        );
        assert!(output.contains("SUMMARY · GLASS"));

        state.layout = TuiLayout::Mobile;
        let compact = rendered(&state, 64, 24);
        assert!(compact.contains("CORE · GC TASKS"));
        assert!(compact.contains("generation-11"));
    }

    #[test]
    fn revealing_ignored_files_keeps_source_selection_and_returns_to_source_only() {
        let mut state = state(TuiLayout::Auto);
        state.replace_browser_files(
            vec!["a.py".into(), "z.py".into()],
            vec!["__pycache__/a.pyc".into()],
        );
        state.selected_file = 1;
        state.toggle_ignored_files();
        assert_eq!(state.files[state.selected_file], "z.py");
        assert!(state.files.iter().any(|p| p.ends_with(".pyc")));
        state.toggle_ignored_files();
        assert_eq!(state.files[state.selected_file], "z.py");
        assert!(!state.files.iter().any(|p| p.ends_with(".pyc")));
        state.replace_browser_files(Vec::new(), vec!["cache.pyc".into()]);
        assert!(
            state.files.is_empty(),
            "an empty source listing must clear stale files"
        );
    }

    #[test]
    fn phone_binary_recovery_exposes_whole_file_resolution() {
        let mut state = state(TuiLayout::Mobile);
        state.surface = DevSurface::Git;
        state.git_recovery.open = true;
        let path = "assets/customer_invoice_reconciliation_snapshot.bin".to_owned();
        state.git_recovery.data = Some(crate::git::GitRecovery {
            operation: Some(crate::git::GitOperation::Merge),
            conflicts: vec![path.clone()],
            path: Some(path),
            stages: [None, None, None],
            index_fingerprint: None,
            editable: false,
            result: None,
            disk_fingerprint: None,
            result_dirty: false,
            project_revision: 0,
        });
        for height in [12, 20] {
            let output = rendered(&state, 42, height);
            assert!(output.contains("f whole file"), "{output}");
            assert!(output.contains("r refresh"), "{output}");
        }
    }

    #[test]
    fn phone_editor_reserves_filename_dirty_state_and_mode() {
        let mut state = state(TuiLayout::Auto);
        state.surface = DevSurface::Code;
        state.code_edit_mode = true;
        state.focused_editor_path = "src/日本語/customer_invoice_reconciliation_batch_06.py".into();
        state.focused_editor_content = "value = 1\n".into();
        state.focused_editor_dirty = true;
        state.editor_engine.mode = super::super::editor::EditorMode::Insert;
        for (width, height) in [(42, 12), (42, 20), (58, 24), (80, 24), (110, 34)] {
            let output = rendered(&state, width, height);
            let header = output.lines().next().unwrap();
            assert!(header.contains("batch_06.py"), "{width}x{height}\n{output}");
            assert!(header.contains("UNSAVED"), "{width}x{height}\n{output}");
            assert!(header.contains("INSERT"), "{width}x{height}\n{output}");
        }
    }

    #[test]
    fn compact_workspaces_prioritize_source_and_open_diffs() {
        let mut state = state(TuiLayout::Auto);
        state.surface = DevSurface::Code;
        state.lsp.clear();
        let area = Rect::new(0, 0, 80, 24);
        let screen = screen_geometry(&state, area);
        assert!(screen.navigation.is_none());
        let code = code_surface_geometry(&state, screen.surface);
        assert!(code.editor.width >= 54);
        assert!(code.collaboration.is_none());
        assert!(code.editor.height >= 17);
        state.surface = DevSurface::Git;
        state.snapshot_ready = true;
        state.git_entries = vec![crate::git::GitStatusEntry {
            path: "src/long/path/invoice.py".into(),
            original_path: None,
            index_status: ' ',
            worktree_status: 'M',
            untracked: false,
        }];
        state.git_diff_open = true;
        state.git_diff_path = Some("src/long/path/invoice.py".into());
        state.git_diff = "diff --git a/invoice.py b/invoice.py\nindex aaaaaaa..bbbbbbb 100644\n--- a/invoice.py\n+++ b/invoice.py\n@@ -1 +1 @@\n-before_value\n+after_value\n".into();
        // Automatic selection previews leave the file list available.
        assert!(
            !git_surface_geometry(&state, Rect::new(0, 2, 42, 15))
                .files
                .is_empty()
        );
        state.git_diff_expanded = true;
        let output = rendered(&state, 42, 20);
        assert!(output.contains("before_value"), "{output}");
        assert!(output.contains("after_value"), "{output}");
        assert!(!output.contains("diff --git"), "{output}");
        assert!(output.contains("Esc back"), "{output}");
        let geometry = git_surface_geometry(&state, Rect::new(0, 2, 42, 15));
        assert!(geometry.files.is_empty());
        assert_eq!(geometry.diff.height, 15);
        state.close_git_diff();
        state.show_surface(DevSurface::Git);
        assert!(state.git_diff_open, "the selection preview may reload");
        assert!(
            !state.git_diff_expanded,
            "Escape keeps the file list available"
        );
        assert!(
            !git_surface_geometry(&state, Rect::new(0, 2, 42, 15))
                .files
                .is_empty()
        );
    }

    #[test]
    fn surface_empty_states_show_guided_next_actions() {
        let mut desktop = state(TuiLayout::Desktop);
        for (surface, marker) in [
            (DevSurface::App, "Browser actions"),
            (DevSurface::Terminal, "No managed processes"),
            (DevSurface::Tasks, "SUMMARY"),
            (DevSurface::Debug, "TESTS"),
            (DevSurface::More, "ROUTES"),
        ] {
            desktop.surface = surface;
            assert!(
                rendered(&desktop, 140, 40).contains(marker),
                "{surface:?} should expose {marker}"
            );
        }

        let mut compact = state(TuiLayout::Desktop);
        compact.surface = DevSurface::Code;
        let desktop_output = rendered(&compact, 140, 40);
        assert!(!desktop_output.contains("←→ move · Enter open"));
        assert!(!desktop_output.contains("n navigate · t type"));
        let compact_output = rendered(&compact, 100, 28);
        assert!(!compact_output.contains("SURFACES"));
        assert!(!compact_output.contains("←→ move · Enter open"));
    }

    #[test]
    fn progress_overlays_and_visual_fallback_diagnostics_are_visible() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Agent;
        let agent = rendered(&state, 140, 40);
        assert!(agent.contains("Idle"));
        state.surface = DevSurface::App;
        state.browser_workspace.state_mut().url = "https://example.test".into();
        let fallback = rendered(&state, 140, 40);
        assert!(fallback.contains("target"));
        assert!(fallback.contains("Connect a browser") || fallback.contains("visual"));

        state.browser_visual_live = true;
        state.browser_workspace.state_mut().presentation =
            glass_browser::browser_workspace::BrowserPresentationPath::Herdr;
        let herdr = rendered(&state, 140, 40);
        assert!(herdr.contains("Live browser view is active"));
    }

    #[test]
    fn every_surface_exposes_a_distinct_workbench_hierarchy() {
        let mut state = state(TuiLayout::Desktop);

        for (surface, markers) in [
            (DevSurface::Agent, ["CORE", "START HERE"]),
            (DevSurface::Code, ["FILES", "preview"]),
            (DevSurface::App, ["BROWSER", "No page"]),
            (DevSurface::Terminal, ["TERMINAL", "No managed"]),
            (DevSurface::Tasks, ["TASKS", "SUMMARY"]),
            (DevSurface::Git, ["CHANGES", "DIFF"]),
            (DevSurface::Debug, ["DEBUG", "TESTS"]),
            (DevSurface::More, ["CORE", "ROUTES"]),
        ] {
            state.show_surface(surface);
            let output = rendered(&state, 220, 40);
            for marker in markers {
                assert!(
                    output.contains(marker),
                    "{surface:?} should expose {marker}"
                );
            }
        }
    }
    #[test]
    fn terminal_layout_prioritizes_logs_and_scrollback_is_truthful() {
        let (_, processes, logs) = terminal_panel_heights(28, 1);
        assert_eq!(processes, 3);
        assert!(
            logs >= 18,
            "single process leaves most height for logs: {logs}"
        );
        let (_, short_processes, short_logs) = terminal_panel_heights(8, 1);
        assert_eq!(short_processes, 3);
        assert!(
            short_logs >= 3,
            "short layout keeps useful log rows: {short_logs}"
        );

        let content = (1..=23)
            .map(|index| format!("invoice-{index:03} settled"))
            .collect::<Vec<_>>()
            .join("\n");
        let follow = terminal_log_window(&content, 80, 5, 0);
        assert!(follow.contains("invoice-023 settled"), "{follow}");
        let back = terminal_log_window(&content, 80, 5, 3);
        assert_ne!(follow, back);
        assert!(!back.contains("invoice-023 settled"), "{back}");
        assert!(back.contains("invoice-020 settled"), "{back}");
    }

    #[test]
    fn terminal_surface_keeps_process_identity_and_returns_to_log_tail() {
        let mut state = state(TuiLayout::Mobile);
        state.surface = DevSurface::Terminal;
        state.snapshot_ready = true;
        state.process_entries = vec![crate::tui::state::ProcessRow {
            name: "billing".into(),
            command: "python -m billing_worker --queue customer-invoices".into(),
            pid: Some(4242),
            health: crate::development::ProcessHealth::Healthy,
            url: None,
        }];
        state.process_logs = (1..=23)
            .map(|index| format!("invoice-{index:03} settled"))
            .collect::<Vec<_>>()
            .join("\n");

        let follow = rendered(&state, 42, 20);
        assert!(follow.contains("pid 4242"), "{follow}");
        assert!(follow.contains("invoice-023 settled"), "{follow}");
        assert!(follow.contains("LOGS"), "{follow}");

        state.scroll_surface(-10);
        let scrolled = rendered(&state, 42, 20);
        assert_ne!(follow, scrolled);
        assert!(!scrolled.contains("invoice-023 settled"), "{scrolled}");
        state.scroll_end();
        assert_eq!(state.current_scroll(), 0);
        let tail = rendered(&state, 42, 20);
        assert!(tail.contains("invoice-023 settled"), "{tail}");

        let short = rendered(&state, 42, 12);
        assert!(short.contains("billing"), "{short}");
        assert!(short.contains("pid 4242"), "{short}");
        assert!(short.contains("invoice-023 settled"), "{short}");
        assert!(!short.contains("No managed processes"), "{short}");
    }

    #[test]
    fn terminal_and_debug_surfaces_select_rows() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Terminal;
        state.process_entries = vec![
            crate::tui::state::ProcessRow {
                name: "dev".into(),
                command: "npm run dev".into(),
                pid: Some(42),
                health: crate::development::ProcessHealth::Healthy,
                url: Some("http://127.0.0.1:5173/".into()),
            },
            crate::tui::state::ProcessRow {
                name: "test".into(),
                command: "cargo test".into(),
                pid: Some(43),
                health: crate::development::ProcessHealth::Starting,
                url: None,
            },
        ];
        let terminal = rendered(&state, 140, 40);
        assert!(terminal.contains("PROCESSES · 2"));
        assert!(terminal.contains("dev"));
        state.move_process_selection(1);
        assert_eq!(
            state
                .selected_process_entry()
                .map(|entry| entry.name.as_str()),
            Some("test")
        );

        state.surface = DevSurface::Debug;
        state.debug_sessions = vec![crate::tui::state::DebugSessionRow {
            name: "lldb".into(),
            state: crate::debugger::DebugSessionState::Stopped,
            pid: 9,
            breakpoints: 1,
            watches: 0,
        }];
        state.debug_threads = vec![crate::tui::state::DebugThreadRow {
            id: 1,
            name: "main".into(),
        }];
        state.debug_frames = vec![crate::tui::state::DebugFrameRow {
            id: 12,
            name: "main".into(),
            path: Some("src/main.rs".into()),
            line: Some(40),
        }];
        let debug = rendered(&state, 140, 40);
        assert!(debug.contains("DEBUG · 1"));
        assert!(debug.contains("THREADS"));
        assert!(debug.contains("FRAMES"));
        assert!(debug.contains("src/main.rs:40"));
        assert!(debug.contains("VARIABLES"));
        state.debug_pane = crate::tui::state::DebugPane::Frames;
        state.move_debug_selection(0);
        assert_eq!(
            state.selected_debug_frame().and_then(|frame| frame.line),
            Some(40)
        );
    }

    #[test]
    fn git_surface_selects_files_before_loading_focused_diff() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Git;
        state.git = "branch main\nworking tree dirty".into();
        state.git_entries = vec![
            crate::git::GitStatusEntry {
                path: "src/main.rs".into(),
                original_path: None,
                index_status: ' ',
                worktree_status: 'M',
                untracked: false,
            },
            crate::git::GitStatusEntry {
                path: "tests/agent.rs".into(),
                original_path: None,
                index_status: '?',
                worktree_status: '?',
                untracked: true,
            },
        ];

        let output = rendered(&state, 140, 40);
        assert!(output.contains("CHANGES · 2"));
        assert!(output.contains("src/main.rs"));
        assert!(output.contains("agent.rs") && output.contains("tests"));
        assert!(output.contains("src/main.rs"));
        assert!(output.contains("Space stage"));
        assert!(!output.contains("0 staged"));
        assert!(output.contains("1 unstaged"));
        assert!(output.contains("1 untracked"));
        assert!(!output.contains("0!"));

        let medium = rendered(&state, 120, 36);
        assert!(medium.contains("CHANGES · 2"));
        assert!(
            !medium.contains("INDEX/WORKTRE"),
            "narrow changes header should not clip its title: {medium}"
        );

        state.layout = TuiLayout::Auto;
        let compact = rendered(&state, 48, 18);
        assert!(!compact.contains("S:0"), "{compact}");
        assert!(compact.contains("U:1"));
        assert!(compact.contains("?:1"));

        state.move_git_selection(1);
        assert_eq!(
            state.selected_git_entry().map(|entry| entry.path.as_str()),
            Some("tests/agent.rs")
        );
    }

    #[test]
    fn help_scroll_and_git_diff_keep_small_cockpits_interactive() {
        let mut state = state(TuiLayout::Mobile);
        state.toggle_help();
        let help = rendered(&state, 48, 18);
        assert!(help.contains("START"));
        state.scroll_help(16);
        assert!(state.help_scroll <= 16);
        assert!(
            rendered(&state, 48, 18).contains("Browser"),
            "small-screen help must expose the remaining surface list after scrolling"
        );

        state.help_open = false;
        state.surface = DevSurface::Git;
        let mut worker = super::super::snapshot::SnapshotWorker::spawn(&state);
        state.queue_git_diff(&mut worker);
        assert!(state.git_diff_open);
        assert!(state.running_tool_job.is_some());
        assert!(state.git_diff.contains("Loading"));
        drop(worker);
    }

    #[test]
    fn phone_sizes_keep_primary_surfaces_reachable() {
        for (width, height) in [(48, 18), (64, 24), (80, 24)] {
            let mut state = state(TuiLayout::Mobile);
            for expected in DevSurface::PRIMARY {
                state.show_surface(expected);
                assert_eq!(state.surface, expected);
                assert!(rendered(&state, width, height).contains(expected.label()));
            }
        }
    }

    #[test]
    fn composer_palette_focus_and_local_scroll_are_interactive_state() {
        let mut state = state(TuiLayout::Desktop);
        state.open_composer();
        state.insert_composer_text("hello");
        state.composer_backspace();
        assert_eq!(state.composer_input, "hell");
        state.close_composer();

        state.open_palette();
        assert!(rendered(&state, 120, 32).contains("▏"));
        assert!(rendered(&state, 120, 32).contains("GLASS"));
        assert!(rendered(&state, 120, 32).contains("↑↓ move · Enter run · Esc close"));
        assert!(!rendered(&state, 120, 32).contains("SELECT AN ACTION"));
        assert_eq!(state.palette_selection, 0);
        state.move_palette_selection(2);
        assert_eq!(
            state.selected_palette_action().map(|action| action.label),
            state
                .palette_action_indices()
                .get(2)
                .and_then(|index| state.surface_actions().get(*index))
                .map(|action| action.label)
        );
        state.insert_palette_text("browser");
        state.move_palette_cursor(false);
        state.palette_backspace();
        state.insert_palette_char('e');
        assert!(state.command_cursor < state.command_input.len());
        assert!(!state.palette_matches().contains(&"browser"));

        state.close_palette();
        assert!(
            state.composer_mode,
            "closing a Glass palette returns to Agent input"
        );
        state.command_history = vec![
            "editor proposals".into(),
            "agent status".into(),
            "browser observe".into(),
            "review".into(),
        ];
        state.open_palette();
        state.navigate_palette_history(true);
        assert_eq!(state.command_input, "review");
        state.navigate_palette_history(true);
        assert_eq!(state.command_input, "agent status");
        state.navigate_palette_history(false);
        assert_eq!(state.command_input, "review");
        state.command_input = "agnt".into();
        state.command_cursor = state.command_input.len();
        state.complete_palette();
        assert_eq!(state.command_input, "agent");

        state.close_palette();
        state.surface = DevSurface::Code;
        let surface = state.surface;
        state.scroll_surface(3);
        assert_eq!(state.surface, surface);
        assert_eq!(state.current_scroll(), 3);
    }

    #[test]
    fn command_palette_lists_arrow_selectable_surface_actions() {
        let mut palette_state = state(TuiLayout::Desktop);
        palette_state.open_palette();
        let first_page = rendered(&palette_state, 120, 32);
        for marker in ["GLASS", "↑↓ move", "Compose message"] {
            assert!(
                first_page.contains(marker),
                "missing palette marker {marker}"
            );
        }
        assert!(!first_page.contains("GLASS DEV"));
        for (width, height) in [(80, 24), (120, 40)] {
            let buffer = rendered_buffer(&palette_state, width, height);
            let palette_rows = (0..height)
                .filter(|row| {
                    let text = (0..width)
                        .map(|column| buffer[(column, *row)].symbol())
                        .collect::<String>();
                    text.contains("GLASS")
                })
                .count();
            assert!(
                palette_rows <= 9,
                "search plus at most 8 rows: {width}x{height}"
            );
            let output = rendered(&palette_state, width, height);
            assert_eq!(output.matches("↑↓ move · Enter run · Esc close").count(), 1);
            assert!(!output.contains("COMMAND PALETTE"));
        }
        palette_state.insert_palette_text("Glass Core setup guidance");
        assert!(rendered(&palette_state, 80, 24).contains("Glass Core setup guidance"));
        palette_state.command_input.clear();
        palette_state.command_cursor = 0;
        palette_state.palette_selection = 0;

        let mut git_state = state(TuiLayout::Desktop);
        git_state.surface = DevSurface::Git;
        let git_content = command_palette_content(&git_state);
        assert!(git_content.contains("Stage all changes"));
        assert!(!git_content.contains("git stage"));
        assert!(!git_content.contains("Open selected file"));
        assert!(!git_content.contains("COMMAND ROOTS"));

        palette_state.move_palette_selection(5);
        assert_eq!(palette_state.palette_selection, 5);
        assert!(rendered(&palette_state, 120, 32).contains("›"));
        palette_state.scroll_palette(-1);
        assert_eq!(palette_state.palette_selection, 0);
    }

    #[test]
    fn redesigned_action_menu_keeps_selection_and_context_visible() {
        let mut desktop = state(TuiLayout::Desktop);
        desktop.surface = DevSurface::Agent;
        desktop.open_menu();
        assert_eq!(desktop.status, "Command center · Agent");
        let output = rendered(&desktop, 118, 32);
        assert!(output.contains("ACTIONS · Agent"));
        assert!(output.contains("Compose message"));
        assert!(!output.contains("[i]"));
        assert!(output.contains("DETAILS"));
        assert!(output.contains("Start Core conversation"));

        let mut mobile = state(TuiLayout::Mobile);
        mobile.surface = DevSurface::Agent;
        mobile.open_menu();
        assert_eq!(mobile.status, "Command center · Agent");
        mobile.menu_selection = mobile.surface_actions().len();
        assert!(rendered(&mobile, 48, 18).contains("Search commands"));
    }

    #[test]
    fn phone_layout_stacks_surface_panels_without_browser_inspector() {
        let mut state = state(TuiLayout::Mobile);
        state.surface = DevSurface::More;
        let more = rendered(&state, 160, 24);
        let readiness = more.find("CORE").expect("readiness panel");
        let experiments = more.find("EXPERIMENTS").expect("experiments panel");
        let routes = more.find("ROUTES").expect("routes panel");
        assert!(readiness < experiments && experiments < routes);

        state.surface = DevSurface::App;
        state.browser_workspace.state_mut().url = "https://example.test".into();
        let app = rendered(&state, 160, 24);
        assert!(app.contains("VISUAL PLANE"));
        assert!(!app.contains("INSPECTOR"));
    }

    #[test]
    fn phone_composer_preserves_status_for_long_drafts() {
        let mut state = state(TuiLayout::Mobile);
        state.surface = DevSurface::Agent;
        state.open_composer();
        state.insert_composer_text(
            "Inspect the workspace and summarize the three most important development commands",
        );

        let output = rendered(&state, 48, 18);
        assert!(output.contains("development commands"));
        assert!(output.contains("CORE"));
        assert!(output.contains("Enter sends"));
        assert!(output.contains("▌"));
    }

    #[test]
    fn multiline_composer_keeps_cursor_and_send_status_at_every_terminal_size() {
        let mut state = state(TuiLayout::Auto);
        state.surface = DevSurface::Agent;
        state.open_composer();
        state.insert_composer_text(&format!(
            "{} café 日本語 e\u{301} 👩‍💻\nFINAL_DRAFT",
            "long draft ".repeat(30)
        ));
        for (width, height) in [(110, 34), (80, 24), (58, 24), (42, 20), (42, 12)] {
            let output = rendered(&state, width, height);
            assert!(
                output.contains("FINAL_DRAFT▌"),
                "{width}x{height}\n{output}"
            );
            assert!(output.contains("Enter sends"), "{width}x{height}\n{output}");
            let rows =
                composer_input_lines(&state, width - 2, height.saturating_sub(9).clamp(1, 6));
            assert!(rows.iter().all(|row| row.width() <= usize::from(width - 2)));
        }
        state.composer_cursor = 0;
        let output = rendered(&state, 42, 12);
        assert!(output.contains("> ▌long draft"), "{output}");
        assert!(output.contains("Enter sends"));
    }

    #[test]
    fn follow_up_queue_keeps_stale_destination_feedback_visible() {
        let mut state = state(TuiLayout::Auto);
        state.follow_up_queue_open = true;
        state.status = "This item targets an older run · press t to retarget explicitly".into();
        for (width, height) in [(42, 12), (80, 24)] {
            let output = rendered_lines(&state, width, height).join("\n");
            assert!(output.contains("older run"), "{output}");
        }
    }

    #[test]
    fn follow_up_queue_window_keeps_final_selection_visible() {
        let (start, end) = follow_up_queue_window(30, 29, 4);
        assert_eq!((start, end), (26, 30));
        assert!(start <= 29 && 29 < end);
        assert_eq!(follow_up_queue_window(30, 0, 4), (0, 4));
        assert_eq!(follow_up_queue_window(3, 2, 4), (0, 3));
        assert_eq!(follow_up_queue_window(0, 0, 4), (0, 0));
    }

    #[test]
    fn open_files_count_uses_open_documents_not_project_files() {
        let (mut state, root) = overlay_state();
        std::fs::write(
            root.join("a.rs"),
            "a
",
        )
        .unwrap();
        std::fs::write(
            root.join("b.rs"),
            "b
",
        )
        .unwrap();
        state.open_path("a.rs").unwrap();
        state.open_path("b.rs").unwrap();
        state.files = vec!["a.rs".into(), "b.rs".into()];
        state
            .files
            .extend((0..24).map(|index| format!("generated/{index}.rs")));
        state.open_document_picker();
        let screen = rendered(&state, 80, 20);
        assert!(screen.contains("2/2"), "{screen}");
        for character in "a.rs".chars() {
            state.insert_file_picker_char(character);
        }
        let screen = rendered(&state, 80, 20);
        assert!(screen.contains("1/2"), "{screen}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn narrow_open_failure_status_keeps_outcome_and_filename_visible() {
        let (mut state, root) = overlay_state();
        std::fs::write(root.join("a.rs"), "clean\n").unwrap();
        state.open_path("a.rs").expect("initial file opens");
        let missing = "src/billing/nonexistent_customer_invoice_service.py";
        let error = state.open_path(missing).expect_err("missing file fails");
        assert!(error.contains("file does not exist"));

        let screen = rendered(&state, 42, 20);
        assert!(screen.contains("Open failed"), "{screen}");
        assert!(
            screen.contains("nonexis"),
            "useful basename fragment: {screen}"
        );
        let line = status_line(&state, 39);
        assert_eq!(line.spans[0].content.as_ref(), " × ");
        assert!(line.width() <= 39);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn source_search_snippet_keeps_late_match_visible_and_distinct() {
        let line = format!("{}invoice_total{}", "x".repeat(100), "y".repeat(100));
        let preview_start = 101usize.saturating_sub(17);
        let hit = super::super::code_search::SourceMatch {
            path: "src/billing.rs".into(),
            line: 9,
            column: 101,
            text: line[preview_start..].to_string(),
            context_before: Vec::new(),
            context_after: Vec::new(),
            line_fingerprint: "test".into(),
        };
        for width in [42u16, 110u16] {
            let spans = source_hit_snippet_spans(&hit, "invoice_total", false, width, true);
            let line = Line::from(spans.clone());
            assert!(line.width() <= usize::from(width) + 2);
            let text = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            assert!(text.contains("invoice_total"), "width {width}: {text}");
            let matched = spans
                .iter()
                .find(|span| span.content.as_ref() == "invoice_total");
            assert!(
                matched.is_some_and(|span| span.style.add_modifier.contains(Modifier::UNDERLINED)),
                "match span is distinct at width {width}: {spans:?}"
            );
        }
    }

    #[test]
    fn source_search_context_preview_is_available_on_desktop_and_compact_stays_navigable() {
        let mut state = state(TuiLayout::Desktop);
        state.code_search.open = true;
        state.code_search.query = "invoice_total".into();
        state.code_search.results = Some(super::super::code_search::SearchResults {
            matches: vec![super::super::code_search::SourceMatch {
                path: "src/billing.rs".into(),
                line: 12,
                column: 8,
                text: "let invoice_total = subtotal + tax;".into(),
                context_before: vec!["fn totals() {".into(), "    let tax = 2;".into()],
                context_after: vec!["    invoice_total".into(), "}".into()],
                line_fingerprint: "test".into(),
            }],
            truncated: false,
            files_skipped: 0,
        });
        let desktop = rendered(&state, 110, 30);
        assert!(desktop.contains("Context · src/billing.rs:12"), "{desktop}");
        assert!(desktop.contains("fn totals()"), "{desktop}");
        assert!(desktop.contains("invoice_total"), "{desktop}");
        let compact = rendered(&state, 42, 12);
        assert!(compact.contains("invoice_total"), "{compact}");
        assert!(compact.contains("src/billing.rs:12:8"), "{compact}");
        assert!(compact.contains("Enter opens"), "{compact}");
    }

    #[test]
    fn replacement_preview_pans_wide_cells_without_losing_diff_identity() {
        let line = "+let label = \"界🙂 alphabetic tail\";";
        let panned = pan_diff_line(line, 14, 18);
        assert!(panned.starts_with('+'), "{panned}");
        assert!(glass_tui::text::width(&panned) <= 18, "{panned}");
        assert!(
            panned.contains("alphabetic") || panned.contains("alpha"),
            "{panned}"
        );
        let removed = pan_diff_line(&line.replacen('+', "-", 1), 14, 18);
        assert!(removed.starts_with('-'), "{removed}");
        assert_eq!(glass_tui::text::width("界🙂"), 4);
    }

    #[test]
    fn unicode_file_search_highlights_original_casing() {
        let paths = vec!["src/État.py".to_string(), "src/service.py".to_string()];
        let spans = file_search_spans(&paths[0], 42, true, &paths, "état");
        let line = Line::from(spans);
        let text = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(
            text.contains("État.py"),
            "original casing is preserved: {text}"
        );
        assert!(
            !text.contains("état.py"),
            "label casing must not be rewritten: {text}"
        );
        assert!(
            line.spans
                .iter()
                .any(|span| span.style.add_modifier.contains(Modifier::UNDERLINED)),
            "case-insensitive query remains highlighted"
        );
    }

    #[test]
    fn compact_labels_use_terminal_cells_without_splitting_graphemes() {
        let compact = compact_path("src/invoice/abc👩‍💻.py", 7);
        assert!(glass_tui::text::width(&compact) <= 8, "{compact:?}");
        assert!(!compact.contains('\u{200d}') || compact.contains("👩‍💻"));

        let row = palette_row_text("界ab", 8);
        assert_eq!(glass_tui::text::width(&row), 8);
    }

    #[test]
    fn input_preview_uses_cells_without_splitting_joined_graphemes() {
        let input = "ab👩‍💻cd🇯🇵efgh界界";
        let emoji_end = "ab👩‍💻".len();
        for width in 8..15 {
            let (before, after) = input_preview(input, emoji_end, width);
            assert!(
                glass_tui::text::width(&before) + glass_tui::text::width(&after)
                    <= usize::from(width.max(8)).saturating_sub(1),
                "width {width}: {before:?}|{after:?}"
            );
            for part in [&before, &after] {
                if part.contains('\u{200d}') {
                    assert!(part.contains("👩‍💻"), "split ZWJ preview: {part:?}");
                }
                if part.contains('🇯') || part.contains('🇵') {
                    assert!(part.contains("🇯🇵"), "split flag preview: {part:?}");
                }
            }
        }

        let (before, after) = input_preview(input, input.len(), 12);
        assert!(before.starts_with('…'));
        assert!(after.is_empty());
        assert!(glass_tui::text::width(&before) <= 11);
    }

    #[test]
    fn long_input_preview_keeps_cursor_context_visible() {
        let input = "0123456789abcdefghij";
        let (before, after) = input_preview(input, 10, 12);
        assert!(before.starts_with('…'));
        assert!(before.contains('9'));
        assert!(after.starts_with('a'));
        assert!(after.ends_with('…'));
        assert!(before.chars().count() + after.chars().count() < 12);

        let (before, after) = input_preview(input, input.len(), 12);
        assert!(before.starts_with('…'));
        assert!(before.ends_with('j'));
        assert!(after.is_empty());
    }

    #[test]
    fn composer_ctrl_d_mode_toggle_is_visible_and_stateful() {
        let mut state = state(TuiLayout::Mobile);
        state.surface = DevSurface::Agent;
        state.open_composer();
        assert!(!state.composer_steer);
        state.toggle_composer_steer();
        assert!(state.composer_steer);
        assert!(state.status.contains("Steer mode"));
        let output = rendered(&state, 118, 32);
        assert!(!output.contains("Ctrl-D mode"));
        state.toggle_composer_steer();
        assert!(!state.composer_steer);
        assert!(state.status.contains("Follow-up mode"));
    }

    #[test]
    fn agent_transcript_scroll_follows_surface_navigation() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Agent;
        let agent = crate::AgentId::parse("agent-0001").unwrap();
        state.selected_agent = Some(agent.clone());
        let items = (1..=20)
            .map(|line| super::super::projection::ConversationEntry {
                kind: super::super::projection::ConversationKind::User,
                text: format!("TRANSCRIPT_LINE_{line:02}"),
                streaming: false,
                entry_id: None,
                client_message_id: None,
                tool_name: None,
                tool_card: None,
                core_ui: None,
                subagent_activity: None,
            })
            .collect();
        state.agent_conversations.insert(
            agent,
            super::super::snapshot::AgentConversation {
                text: String::new(),
                items,
                reasoning: String::new(),
                ..Default::default()
            },
        );
        let tail = rendered(&state, 118, 20);
        assert!(tail.contains("TRANSCRIPT_LINE_20"));
        state.scroll_home();
        let top = rendered(&state, 118, 20);
        assert!(top.contains("TRANSCRIPT_LINE_01"));
        state.scroll_surface(8);
        let scrolled = rendered(&state, 118, 20);
        assert!(!scrolled.contains("TRANSCRIPT_LINE_01"));
        assert!(scrolled.contains("TRANSCRIPT_LINE_04"));
    }

    #[test]
    fn subagents_view_is_read_only_and_keeps_the_main_composer_hidden() {
        let mut state = state(TuiLayout::Desktop);
        state.surface = DevSurface::Agent;
        let parent = crate::AgentId::parse("agent-0001").unwrap();
        state.selected_agent = Some(parent.clone());
        state.composer_mode = true;
        state.composer_input = "UNSENT_MAIN_DRAFT".into();
        state.composer_cursor = state.composer_input.len();
        state
            .conversation_items
            .push(super::super::projection::ConversationEntry::user(
                "MAIN_TRANSCRIPT_SENTINEL",
                None,
                None,
            ));
        state.subagents_viewer = Some(super::super::state::SubagentViewer {
            parent_agent: parent.clone(),
            parent_session_id: "parent-1".into(),
            list_request_id: String::new(),
            children: vec![serde_json::json!({
                "taskId":"task-child-2",
                "parentSessionId":"parent-1",
                "parentCallId":"call-2",
                "childSessionId":"child-2",
                "taskIndex":2,
                "taskCount":2,
                "readOnly":true,
                "state":"running"
            })],
            live_events: Vec::new(),
            selected_child: 0,
            pending_open_child: None,
            child_entries: Vec::new(),
            selected_entry: 0,
            watching_child: false,
            entries_request_id: None,
            output_inspector: None,
            output_request_id: None,
            pending_output_offset: None,
            entries_cursor: 0,
            entries_has_more: false,
            entries_scroll: 0,
            error: None,
            last_event_sequence: 0,
            previous_composer_mode: true,
        });

        for (width, height) in [(80, 24), (120, 40)] {
            let output = rendered(&state, width, height);
            assert!(output.contains("SUBAGENTS"));
            assert!(output.contains("task-child-2"));
            assert!(output.to_ascii_lowercase().contains("read only"));
            assert!(output.contains("Enter watch"));
            assert!(!output.contains("UNSENT_MAIN_DRAFT"));
            assert!(!output.contains("MAIN_TRANSCRIPT_SENTINEL"));
            assert!(!output.contains("composer"));
            assert!(!output.contains("abort"));
            assert!(!output.contains("approve"));
            if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("create TUI snapshot directory");
                std::fs::write(
                    directory.join(format!("subagents-list-{width}x{height}.txt")),
                    &output,
                )
                .expect("write subagents list snapshot");
            }
        }
        let viewer = state.subagents_viewer.as_mut().unwrap();
        viewer.watching_child = true;
        viewer.child_entries = vec![
            serde_json::json!({"record":{"k":"assistant","t":"CHILD_TRANSCRIPT_SENTINEL"}}),
            serde_json::json!({"record":{"k":"call","id":"child-call-42","name":"bash","args":{"cmd":"printf visible"}}}),
            serde_json::json!({"record":{"k":"bash","id":"child-call-42","name":"bash","cmd":"printf visible","out":"CHILD_TOOL_OUTPUT_SENTINEL","code":0}}),
            serde_json::json!({"record":{"k":"reasoning","t":"PRIVATE_REASONING_SENTINEL"}}),
        ];
        viewer.live_events = vec![
            serde_json::json!({"kind":"tool_end","toolName":"bash","text":"LIVE_TOOL_OUTPUT_SENTINEL","isError":false}),
        ];
        for (width, height) in [(80, 24), (120, 40)] {
            let detail = rendered(&state, width, height);
            assert!(detail.contains("CHILD_TRANSCRIPT_SENTINEL"));
            assert!(detail.contains("child-call-42"));
            assert!(detail.contains("CHILD_TOOL_OUTPUT_SENTINEL"));
            assert!(detail.contains("LIVE_TOOL_OUTPUT_SENTINEL"));
            assert!(!detail.contains("PRIVATE_REASONING_SENTINEL"));
            assert!(!detail.contains("UNSENT_MAIN_DRAFT"));
            if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
                let directory = std::path::PathBuf::from(directory);
                std::fs::create_dir_all(&directory).expect("create TUI snapshot directory");
                std::fs::write(
                    directory.join(format!("subagents-detail-{width}x{height}.txt")),
                    &detail,
                )
                .expect("write subagents detail snapshot");
            }
        }
        state.subagents_viewer.as_mut().unwrap().output_inspector =
            Some(super::super::state::SubagentOutputInspector {
                entry_id: "child-2@512".into(),
                call_id: "child-call-42".into(),
                tool_name: "bash".into(),
                field: "out".into(),
                text: "FULL_OUTPUT_CHUNK_SENTINEL\nnext line".into(),
                field_bytes: 100_000,
                next_offset: Some(16_384),
                scroll: 0,
            });
        let inspector = rendered(&state, 120, 40);
        assert!(inspector.contains("child-call-42"));
        assert!(inspector.contains("FULL_OUTPUT_CHUNK_SENTINEL"));
        assert!(inspector.contains("n load next chunk"));
        assert!(!inspector.contains("UNSENT_MAIN_DRAFT"));
        if let Some(directory) = std::env::var_os("GLASS_TUI_SNAPSHOT_DIR") {
            let directory = std::path::PathBuf::from(directory);
            std::fs::create_dir_all(&directory).expect("create TUI snapshot directory");
            std::fs::write(directory.join("subagents-output-120x40.txt"), &inspector)
                .expect("write subagents output snapshot");
        }
        state.close_subagents_viewer();
        assert_eq!(state.selected_agent, Some(parent));
        assert_eq!(state.composer_input, "UNSENT_MAIN_DRAFT");
        assert_eq!(state.composer_cursor, "UNSENT_MAIN_DRAFT".len());
        assert!(state.composer_mode);
    }
    #[test]
    fn watch_value_state_labels_do_not_depend_on_color() {
        let ok = crate::tui::code_debug::WatchValue {
            expression: "x".into(),
            value: Ok("2".into()),
        };
        let err = crate::tui::code_debug::WatchValue {
            expression: "missing".into(),
            value: Err("NameError".into()),
        };
        assert_eq!(watch_value_label(Some(&ok), false, true).0, "OK");
        assert_eq!(watch_value_label(Some(&err), false, true).0, "ERR");
        assert_eq!(watch_value_label(None, true, true).0, "EVAL");
        assert_eq!(watch_value_label(None, false, false).0, "UNAVAIL");
    }
}

#[cfg(test)]
mod theme_preview_render_tests {
    use super::theme_sample_line;

    #[test]
    fn theme_samples_expose_interface_roles_before_names_truncate() {
        for index in 0..glass_tui::theme::workspace::NAMES.len() {
            let text = theme_sample_line(index, true)
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            assert!(text.starts_with("▸ "), "{text}");
            assert!(text.contains("fn main"), "{text}");
            assert!(text.contains("+add"), "{text}");
            assert!(text.contains("agent"), "{text}");
        }
    }
}

#[cfg(test)]
mod core_task_dependency_view_tests {
    use super::core_task_dependency_lines;
    use crate::tui::snapshot::{CoreTaskGraph, CoreTaskRow};

    fn task(id: &str, parent: Option<&str>, status: &str, dependencies: Vec<&str>) -> CoreTaskRow {
        CoreTaskRow {
            id: id.into(),
            kind: "gc.worker".into(),
            status: status.into(),
            parent: parent.map(str::to_string),
            background: false,
            dependency_count: dependencies.len(),
            dependencies: dependencies.into_iter().map(str::to_string).collect(),
        }
    }

    #[test]
    fn dependency_view_groups_children_and_explains_blocking_without_id_joins() {
        let graph = CoreTaskGraph {
            sequence: Some(7),
            tasks: vec![
                task("parent-build", None, "running", vec![]),
                task("child-test", Some("parent-build"), "running", vec![]),
                task(
                    "child-package",
                    Some("parent-build"),
                    "blocked",
                    vec!["base-image"],
                ),
                task("base-image", None, "failed", vec![]),
            ],
            has_more: false,
            error: None,
        };
        let lines = core_task_dependency_lines(&graph, 2).join("\n");
        assert!(lines.contains("parent-build"), "{lines}");
        assert!(lines.contains("├─child-test"), "{lines}");
        assert!(lines.contains("└─child-package"), "{lines}");
        assert!(lines.contains("BLOCKED BY base-image (failed)"), "{lines}");
        assert!(
            lines.contains(
                "Detail selected task · id child-package · parent parent-build · dependencies base-image"
            ),
            "{lines}"
        );
    }
}
