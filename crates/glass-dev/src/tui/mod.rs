//! Decomposed full Glass Dev terminal application.
//!
//! The event loop keeps overlays above surface keys: quit, editor exit, Core UI,
//! help, menus, pickers, recovery, human mutation confirmation, the
//! full-screen editor, composer dock, then the command palette. Git workbench
//! keys stay live while a diff is open, but they do not trap confirm or
//! palette input. `Ctrl-C` opens quit confirmation from editor input; an
//! already-open unsaved-exit prompt keeps its save/discard/stay choices. Clean
//! `Esc` from NORMAL leaves the editor; unsaved work still asks.

mod bindings;
mod code_assist;
mod code_debug;
mod code_hierarchy;
mod code_locations;
mod code_search;
mod code_structure;
mod code_watches;
mod command;
mod core_conversation;
mod coverage;
mod debug_advanced;
mod debug_console;
mod debug_workflows;
mod editor;
mod editor_layout;
mod file_browser;
mod file_view;
mod git_actions;
mod git_blame;
mod git_history;
mod git_lines;
mod git_recovery;
mod git_resolve;
mod git_signing;
mod git_sync;
mod git_tools;
mod git_worktrees;
mod language_routes;
mod overlay;
mod parse;
mod playbooks;
mod pointer;
mod pr_drafts;
mod pr_review;
mod problems;
mod project_search;
mod project_snippets;
mod projection;
mod refactors;
/// Rendering primitives and frame composition for the development TUI.
pub mod render;
mod repository_assets;
mod repository_manager;
mod run_menu;
mod save_actions;
mod selective_stash;
mod snapshot;
mod snippets;
/// Public reducer state and surface-selection types for the development TUI.
pub mod state;
mod state_file;
mod syntax;
mod test_explorer;

use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use glass_browser::browser::policy::BrowserPolicy;
use glass_browser::browser_workspace::{BrowserConnectionPhase, BrowserWorkspaceIntent};
use glass_browser::cli::args::{
    TuiLayout, TuiLiveBackend, TuiLiveFit, TuiLiveMode, TuiLiveQuality,
};
use glass_browser::presentation::{
    BrowserFrame, CaptureScale, FrameDamage, FrameDropCounts, FrameEncoding,
    PRESENTATION_CONTRACT_SCHEMA_VERSION, PixelSize, TargetResourceIdentity,
};
use glass_browser::terminal_graphics::{GraphicsMode, PaneArea, TerminalGraphics};
use glass_browser::tui::live_view::{
    VisualPath, decide_path, frame_fit, frame_interval_ms, pane_size, png_dimensions,
};
use glass_browser::tui::{HerdrEnvironment, HerdrEvent, HerdrFrame, HerdrGraphicsWorker};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use state::ConversationPicker;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use zeroize::Zeroize;

/// Public TUI state, selected surface, product mode, and responsive class.
pub use state::{DevSurface, DevTuiState, ProductMode, ResponsiveClass};

/// Visual settings used to select the live browser preview path.
#[derive(Debug, Clone, Copy)]
pub struct TuiVisualOptions {
    /// Requested live-rendering mode.
    pub mode: TuiLiveMode,
    /// Preferred rendering backend.
    pub backend: TuiLiveBackend,
    /// Requested image quality.
    pub quality: TuiLiveQuality,
    /// Frame fit policy.
    pub fit: TuiLiveFit,
}

const KITTY_CLEAR: &[u8] = b"\x1b_Ga=d,d=A\x1b\\";

struct VisualRuntime {
    path: VisualPath,
    live: bool,
    quality: TuiLiveQuality,
    fit: TuiLiveFit,
    herdr: Option<HerdrGraphicsWorker>,
    kitty: Option<TerminalGraphics>,
    kitty_generation: u64,
    kitty_pane: Option<PaneArea>,
    kitty_drawn: bool,
}

impl VisualRuntime {
    fn new(
        options: TuiVisualOptions,
    ) -> Result<Self, glass_browser::terminal_graphics::GraphicsError> {
        let herdr_available = HerdrEnvironment::from_process().is_some();
        let path = decide_path(options.mode, options.backend, herdr_available);
        let herdr = matches!(&path, VisualPath::Herdr)
            .then(|| HerdrEnvironment::from_process().map(HerdrGraphicsWorker::spawn))
            .flatten();
        let kitty = if matches!(&path, VisualPath::Kitty) {
            Some(Self::new_kitty_renderer()?)
        } else {
            None
        };
        let live = matches!(
            &path,
            VisualPath::Herdr | VisualPath::Kitty | VisualPath::Ansi
        ) && matches!(options.mode, TuiLiveMode::On | TuiLiveMode::Auto);
        Ok(Self {
            path,
            live,
            quality: options.quality,
            fit: options.fit,
            herdr,
            kitty,
            kitty_generation: 0,
            kitty_pane: None,
            kitty_drawn: false,
        })
    }

    fn new_kitty_renderer()
    -> Result<TerminalGraphics, glass_browser::terminal_graphics::GraphicsError> {
        let identity = TargetResourceIdentity::new("glass-tui", Some("kitty-live".into()))?;
        TerminalGraphics::new(GraphicsMode::Kitty, identity)
    }

    fn request_live(&mut self, live: bool) -> Option<String> {
        if !live {
            self.live = false;
            return None;
        }
        match &self.path {
            VisualPath::Herdr if self.herdr.is_some() => {
                self.live = true;
                None
            }
            VisualPath::Kitty => {
                self.live = true;
                None
            }
            VisualPath::Ansi => {
                self.live = true;
                None
            }
            VisualPath::SemanticOnly { reason } => {
                self.live = false;
                Some(reason.clone())
            }
            VisualPath::Herdr => {
                self.live = false;
                Some("Herdr pane graphics are unavailable in this terminal".into())
            }
        }
    }

    fn sync_state(&self, state: &mut DevTuiState) {
        state.browser_visual_live = self.live;
        let browser = state.browser_workspace.state_mut();
        if !self.live {
            browser.presentation =
                glass_browser::browser_workspace::BrowserPresentationPath::SemanticOnly;
            browser.presentation_reason = match &self.path {
                VisualPath::SemanticOnly { reason } => Some(reason.clone()),
                _ => {
                    Some("visual presentation is off; semantic inspection remains available".into())
                }
            };
            return;
        }
        match self.path {
            VisualPath::Herdr => {
                browser.presentation =
                    glass_browser::browser_workspace::BrowserPresentationPath::Herdr;
                browser.presentation_reason =
                    Some("waiting for the Herdr pane graphics stream".into());
            }
            VisualPath::Kitty => {
                browser.presentation =
                    glass_browser::browser_workspace::BrowserPresentationPath::Kitty;
                browser.presentation_reason =
                    Some("waiting for a Kitty terminal graphics frame".into());
            }
            VisualPath::Ansi => {
                browser.presentation =
                    glass_browser::browser_workspace::BrowserPresentationPath::Ansi;
                browser.presentation_reason =
                    Some("waiting for a bounded ANSI frame; semantic inspector stays live".into());
            }
            VisualPath::SemanticOnly { .. } => {}
        }
    }

    fn poll_events(&self) -> Vec<HerdrEvent> {
        let Some(herdr) = self.herdr.as_ref() else {
            return Vec::new();
        };
        let mut events = Vec::new();
        while let Some(event) = herdr.try_event() {
            events.push(event);
        }
        events
    }

    fn submit_herdr(&self, png: Vec<u8>, columns: u16, rows: u16) -> bool {
        let Some(herdr) = self.herdr.as_ref() else {
            return false;
        };
        let (image_width, image_height) = png_dimensions(&png).unwrap_or((1, 1));
        herdr.try_send(HerdrFrame {
            png,
            image_width,
            image_height,
            viewport_col: 0,
            viewport_row: 3,
            grid_cols: u32::from(columns),
            grid_rows: u32::from(rows.saturating_sub(6).max(1)),
        })
    }

    fn sync_kitty_area(
        &mut self,
        pane: Option<PaneArea>,
        terminal: &mut TerminalGuard,
    ) -> io::Result<()> {
        if !matches!(self.path, VisualPath::Kitty) {
            return Ok(());
        }
        if self.kitty_pane != pane && self.kitty_drawn {
            terminal.write_bytes(KITTY_CLEAR)?;
            self.kitty_drawn = false;
        }
        self.kitty_pane = pane;
        Ok(())
    }

    fn submit_kitty(
        &mut self,
        png: &[u8],
        pane: PaneArea,
        browser_revision: u64,
    ) -> Result<Vec<u8>, String> {
        let (image_width, image_height) =
            png_dimensions(png).ok_or_else(|| "screenshot payload was not a PNG".to_string())?;
        let viewport = PixelSize::new(image_width, image_height);
        viewport
            .validate("screenshot")
            .map_err(|error| error.to_string())?;

        let reset = self
            .kitty
            .as_ref()
            .is_none_or(|graphics| browser_revision < graphics.browser_revision());
        if reset {
            self.kitty = Some(Self::new_kitty_renderer().map_err(|error| error.to_string())?);
            self.kitty_pane = Some(pane);
            self.kitty_drawn = false;
        }
        let graphics = self
            .kitty
            .as_mut()
            .ok_or_else(|| "Kitty renderer is unavailable".to_string())?;
        graphics
            .resize(
                pane,
                viewport,
                viewport,
                CaptureScale::FULL,
                browser_revision,
            )
            .map_err(|error| error.to_string())?;
        self.kitty_generation = self.kitty_generation.saturating_add(1).max(1);
        let frame = BrowserFrame {
            schema_version: PRESENTATION_CONTRACT_SCHEMA_VERSION,
            generation: self.kitty_generation,
            identity: TargetResourceIdentity::new("glass-tui", Some("kitty-live".into()))
                .map_err(|error| error.to_string())?,
            acquired_at_ms: self.kitty_generation,
            viewport,
            content: viewport,
            capture_scale: CaptureScale::FULL,
            encoding: FrameEncoding::Png,
            keyframe: true,
            damage: FrameDamage::Full,
            browser_revision,
            geometry_revision: graphics.geometry_revision(),
            dropped: FrameDropCounts::default(),
        };
        graphics
            .submit(frame, png)
            .map_err(|error| error.to_string())?;
        graphics
            .present_pending()
            .map_err(|error| error.to_string())?;
        let rendered = graphics
            .render_current("")
            .map_err(|error| error.to_string())?;
        if rendered.mode != GraphicsMode::Kitty {
            return Err("Kitty renderer returned a semantic frame".into());
        }
        Ok(rendered.bytes)
    }

    fn mark_kitty_drawn(&mut self) {
        self.kitty_drawn = true;
    }

    fn shutdown(&mut self) -> Vec<u8> {
        self.kitty
            .as_mut()
            .map(TerminalGraphics::shutdown)
            .unwrap_or_default()
    }

    fn disable_herdr(&mut self, reason: String) -> bool {
        if !matches!(self.path, VisualPath::Herdr) {
            return false;
        }
        self.herdr.take();
        self.live = false;
        self.path = VisualPath::SemanticOnly { reason };
        true
    }
}

const VISUAL_PAUSED_STATUS: &str = "Live view paused · browser pane hidden";
const VISUAL_RESUMING_STATUS: &str = "Live view resuming · waiting for a fresh frame";
const VISUAL_PAUSED_REASON: &str = "Live view paused while the browser pane is hidden";
const VISUAL_RESUMING_REASON: &str = "Live view resuming; waiting for a fresh visible frame";

fn preserve_browser_recovery_status(state: &mut DevTuiState) {
    if state.browser_recovery.is_some() {
        state.status = state::BROWSER_RECOVERY_STATUS.into();
    }
}

fn rendered_browser_visual_area(state: &DevTuiState) -> Option<Rect> {
    render::browser_visual_area(
        state,
        Rect::new(0, 0, state.terminal_width, state.terminal_height),
    )
}

fn visual_capture_area(state: &DevTuiState, visual: &VisualRuntime) -> Option<Rect> {
    (visual.live
        && state.browser_visual_live
        && state.browser_workspace.state().connection == BrowserConnectionPhase::Connected)
        .then(|| rendered_browser_visual_area(state))
        .flatten()
}

fn reconcile_visual_pane_visibility(
    state: &mut DevTuiState,
    visual: &VisualRuntime,
    previous_visible: &mut Option<bool>,
    has_pending_job: bool,
    pending_job_hidden: &mut bool,
) -> Option<Rect> {
    let live = visual.live && state.browser_visual_live;
    let area = live.then(|| rendered_browser_visual_area(state)).flatten();
    if !live {
        if previous_visible.take() == Some(true) {
            if has_pending_job {
                *pending_job_hidden = true;
            }
            state.browser_pane = None;
            state.browser_workspace.state_mut().frame_revision = None;
        }
        return None;
    }

    let visible = area.is_some();
    if !visible {
        if *previous_visible != Some(false) {
            if *previous_visible == Some(true) && has_pending_job {
                *pending_job_hidden = true;
            }
            let browser = state.browser_workspace.state_mut();
            browser.frame_revision = None;
            browser.presentation_reason = Some(VISUAL_PAUSED_REASON.into());
            state.browser_pane = None;
            if state.status.starts_with("Live view") {
                state.status = VISUAL_PAUSED_STATUS.into();
            }
        }
    } else if *previous_visible == Some(false) {
        let browser = state.browser_workspace.state_mut();
        if browser.presentation_reason.as_deref() == Some(VISUAL_PAUSED_REASON) {
            browser.presentation_reason = Some(VISUAL_RESUMING_REASON.into());
        }
        if state.status == VISUAL_PAUSED_STATUS {
            state.status = VISUAL_RESUMING_STATUS.into();
        }
    }
    *previous_visible = Some(visible);
    area
}

fn take_visual_result_if_current(
    result_id: u64,
    pending_job: &mut Option<u64>,
    pending_job_hidden: &mut bool,
    pane_available: bool,
) -> bool {
    let belongs_to_pending = *pending_job == Some(result_id);
    if belongs_to_pending {
        *pending_job = None;
    }
    let accepted = belongs_to_pending && !*pending_job_hidden && pane_available;
    if belongs_to_pending {
        *pending_job_hidden = false;
    }
    accepted
}

fn reconcile_browser_visual_request(state: &mut DevTuiState, visual: &mut VisualRuntime) {
    let Some(request) = state.take_browser_visual_request() else {
        return;
    };
    if let Some(reason) = visual.request_live(request.live) {
        visual.sync_state(state);
        state.browser_workspace.state_mut().presentation_reason = Some(reason.clone());
        state.status = format!("Live view unavailable · {reason}");
        return;
    }
    visual.sync_state(state);
    if let Some(failure) = request.failure {
        state.browser_workspace.state_mut().presentation_reason = Some(failure.clone());
        state.status = format!("Live view unavailable · {failure}");
    } else if let Some(status) = request.status {
        state.status = status;
    }
}

/// Run the interactive Glass Dev TUI with the complete browser policy.
pub(crate) fn run_with_browser_policy(
    root: impl AsRef<Path>,
    layout: TuiLayout,
    visual_options: TuiVisualOptions,
    browser_start_defaults: crate::BrowserStartConfig,
    browser_policy: BrowserPolicy,
) -> Result<(), Box<dyn std::error::Error>> {
    run_with_browser_policy_and_resume(
        root,
        layout,
        visual_options,
        browser_start_defaults,
        browser_policy,
        None,
    )
}

pub(crate) fn run_with_browser_policy_and_resume(
    root: impl AsRef<Path>,
    layout: TuiLayout,
    visual_options: TuiVisualOptions,
    browser_start_defaults: crate::BrowserStartConfig,
    browser_policy: BrowserPolicy,
    mut initial_resume: Option<(serde_json::Value, bool)>,
) -> Result<(), Box<dyn std::error::Error>> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("Glass Dev TUI requires an interactive terminal; use a CLI subcommand or --mcp for non-interactive use".into());
    }
    if let Ok(name) = std::env::var("GLASS_TUI_THEME") {
        glass_tui::theme::workspace::select(&name)?;
    }
    let mut state = DevTuiState::open_for_tui_with_browser_policy(root, layout, browser_policy)?;
    state.set_browser_start_defaults(browser_start_defaults);
    let mut visual = VisualRuntime::new(visual_options)?;
    visual.sync_state(&mut state);
    let mut worker = snapshot::SnapshotWorker::spawn(&state);
    worker.request_refresh();
    let mut guard = TerminalGuard::enter()?;
    let mut last_refresh = Instant::now();
    let mut last_editor_reconcile = Instant::now();
    let mut last_visual = Instant::now();
    let mut last_render = Instant::now() - Duration::from_millis(33);
    let mut render_requested = true;
    let mut previous_overlay_mask = 0_u64;
    let mut previous_active_overlay = overlay::active_overlay(&state);
    let mut pointer = pointer::PointerState::default();
    let mut previous_visual_pane_visible = None;
    let mut pending_visual_job = None;
    let mut pending_visual_job_hidden = false;
    loop {
        let size = guard.terminal.size()?;
        if state.snapshot_ready
            && let Some((catalog, direct)) = initial_resume.take()
        {
            state.open_session_picker(&catalog);
            if direct {
                state.submit_session_picker(&mut worker);
            }
            render_requested = true;
        }
        render_requested |= state.poll_native_browser_dialog();
        let active_overlay = overlay::active_overlay(&state);
        reset_pointer_on_overlay_transition(&state, &mut pointer, &mut previous_active_overlay);
        let overlay_mask = terminal_overlay_mask(&state);
        if overlay_mask != previous_overlay_mask {
            guard
                .terminal
                .resize(Rect::new(0, 0, size.width, size.height))?;
            previous_overlay_mask = overlay_mask;
        }
        let resized = state.terminal_width != size.width || state.terminal_height != size.height;
        state.set_terminal_size(size.width, size.height);
        render_requested |= resized;
        let visual_area = reconcile_visual_pane_visibility(
            &mut state,
            &visual,
            &mut previous_visual_pane_visible,
            pending_visual_job.is_some(),
            &mut pending_visual_job_hidden,
        );
        let kitty_area =
            visual_area.map(|area| PaneArea::new(area.x, area.y, area.width, area.height));
        visual.sync_kitty_area(kitty_area, &mut guard)?;
        let render_interval = if state.browser_visual_live && visual.live {
            Duration::from_millis(33)
        } else if active_overlay.is_some() || state.running_tool_job.is_some() {
            Duration::from_millis(100)
        } else if worker.is_busy() {
            // Background snapshots remain responsive without forcing an idle
            // terminal into the interactive overlay cadence.
            Duration::from_millis(250)
        } else {
            Duration::from_secs(1)
        };
        if render_requested || last_render.elapsed() >= render_interval {
            guard.terminal.draw(|frame| render::render(frame, &state))?;
            last_render = Instant::now();
            render_requested = false;
        }
        if state.quit {
            break;
        }
        if event::poll(Duration::from_millis(50))? {
            render_requested = true;
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    let active_overlay = overlay::active_overlay(&state);
                    // The quit modal is the strongest user-facing guard.
                    if active_overlay == Some(overlay::ActiveOverlay::QuitConfirmation) {
                        match key.code {
                            KeyCode::Enter | KeyCode::Char('y' | 'Y') => state.confirm_quit(),
                            KeyCode::Esc | KeyCode::Char('n' | 'N') => state.cancel_quit(),
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::SecretPrompt) {
                        match key.code {
                            KeyCode::Esc => state.secret_prompt_decline(),
                            KeyCode::Enter => state.secret_prompt_submit(),
                            KeyCode::Backspace => state.secret_prompt_backspace(),
                            KeyCode::Char(character)
                                if !key.modifiers.intersects(
                                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                                ) =>
                            {
                                state.secret_prompt_insert_char(character)
                            }
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::ApprovalPrompt) {
                        match key.code {
                            KeyCode::Enter => state.approval_prompt_approve(),
                            KeyCode::Char('y' | 'Y' | 'a' | 'A')
                                if !key.modifiers.intersects(
                                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                                ) =>
                            {
                                state.approval_prompt_approve()
                            }
                            KeyCode::Esc => state.approval_prompt_deny(),
                            KeyCode::Char('n' | 'N' | 'd' | 'D')
                                if !key.modifiers.intersects(
                                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                                ) =>
                            {
                                state.approval_prompt_deny()
                            }
                            KeyCode::PageUp => state.approval_prompt_scroll(-4),
                            KeyCode::PageDown => state.approval_prompt_scroll(4),
                            KeyCode::Up => state.approval_prompt_scroll(-1),
                            KeyCode::Down => state.approval_prompt_scroll(1),
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::ToolOutputInspector) {
                        if state.tool_output_find_input {
                            match key.code {
                                KeyCode::Esc => state.tool_output_find_input = false,
                                KeyCode::Enter => {
                                    state.tool_output_find_input = false;
                                    state.tool_output_find(true);
                                }
                                KeyCode::Backspace => {
                                    state.tool_output_query.pop();
                                }
                                KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                                    state.tool_output_query.clear();
                                }
                                KeyCode::Char(c)
                                    if !c.is_control()
                                        && (key.modifiers.is_empty()
                                            || key.modifiers == KeyModifiers::SHIFT)
                                        && state.tool_output_query.len() + c.len_utf8() <= 256 =>
                                {
                                    state.tool_output_query.push(c);
                                }
                                _ => {}
                            }
                        } else {
                            match key.code {
                                KeyCode::Esc => state.close_tool_output_inspector(),
                                KeyCode::Char('/') => state.tool_output_find_input = true,
                                KeyCode::Char('n') => state.tool_output_find(true),
                                KeyCode::Char('N') => state.tool_output_find(false),
                                KeyCode::Char('y') => state.copy_tool_output_original(),
                                KeyCode::Up => {
                                    state.tool_output_scroll =
                                        state.tool_output_scroll.saturating_sub(1)
                                }
                                KeyCode::Down => {
                                    state.tool_output_scroll =
                                        state.tool_output_scroll.saturating_add(1)
                                }
                                KeyCode::PageUp => {
                                    state.tool_output_scroll =
                                        state.tool_output_scroll.saturating_sub(10)
                                }
                                KeyCode::PageDown => {
                                    state.tool_output_scroll =
                                        state.tool_output_scroll.saturating_add(10)
                                }
                                KeyCode::Home => state.tool_output_scroll = 0,
                                _ => {}
                            }
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::SubagentsViewer) {
                        let watching = state
                            .subagents_viewer
                            .as_ref()
                            .is_some_and(|viewer| viewer.watching_child);
                        let inspecting = state
                            .subagents_viewer
                            .as_ref()
                            .is_some_and(|viewer| viewer.output_inspector.is_some());
                        match (key.code, key.modifiers) {
                            (KeyCode::Esc, _) => state.back_subagents_viewer(),
                            (KeyCode::Char('m' | 'M'), _) => state.close_subagents_viewer(),
                            (KeyCode::Up, _) => state.move_subagent_selection(-1),
                            (KeyCode::Down, _) => state.move_subagent_selection(1),
                            (KeyCode::PageUp, _) if inspecting => {
                                if let Some(viewer) = state.subagents_viewer.as_mut()
                                    && let Some(inspector) = viewer.output_inspector.as_mut()
                                {
                                    inspector.scroll = inspector.scroll.saturating_sub(10);
                                }
                            }
                            (KeyCode::PageDown, _) if inspecting => {
                                if let Some(viewer) = state.subagents_viewer.as_mut()
                                    && let Some(inspector) = viewer.output_inspector.as_mut()
                                {
                                    inspector.scroll = inspector.scroll.saturating_add(10);
                                }
                            }
                            (KeyCode::Home, _) if inspecting => {
                                if let Some(viewer) = state.subagents_viewer.as_mut()
                                    && let Some(inspector) = viewer.output_inspector.as_mut()
                                {
                                    inspector.scroll = 0;
                                }
                            }
                            (KeyCode::PageUp, _) if watching => {
                                for _ in 0..10 {
                                    state.move_subagent_selection(-1);
                                }
                            }
                            (KeyCode::PageDown, _) if watching => {
                                for _ in 0..10 {
                                    state.move_subagent_selection(1);
                                }
                            }
                            (KeyCode::Tab, _) if watching && !inspecting => {
                                state.move_subagent_entry_selection(1)
                            }
                            (KeyCode::BackTab, _) if watching && !inspecting => {
                                state.move_subagent_entry_selection(-1)
                            }
                            (KeyCode::Enter, _) if watching && !inspecting => {
                                if let Err(error) = state.inspect_selected_subagent_output() {
                                    state.set_subagents_viewer_error(error);
                                }
                            }
                            (KeyCode::Enter, _) if !watching => {
                                if let Err(error) = state.watch_selected_subagent() {
                                    state.set_subagents_viewer_error(error);
                                }
                            }
                            (KeyCode::Char('n' | 'N'), _) if inspecting => {
                                if let Err(error) = state.next_subagent_output_chunk() {
                                    state.set_subagents_viewer_error(error);
                                }
                            }
                            (KeyCode::Char('n' | 'N'), _) if watching => {
                                if let Err(error) = state.next_subagent_entries_page() {
                                    state.set_subagents_viewer_error(error);
                                }
                            }
                            _ => {}
                        }
                    } else if active_overlay
                        == Some(overlay::ActiveOverlay::SendAttemptRetryConfirmation)
                    {
                        match key.code {
                            KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                                state.confirm_uncertain_send_retry(&mut worker)
                            }
                            KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                                state.cancel_uncertain_send_retry()
                            }
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::EditorExitPrompt) {
                        state.handle_editor_exit_key(key.code);
                    } else if active_overlay == Some(overlay::ActiveOverlay::NativeGcUiPanel) {
                        match (key.code, key.modifiers) {
                            (KeyCode::Esc, _) => state.close_native_gc_ui_panel(),
                            (KeyCode::Char('u'), modifiers)
                                if modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.native_gc_ui_search_clear()
                            }
                            (KeyCode::Char('/'), modifiers)
                                if !modifiers.intersects(
                                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                                ) =>
                            {
                                state.native_gc_ui_search_start()
                            }
                            (KeyCode::Enter, _) => state.native_gc_ui_search_finish(),
                            (KeyCode::Backspace, _)
                                if state
                                    .native_gc_ui_panel
                                    .as_ref()
                                    .is_some_and(|panel| panel.searching) =>
                            {
                                state.native_gc_ui_search_backspace()
                            }
                            (KeyCode::Char(character), modifiers)
                                if !modifiers.intersects(
                                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                                ) && state
                                    .native_gc_ui_panel
                                    .as_ref()
                                    .is_some_and(|panel| panel.searching) =>
                            {
                                state.native_gc_ui_search_char(character)
                            }
                            (KeyCode::Up, _) | (KeyCode::Char('k'), _)
                                if !state
                                    .native_gc_ui_panel
                                    .as_ref()
                                    .is_some_and(|panel| panel.searching) =>
                            {
                                state.scroll_native_gc_ui(-1)
                            }
                            (KeyCode::Down, _) | (KeyCode::Char('j'), _)
                                if !state
                                    .native_gc_ui_panel
                                    .as_ref()
                                    .is_some_and(|panel| panel.searching) =>
                            {
                                state.scroll_native_gc_ui(1)
                            }
                            (KeyCode::PageUp, _) => state.scroll_native_gc_ui(-8),
                            (KeyCode::PageDown, _) => state.scroll_native_gc_ui(8),
                            (KeyCode::Home, _) => state.scroll_native_gc_ui(i32::MIN),
                            (KeyCode::End, _) => state.scroll_native_gc_ui(i32::MAX),
                            _ => {}
                        }
                    } else if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        state.request_quit();
                    } else if active_overlay == Some(overlay::ActiveOverlay::BrowserDialog) {
                        state.handle_native_browser_dialog_key(key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::Help) {
                        match key.code {
                            KeyCode::Esc | KeyCode::Char('?') => state.toggle_help(),
                            KeyCode::Up | KeyCode::Char('k') => state.scroll_help(-1),
                            KeyCode::Down | KeyCode::Char('j') => state.scroll_help(1),
                            KeyCode::PageUp => state.scroll_help(-8),
                            KeyCode::PageDown => state.scroll_help(8),
                            KeyCode::Home => state.help_scroll = 0,
                            _ => {}
                        }
                    } else if matches!(
                        active_overlay,
                        None | Some(
                            overlay::ActiveOverlay::Composer
                                | overlay::ActiveOverlay::FullscreenEditor
                        )
                    ) && key.code == KeyCode::Tab
                        && key
                            .modifiers
                            .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
                    {
                        state.previous_surface();
                    } else if matches!(
                        active_overlay,
                        None | Some(
                            overlay::ActiveOverlay::Composer
                                | overlay::ActiveOverlay::FullscreenEditor
                        )
                    ) && key.code == KeyCode::Tab
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        state.next_surface();
                    } else if matches!(
                        active_overlay,
                        None | Some(
                            overlay::ActiveOverlay::Composer
                                | overlay::ActiveOverlay::FullscreenEditor
                        )
                    ) && key.modifiers.contains(KeyModifiers::ALT)
                        && let KeyCode::Char(digit @ '1'..='8') = key.code
                    {
                        let number = digit.to_digit(10).unwrap_or_default() as usize - 1;
                        let surfaces: &[DevSurface] = if state
                            .responsive_class(state.terminal_width, state.terminal_height)
                            == ResponsiveClass::Phone
                        {
                            &DevSurface::PHONE
                        } else {
                            &DevSurface::PRIMARY
                        };
                        if let Some(surface) = surfaces.get(number) {
                            state.show_surface(*surface);
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::AttentionInbox) {
                        handle_attention_key(&mut state, key.code, key.modifiers);
                    } else if let Some(picker) = active_conversation_picker(active_overlay) {
                        handle_conversation_picker_key(
                            &mut state,
                            &mut worker,
                            picker,
                            key.code,
                            key.modifiers,
                        );
                    } else if active_overlay == Some(overlay::ActiveOverlay::RunMenu) {
                        match key.code {
                            KeyCode::Esc | KeyCode::F(5) | KeyCode::Char('q') => {
                                state.run_menu.open = false
                            }
                            KeyCode::Up | KeyCode::Char('k') => state.run_menu.move_selection(-1),
                            KeyCode::Down | KeyCode::Char('j') => state.run_menu.move_selection(1),
                            KeyCode::PageUp => state.run_menu.move_selection(-10),
                            KeyCode::PageDown => state.run_menu.move_selection(10),
                            KeyCode::Enter => state.activate_run_target(),
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::CodeAssist) {
                        code_assist::handle_key(&mut state, &worker, key.code);
                    } else if active_overlay == Some(overlay::ActiveOverlay::CodeDebug) {
                        handle_code_debug_panel_key(&mut state, &worker, key);
                    } else if state.surface == DevSurface::Code
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::FullscreenEditor)
                        )
                        && matches!(key.code, KeyCode::Char('b' | 'B'))
                        && key
                            .modifiers
                            .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
                    {
                        state.open_git_blame(&worker, false);
                    } else if state.surface == DevSurface::Code
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::FullscreenEditor)
                        )
                        && handle_code_debug_shortcut(&mut state, key)
                    {
                    } else if active_overlay == Some(overlay::ActiveOverlay::Problems) {
                        match key.code {
                            KeyCode::Esc if state.problems.refactors => state.problems.close(),
                            KeyCode::Esc
                                if state.problems.fixes.is_some()
                                    || state.problems.fix_pending.is_some() =>
                            {
                                state.problems.clear_fixes()
                            }
                            KeyCode::Esc => state.problems.close(),
                            KeyCode::Up => state.problems.move_selection(-1),
                            KeyCode::Down => state.problems.move_selection(1),
                            KeyCode::PageUp => state.problems.move_selection(-10),
                            KeyCode::PageDown => state.problems.move_selection(10),
                            KeyCode::Enter if state.problems.fixes.is_some() => {
                                state.preview_problem_quick_fix()
                            }
                            KeyCode::Enter if state.problems.fix_pending.is_none() => {
                                state.open_problem_source()
                            }
                            KeyCode::Char('a')
                                if key.modifiers.is_empty()
                                    && state.problems.fixes.is_none()
                                    && state.problems.fix_pending.is_none() =>
                            {
                                state.request_problem_quick_fixes(&worker)
                            }
                            KeyCode::Char('r')
                                if key.modifiers == KeyModifiers::NONE
                                    && state.problems.fixes.is_none()
                                    && state.problems.fix_pending.is_none() =>
                            {
                                state.rerun_problem_suite();
                            }
                            _ => {}
                        }
                    } else if state.surface == DevSurface::Code
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::FullscreenEditor)
                        )
                        && matches!(key.code, KeyCode::Char('m' | 'M'))
                        && key
                            .modifiers
                            .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
                    {
                        state.problems.open = true;
                    } else if active_overlay == Some(overlay::ActiveOverlay::GitSigning) {
                        git_signing::key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::SelectiveStash) {
                        selective_stash::key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::GitResolve) {
                        git_resolve::key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::GitRecovery) {
                        handle_git_recovery_key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::DebugWorkflows) {
                        debug_workflows::key(&mut state, &worker, key.code);
                    } else if active_overlay == Some(overlay::ActiveOverlay::Coverage) {
                        coverage::key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::DebugConsole) {
                        debug_console::key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::CodeStructure) {
                        code_structure::key(&mut state, &worker, key.code);
                    } else if active_overlay == Some(overlay::ActiveOverlay::TestExplorer) {
                        test_explorer::key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::RepositoryAssets) {
                        repository_assets::key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::DebugAdvanced) {
                        debug_advanced::key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::CodeHierarchy) {
                        code_hierarchy::handle_key(&mut state, &worker, key.code);
                    } else if active_overlay == Some(overlay::ActiveOverlay::PrReview) {
                        pr_review::handle_key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::RepoManager) {
                        repository_manager::handle_key(
                            &mut state,
                            &worker,
                            key.code,
                            key.modifiers,
                        );
                    } else if active_overlay == Some(overlay::ActiveOverlay::GitTools) {
                        git_tools::handle_key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay == Some(overlay::ActiveOverlay::GitHistory) {
                        handle_git_history_key(&mut state, &worker, key.code, key.modifiers);
                    } else if active_overlay.is_none()
                        && state.surface == DevSurface::Git
                        && state.git_lines.is_some()
                    {
                        git_lines::handle_key(&mut state, key.code);
                    } else if active_overlay == Some(overlay::ActiveOverlay::ThreadGitReview) {
                        if key.code == KeyCode::Esc {
                            state.close_thread_git_review();
                        } else if let Some(review) = &mut state.thread_git_review {
                            let delta = match key.code {
                                KeyCode::Up | KeyCode::Char('k') => -1,
                                KeyCode::Down | KeyCode::Char('j') => 1,
                                KeyCode::PageUp => -10,
                                KeyCode::PageDown => 10,
                                KeyCode::Home => i16::MIN,
                                _ => 0,
                            };
                            if delta != 0 {
                                let limit = review
                                    .result
                                    .as_ref()
                                    .and_then(|result| result.as_ref().ok())
                                    .map_or(0, |result| {
                                        result.diff.lines().count().saturating_sub(1)
                                    });
                                review.scroll = review
                                    .scroll
                                    .saturating_add_signed(delta)
                                    .min(limit.min(u16::MAX as usize) as u16);
                            }
                        }
                    } else if state.surface == DevSurface::Agent
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::Composer)
                        )
                        && matches!(key.code, KeyCode::Char('d' | 'D'))
                        && key
                            .modifiers
                            .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
                    {
                        state.open_thread_git_review(&worker);
                    } else if state.surface == DevSurface::Code
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::FullscreenEditor)
                        )
                        && matches!(key.code, KeyCode::Char('l' | 'L'))
                        && key
                            .modifiers
                            .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
                    {
                        state.open_git_history(&worker, true);
                    } else if active_overlay == Some(overlay::ActiveOverlay::CodeSearch) {
                        handle_code_search_key(&mut state, &worker, key.code, key.modifiers);
                    } else if state.surface == DevSurface::Code
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::FullscreenEditor)
                        )
                        && transcript_search_shortcut(key.code, key.modifiers)
                    {
                        state.code_search.open = true;
                    } else if active_overlay == Some(overlay::ActiveOverlay::TranscriptSearch) {
                        if state.project_search.open {
                            handle_project_search_key(&mut state, key.code, key.modifiers);
                        } else if project_search_shortcut(key.code, key.modifiers) {
                            state.open_project_search(&worker);
                        } else {
                            handle_transcript_search_key(&mut state, key.code, key.modifiers);
                        }
                    } else if state.surface == DevSurface::Agent
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::Composer)
                        )
                        && project_search_shortcut(key.code, key.modifiers)
                    {
                        state.open_project_search(&worker);
                    } else if state.surface == DevSurface::Agent
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::Composer)
                        )
                        && transcript_search_shortcut(key.code, key.modifiers)
                    {
                        state.open_transcript_search();
                    } else if state.surface == DevSurface::Agent
                        && state.reasoning_view_open
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::Composer)
                        )
                    {
                        match key.code {
                            KeyCode::Esc => state.toggle_reasoning_view(),
                            KeyCode::Char('t' | 'T')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.toggle_reasoning_view()
                            }
                            KeyCode::Up | KeyCode::Char('k') => state.scroll_surface(-1),
                            KeyCode::Down | KeyCode::Char('j') => state.scroll_surface(1),
                            KeyCode::PageUp => state.scroll_surface(-10),
                            KeyCode::PageDown => state.scroll_surface(10),
                            _ => {}
                        }
                    } else if state.surface == DevSurface::Agent
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::Composer)
                        )
                        && key.code == KeyCode::Char('t')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        state.toggle_reasoning_view();
                    } else if state.surface == DevSurface::Agent
                        && matches!(
                            active_overlay,
                            None | Some(overlay::ActiveOverlay::Composer)
                        )
                        && key.code == KeyCode::Char('T')
                        && key
                            .modifiers
                            .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
                    {
                        state.open_thread_picker();
                    } else if matches!(
                        active_overlay,
                        None | Some(overlay::ActiveOverlay::Composer)
                    ) && attention_shortcut(key.code, key.modifiers)
                    {
                        state.open_attention_inbox();
                    } else if matches!(
                        active_overlay,
                        None | Some(overlay::ActiveOverlay::Composer)
                    ) && key.code == KeyCode::Char('q')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        state.open_follow_up_queue();
                    } else if active_overlay.is_none() && key.code == KeyCode::Char('?') {
                        state.toggle_help();
                    } else if active_overlay.is_none()
                        && key.code == KeyCode::Char('/')
                        && !key.modifiers.intersects(
                            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                        )
                    {
                        state.open_gc_command_menu(&mut worker);
                    } else if active_overlay == Some(overlay::ActiveOverlay::CommandCenterMenu) {
                        match key.code {
                            KeyCode::Esc => state.close_menu(),
                            KeyCode::Enter => state.run_menu_action(),
                            KeyCode::Up | KeyCode::Char('k') => state.move_menu_selection(-1),
                            KeyCode::Down | KeyCode::Char('j') => state.move_menu_selection(1),
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::BrowserTargetPicker) {
                        match key.code {
                            KeyCode::Esc => state.close_browser_target_picker(),
                            KeyCode::Enter => state.select_browser_target(),
                            KeyCode::Up | KeyCode::Char('k') => {
                                state.move_browser_target_selection(-1)
                            }
                            KeyCode::Down | KeyCode::Char('j') => {
                                state.move_browser_target_selection(1)
                            }
                            KeyCode::Backspace => state.browser_target_backspace(),
                            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                state.clear_browser_target_query()
                            }
                            KeyCode::Char(character) => {
                                state.insert_browser_target_query(character)
                            }
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::FollowUpQueue) {
                        if state.follow_up_queue_retry_confirmation.is_some() {
                            match key.code {
                                KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                                    state.confirm_follow_up_queue_retry()
                                }
                                KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                                    state.cancel_follow_up_queue_retry()
                                }
                                _ => {}
                            }
                        } else if state.follow_up_queue_is_editing() {
                            match (key.code, key.modifiers) {
                                (KeyCode::Esc, _) => state.cancel_follow_up_queue_edit(),
                                (KeyCode::Enter, value) if value.contains(KeyModifiers::SHIFT) => {
                                    state
                                        .follow_up_queue_edit_text
                                        .insert(state.follow_up_queue_edit_cursor, '\n');
                                    state.follow_up_queue_edit_cursor += 1;
                                }
                                (KeyCode::Enter, _) => state.commit_follow_up_queue_edit(),
                                (KeyCode::Backspace, _) => state.follow_up_queue_edit_backspace(),
                                (KeyCode::Left, _) => {
                                    state.follow_up_queue_edit_cursor = state
                                        .follow_up_queue_edit_text
                                        [..state.follow_up_queue_edit_cursor]
                                        .char_indices()
                                        .next_back()
                                        .map_or(0, |(index, _)| index);
                                }
                                (KeyCode::Right, _) => {
                                    if let Some(character) = state.follow_up_queue_edit_text
                                        [state.follow_up_queue_edit_cursor..]
                                        .chars()
                                        .next()
                                    {
                                        state.follow_up_queue_edit_cursor += character.len_utf8();
                                    }
                                }
                                (KeyCode::Char('a'), value)
                                    if value.contains(KeyModifiers::CONTROL) =>
                                {
                                    state.follow_up_queue_edit_cursor = 0;
                                }
                                (KeyCode::Char('e'), value)
                                    if value.contains(KeyModifiers::CONTROL) =>
                                {
                                    state.follow_up_queue_edit_cursor =
                                        state.follow_up_queue_edit_text.len();
                                }
                                (KeyCode::Char(character), _) => {
                                    state.follow_up_queue_edit_char(character)
                                }
                                _ => {}
                            }
                        } else if attention_shortcut(key.code, key.modifiers) {
                            state.close_follow_up_queue();
                            state.open_attention_inbox();
                        } else {
                            match key.code {
                                KeyCode::Esc => state.close_follow_up_queue(),
                                KeyCode::Enter => {
                                    state.dispatch_selected_follow_up_queue_entry(&mut worker)
                                }
                                KeyCode::Up | KeyCode::Char('k') => {
                                    state.move_follow_up_queue_selection(-1)
                                }
                                KeyCode::Down | KeyCode::Char('j') => {
                                    state.move_follow_up_queue_selection(1)
                                }
                                KeyCode::Char('a') => state.begin_follow_up_queue_add(
                                    crate::thread_store::FollowUpQueueMode::FollowUp,
                                ),
                                KeyCode::Char('s') => state.begin_follow_up_queue_add(
                                    crate::thread_store::FollowUpQueueMode::Steer,
                                ),
                                KeyCode::Char('e') => state.begin_follow_up_queue_edit(),
                                KeyCode::Char('d') => state.remove_selected_follow_up_queue_entry(),
                                KeyCode::Char('<') => {
                                    state.reorder_selected_follow_up_queue_entry(-1)
                                }
                                KeyCode::Char('>') => {
                                    state.reorder_selected_follow_up_queue_entry(1)
                                }
                                KeyCode::Char('t') => {
                                    state.retarget_selected_follow_up_queue_entry()
                                }
                                _ => {}
                            }
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::BrowserRecovery) {
                        match key.code {
                            KeyCode::Esc => state.dismiss_browser_recovery(),
                            KeyCode::Char('1') => state.accept_browser_recovery(0, &mut worker),
                            KeyCode::Char('2') => state.accept_browser_recovery(1, &mut worker),
                            KeyCode::Char('3')
                                if state
                                    .browser_recovery
                                    .as_ref()
                                    .is_some_and(|offer| offer.compatible_endpoint) =>
                            {
                                state.accept_browser_recovery(2, &mut worker)
                            }
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::MutationConfirmation) {
                        match key.code {
                            KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                                state.approve_confirmation_async(&mut worker);
                            }
                            KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                                state.deny_confirmation();
                            }
                            KeyCode::PageUp => {
                                if let Some(pending) = state.pending_confirmation.as_mut() {
                                    pending.scroll = pending.scroll.saturating_sub(4);
                                }
                            }
                            KeyCode::PageDown => {
                                if let Some(pending) = state.pending_confirmation.as_mut() {
                                    pending.scroll = pending.scroll.saturating_add(4).min(512);
                                }
                            }
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::FullscreenEditor) {
                        match (key.code, key.modifiers) {
                            (KeyCode::Char('a' | 'A'), value)
                                if state.surface == DevSurface::Code
                                    && value.contains(KeyModifiers::CONTROL)
                                    && value.contains(KeyModifiers::SHIFT) =>
                            {
                                state.attach_focused_code_context();
                            }
                            (KeyCode::Char('x' | 'X'), value)
                                if state.surface == DevSurface::Code
                                    && value.contains(KeyModifiers::CONTROL)
                                    && value.contains(KeyModifiers::SHIFT) =>
                            {
                                state.toggle_composer_code_context();
                            }
                            (KeyCode::Char('l'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.focus_composer_dock();
                            }
                            (KeyCode::Char('g'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.jump_to_app_keep_dock();
                            }
                            (KeyCode::Esc, _) => state.handle_editor_escape(),
                            _ => state.edit_code_key(key.code, key.modifiers),
                        }
                    } else if dispatch_file_picker_key(&mut state, key.code, key.modifiers) {
                    } else if active_overlay == Some(overlay::ActiveOverlay::GcCommandMenu) {
                        match (key.code, key.modifiers) {
                            (KeyCode::Esc, _) => state.cancel_gc_command_menu(),
                            (KeyCode::Backspace, _) if state.gc_command_query.is_empty() => {
                                state.dismiss_gc_command_menu_trigger();
                            }
                            (KeyCode::Home, _) => state.select_gc_command_first(),
                            (KeyCode::End, _) => state.select_gc_command_last(),
                            (KeyCode::PageUp, _) => {
                                let step = render::gc_command_menu_geometry_for_screen(&state)
                                    .visible_command_rows
                                    .max(1) as i32;
                                state.move_gc_command_selection(-step);
                            }
                            (KeyCode::PageDown, _) => {
                                let step = render::gc_command_menu_geometry_for_screen(&state)
                                    .visible_command_rows
                                    .max(1) as i32;
                                state.move_gc_command_selection(step);
                            }
                            (KeyCode::Enter, _) => state.submit_gc_command_selection(&mut worker),
                            (KeyCode::Tab, _) => state.complete_gc_command_selection(),
                            (KeyCode::Up, _) => state.move_gc_command_selection(-1),
                            (KeyCode::Down, _) => state.move_gc_command_selection(1),
                            (KeyCode::Backspace, _) => state.backspace_gc_command_query(),
                            (KeyCode::Char(character), modifiers)
                                if !modifiers.intersects(
                                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                                ) =>
                            {
                                state.insert_gc_command_query(character)
                            }
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::Composer)
                        && state.surface == DevSurface::Agent
                        && matches!(
                            key.code,
                            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End
                        )
                    {
                        match key.code {
                            KeyCode::PageUp => state.scroll_surface(-10),
                            KeyCode::PageDown => state.scroll_surface(10),
                            KeyCode::Home => state.scroll_home(),
                            KeyCode::End => state.scroll_end(),
                            _ => unreachable!("matched transcript scroll key"),
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::Composer)
                        && state.surface == DevSurface::Agent
                        && state.transcript_navigation_focus
                    {
                        match key.code {
                            KeyCode::Up | KeyCode::Char('k') => {
                                state.move_transcript_selection(-1);
                            }
                            KeyCode::Down | KeyCode::Char('j') => {
                                state.move_transcript_selection(1);
                            }
                            KeyCode::Char('e') if state.selected_subagent_activity().is_some() => {
                                state.toggle_selected_subagent_exchange();
                            }
                            KeyCode::Enter if state.selected_subagent_activity().is_some() => {
                                state.open_selected_subagent_activity();
                            }
                            KeyCode::Enter => {
                                state.status =
                                    "Select a child activity card · Esc returns to the composer"
                                        .into();
                            }
                            KeyCode::Esc => state.return_to_composer_focus(),
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::Composer) {
                        match (key.code, key.modifiers) {
                            (KeyCode::Up, modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.focus_transcript_navigation(-1);
                            }
                            (KeyCode::Down, modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.focus_transcript_navigation(1);
                            }
                            (KeyCode::Char('k'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.open_palette();
                            }
                            (KeyCode::Char('f'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.fork_selected_transcript(&mut worker);
                            }
                            (KeyCode::Char('r'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.rewind_selected_transcript(&mut worker);
                            }
                            (KeyCode::Char('e'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.edit_last_user_message();
                            }
                            (KeyCode::Char('o'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers
                                        .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT) =>
                            {
                                state.open_tool_output_inspector();
                            }
                            (KeyCode::Char('o'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.toggle_transcript_expand();
                            }
                            (KeyCode::Esc, _) => state.close_composer(),
                            (KeyCode::Enter, value)
                                if value.intersects(
                                    KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT,
                                ) =>
                            {
                                let (outcome, text, cursor) = core_conversation::edit_draft(
                                    &state.composer_input,
                                    state.composer_cursor,
                                    key,
                                );
                                state.set_composer_edit(text, cursor);
                                if matches!(outcome, glass_tui::Edit::Submit(_)) {
                                    state.submit_composer(&mut worker);
                                }
                            }
                            (KeyCode::Enter, _) => state.submit_composer(&mut worker),
                            (KeyCode::Char('/'), modifiers)
                                if state.composer_input.is_empty()
                                    && state.composer_cursor == 0
                                    && !modifiers.intersects(
                                        KeyModifiers::CONTROL
                                            | KeyModifiers::ALT
                                            | KeyModifiers::SUPER,
                                    ) =>
                            {
                                state.open_gc_command_menu(&mut worker)
                            }
                            (KeyCode::Tab, _) => state.complete_composer_mention(),
                            (KeyCode::Up, _) => state.navigate_composer_history(true),
                            (KeyCode::Down, _) => state.navigate_composer_history(false),
                            (KeyCode::Char('p'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.navigate_composer_history(true);
                            }
                            (KeyCode::Char('n'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.navigate_composer_history(false);
                            }
                            (KeyCode::Char('x' | 'X'), value)
                                if state.surface == DevSurface::Code
                                    && value.contains(KeyModifiers::CONTROL)
                                    && value.contains(KeyModifiers::SHIFT) =>
                            {
                                state.toggle_composer_code_context();
                            }
                            (KeyCode::Char('a' | 'A'), value)
                                if state.surface == DevSurface::Code
                                    && value.contains(KeyModifiers::CONTROL)
                                    && value.contains(KeyModifiers::SHIFT) =>
                            {
                                state.attach_focused_code_context();
                            }
                            (KeyCode::Char('x'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.abort_selected_agent(&mut worker);
                            }
                            (KeyCode::Char('d'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.toggle_composer_steer();
                            }
                            (KeyCode::Char('g'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.jump_to_app_keep_dock();
                            }
                            _ => {
                                let (outcome, text, cursor) = core_conversation::edit_draft(
                                    &state.composer_input,
                                    state.composer_cursor,
                                    key,
                                );
                                state.set_composer_edit(text, cursor);
                                if matches!(outcome, glass_tui::Edit::Submit(_)) {
                                    state.submit_composer(&mut worker);
                                }
                            }
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::ThemePreview) {
                        match key.code {
                            KeyCode::Esc => state.cancel_theme_preview(),
                            KeyCode::Enter => state.accept_theme_preview(),
                            KeyCode::Up | KeyCode::Char('k') => state.move_theme_preview(-1),
                            KeyCode::Down | KeyCode::Char('j') => state.move_theme_preview(1),
                            _ => {}
                        }
                    } else if active_overlay == Some(overlay::ActiveOverlay::CommandPalette) {
                        match (key.code, key.modifiers) {
                            (KeyCode::Esc, _) => state.close_palette(),
                            (KeyCode::Enter, _) => state.submit_palette(&mut worker),
                            (KeyCode::Backspace, _) => state.palette_backspace(),
                            (KeyCode::Char('u'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.command_input.clear();
                                state.command_cursor = 0;
                                state.palette_error = None;
                                state.palette_scroll = 0;
                                state.palette_selection = 0;
                            }
                            (KeyCode::Char('p'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.navigate_palette_history(true);
                            }
                            (KeyCode::Char('n'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.navigate_palette_history(false);
                            }
                            (KeyCode::Left, _) => state.move_palette_cursor(false),
                            (KeyCode::Right, _) => state.move_palette_cursor(true),
                            (KeyCode::Up, _) => state.move_palette_selection(-1),
                            (KeyCode::Down, _) => state.move_palette_selection(1),
                            (KeyCode::PageUp, _) => state.scroll_palette(-1),
                            (KeyCode::PageDown, _) => state.scroll_palette(1),
                            (KeyCode::Tab, _) if state.command_input.trim().is_empty() => {
                                state.move_palette_selection(1)
                            }
                            (KeyCode::Tab, _) => state.complete_palette(),
                            (KeyCode::Char(character), _) => state.insert_palette_char(character),
                            _ => {}
                        }
                    } else {
                        match (key.code, key.modifiers) {
                            (KeyCode::Char('l'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.focus_composer_dock();
                            }
                            (KeyCode::Char('g'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.jump_to_app_keep_dock();
                            }
                            (KeyCode::Char('p'), value)
                                if value.contains(KeyModifiers::CONTROL)
                                    && value.contains(KeyModifiers::SHIFT) =>
                            {
                                state.open_palette();
                            }
                            (KeyCode::Char('p'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.open_file_picker();
                            }
                            (KeyCode::Char('k'), value)
                                if value.contains(KeyModifiers::CONTROL) =>
                            {
                                state.open_palette();
                            }
                            (KeyCode::Esc, _)
                                if state.git_diff_open && state.surface == DevSurface::Git =>
                            {
                                state.close_git_diff();
                            }
                            (KeyCode::Esc, _) if state.running_tool_job.is_some() => {
                                state.status =
                                    "Background operation is bounded · Ctrl-C opens quit confirmation"
                                        .into();
                            }
                            (KeyCode::Char('s'), _) if state.surface == DevSurface::Terminal => {
                                state.request_detected_dev();
                            }
                            (KeyCode::Char('u'), _) if state.surface == DevSurface::Terminal => {
                                match state.attach_selected_process_url() {
                                    Ok(message) => state.status = message,
                                    Err(error) => state.status = error,
                                }
                            }
                            (KeyCode::Char('x'), _)
                                if state.surface == DevSurface::Terminal
                                    && !state.composer_mode =>
                            {
                                state.stop_selected_process();
                            }
                            (KeyCode::Char('g'), _)
                                if state.surface == DevSurface::App && !state.code_edit_mode =>
                            {
                                state.jump_source_from_page();
                            }
                            (KeyCode::Char('s'), KeyModifiers::NONE)
                                if state.surface == DevSurface::Git =>
                            {
                                state.toggle_git_diff_side(&mut worker);
                            }
                            (KeyCode::Char(key @ ('[' | ']')), KeyModifiers::NONE)
                                if state.surface == DevSurface::Git =>
                            {
                                state.move_git_hunk(if key == '[' { -1 } else { 1 });
                            }
                            (KeyCode::Char('v'), KeyModifiers::NONE)
                                if state.surface == DevSurface::Git =>
                            {
                                state.open_git_lines();
                            }
                            (KeyCode::Char('a'), KeyModifiers::NONE)
                                if state.surface == DevSurface::Git =>
                            {
                                state.apply_selected_git_hunk();
                            }
                            (KeyCode::Char('u'), KeyModifiers::NONE)
                                if state.surface == DevSurface::Git =>
                            {
                                let path =
                                    state.selected_git_entry().map(|entry| entry.path.clone());
                                state.request_git_recovery(&worker, path);
                            }
                            (KeyCode::Char('b'), KeyModifiers::NONE)
                                if state.surface == DevSurface::Git =>
                            {
                                state.open_git_blame(&worker, false);
                            }
                            (KeyCode::Char(key @ ('l' | 'L')), modifiers)
                                if state.surface == DevSurface::Git
                                    && matches!(
                                        modifiers,
                                        KeyModifiers::NONE | KeyModifiers::SHIFT
                                    ) =>
                            {
                                state.open_git_history(
                                    &worker,
                                    key == 'L' || modifiers.contains(KeyModifiers::SHIFT),
                                );
                            }
                            (KeyCode::Char('d'), _) if state.surface == DevSurface::Git => {
                                state.git_diff_expanded = true;
                                state.queue_git_diff(&mut worker);
                            }
                            (KeyCode::Char('c'), _)
                                if state.surface == DevSurface::Git && !state.composer_mode =>
                            {
                                state.compose_git_commit();
                            }
                            (KeyCode::Char('o'), _)
                                if state.surface == DevSurface::Git && !state.composer_mode =>
                            {
                                state.open_selected_git_file();
                            }
                            (KeyCode::Char('x'), _)
                                if state.surface == DevSurface::Git && !state.composer_mode =>
                            {
                                state.discard_selected_git_file();
                            }
                            (KeyCode::Char('r'), _)
                                if state.surface == DevSurface::Git && !state.composer_mode =>
                            {
                                state.queue_github_review(&mut worker);
                            }
                            (KeyCode::Char(' '), _)
                                if state.surface == DevSurface::Git && !state.composer_mode =>
                            {
                                state.toggle_selected_git_stage();
                            }
                            (KeyCode::Char(' '), _)
                                if state.surface == DevSurface::Terminal
                                    && !state.composer_mode =>
                            {
                                state.restart_selected_process();
                            }
                            (KeyCode::Char(' '), _)
                                if state.surface == DevSurface::Debug && !state.composer_mode =>
                            {
                                state.continue_selected_debug();
                            }
                            (KeyCode::Enter, _)
                                if state.surface == DevSurface::Agent
                                    && state.selected_subagent_activity().is_some() =>
                            {
                                state.open_selected_subagent_activity();
                            }
                            (KeyCode::Enter, _) if state.surface == DevSurface::Agent => {
                                state.start_agent_interaction();
                            }
                            (KeyCode::Up | KeyCode::Char('k'), _)
                                if state.surface == DevSurface::Git =>
                            {
                                state.move_git_selection(-1);
                            }
                            (KeyCode::Down | KeyCode::Char('j'), _)
                                if state.surface == DevSurface::Git =>
                            {
                                state.move_git_selection(1);
                            }
                            (KeyCode::Enter, _) if state.surface == DevSurface::Git => {
                                state.git_diff_expanded = true;
                                state.queue_git_diff(&mut worker);
                            }
                            (KeyCode::Up, _) | (KeyCode::Char('k'), _)
                                if state.surface == DevSurface::Terminal =>
                            {
                                state.move_process_selection(-1);
                            }
                            (KeyCode::Down, _) | (KeyCode::Char('j'), _)
                                if state.surface == DevSurface::Terminal =>
                            {
                                state.move_process_selection(1);
                            }
                            (KeyCode::Enter, _) if state.surface == DevSurface::Terminal => {
                                state.queue_selected_process_logs(&mut worker);
                            }
                            (KeyCode::Up, _) | (KeyCode::Char('k'), _)
                                if state.surface == DevSurface::Debug =>
                            {
                                state.move_debug_selection(-1);
                            }
                            (KeyCode::Down, _) | (KeyCode::Char('j'), _)
                                if state.surface == DevSurface::Debug =>
                            {
                                state.move_debug_selection(1);
                            }
                            (KeyCode::Char(']'), _) if state.surface == DevSurface::Debug => {
                                state.cycle_debug_pane(1);
                            }
                            (KeyCode::Char('['), _) if state.surface == DevSurface::Debug => {
                                state.cycle_debug_pane(-1);
                            }
                            (KeyCode::Enter, _) if state.surface == DevSurface::Debug => {
                                state.activate_debug_selection(&mut worker);
                            }
                            (KeyCode::Char('n'), _)
                                if state.surface == DevSurface::Debug && !state.composer_mode =>
                            {
                                state.step_selected_debug("over");
                            }
                            (KeyCode::Char('i'), _)
                                if state.surface == DevSurface::Debug && !state.composer_mode =>
                            {
                                state.step_selected_debug("in");
                            }
                            (KeyCode::Char('o'), _)
                                if state.surface == DevSurface::Debug && !state.composer_mode =>
                            {
                                state.step_selected_debug("out");
                            }
                            (KeyCode::Char('p'), _)
                                if state.surface == DevSurface::Debug && !state.composer_mode =>
                            {
                                state.pause_selected_debug();
                            }
                            (KeyCode::Char('b'), _)
                                if state.surface == DevSurface::Debug && !state.composer_mode =>
                            {
                                state.breakpoint_focused_line();
                            }
                            (KeyCode::Char('['), _)
                                if state.surface == DevSurface::Tasks && !state.composer_mode =>
                            {
                                state.move_core_task_selection(-1);
                            }
                            (KeyCode::Char(']'), _)
                                if state.surface == DevSurface::Tasks && !state.composer_mode =>
                            {
                                state.move_core_task_selection(1);
                            }
                            (KeyCode::Up, _) | (KeyCode::Char('k'), _)
                                if state.surface == DevSurface::Tasks =>
                            {
                                state.move_todo_selection(-1);
                            }
                            (KeyCode::Down, _) | (KeyCode::Char('j'), _)
                                if state.surface == DevSurface::Tasks =>
                            {
                                state.move_todo_selection(1);
                            }
                            (KeyCode::Enter, _) if state.surface == DevSurface::Tasks => {
                                state.complete_selected_todo();
                            }
                            (KeyCode::Char(' '), _)
                                if state.surface == DevSurface::Tasks && !state.composer_mode =>
                            {
                                state.activate_selected_todo();
                            }
                            (KeyCode::Up, _) | (KeyCode::Char('k'), _)
                                if state.surface == DevSurface::More =>
                            {
                                state.move_more_selection(-1);
                            }
                            (KeyCode::Down, _) | (KeyCode::Char('j'), _)
                                if state.surface == DevSurface::More =>
                            {
                                state.move_more_selection(1);
                            }
                            (KeyCode::Enter, _) if state.surface == DevSurface::More => {
                                state.activate_more_selection();
                            }
                            (KeyCode::Enter, _) if state.surface == DevSurface::Code => {
                                state.open_selected_file_for_edit();
                            }
                            (KeyCode::Char(']'), _) if state.surface == DevSurface::Agent => {
                                state.cycle_agent_selection(1)
                            }
                            (KeyCode::Char('['), _) if state.surface == DevSurface::Agent => {
                                state.cycle_agent_selection(-1)
                            }
                            (KeyCode::Char(']'), _) if state.surface == DevSurface::Code => {
                                state.cycle_editor_buffer(1)
                            }
                            (KeyCode::Char('['), _) if state.surface == DevSurface::Code => {
                                state.cycle_editor_buffer(-1)
                            }
                            (KeyCode::Char('T' | 't'), _) if state.surface == DevSurface::App => {
                                state.queue_browser_targets(&mut worker);
                            }
                            (KeyCode::Char('C'), _) if state.surface == DevSurface::App => {
                                state.comment_selected_app_entity();
                            }
                            (KeyCode::Enter, _) if state.surface == DevSurface::App => {
                                state.queue_browser_intent(BrowserWorkspaceIntent::ActivateSelected)
                            }
                            (KeyCode::PageUp, _) => state.scroll_surface(-10),
                            (KeyCode::PageDown, _) => state.scroll_surface(10),
                            (KeyCode::Home, _) => state.scroll_home(),
                            (KeyCode::End, _) => state.scroll_end(),
                            (KeyCode::Left, modifiers)
                                if !modifiers.contains(KeyModifiers::ALT) =>
                            {
                                state.previous_surface()
                            }
                            (KeyCode::Right, modifiers)
                                if !modifiers.contains(KeyModifiers::ALT) =>
                            {
                                state.next_surface()
                            }
                            (KeyCode::Left, modifiers)
                                if modifiers.contains(KeyModifiers::ALT)
                                    && state.surface == DevSurface::App =>
                            {
                                state.queue_browser_intent(BrowserWorkspaceIntent::Back)
                            }
                            (KeyCode::Right, modifiers)
                                if modifiers.contains(KeyModifiers::ALT)
                                    && state.surface == DevSurface::App =>
                            {
                                state.queue_browser_intent(BrowserWorkspaceIntent::Forward)
                            }
                            (KeyCode::Char('r'), modifiers)
                                if modifiers.contains(KeyModifiers::CONTROL)
                                    && state.surface == DevSurface::App =>
                            {
                                state.queue_browser_intent(BrowserWorkspaceIntent::Reload)
                            }
                            (KeyCode::Char('f'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.fork_selected_transcript(&mut worker);
                            }
                            (KeyCode::Char('r'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.rewind_selected_transcript(&mut worker);
                            }
                            (KeyCode::Char('e'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.edit_last_user_message();
                            }
                            (KeyCode::Char('o'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers
                                        .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT) =>
                            {
                                state.open_tool_output_inspector();
                            }
                            (KeyCode::Char('o'), modifiers)
                                if state.surface == DevSurface::Agent
                                    && modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                state.toggle_transcript_expand();
                            }
                            (KeyCode::Up, _) | (KeyCode::Char('k'), _)
                                if state.surface == DevSurface::Agent =>
                            {
                                state.move_transcript_selection(-1);
                            }
                            (KeyCode::Down, _) | (KeyCode::Char('j'), _)
                                if state.surface == DevSurface::Agent =>
                            {
                                state.move_transcript_selection(1);
                            }
                            (KeyCode::Left, _) | (KeyCode::Char('h'), _)
                                if state.surface == DevSurface::Code && !state.code_edit_mode =>
                            {
                                state.status = state.collapse_selected_file_directory();
                            }
                            (KeyCode::Right, _) | (KeyCode::Char('l'), _)
                                if state.surface == DevSurface::Code && !state.code_edit_mode =>
                            {
                                state.status = state.expand_file_directory();
                            }
                            (KeyCode::Up, _) | (KeyCode::Char('k'), _)
                                if state.surface == DevSurface::Code =>
                            {
                                state.move_file_selection(-1)
                            }
                            (KeyCode::Down, _) | (KeyCode::Char('j'), _)
                                if state.surface == DevSurface::Code =>
                            {
                                state.move_file_selection(1)
                            }
                            (KeyCode::Up, _) | (KeyCode::Char('k'), _)
                                if state.surface == DevSurface::App =>
                            {
                                state.queue_browser_intent(BrowserWorkspaceIntent::MoveSelection {
                                    delta: -1,
                                });
                            }
                            (KeyCode::Down, _) | (KeyCode::Char('j'), _)
                                if state.surface == DevSurface::App =>
                            {
                                state.queue_browser_intent(BrowserWorkspaceIntent::MoveSelection {
                                    delta: 1,
                                });
                            }
                            (KeyCode::Up, _) | (KeyCode::Char('k'), _) => state.scroll_surface(-1),
                            (KeyCode::Down, _) | (KeyCode::Char('j'), _) => state.scroll_surface(1),
                            (KeyCode::Tab, modifiers)
                                if modifiers.contains(KeyModifiers::SHIFT) =>
                            {
                                state.previous_surface()
                            }
                            (KeyCode::Tab, _) => state.next_surface(),
                            (KeyCode::Char(character), _) => state.handle_printable(character),
                            _ => {}
                        }
                    }
                    #[cfg(unix)]
                    state.persist_composer_draft();
                }
                Event::Paste(mut text) => {
                    if overlay::active_overlay(&state) == Some(overlay::ActiveOverlay::SecretPrompt)
                    {
                        state.secret_prompt_insert(&text);
                        text.zeroize();
                    } else {
                        route_paste(&mut state, &text);
                    }
                    #[cfg(unix)]
                    state.persist_composer_draft();
                }
                Event::Mouse(mouse) => {
                    pointer.handle(&mut state, mouse, Instant::now());
                }
                Event::FocusLost => {
                    let _ = state
                        .browser_workspace
                        .reduce(BrowserWorkspaceIntent::CloseOverlay);
                }
                Event::Resize(width, height) => state.set_terminal_size(width, height),
                Event::Key(_) | Event::FocusGained => {}
            }
        }
        reset_pointer_on_overlay_transition(&state, &mut pointer, &mut previous_active_overlay);
        let menu_was_open = state.menu_open;
        pointer.poll(&mut state, Instant::now());
        reset_pointer_on_overlay_transition(&state, &mut pointer, &mut previous_active_overlay);
        reconcile_browser_visual_request(&mut state, &mut visual);
        let visual_area = reconcile_visual_pane_visibility(
            &mut state,
            &visual,
            &mut previous_visual_pane_visible,
            pending_visual_job.is_some(),
            &mut pending_visual_job_hidden,
        );
        let kitty_area =
            visual_area.map(|area| PaneArea::new(area.x, area.y, area.width, area.height));
        visual.sync_kitty_area(kitty_area, &mut guard)?;
        render_requested |= menu_was_open != state.menu_open;
        if state.agent_login_requested {
            state.agent_login_requested = false;
            run_core_login(&mut state, &mut guard);
            worker.request_refresh();
        }
        if state.agent_command_ui_requested {
            state.agent_command_ui_requested = false;
            run_core_command_ui(&mut state, &mut guard);
            worker.request_refresh();
        }
        if let Some(name) = state.harness_launch_requested.take() {
            run_external_harness(&mut state, &mut guard, &name);
            worker.request_refresh();
        }
        if let Some(path) = state
            .git_history
            .worktrees
            .as_mut()
            .and_then(|view| view.launch.take())
        {
            run_worktree_workspace(&mut state, &mut guard, &path);
            state.request_git_worktree(&worker, git_worktrees::Request::List);
            worker.request_refresh();
            render_requested = true;
        }

        let visual_events = visual.poll_events();
        render_requested |= !visual_events.is_empty();
        for event in visual_events {
            handle_herdr_event(&mut state, &mut visual, event);
        }
        render_requested |= state.poll_test_explorer(&worker);
        render_requested |= state.poll_coverage(&worker);
        render_requested |= state.poll_language_route(&worker);
        render_requested |= state.poll_code_structure(&worker);
        render_requested |= state.poll_save_actions(&worker);
        render_requested |= state.flush_pending_editor_input();
        render_requested |= state.poll_pending_quit();
        render_requested |= command::resume_deferred_tool(&mut state);
        #[cfg(unix)]
        {
            render_requested |= state.poll_composer_draft_io();
        }
        render_requested |= state.poll_follow_up_queue_io(&mut worker);
        render_requested |= state.poll_confirmed_send_retry(&mut worker);
        render_requested |= state.poll_thread_git_review();
        render_requested |= state.poll_git_history(&worker);
        render_requested |= state.poll_commit_actions(&worker);
        render_requested |= state.poll_git_sync();
        render_requested |= state.poll_git_tools(&worker);
        render_requested |= state.poll_repository_manager(&worker);
        render_requested |= state.poll_repository_assets(&worker);
        render_requested |= state.poll_pr_review(&worker);
        render_requested |= state.tick_editor_layout();
        render_requested |= state.poll_git_signing(&worker);
        render_requested |= state.poll_selective_stash(&worker);
        render_requested |= state.poll_git_stashes(&worker);
        render_requested |= state.poll_git_worktrees(&worker);
        render_requested |= state.poll_git_resolve(&worker);
        render_requested |= state.git_recovery.poll();
        if state.git_recovery.open_editor {
            render_requested |= state.open_git_conflict_editor();
        }
        if state.git_recovery.refresh {
            state.git_recovery.refresh = false;
            if state.git_recovery.open {
                let path = state
                    .git_recovery
                    .data
                    .as_ref()
                    .and_then(|data| data.path.clone());
                state.request_git_recovery(&worker, path);
                render_requested = true;
            }
        }
        render_requested |= state.poll_project_search();
        render_requested |= state.poll_code_search();
        render_requested |= state.poll_refactor_request(&worker);
        render_requested |= state.poll_problem_quick_fixes();
        if last_editor_reconcile.elapsed() >= Duration::from_millis(500) {
            render_requested |= state.tick_editor_reconcile();
            last_editor_reconcile = Instant::now();
        }
        state.flush_pending_open_file();
        render_requested |= state.flush_pending_editor_breakpoint();
        render_requested |= state.poll_code_assist(&worker);
        render_requested |= state.poll_code_hierarchy(&worker);
        render_requested |= state.poll_debug_settings(&worker);
        render_requested |= state.poll_debug_advanced(&worker);
        render_requested |= state.poll_debug_workflows(&worker);
        render_requested |= state.poll_debug_console(&worker);
        render_requested |= state.poll_code_debug(&worker);
        if state.git_diff_requested && state.thread_git_review.is_none() {
            state.git_diff_requested = false;
            state.queue_git_diff(&mut worker);
        }
        if state.process_logs_requested {
            state.process_logs_requested = false;
            state.queue_selected_process_logs(&mut worker);
        }
        if state.debug_threads_requested {
            state.debug_threads_requested = false;
            state.queue_debug_threads(&mut worker);
        }
        if state.debug_stack_requested {
            state.debug_stack_requested = false;
            state.queue_debug_stack(&mut worker);
        }
        if state.debug_scopes_requested {
            state.debug_scopes_requested = false;
            state.queue_debug_scopes(&mut worker);
        }
        if state.debug_variables_requested {
            state.debug_variables_requested = false;
            state.queue_debug_variables(&mut worker);
        }
        if state.github_review_requested {
            state.github_review_requested = false;
            state.queue_github_review(&mut worker);
        }
        if state.queued_tool_request.is_some()
            && state.pending_confirmation.is_none()
            && !state.browser_target_picker_requested
        {
            state.submit_queued_tool(&mut worker);
        }
        state.tick_gc_command_discovery(&mut worker);
        if state.tick_subagents_viewer() {
            render_requested = true;
        }
        state.flush_pending_selection_preview(&mut worker);
        if state.tick_pair_apply() {
            render_requested = true;
            last_render = Instant::now()
                .checked_sub(Duration::from_millis(33))
                .unwrap_or_else(Instant::now);
        }
        if state.tick_fim() {
            render_requested = true;
            last_render = Instant::now()
                .checked_sub(Duration::from_millis(33))
                .unwrap_or_else(Instant::now);
        }
        if last_refresh.elapsed() >= Duration::from_millis(250) {
            worker.request_refresh();
            last_refresh = Instant::now();
        } else if worker.is_busy() && last_render.elapsed() >= Duration::from_millis(100) {
            // Conversation tail keeps streaming while a full pass is in flight.
            worker.request_conversation();
            state.conversation_cursor = worker.conversation_cursor();
        }
        if pending_visual_job.is_none()
            && visual_capture_area(&state, &visual).is_some()
            && last_visual.elapsed() >= Duration::from_millis(frame_interval_ms(visual.quality))
        {
            let area = visual_capture_area(&state, &visual).expect("checked visual capture area");
            let available = (area.width, area.height);
            let (columns, rows) = pane_size(visual.quality, available);
            pending_visual_job = worker.submit_screenshot(columns, rows);
            if pending_visual_job.is_some() {
                last_visual = Instant::now();
            }
        }
        if let Ok(Some(result)) = worker.try_job_result() {
            render_requested = true;
            let browser_start = result.tool == "glass.browser.start" && result.result.is_ok();
            let browser_observe = result.tool == "glass.browser.observe" && result.result.is_ok();
            state.apply_tool_job_result(result);
            reconcile_browser_visual_request(&mut state, &mut visual);
            if state.pending_verify.is_some() {
                state.submit_pending_verify(&mut worker);
            } else if browser_start {
                state.continue_pending_browser_navigation(&mut worker);
            } else if browser_observe && state.pending_browser_navigation.is_some() {
                state.submit_pending_browser_navigation(&mut worker);
            } else {
                state.queue_browser_observe(&mut worker);
            }
        }
        // A failed observation schedules a short retry; revisit the pending
        // request on later ticks after its cooldown expires.
        state.queue_browser_observe(&mut worker);
        state.flush_pending_selection_preview(&mut worker);
        if let Ok(Some(result)) = worker.try_visual_result() {
            render_requested = true;
            if take_visual_result_if_current(
                result.id,
                &mut pending_visual_job,
                &mut pending_visual_job_hidden,
                visual_capture_area(&state, &visual).is_some(),
            ) {
                match &visual.path {
                    VisualPath::Herdr if visual.live => match visual_png(&result) {
                        Ok(png) => {
                            if visual.submit_herdr(png, result.columns, result.rows) {
                                let browser = state.browser_workspace.state_mut();
                                browser.presentation =
                                glass_browser::browser_workspace::BrowserPresentationPath::Herdr;
                                browser.frame_revision = browser.browser_revision;
                                browser.presentation_reason =
                                    Some("Herdr pane graphics frame queued".into());
                                state.status = "Live view updated · Herdr pane".into();
                            }
                        }
                        Err(error) => {
                            state.request_browser_visual_failure(error);
                            reconcile_browser_visual_request(&mut state, &mut visual);
                        }
                    },
                    VisualPath::Kitty if visual.live => match visual_png(&result) {
                        Ok(png) => {
                            let pane = render::browser_visual_area(
                                &state,
                                Rect::new(0, 0, state.terminal_width, state.terminal_height),
                            )
                            .map(|area| PaneArea::new(area.x, area.y, area.width, area.height));
                            if let Some(pane) = pane {
                                let browser_revision = state
                                    .browser_workspace
                                    .state()
                                    .browser_revision
                                    .unwrap_or(0);
                                match visual.submit_kitty(&png, pane, browser_revision) {
                                    Ok(bytes) => {
                                        guard.write_bytes(&bytes)?;
                                        visual.mark_kitty_drawn();
                                        let browser = state.browser_workspace.state_mut();
                                        browser.presentation =
                                        glass_browser::browser_workspace::BrowserPresentationPath::Kitty;
                                        browser.frame_revision = browser.browser_revision;
                                        browser.presentation_reason = Some(
                                        "Kitty terminal graphics frame emitted · semantic controls remain authoritative"
                                            .into(),
                                    );
                                        state.status = "Live view updated · Kitty graphics".into();
                                    }
                                    Err(error) => {
                                        state.request_browser_visual_failure(error.clone());
                                        reconcile_browser_visual_request(&mut state, &mut visual);
                                        visual.sync_kitty_area(None, &mut guard)?;
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            state.request_browser_visual_failure(error.clone());
                            reconcile_browser_visual_request(&mut state, &mut visual);
                            visual.sync_kitty_area(None, &mut guard)?;
                        }
                    },
                    VisualPath::Kitty => {}
                    VisualPath::Ansi => apply_ansi_visual_result(&mut state, &visual, result),
                    VisualPath::SemanticOnly { .. } => {}
                    VisualPath::Herdr => {}
                }
                reconcile_browser_visual_request(&mut state, &mut visual);
            }
        }
        if let Some(snapshot) = worker.take_pending() {
            state.apply_snapshot(&snapshot);
            render_requested = true;
        }
        state.flush_pending_open_file();
    }

    state.flush_editor_layout();
    state.flush_pr_review_drafts();
    let kitty_cleanup = visual.shutdown();
    guard.write_bytes(&kitty_cleanup)?;
    drop(worker);
    Ok(())
}
fn terminal_overlay_mask(state: &DevTuiState) -> u64 {
    let overlay = overlay::active_overlay(state)
        .map(|active| {
            let bit = match active {
                overlay::ActiveOverlay::AttentionInbox => 30,
                overlay::ActiveOverlay::ThreadPicker => 29,
                overlay::ActiveOverlay::SendAttemptRetryConfirmation => 28,
                overlay::ActiveOverlay::SubagentsViewer => 31,
                overlay::ActiveOverlay::TranscriptSearch => 6,
                overlay::ActiveOverlay::ThreadGitReview => 5,
                overlay::ActiveOverlay::CodeSearch => 4,
                overlay::ActiveOverlay::GitHistory => 3,
                overlay::ActiveOverlay::GitRecovery => 2,
                overlay::ActiveOverlay::Problems => 1,
                overlay::ActiveOverlay::RunMenu | overlay::ActiveOverlay::CodeDebug => 0,
                // Overlay ids have grown past the upper bits over time. Keep
                // ordinary overlays in 8..27, leaving bit 7 for Git diff and
                // 28..30 for the three independently tracked inbox states.
                _ => 8 + active as u32,
            };
            1_u64 << bit
        })
        .unwrap_or_default();
    // Preserve the pre-existing Git diff presentation bit while reserving the
    // upper bits for the single resolver-selected overlay.
    let git_diff = if state.git_diff_open { 1_u64 << 7 } else { 0 };
    overlay | git_diff
}

fn reset_pointer_on_overlay_transition(
    state: &DevTuiState,
    pointer: &mut pointer::PointerState,
    previous: &mut Option<overlay::ActiveOverlay>,
) {
    let current = overlay::active_overlay(state);
    if current != *previous {
        pointer.reset();
        *previous = current;
    }
}

fn active_conversation_picker(
    overlay: Option<overlay::ActiveOverlay>,
) -> Option<ConversationPicker> {
    match overlay {
        Some(overlay::ActiveOverlay::ThreadPicker) => Some(ConversationPicker::ProjectThreads),
        Some(overlay::ActiveOverlay::SessionPicker) => Some(ConversationPicker::SavedSessions),
        _ => None,
    }
}

fn handle_code_debug_shortcut(state: &mut DevTuiState, key: KeyEvent) -> bool {
    let plain = key.modifiers.is_empty();
    let leader = std::mem::take(&mut state.code_debug.leader);
    let action = match key.code {
        KeyCode::Char('d') if leader && plain => "actions",
        KeyCode::Char(' ')
            if plain
                && (!state.code_edit_mode
                    || (state.editor_engine.mode == editor::EditorMode::Normal
                        && !state.editor_input_pending())) =>
        {
            state.code_debug.leader = true;
            state.status = "Space d · Debug actions".into();
            return true;
        }
        KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
            state.open_palette();
            return true;
        }
        KeyCode::F(5) if plain && state.code_debug_stop().is_some() => "continue",
        KeyCode::F(5) if plain => "run",
        KeyCode::F(9) if plain => "breakpoint",
        KeyCode::F(10) if plain => "over",
        KeyCode::F(11) if key.modifiers == KeyModifiers::SHIFT => "out",
        KeyCode::F(11) if plain => "in",
        _ => return false,
    };
    state.code_debug_action(action);
    true
}

fn handle_code_debug_panel_key(
    state: &mut DevTuiState,
    worker: &snapshot::SnapshotWorker,
    key: KeyEvent,
) {
    use code_debug::Panel;
    if code_watches::handle_key(state, worker, key) {
        return;
    }
    if !key.modifiers.is_empty() {
        return;
    }
    if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
        state.close_code_debug_panel();
        return;
    }
    match state.code_debug.panel {
        Some(Panel::Actions) => {
            let action = match key.code {
                KeyCode::Char('b') => "breakpoint",
                KeyCode::Char('t') => "condition",
                KeyCode::Char('w') => "watches",
                KeyCode::Char('r') => "run",
                KeyCode::Char('c') => "continue",
                KeyCode::Char('n') => "over",
                KeyCode::Char('i') => "in",
                KeyCode::Char('o') => "out",
                KeyCode::Char('v') => "inspect",
                _ => return,
            };
            state.code_debug_action(action);
        }
        Some(Panel::Inspect | Panel::Watches) => match key.code {
            KeyCode::Char('c') => state.open_debug_console(),
            KeyCode::Char('w') => state.code_debug.panel = Some(Panel::Watches),
            KeyCode::Down | KeyCode::Char('j') => state.select_code_debug_frame(1),
            KeyCode::Up | KeyCode::Char('k') => state.select_code_debug_frame(-1),
            KeyCode::Enter => state.jump_code_debug_frame(),
            KeyCode::Char('l') => state.open_code_debug_variable(worker),
            KeyCode::Char('h') => state.leave_code_debug_variable(),
            KeyCode::Char('u') => {
                state.code_debug.locals_offset = state.code_debug.locals_offset.saturating_sub(1)
            }
            KeyCode::Char('d') => {
                let debug = &mut state.code_debug;
                debug.locals_offset =
                    (debug.locals_offset + 1).min(debug.locals.len().saturating_sub(1));
            }
            _ => {}
        },
        Some(Panel::Breakpoint) | None => {}
    }
}

fn handle_conversation_picker_key(
    state: &mut DevTuiState,
    worker: &mut snapshot::SnapshotWorker,
    picker: ConversationPicker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    let searching = state.conversation_picker_query(picker).is_some();
    let opening_session =
        matches!(picker, ConversationPicker::SavedSessions) && state.running_tool_job.is_some();
    let plain = matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT);
    match code {
        KeyCode::Esc if searching && !opening_session => {
            state.edit_conversation_picker_query(picker, |query| *query = None);
        }
        KeyCode::Esc => match picker {
            ConversationPicker::ProjectThreads => state.close_thread_picker(),
            ConversationPicker::SavedSessions => state.close_session_picker(),
        },
        KeyCode::Enter => match picker {
            ConversationPicker::ProjectThreads => state.activate_thread_picker_selection(),
            ConversationPicker::SavedSessions => state.submit_session_picker(worker),
        },
        KeyCode::Char('/') if !searching && plain => {
            state.edit_conversation_picker_query(picker, |q| *q = Some(String::new()));
        }
        KeyCode::Backspace if searching => state.edit_conversation_picker_query(picker, |q| {
            if let Some(query) = q {
                query.pop();
            }
        }),
        KeyCode::Char(character) if searching && plain => {
            append_conversation_picker_query(state, picker, character.encode_utf8(&mut [0; 4]));
        }
        KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
            let delta = match code {
                KeyCode::Up => -1,
                KeyCode::Down => 1,
                KeyCode::Home => i32::MIN,
                _ => i32::MAX,
            };
            state.move_conversation_picker_selection(picker, delta);
        }
        KeyCode::Char(key @ ('j' | 'k')) if !searching && plain => {
            state.move_conversation_picker_selection(picker, if key == 'j' { 1 } else { -1 });
        }
        _ => {}
    }
}

fn append_conversation_picker_query(
    state: &mut DevTuiState,
    picker: ConversationPicker,
    text: &str,
) {
    state.edit_conversation_picker_query(picker, |query| {
        append_filter_text(query.get_or_insert_with(String::new), text);
    });
}

fn append_filter_text(query: &mut String, text: &str) {
    let remaining = 256usize.saturating_sub(query.chars().count());
    query.extend(
        text.chars()
            .map(|character| {
                if character.is_whitespace() {
                    ' '
                } else {
                    character
                }
            })
            .filter(|character| !character.is_control())
            .take(remaining),
    );
}

fn attention_shortcut(code: KeyCode, modifiers: KeyModifiers) -> bool {
    matches!(code, KeyCode::Char('a' | 'A'))
        && modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
}

fn handle_attention_key(state: &mut DevTuiState, code: KeyCode, modifiers: KeyModifiers) {
    if state.attention_detail_open {
        match code {
            KeyCode::Esc | KeyCode::Tab => state.attention_detail_open = false,
            KeyCode::Enter => state.activate_attention_selection(),
            KeyCode::Up => {
                state.attention_detail_scroll = state.attention_detail_scroll.saturating_sub(1)
            }
            KeyCode::Down => {
                state.attention_detail_scroll =
                    state.attention_detail_scroll.saturating_add(1).min(16)
            }
            _ => {}
        }
        return;
    }
    if attention_shortcut(code, modifiers) {
        state.next_attention_item();
        return;
    }
    let filtering = state.attention_query.is_some();
    let plain = matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT);
    match code {
        KeyCode::Esc if filtering => state.edit_attention_query(|query| *query = None),
        KeyCode::Esc => state.close_attention_inbox(),
        KeyCode::Enter => state.activate_attention_selection(),
        KeyCode::Tab
            if state
                .attention_matches()
                .contains(&state.attention_selection) =>
        {
            state.attention_detail_open = true;
            state.attention_detail_scroll = 0;
        }
        KeyCode::Up => state.move_attention_selection(-1),
        KeyCode::Down => state.move_attention_selection(1),
        KeyCode::Char('/') if !filtering && plain => {
            state.edit_attention_query(|query| *query = Some(String::new()));
        }
        KeyCode::Backspace if filtering => state.edit_attention_query(|query| {
            if let Some(query) = query {
                query.pop();
            }
        }),
        KeyCode::Char(character) if filtering && plain => state.edit_attention_query(|query| {
            append_filter_text(
                query.get_or_insert_with(String::new),
                character.encode_utf8(&mut [0; 4]),
            );
        }),
        KeyCode::Char('k') if plain => state.move_attention_selection(-1),
        KeyCode::Char('j') if plain => state.move_attention_selection(1),
        KeyCode::Char('n') if plain => state.next_attention_item(),
        _ => {}
    }
}

fn transcript_search_shortcut(code: KeyCode, modifiers: KeyModifiers) -> bool {
    matches!(code, KeyCode::Char('f' | 'F'))
        && modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
}

fn handle_transcript_search_key(state: &mut DevTuiState, code: KeyCode, modifiers: KeyModifiers) {
    if transcript_search_shortcut(code, modifiers) || code == KeyCode::Esc {
        state.transcript_search.open = false;
        return;
    }
    match code {
        KeyCode::Enter => state.jump_to_transcript_result(),
        KeyCode::Up => state.move_transcript_search(-1),
        KeyCode::Down => state.move_transcript_search(1),
        KeyCode::PageUp => state.move_transcript_search(-8),
        KeyCode::PageDown => state.move_transcript_search(8),
        KeyCode::Backspace => state.edit_transcript_query(|query| {
            query.pop();
        }),
        KeyCode::Char('u' | 'U') if modifiers.contains(KeyModifiers::CONTROL) => {
            state.edit_transcript_query(String::clear);
        }
        KeyCode::Char(character)
            if matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
        {
            state.edit_transcript_query(|query| {
                append_filter_text(query, character.encode_utf8(&mut [0; 4]));
            });
        }
        _ => {}
    }
}

fn project_search_shortcut(code: KeyCode, modifiers: KeyModifiers) -> bool {
    matches!(code, KeyCode::Char('f' | 'F'))
        && modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn handle_project_search_key(state: &mut DevTuiState, code: KeyCode, modifiers: KeyModifiers) {
    if project_search_shortcut(code, modifiers) || code == KeyCode::Esc {
        state.project_search.open = false;
        return;
    }
    match code {
        KeyCode::Enter => state.jump_to_project_result(),
        KeyCode::Up => state.move_project_search(-1),
        KeyCode::Down => state.move_project_search(1),
        KeyCode::PageUp => state.move_project_search(-8),
        KeyCode::PageDown => state.move_project_search(8),
        KeyCode::Backspace => state.edit_project_search(|query| {
            query.pop();
        }),
        KeyCode::Char('u' | 'U') if modifiers.contains(KeyModifiers::CONTROL) => {
            state.edit_project_search(String::clear)
        }
        KeyCode::Char(character)
            if matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
        {
            state.edit_project_search(|query| {
                append_filter_text(query, character.encode_utf8(&mut [0; 4]));
            })
        }
        _ => {}
    }
}

fn handle_code_search_key(
    state: &mut DevTuiState,
    worker: &snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    let search = &mut state.code_search;
    if search.apply_pending.is_some() {
        return;
    }
    if let Some(preview) = &search.preview {
        match code {
            KeyCode::Esc => {
                search.preview = None;
                search.error = None;
                if std::mem::take(&mut search.rename_preview) {
                    search.open = false;
                }
                if search.quick_fix_title.take().is_some() {
                    search.open = false;
                    state.problems.open = true;
                }
            }
            KeyCode::Left | KeyCode::Right => {
                let delta = if code == KeyCode::Left { -1 } else { 1 };
                search.replacement_file = search
                    .replacement_file
                    .saturating_add_signed(delta)
                    .min(preview.files.len().saturating_sub(1));
                search.replacement_scroll = 0;
                search.replacement_column = 0;
            }
            KeyCode::Char('h') => {
                search.replacement_column = search.replacement_column.saturating_sub(16)
            }
            KeyCode::Char('l') => {
                let width = preview
                    .files
                    .get(search.replacement_file)
                    .map_or(0, |file| {
                        file.diff
                            .lines()
                            .map(glass_tui::text::width)
                            .max()
                            .unwrap_or(0)
                    });
                search.replacement_column =
                    (search.replacement_column + 16).min(width.saturating_sub(1));
            }
            KeyCode::Up | KeyCode::PageUp => {
                search.replacement_scroll = search
                    .replacement_scroll
                    .saturating_sub(if code == KeyCode::Up { 1 } else { 8 })
            }
            KeyCode::Down | KeyCode::PageDown => {
                let count = preview
                    .files
                    .get(search.replacement_file)
                    .map_or(0, |file| file.diff.lines().count());
                search.replacement_scroll = (search.replacement_scroll
                    + if code == KeyCode::Down { 1 } else { 8 })
                .min(count.saturating_sub(1));
            }
            KeyCode::Char('a') if modifiers.is_empty() => state.apply_code_replacement(worker),
            _ => {}
        }
        return;
    }
    if search.preview_pending.is_some() {
        if code == KeyCode::Esc {
            search.preview_pending = None;
        }
        return;
    }
    if code == KeyCode::Esc || transcript_search_shortcut(code, modifiers) {
        state.code_search.open = false;
        return;
    }
    match code {
        KeyCode::Up => search.move_selection(-1),
        KeyCode::Down => search.move_selection(1),
        KeyCode::PageUp => search.move_selection(-5),
        KeyCode::PageDown => search.move_selection(5),
        KeyCode::Enter if search.editing_replacement && search.pending.is_none() => {
            state.preview_code_replacement(worker)
        }
        KeyCode::Enter if search.results.is_some() => state.jump_to_code_match(),
        KeyCode::Enter | KeyCode::F(5) => state.submit_code_search(worker),
        _ if search.pending.is_some() => {}
        KeyCode::Tab => {
            if search.editing_replacement {
                search.editing_replacement = false;
            } else {
                search.editing_scope = !search.editing_scope;
            }
        }
        KeyCode::Char('t' | 'T') if modifiers.contains(KeyModifiers::CONTROL) => {
            search.editing_replacement = !search.editing_replacement;
            search.error = None;
        }
        KeyCode::Backspace => search.edit(|text| {
            text.pop();
        }),
        KeyCode::Char('r' | 'R') if modifiers.contains(KeyModifiers::CONTROL) => {
            search.regex = !search.regex;
            search.invalidate();
        }
        KeyCode::Char(character)
            if matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
        {
            search.edit(|text| append_filter_text(text, character.encode_utf8(&mut [0; 4])));
        }
        _ => {}
    }
}

fn handle_git_recovery_key(
    state: &mut DevTuiState,
    worker: &snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    match code {
        KeyCode::Esc => {
            state.git_recovery.open = false;
            state.git_recovery.pending = None;
            state.git_recovery.open_editor = false;
        }
        KeyCode::Up => state.move_git_conflict(worker, -1),
        KeyCode::Down => state.move_git_conflict(worker, 1),
        KeyCode::Tab => {
            state.git_recovery.stage = (state.git_recovery.stage + 1) % 4;
            state.git_recovery.scroll = 0;
        }
        KeyCode::PageUp => state.git_recovery.scroll = state.git_recovery.scroll.saturating_sub(10),
        KeyCode::PageDown => {
            state.git_recovery.scroll = state.git_recovery.scroll.saturating_add(10)
        }
        KeyCode::F(5) | KeyCode::Char('r') => {
            let path = state
                .git_recovery
                .data
                .as_ref()
                .and_then(|data| data.path.clone());
            state.request_git_recovery(worker, path);
        }
        KeyCode::Char('f') if state.git_recovery.pending.is_none() => state.open_git_resolve(),
        KeyCode::Enter | KeyCode::Char('e') if state.git_recovery.pending.is_none() => {
            state.open_git_conflict_editor();
        }
        KeyCode::Char(choice @ ('2' | '3' | 'b')) if modifiers.is_empty() => {
            state.choose_git_conflict_region(worker, choice)
        }
        KeyCode::Char('[') => state.move_git_conflict_region(-1),
        KeyCode::Char(']') => state.move_git_conflict_region(1),
        KeyCode::Char(key @ ('s' | 'a' | 'c' | 'w')) if modifiers == KeyModifiers::NONE => {
            state.confirm_git_recovery_action(key);
        }
        _ => {}
    }
}

fn handle_git_history_key(
    state: &mut DevTuiState,
    worker: &snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    if state.git_history.actions.is_some() {
        git_actions::handle_key(state, worker, code, modifiers);
        return;
    }
    if state.git_history.blame.is_some() {
        match code {
            KeyCode::Esc => {
                if state
                    .git_history
                    .blame
                    .as_ref()
                    .is_some_and(|view| view.from_history)
                {
                    state.git_history.blame = None;
                } else {
                    state.close_git_history();
                }
            }
            KeyCode::Enter => state.review_git_blame_commit(worker),
            KeyCode::Char('o') if modifiers.is_empty() => {
                state.open_git_blame_source();
            }
            KeyCode::F(5) | KeyCode::Char('r') => state.refresh_git_blame(worker, None),
            KeyCode::Char('[') => state.refresh_git_blame(worker, Some(-1)),
            KeyCode::Char(']') => state.refresh_git_blame(worker, Some(1)),
            KeyCode::Up | KeyCode::Char('k') => {
                state.git_history.blame.as_mut().unwrap().move_selection(-1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                state.git_history.blame.as_mut().unwrap().move_selection(1)
            }
            KeyCode::PageUp => state
                .git_history
                .blame
                .as_mut()
                .unwrap()
                .move_selection(-10),
            KeyCode::PageDown => state.git_history.blame.as_mut().unwrap().move_selection(10),
            _ => {}
        }
        return;
    }
    if code == KeyCode::Char('V') && modifiers.contains(KeyModifiers::SHIFT) {
        state.open_git_signing(git_signing::Mode::Verify);
        return;
    }
    if state.git_history.worktrees.is_some() {
        handle_git_worktree_key(state, worker, code, modifiers);
        return;
    }
    if state.git_history.stashes.is_some() {
        handle_git_stash_key(state, worker, code, modifiers);
        return;
    }
    let history = &mut state.git_history;
    if let Some(review) = &mut history.comparison {
        if let Some(source) = &mut review.source {
            let delta: i16 = match code {
                KeyCode::Esc => {
                    review.source = None;
                    return;
                }
                KeyCode::Up | KeyCode::Char('k') => -1,
                KeyCode::Down | KeyCode::Char('j') => 1,
                KeyCode::PageUp => -10,
                KeyCode::PageDown => 10,
                _ => 0,
            };
            let limit = source
                .result
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .map_or(0, |text| {
                    text.lines()
                        .count()
                        .saturating_sub(1)
                        .min(u16::MAX as usize) as u16
                });
            source.scroll = source.scroll.saturating_add_signed(delta).min(limit);
            return;
        }
        match code {
            KeyCode::Esc => {
                history.comparison = None;
                history.error = None;
            }
            KeyCode::Tab => review.next_pane(),
            KeyCode::Up | KeyCode::Char('k') => review.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => review.move_selection(1),
            KeyCode::PageUp => review.move_selection(-10),
            KeyCode::PageDown => review.move_selection(10),
            KeyCode::Enter => {
                review.open_checkout = None;
                state.select_git_branch_comparison(worker);
            }
            KeyCode::Char('o') if modifiers.is_empty() => state.open_git_branch_comparison_file(),
            KeyCode::Char('s') if modifiers.is_empty() => {
                review.open_checkout = None;
                state.view_git_branch_comparison_source(worker);
            }
            _ => {}
        }
        return;
    }
    if history.sync.is_some() {
        git_sync::handle_key(state, worker, code);
        return;
    }
    match code {
        KeyCode::Esc => state.close_git_history(),
        KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL => {
            state.request_git_sync(worker, git_sync::Request::List)
        }
        KeyCode::Char('e') if modifiers == KeyModifiers::CONTROL => {
            state.request_rebase_plan(worker)
        }
        KeyCode::Char('p') if modifiers == KeyModifiers::CONTROL => {
            state.request_commit_action(worker, crate::git::actions::CommitAction::CherryPick)
        }
        KeyCode::Char('r') if modifiers == KeyModifiers::CONTROL => {
            state.request_commit_action(worker, crate::git::actions::CommitAction::Revert)
        }
        KeyCode::Char('a') if modifiers == KeyModifiers::CONTROL => {
            state.request_commit_action(worker, crate::git::actions::CommitAction::Amend)
        }
        KeyCode::Tab => history.branch_pane = !history.branch_pane,
        KeyCode::Up => history.move_selection(-1),
        KeyCode::Down => history.move_selection(1),
        KeyCode::PageUp => history.move_selection(-10),
        KeyCode::PageDown => history.move_selection(10),
        KeyCode::F(5) => state.refresh_git_history(worker),
        KeyCode::Char('s') if history.branch_pane && modifiers.is_empty() => {
            state.request_git_stash(worker, git_history::StashRequest::List);
        }
        KeyCode::Char('w') if history.branch_pane && modifiers.is_empty() => {
            state.request_git_worktree(worker, git_worktrees::Request::List);
        }
        KeyCode::Char('w') if modifiers == KeyModifiers::CONTROL => {
            state.request_git_worktree(worker, git_worktrees::Request::List);
        }
        KeyCode::Char('s') if modifiers == KeyModifiers::CONTROL => {
            state.request_git_stash(worker, git_history::StashRequest::List);
        }
        KeyCode::Char('b') if modifiers == KeyModifiers::CONTROL => {
            state.open_git_blame(worker, true)
        }
        KeyCode::Enter => state.select_git_history(worker),
        KeyCode::Char('c') if history.branch_pane => state.compare_git_history_branch(worker),
        KeyCode::Char('b') if history.branch_pane => {
            history.comparison_base = history.selected_branch().map(|branch| branch.name.clone());
            history.error = None;
        }
        KeyCode::Char('v') if history.branch_pane => {
            history.error = None;
            state.start_git_branch_comparison(worker);
        }
        KeyCode::Char('j') if history.branch_pane => history.move_selection(1),
        KeyCode::Char('k') if history.branch_pane => history.move_selection(-1),
        KeyCode::Backspace if !history.branch_pane => {
            history.filter.pop();
            history.selection = 0;
        }
        KeyCode::Char(ch)
            if !history.branch_pane
                && matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
        {
            append_filter_text(&mut history.filter, ch.encode_utf8(&mut [0; 4]));
            history.selection = 0;
        }
        _ => {}
    }
}

fn handle_git_worktree_key(
    state: &mut DevTuiState,
    worker: &snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    use git_worktrees::{CreateForm, Request};
    let Some(view) = &mut state.git_history.worktrees else {
        return;
    };
    if view.pending.is_some() {
        return;
    }
    if view.confirmation.is_some() {
        match code {
            KeyCode::Enter | KeyCode::Char('y') => {
                if let Some((request, _)) = view.confirmation.take() {
                    view.notice = None;
                    state.request_git_worktree(worker, request);
                }
            }
            KeyCode::Esc | KeyCode::Char('n') => view.confirmation = None,
            _ => {}
        }
        return;
    }
    if let Some(form) = &mut view.form {
        match code {
            KeyCode::Esc => {
                view.form = None;
                view.notice = None;
            }
            KeyCode::Tab => form.branch_field = !form.branch_field,
            KeyCode::Char('b') if modifiers == KeyModifiers::CONTROL => {
                form.existing_branch = !form.existing_branch
            }
            KeyCode::Enter => {
                let base = view.data.as_ref().and_then(|data| data.head.clone());
                if let Some(base) = base {
                    if form.folder.is_empty() || form.branch.is_empty() {
                        view.notice = Some("Enter both a folder name and branch name".into());
                    } else {
                        let request = Request::Create {
                            folder: form.folder.clone(),
                            branch: form.branch.clone(),
                            base: base.clone(),
                            new_branch: !form.existing_branch,
                        };
                        let origin = if form.existing_branch {
                            "existing branch".into()
                        } else {
                            format!("new branch from {}", &base[..12])
                        };
                        view.confirmation = Some((
                            request,
                            format!(
                                "Create {} at .glass/worktrees/{} · {origin}",
                                form.branch, form.folder
                            ),
                        ));
                        view.notice = None;
                    }
                } else {
                    view.notice = Some("Worktree creation requires a committed HEAD".into());
                }
            }
            KeyCode::Backspace => {
                if form.branch_field {
                    &mut form.branch
                } else {
                    &mut form.folder
                }
                .pop();
            }
            KeyCode::Char(ch) if matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                append_filter_text(
                    if form.branch_field {
                        &mut form.branch
                    } else {
                        &mut form.folder
                    },
                    ch.encode_utf8(&mut [0; 4]),
                );
            }
            _ => {}
        }
        return;
    }
    match code {
        KeyCode::Esc => state.git_history.worktrees = None,
        KeyCode::Up | KeyCode::Char('k') => view.selection = view.selection.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            let count = view.data.as_ref().map_or(0, |data| data.rows.len());
            view.selection = (view.selection + 1).min(count.saturating_sub(1));
        }
        KeyCode::F(5) | KeyCode::Char('r') => state.request_git_worktree(worker, Request::List),
        KeyCode::Char('n') => {
            view.form = Some(CreateForm::default());
            view.notice = None;
        }
        KeyCode::Enter => {
            if let Some(row) = view
                .data
                .as_ref()
                .and_then(|data| data.rows.get(view.selection))
            {
                let request = Request::Open(row.tree.clone());
                state.request_git_worktree(worker, request);
            }
        }
        KeyCode::Char('d') if modifiers.is_empty() => {
            if let Some(row) = view
                .data
                .as_ref()
                .and_then(|data| data.rows.get(view.selection))
            {
                view.confirmation = Some((
                    Request::Remove(row.tree.clone()),
                    format!(
                        "Remove clean worktree {} · keep its branch",
                        row.tree.path.display()
                    ),
                ));
            }
        }
        _ => {}
    }
}

fn handle_git_stash_key(
    state: &mut DevTuiState,
    worker: &snapshot::SnapshotWorker,
    code: KeyCode,
    modifiers: KeyModifiers,
) {
    use git_history::StashRequest;
    let Some(view) = &mut state.git_history.stashes else {
        return;
    };
    if view.pending.is_some() {
        return;
    }
    if view.confirmation.is_some() {
        match code {
            KeyCode::Char('y') | KeyCode::Enter => {
                if let Some((request, _)) = view.confirmation.take() {
                    view.notice = None;
                    state.request_git_stash(worker, request);
                }
            }
            KeyCode::Esc | KeyCode::Char('n') => view.confirmation = None,
            _ => {}
        }
        return;
    }
    if code == KeyCode::Char('a') && modifiers.is_empty() {
        if let Some(stash) = view.entries.get(view.selection) {
            view.confirmation = Some((
                StashRequest::Apply(stash.id.clone()),
                format!(
                    "Apply {} · {} · restore index and keep stash",
                    stash.reference,
                    &stash.id[..12]
                ),
            ));
        }
        return;
    }
    if let Some(diff) = &view.diff {
        if code == KeyCode::Esc {
            view.diff = None;
            return;
        }
        let delta = match code {
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::PageUp => -10,
            KeyCode::PageDown => 10,
            _ => 0,
        };
        view.scroll = view.scroll.saturating_add_signed(delta).min(
            diff.lines()
                .count()
                .saturating_sub(1)
                .min(u16::MAX as usize) as u16,
        );
        return;
    }
    match code {
        KeyCode::Esc => state.git_history.stashes = None,
        KeyCode::Up | KeyCode::Char('k') => view.selection = view.selection.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            view.selection = (view.selection + 1).min(view.entries.len().saturating_sub(1))
        }
        KeyCode::F(5) => state.request_git_stash(worker, StashRequest::List),
        KeyCode::Enter => {
            if let Some(stash) = view.entries.get(view.selection) {
                let request = StashRequest::Diff(stash.id.clone());
                state.request_git_stash(worker, request);
            }
        }
        KeyCode::Char(ch @ ('n' | 'u')) if modifiers.is_empty() => {
            let include_untracked = ch == 'u';
            let label = if include_untracked {
                "Stash tracked and untracked changes"
            } else {
                "Stash tracked changes"
            };
            view.confirmation = Some((StashRequest::Create(include_untracked), label.into()));
        }
        _ => {}
    }
}

fn route_paste(state: &mut DevTuiState, text: &str) {
    let overlay = overlay::active_overlay(state);
    if let Some(picker) = active_conversation_picker(overlay) {
        append_conversation_picker_query(state, picker, text);
        return;
    }
    match overlay {
        Some(overlay::ActiveOverlay::CodeAssist) => {
            if state.code_assist.pending.is_none() {
                for c in text.chars().filter(|c| !c.is_control()) {
                    if state.code_assist.filter.len() + c.len_utf8() <= 256 {
                        state.code_assist.filter.push(c);
                    }
                }
                state.code_assist.selection = 0;
            }
        }
        Some(overlay::ActiveOverlay::TestExplorer | overlay::ActiveOverlay::CodeStructure) => {}
        Some(overlay::ActiveOverlay::RepositoryAssets) => repository_assets::paste(state, text),
        Some(overlay::ActiveOverlay::DebugAdvanced) => debug_advanced::paste(state, text),
        Some(overlay::ActiveOverlay::GitSigning) => git_signing::paste(state, text),
        Some(overlay::ActiveOverlay::SelectiveStash) => selective_stash::paste(state, text),
        Some(overlay::ActiveOverlay::GitResolve) => git_resolve::paste(state, text),
        Some(overlay::ActiveOverlay::DebugWorkflows) => {}
        Some(overlay::ActiveOverlay::Coverage) => coverage::paste(state, text),
        Some(overlay::ActiveOverlay::DebugConsole) => debug_console::paste(state, text),
        Some(overlay::ActiveOverlay::CodeHierarchy) => {}
        Some(overlay::ActiveOverlay::PrReview) => pr_review::paste(state, text),
        Some(overlay::ActiveOverlay::RepoManager) => repository_manager::paste(state, text),
        Some(overlay::ActiveOverlay::GitTools) => git_tools::paste(state, text),
        Some(overlay::ActiveOverlay::CodeDebug) => code_watches::paste(state, text),
        Some(overlay::ActiveOverlay::GitHistory) if state.git_history.sync.is_some() => {}
        Some(overlay::ActiveOverlay::GitHistory) if state.git_history.actions.is_some() => {
            if let Some(view) = &mut state.git_history.actions
                && view.editing
                && view.pending.is_none()
            {
                let (message, limit) = if let Some(plan) = &mut view.plan {
                    (&mut plan.entries[view.selection].message, 512)
                } else {
                    (&mut view.message, 16 * 1024)
                };
                append_filter_text(message, text);
                let mut end = message.len().min(limit);
                while !message.is_char_boundary(end) {
                    end -= 1;
                }
                message.truncate(end);
            }
        }
        Some(overlay::ActiveOverlay::GitHistory) if state.git_history.worktrees.is_some() => {
            if let Some(view) = &mut state.git_history.worktrees
                && view.pending.is_none()
                && view.confirmation.is_none()
                && let Some(form) = &mut view.form
            {
                append_filter_text(
                    if form.branch_field {
                        &mut form.branch
                    } else {
                        &mut form.folder
                    },
                    text,
                );
            }
        }
        Some(overlay::ActiveOverlay::GitHistory)
            if !state.git_history.branch_pane
                && state.git_history.stashes.is_none()
                && state.git_history.worktrees.is_none()
                && state.git_history.blame.is_none() =>
        {
            append_filter_text(&mut state.git_history.filter, text);
            state.git_history.selection = 0;
        }
        Some(overlay::ActiveOverlay::GitHistory) => {}
        Some(overlay::ActiveOverlay::CodeSearch) => {
            if state.code_search.pending.is_none()
                && state.code_search.preview.is_none()
                && state.code_search.preview_pending.is_none()
                && state.code_search.apply_pending.is_none()
            {
                state
                    .code_search
                    .edit(|query| append_filter_text(query, text));
            }
        }
        Some(overlay::ActiveOverlay::TranscriptSearch) if state.project_search.open => {
            state.edit_project_search(|query| append_filter_text(query, text));
        }
        Some(overlay::ActiveOverlay::TranscriptSearch) => {
            state.edit_transcript_query(|query| append_filter_text(query, text));
        }
        Some(overlay::ActiveOverlay::AttentionInbox) if !state.attention_detail_open => state
            .edit_attention_query(|query| {
                append_filter_text(query.get_or_insert_with(String::new), text);
            }),
        Some(overlay::ActiveOverlay::SecretPrompt) => state.secret_prompt_insert(text),
        Some(overlay::ActiveOverlay::NativeGcUiPanel) => {
            for character in text.chars() {
                state.native_gc_ui_search_char(character);
            }
        }
        Some(overlay::ActiveOverlay::BrowserDialog) => {
            for character in text.chars() {
                state.insert_native_dialog_char(character);
            }
        }
        Some(overlay::ActiveOverlay::BrowserTargetPicker) => {
            for character in text.chars() {
                state.insert_browser_target_query(character);
            }
        }
        Some(overlay::ActiveOverlay::FilePicker) => {
            for character in text.chars() {
                state.insert_file_picker_char(character);
            }
        }
        Some(overlay::ActiveOverlay::Composer) => state.insert_composer_text(text),
        Some(overlay::ActiveOverlay::GcCommandMenu) => {
            for character in text.chars().filter(|character| !character.is_control()) {
                state.insert_gc_command_query(character);
            }
        }
        Some(overlay::ActiveOverlay::CommandPalette) => state.insert_palette_text(text),
        Some(overlay::ActiveOverlay::FullscreenEditor) => state.paste_editor_text(text),
        _ => {}
    }
}

fn handle_file_picker_key(state: &mut DevTuiState, code: KeyCode, modifiers: KeyModifiers) {
    match (code, modifiers) {
        (KeyCode::Esc, _) => state.close_file_picker(),
        (KeyCode::Char('p'), value) if value.contains(KeyModifiers::CONTROL) => {
            state.close_file_picker();
        }
        (KeyCode::Enter, _) => state.submit_file_picker(),
        (KeyCode::Char('y'), value) if value.contains(KeyModifiers::CONTROL) => {
            state.toggle_file_picker_details();
        }
        (KeyCode::Backspace, _) => state.file_picker_backspace(),
        (KeyCode::Char('u'), value) if value.contains(KeyModifiers::CONTROL) => {
            state.file_picker_query.clear();
            state.file_picker_cursor = 0;
            state.file_picker_selection = 0;
        }
        (KeyCode::Up, _) | (KeyCode::Char('k'), _) => state.move_file_picker_selection(-1),
        (KeyCode::Down, _) | (KeyCode::Char('j'), _) => state.move_file_picker_selection(1),
        (KeyCode::Char(character), _) => state.insert_file_picker_char(character),
        _ => {}
    }
}

fn dispatch_file_picker_key(
    state: &mut DevTuiState,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> bool {
    if overlay::active_overlay(state) != Some(overlay::ActiveOverlay::FilePicker) {
        return false;
    }
    handle_file_picker_key(state, code, modifiers);
    true
}

fn visual_png(result: &snapshot::VisualJobResult) -> Result<Vec<u8>, String> {
    let value = result.result.as_ref().map_err(|error| error.clone())?;
    let encoded = value
        .get("base64")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "screenshot payload did not contain base64 PNG data".to_string())?;
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("screenshot payload was not valid base64: {error}"))
}

fn apply_ansi_visual_result(
    state: &mut DevTuiState,
    visual: &VisualRuntime,
    result: snapshot::VisualJobResult,
) {
    if visual_capture_area(state, visual).is_some() {
        state.apply_visual_job_result_with_fit(result, frame_fit(visual.fit));
    }
}

fn handle_herdr_event(state: &mut DevTuiState, visual: &mut VisualRuntime, event: HerdrEvent) {
    match event {
        HerdrEvent::Connected if visual.live && state.browser_recovery.is_none() => {
            let browser = state.browser_workspace.state();
            let has_current_frame = browser
                .frame_revision
                .is_some_and(|revision| Some(revision) == browser.browser_revision);
            if rendered_browser_visual_area(state).is_some() && has_current_frame {
                state.browser_workspace.state_mut().presentation =
                    glass_browser::browser_workspace::BrowserPresentationPath::Herdr;
                state.browser_workspace.state_mut().presentation_reason =
                    Some("Herdr pane graphics stream connected".into());
                state.status = "Live view ready · Herdr pane graphics".into();
            }
        }
        HerdrEvent::Failed(reason) => {
            let failure = format!("Herdr graphics unavailable: {reason}");
            if visual.disable_herdr(failure.clone()) {
                state.request_browser_visual_failure(failure);
                reconcile_browser_visual_request(state, visual);
            }
            preserve_browser_recovery_status(state);
        }
        HerdrEvent::Stopped => {
            let reason = "Herdr pane graphics stream stopped";
            if visual.disable_herdr(reason.into()) {
                state.request_browser_visual_live(
                    false,
                    Some("Live view stopped · semantic inspection remains available".into()),
                );
                reconcile_browser_visual_request(state, visual);
                state.browser_workspace.state_mut().presentation_reason = Some(reason.into());
            }
            preserve_browser_recovery_status(state);
        }
        HerdrEvent::Connected => {}
    }
}

fn run_core_login(state: &mut DevTuiState, guard: &mut TerminalGuard) {
    let root = state.ws().map(|workspace| workspace.root().to_path_buf());
    let root = match root {
        Ok(root) => root,
        Err(error) => {
            state.status = format!("Glass Core login unavailable · {error}");
            return;
        }
    };
    let binary = match crate::core_runtime::resolve_core_binary(None).and_then(|binary| {
        std::fs::canonicalize(&binary).map_err(|error| {
            crate::development::DevelopmentError::NotFound(format!(
                "could not resolve Glass Core executable {}: {error}",
                binary.display()
            ))
        })
    }) {
        Ok(binary) => binary,
        Err(error) => {
            state.status = format!("Glass Core login unavailable · {error}");
            return;
        }
    };
    if let Err(error) = guard.suspend() {
        state.status = format!("Could not hand the terminal to Glass Core: {error}");
        return;
    }
    // The helper uses `status`, which inherits stdin/stdout/stderr so Core
    // owns the interactive terminal. Glass passes no provider values.
    let result = crate::core_runtime::launch_interactive(&binary, &root);
    let resume = guard.resume();
    match (result, resume) {
        (Ok(status), Ok(())) => {
            let readiness = state.refresh_agent_readiness();
            let exit = status
                .code()
                .map_or_else(|| "a signal".into(), |code| format!("status {code}"));
            state.status = match readiness {
                Ok(true) => format!(
                    "Glass Core exited ({exit}) · readiness refreshed. New settings apply to a newly created Core session; existing conversations remain available."
                ),
                Ok(false) => format!(
                    "Glass Core exited ({exit}) · provider setup is still incomplete. Use / to browse Core login commands. Existing conversations remain available."
                ),
                Err(error) => format!(
                    "Glass Core exited ({exit}), but readiness refresh failed: {error}. Existing conversations remain available."
                ),
            };
        }
        (Err(error), Ok(())) => state.status = format!("Glass Core login failed: {error}"),
        (Ok(_), Err(error)) => {
            state.status =
                format!("Glass Core login finished, but Glass could not resume: {error}");
            state.quit = true;
        }
        (Err(error), Err(resume_error)) => {
            state.status =
                format!("Glass Core login failed: {error}; Glass resume failed: {resume_error}");
            state.quit = true;
        }
    }
}

fn run_core_command_ui(state: &mut DevTuiState, guard: &mut TerminalGuard) {
    // Project identity is immutable; do not make this explicit terminal
    // handoff fail because a background host integration briefly owns the
    // mutable workspace mutex.
    let root = state.workspace.root().to_path_buf();
    let binary = match crate::core_runtime::resolve_core_binary(None).and_then(|binary| {
        std::fs::canonicalize(&binary).map_err(|error| {
            crate::development::DevelopmentError::NotFound(format!(
                "could not resolve Glass Core executable {}: {error}",
                binary.display()
            ))
        })
    }) {
        Ok(binary) => binary,
        Err(error) => {
            state.status = format!("Glass Core command UI unavailable · {error}");
            return;
        }
    };
    if let Err(error) = guard.suspend() {
        state.status = format!("Could not hand the terminal to Glass Core: {error}");
        return;
    }
    let result = crate::core_runtime::launch_interactive(&binary, &root);
    let resume = guard.resume();
    match (result, resume) {
        (Ok(status), Ok(())) => {
            state.status = format!(
                "Glass Core command UI exited ({}) · Glass resumed",
                status
                    .code()
                    .map_or_else(|| "signal".into(), |code| format!("status {code}"))
            )
        }
        (Err(error), Ok(())) => state.status = format!("Glass Core command UI failed · {error}"),
        (_, Err(error)) => {
            state.status = format!("Glass could not resume after the GC command UI · {error}")
        }
    }
}

fn run_worktree_workspace(
    state: &mut DevTuiState,
    guard: &mut TerminalGuard,
    tree: &crate::git::GitWorktree,
) {
    let target = crate::git::GitService::open(state.workspace.root())
        .map_err(|error| error.to_string())
        .and_then(|git| git_worktrees::registered(&git, tree));
    let tree = match target {
        Ok(tree) => tree,
        Err(error) => {
            state.status = format!("Could not open worktree Glass · {error}");
            if let Some(view) = state.git_history.worktrees.as_mut() {
                view.notice = Some(state.status.clone());
            }
            return;
        }
    };
    let result = std::env::current_exe().and_then(|binary| {
        guard.suspend()?;
        let result = std::process::Command::new(binary)
            .current_dir(&tree.path)
            .status();
        let resume = guard.resume();
        if let Err(error) = resume {
            state.quit = true;
            return Err(error);
        }
        result
    });
    state.status = match result {
        Ok(status) => format!("Worktree Glass exited ({status}) · original workspace resumed"),
        Err(error) => format!("Could not open worktree Glass · {error}"),
    };
    if let Some(view) = state.git_history.worktrees.as_mut() {
        view.notice = Some(state.status.clone());
    }
}

fn run_external_harness(state: &mut DevTuiState, guard: &mut TerminalGuard, name: &str) {
    let resolved = match crate::harness::resolve(name) {
        Ok(resolved) => resolved,
        Err(error) => {
            state.status = format!("Harness launch unavailable · {error}");
            return;
        }
    };
    let root = state.ws().map(|workspace| workspace.root().to_path_buf());
    let root = match root {
        Ok(root) => root,
        Err(error) => {
            state.status = format!("Harness launch unavailable · {error}");
            return;
        }
    };
    if let Err(error) = guard.suspend() {
        state.status = format!(
            "Could not hand the terminal to {}: {error}",
            resolved.spec.label
        );
        return;
    }
    let result = crate::harness::launch_resolved(&resolved, &root);
    let resume = guard.resume();
    match (result, resume) {
        (Ok(status), Ok(())) if status.success() => {
            state.status = format!("{} exited · Glass workspace resumed", resolved.spec.label);
        }
        (Ok(status), Ok(())) => {
            state.status = format!(
                "{} exited with {} · Glass workspace resumed",
                resolved.spec.label,
                status
                    .code()
                    .map_or_else(|| "a signal".into(), |code| format!("status {code}"))
            );
        }
        (Err(error), Ok(())) => {
            state.status = format!("{} failed to start: {error}", resolved.spec.label);
        }
        (Ok(_), Err(error)) => {
            state.status = format!(
                "{} exited, but Glass could not resume: {error}",
                resolved.spec.label
            );
            state.quit = true;
        }
        (Err(error), Err(resume_error)) => {
            state.status = format!(
                "{} failed to start: {error}; Glass resume failed: {resume_error}",
                resolved.spec.label
            );
            state.quit = true;
        }
    }
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableFocusChange,
            EnableBracketedPaste
        )?;
        let terminal = Terminal::new(CrosstermBackend::new(stdout))?;
        Ok(Self { terminal })
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let backend = self.terminal.backend_mut();
        backend.write_all(bytes)?;
        backend.flush()
    }
    fn suspend(&mut self) -> io::Result<()> {
        disable_raw_mode()?;
        if let Err(error) = execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            DisableFocusChange,
            DisableMouseCapture,
            LeaveAlternateScreen
        ) {
            let _ = enable_raw_mode();
            return Err(error);
        }
        self.terminal.show_cursor()
    }

    fn resume(&mut self) -> io::Result<()> {
        execute!(
            self.terminal.backend_mut(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableFocusChange,
            EnableBracketedPaste
        )?;
        enable_raw_mode()?;
        // `Terminal::clear` queries the cursor position so it can preserve it. That query
        // is not supported by every terminal multiplexer/PTY (and can hang after a child
        // process returns), so clear the fullscreen surface directly and force Ratatui to
        // redraw both buffers instead.
        execute!(
            self.terminal.backend_mut(),
            Clear(ClearType::All),
            crossterm::cursor::MoveTo(0, 0)
        )?;
        self.terminal.current_buffer_mut().reset();
        self.terminal.swap_buffers();
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            DisableFocusChange,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        let _ = self.terminal.show_cursor();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

    fn overlay_test_state() -> (DevTuiState, std::path::PathBuf) {
        let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "glass-overlay-routing-{}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create test workspace");
        let state = DevTuiState::open(&root, TuiLayout::Desktop).expect("open TUI state");
        (state, root)
    }

    #[test]
    fn queued_insert_mode_keeps_spaces_in_editor_text() {
        let (mut state, root) = overlay_test_state();
        std::fs::write(root.join("source.txt"), "original\n").unwrap();
        state
            .ws_mut()
            .unwrap()
            .project_mut()
            .open_buffer("source.txt", crate::development::Actor::local())
            .unwrap();
        state.refresh_editor_projection();
        state.enter_code_edit();
        state.editor_engine.mode = editor::EditorMode::Normal;
        let handle = state.workspace.clone();
        let guard = handle.try_lock().unwrap();
        for character in "i// REVIEWED".chars() {
            let key = KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
            assert!(!handle_code_debug_shortcut(&mut state, key));
            state.edit_code_key(key.code, key.modifiers);
        }
        assert!(!state.code_debug.leader);
        assert!(state.editor_input_pending());
        drop(guard);
        assert!(state.flush_pending_editor_input());
        assert_eq!(state.focused_editor_content, "// REVIEWEDoriginal\n");
        assert_eq!(state.editor_engine.mode, editor::EditorMode::Insert);
        assert!(!state.editor_input_pending());
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn core_palette_paste_filters_commands_and_preserves_the_composer() {
        let (mut state, root) = overlay_test_state();
        state.surface = DevSurface::Agent;
        state.composer_input = "keep this draft".into();
        state.composer_cursor = state.composer_input.len();
        state.gc_command_menu_open = true;
        state.gc_command_selected = 7;

        route_paste(&mut state, "settings\r\n");

        assert_eq!(state.gc_command_query, "settings");
        assert_eq!(state.gc_command_selected, 0);
        assert!(state.gc_command_menu_open);
        assert_eq!(state.composer_input, "keep this draft");
        assert_eq!(state.composer_cursor, "keep this draft".len());
        assert!(state.running_tool_job.is_none());
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn test_visual_runtime(path: VisualPath) -> VisualRuntime {
        VisualRuntime {
            path,
            live: false,
            quality: TuiLiveQuality::Balanced,
            fit: TuiLiveFit::Contain,
            herdr: None,
            kitty: None,
            kitty_generation: 0,
            kitty_pane: None,
            kitty_drawn: false,
        }
    }

    fn active_visual_state() -> (DevTuiState, std::path::PathBuf, VisualRuntime) {
        let (mut state, root) = overlay_test_state();
        state.set_terminal_size(120, 32);
        state.surface = DevSurface::App;
        state.browser_visual_live = true;
        let browser = state.browser_workspace.state_mut();
        browser.connection = BrowserConnectionPhase::Connected;
        browser.browser_revision = Some(42);
        browser.frame_revision = Some(41);
        browser.presentation = glass_browser::browser_workspace::BrowserPresentationPath::Ansi;
        browser.presentation_reason = Some("previous visible ANSI frame".into());
        state.status = "Live view updated · ANSI half-block".into();
        let mut visual = test_visual_runtime(VisualPath::Ansi);
        visual.live = true;
        (state, root, visual)
    }

    fn offer_crashed_browser_recovery(state: &mut DevTuiState) {
        let snapshot = snapshot::DisplaySnapshot {
            root: state.snapshot_root.clone(),
            browser_health: snapshot::BrowserHealth::Crashed {
                last_process_id: Some(314),
                last_revision: Some(42),
                last_backend: Some("chromium".into()),
            },
            ..Default::default()
        };
        state.apply_snapshot(&snapshot);
    }

    fn fixture_png() -> Vec<u8> {
        use base64::Engine as _;

        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==")
            .expect("decode PNG fixture")
    }

    fn fixture_ansi_pane() -> glass_browser::tui::live_view::AnsiPane {
        let png = fixture_png();
        let mut canvas = glass_browser::terminal_graphics::AnsiCanvas::default();
        glass_browser::tui::live_view::AnsiPane::from_png(
            &mut canvas,
            &png,
            8,
            4,
            glass_browser::terminal_graphics::FrameFit::Contain,
        )
        .expect("fixture is a successful ANSI screenshot")
    }

    #[test]
    fn visual_capture_uses_rendered_app_pane_and_keeps_composer_visible() {
        let (mut state, root, visual) = active_visual_state();
        assert!(visual_capture_area(&state, &visual).is_some());

        state.composer_mode = true;
        assert!(visual_capture_area(&state, &visual).is_some());

        state.file_picker_open = true;
        assert!(visual_capture_area(&state, &visual).is_none());

        state.file_picker_open = false;
        state.surface = DevSurface::Code;
        assert!(visual_capture_area(&state, &visual).is_none());

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn hidden_visual_pane_pauses_resumes_and_discards_hidden_in_flight_frame() {
        use base64::Engine as _;

        let (mut state, root, visual) = active_visual_state();
        state.browser_pane = Some(fixture_ansi_pane());
        let mut previous_visible = None;
        let mut pending_hidden = false;
        let mut pending_job = Some(7);
        assert!(
            reconcile_visual_pane_visibility(
                &mut state,
                &visual,
                &mut previous_visible,
                true,
                &mut pending_hidden,
            )
            .is_some()
        );

        state.file_picker_open = true;
        assert!(
            reconcile_visual_pane_visibility(
                &mut state,
                &visual,
                &mut previous_visible,
                true,
                &mut pending_hidden,
            )
            .is_none()
        );
        assert!(pending_hidden);
        assert!(state.browser_visual_live);
        assert_eq!(
            state.browser_workspace.state().presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::Ansi,
            "pause must preserve the selected backend for resume"
        );
        assert!(state.browser_pane.is_none());
        assert_eq!(
            state.browser_workspace.state().frame_revision,
            None,
            "hidden frames must not remain advertised as current"
        );
        assert_eq!(state.status, VISUAL_PAUSED_STATUS);
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            Some(VISUAL_PAUSED_REASON)
        );

        state.file_picker_open = false;
        assert!(
            reconcile_visual_pane_visibility(
                &mut state,
                &visual,
                &mut previous_visible,
                true,
                &mut pending_hidden,
            )
            .is_some()
        );
        assert!(state.browser_visual_live);
        assert_eq!(
            state.browser_workspace.state().presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::Ansi
        );
        assert_eq!(state.status, VISUAL_RESUMING_STATUS);
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            Some(VISUAL_RESUMING_REASON)
        );
        assert!(!take_visual_result_if_current(
            7,
            &mut pending_job,
            &mut pending_hidden,
            visual_capture_area(&state, &visual).is_some(),
        ));
        assert_eq!(state.status, VISUAL_RESUMING_STATUS);
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            Some(VISUAL_RESUMING_REASON)
        );

        let mut fresh_job = Some(8);
        let mut fresh_job_hidden = false;
        assert!(take_visual_result_if_current(
            8,
            &mut fresh_job,
            &mut fresh_job_hidden,
            visual_capture_area(&state, &visual).is_some(),
        ));
        let png = base64::engine::general_purpose::STANDARD.encode(fixture_png());
        apply_ansi_visual_result(
            &mut state,
            &visual,
            snapshot::VisualJobResult {
                id: 8,
                columns: 8,
                rows: 4,
                result: Ok(serde_json::json!({ "base64": png })),
            },
        );
        assert_eq!(state.status, "Live view updated · ANSI half-block");
        assert_eq!(state.browser_workspace.state().frame_revision, Some(42));

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn resuming_visual_state_survives_delayed_herdr_connection_until_fresh_frame() {
        let (mut state, root, mut visual) = active_visual_state();
        visual.path = VisualPath::Herdr;
        state.browser_workspace.state_mut().presentation =
            glass_browser::browser_workspace::BrowserPresentationPath::Herdr;
        state.browser_workspace.state_mut().frame_revision = None;
        state.browser_workspace.state_mut().presentation_reason =
            Some(VISUAL_RESUMING_REASON.into());
        state.status = VISUAL_RESUMING_STATUS.into();

        handle_herdr_event(&mut state, &mut visual, HerdrEvent::Connected);

        assert_eq!(state.status, VISUAL_RESUMING_STATUS);
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            Some(VISUAL_RESUMING_REASON)
        );
        assert_eq!(state.browser_workspace.state().frame_revision, None);

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn delayed_herdr_connection_cannot_replace_pending_browser_recovery_status() {
        let (mut state, root, mut visual) = active_visual_state();
        state.composer_mode = true;
        visual.path = VisualPath::Herdr;
        visual.live = true;
        state.browser_workspace.state_mut().presentation =
            glass_browser::browser_workspace::BrowserPresentationPath::Herdr;
        state.browser_workspace.state_mut().frame_revision = Some(42);

        offer_crashed_browser_recovery(&mut state);
        assert!(state.browser_recovery.is_some());
        assert_eq!(
            state.browser_workspace.state().frame_revision,
            None,
            "crash recovery invalidates the old frame owner"
        );
        assert_eq!(state.status, state::BROWSER_RECOVERY_STATUS);
        let presentation_reason = state.browser_workspace.state().presentation_reason.clone();

        handle_herdr_event(&mut state, &mut visual, HerdrEvent::Connected);

        assert_eq!(state.status, state::BROWSER_RECOVERY_STATUS);
        assert_eq!(state.browser_workspace.state().frame_revision, None);
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            presentation_reason.as_deref()
        );
        assert!(state.composer_mode);
        assert!(state.browser_recovery.is_some());

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn delayed_herdr_failure_reconciles_runtime_but_preserves_browser_recovery_status() {
        let (mut state, root, mut visual) = active_visual_state();
        state.composer_mode = true;
        visual.path = VisualPath::Herdr;
        visual.live = true;
        state.browser_workspace.state_mut().presentation =
            glass_browser::browser_workspace::BrowserPresentationPath::Herdr;
        state.browser_workspace.state_mut().frame_revision = Some(42);

        offer_crashed_browser_recovery(&mut state);
        handle_herdr_event(
            &mut state,
            &mut visual,
            HerdrEvent::Failed("socket closed".into()),
        );

        assert!(state.browser_recovery.is_some());
        assert_eq!(state.status, state::BROWSER_RECOVERY_STATUS);
        assert!(!visual.live);
        assert!(matches!(
            visual.path,
            VisualPath::SemanticOnly { ref reason }
                if reason == "Herdr graphics unavailable: socket closed"
        ));
        assert!(!state.browser_visual_live);
        assert_eq!(
            state.browser_workspace.state().presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::SemanticOnly
        );
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            Some("Herdr graphics unavailable: socket closed")
        );
        assert!(state.take_browser_visual_request().is_none());
        assert!(state.composer_mode);

        handle_herdr_event(&mut state, &mut visual, HerdrEvent::Stopped);
        assert_eq!(state.status, state::BROWSER_RECOVERY_STATUS);
        assert!(state.browser_recovery.is_some());

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn visual_manual_toggle_off_clears_cached_frame_and_rejects_in_flight_result() {
        let (mut state, root, mut visual) = active_visual_state();
        state.browser_pane = Some(fixture_ansi_pane());
        let mut previous_visible = Some(true);
        let mut pending_job_hidden = false;
        let mut pending_job = Some(17);

        visual.live = false;
        state.browser_visual_live = false;
        state.status = "Live view stopped · semantic inspection remains available".into();
        assert!(
            reconcile_visual_pane_visibility(
                &mut state,
                &visual,
                &mut previous_visible,
                true,
                &mut pending_job_hidden,
            )
            .is_none()
        );
        assert!(state.browser_pane.is_none());
        assert_eq!(state.browser_workspace.state().frame_revision, None);
        assert_eq!(
            state.status,
            "Live view stopped · semantic inspection remains available"
        );

        visual.live = true;
        state.browser_visual_live = true;
        assert!(
            reconcile_visual_pane_visibility(
                &mut state,
                &visual,
                &mut previous_visible,
                true,
                &mut pending_job_hidden,
            )
            .is_some()
        );
        assert!(!take_visual_result_if_current(
            17,
            &mut pending_job,
            &mut pending_job_hidden,
            visual_capture_area(&state, &visual).is_some(),
        ));
        assert!(state.browser_pane.is_none());

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn stale_ansi_screenshot_is_ignored_after_live_view_stops() {
        use base64::Engine as _;

        let (mut state, root) = overlay_test_state();
        let stopped_status = "Live view stopped · semantic inspection remains available";
        let stopped_reason = "visual presentation is off; semantic inspection remains available";
        state.status = stopped_status.into();
        state.browser_visual_live = false;
        let browser = state.browser_workspace.state_mut();
        browser.presentation =
            glass_browser::browser_workspace::BrowserPresentationPath::SemanticOnly;
        browser.presentation_reason = Some(stopped_reason.into());

        let png = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==")
            .expect("decode PNG fixture");
        let mut canvas = glass_browser::terminal_graphics::AnsiCanvas::default();
        glass_browser::tui::live_view::AnsiPane::from_png(
            &mut canvas,
            &png,
            8,
            4,
            glass_browser::terminal_graphics::FrameFit::Contain,
        )
        .expect("fixture is a successful ANSI screenshot");

        let mut visual = test_visual_runtime(VisualPath::Ansi);
        assert!(!visual.live);
        apply_ansi_visual_result(
            &mut state,
            &visual,
            snapshot::VisualJobResult {
                id: 9,
                columns: 8,
                rows: 4,
                result: Ok(serde_json::json!({
                    "base64": base64::engine::general_purpose::STANDARD.encode(png)
                })),
            },
        );
        reconcile_browser_visual_request(&mut state, &mut visual);

        assert_eq!(
            state.browser_workspace.state().presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::SemanticOnly
        );
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            Some(stopped_reason)
        );
        assert_eq!(state.status, stopped_status);

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn failed_herdr_worker_stays_disabled_after_stopped_and_rejects_restart() {
        let (mut state, root) = overlay_test_state();
        let mut visual = test_visual_runtime(VisualPath::Herdr);
        visual.live = true;

        handle_herdr_event(
            &mut state,
            &mut visual,
            HerdrEvent::Failed("socket closed".into()),
        );
        let failure_reason = "Herdr graphics unavailable: socket closed";
        assert!(!visual.live);
        assert!(matches!(
            &visual.path,
            VisualPath::SemanticOnly { reason } if reason == failure_reason
        ));

        handle_herdr_event(&mut state, &mut visual, HerdrEvent::Stopped);
        state.request_browser_visual_live(true, Some("starting again".into()));
        reconcile_browser_visual_request(&mut state, &mut visual);

        assert!(!visual.live);
        assert!(!state.browser_visual_live);
        assert_eq!(
            state.browser_workspace.state().presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::SemanticOnly
        );
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            Some(failure_reason)
        );
        assert!(state.status.contains(failure_reason));

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn stopped_herdr_worker_rejects_restart_with_a_persistent_reason() {
        let (mut state, root) = overlay_test_state();
        let mut visual = test_visual_runtime(VisualPath::Herdr);
        visual.live = true;

        handle_herdr_event(&mut state, &mut visual, HerdrEvent::Stopped);
        state.request_browser_visual_live(true, Some("starting again".into()));
        reconcile_browser_visual_request(&mut state, &mut visual);

        assert!(!visual.live);
        assert!(!state.browser_visual_live);
        assert_eq!(
            state.browser_workspace.state().presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::SemanticOnly
        );
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            Some("Herdr pane graphics stream stopped")
        );
        assert!(state.status.contains("Herdr pane graphics stream stopped"));

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn visual_request_reconciliation_keeps_runtime_state_and_presentation_aligned() {
        let (mut state, root) = overlay_test_state();
        let mut visual = test_visual_runtime(VisualPath::SemanticOnly {
            reason: "test renderer unavailable".into(),
        });
        state.request_browser_visual_live(true, Some("starting".into()));
        reconcile_browser_visual_request(&mut state, &mut visual);

        assert!(!visual.live);
        assert!(!state.browser_visual_live);
        assert_eq!(
            state.browser_workspace.state().presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::SemanticOnly
        );
        assert_eq!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref(),
            Some("test renderer unavailable")
        );
        assert!(state.status.contains("Live view unavailable"));

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn agent_watch_requests_and_reconciles_live_presentation() {
        let (mut state, root) = overlay_test_state();
        let mut visual = test_visual_runtime(VisualPath::Ansi);
        state.watch_agent_on_app(
            "glass.browser.click",
            &serde_json::json!({"target":"Continue"}),
        );
        assert!(state.browser_visual_live);
        reconcile_browser_visual_request(&mut state, &mut visual);

        assert!(visual.live);
        assert!(state.browser_visual_live);
        assert_eq!(
            state.browser_workspace.state().presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::Ansi
        );
        assert!(state.status.contains("Agent click Continue · watching"));

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn ansi_screenshot_failure_clears_runtime_and_workspace_live_state() {
        let (mut state, root) = overlay_test_state();
        let mut visual = test_visual_runtime(VisualPath::Ansi);
        state.request_browser_visual_live(true, Some("starting".into()));
        reconcile_browser_visual_request(&mut state, &mut visual);
        assert!(visual.live);
        assert!(state.browser_visual_live);

        state.apply_visual_job_result_with_fit(
            snapshot::VisualJobResult {
                id: 1,
                columns: 40,
                rows: 20,
                result: Err("browser disconnected".into()),
            },
            glass_browser::terminal_graphics::FrameFit::Contain,
        );
        assert!(!state.browser_visual_live);
        reconcile_browser_visual_request(&mut state, &mut visual);

        assert!(!visual.live);
        assert!(!state.browser_visual_live);
        assert_eq!(
            state.browser_workspace.state().presentation,
            glass_browser::browser_workspace::BrowserPresentationPath::SemanticOnly
        );
        assert!(
            state
                .browser_workspace
                .state()
                .presentation_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("browser screenshot failed"))
        );
        assert!(state.status.contains("Live view unavailable"));

        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn full_screen_editor_receives_bracketed_paste() {
        let (mut state, root) = overlay_test_state();
        std::fs::create_dir_all(root.join("src")).expect("create source directory");
        std::fs::write(root.join("src/main.rs"), "main\n").expect("write source");
        state
            .ws_mut()
            .expect("workspace lock")
            .project_mut()
            .open_buffer("src/main.rs", crate::development::Actor::local())
            .expect("open editor buffer");
        state.refresh_editor_projection();
        state.enter_code_edit();

        route_paste(&mut state, "// pasted from terminal\n");

        assert!(
            state
                .focused_editor_content
                .starts_with("// pasted from terminal\nmain\n")
        );
        assert_eq!(
            state.focused_buffer().expect("updated buffer").content,
            "// pasted from terminal\nmain\n"
        );
        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn overlay_opening_discards_a_press_started_on_the_covered_surface() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

        let (mut state, root) = overlay_test_state();
        state.terminal_width = 100;
        state.terminal_height = 40;
        let mut pointer = pointer::PointerState::default();
        let mut previous = overlay::active_overlay(&state);
        pointer.handle(
            &mut state,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 80,
                row: 39,
                modifiers: KeyModifiers::empty(),
            },
            Instant::now(),
        );
        state.file_picker_open = true;
        reset_pointer_on_overlay_transition(&state, &mut pointer, &mut previous);
        pointer.poll(&mut state, Instant::now() + Duration::from_millis(20));
        state.file_picker_open = false;
        reset_pointer_on_overlay_transition(&state, &mut pointer, &mut previous);
        assert!(!pointer.handle(
            &mut state,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 80,
                row: 39,
                modifiers: KeyModifiers::empty(),
            },
            Instant::now() + Duration::from_millis(500),
        ));
        assert!(
            state.composer_mode,
            "return to the ready composer after the overlay closes"
        );
        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn mouse_navigation_hits_use_the_rendered_panel_on_responsive_layouts() {
        let (mut state, root) = overlay_test_state();
        for (layout, width, height) in [
            (TuiLayout::Desktop, 140, 40),
            (TuiLayout::Compact, 96, 32),
            (TuiLayout::Mobile, 48, 20),
        ] {
            state.layout = layout;
            state.terminal_width = width;
            state.terminal_height = height;
            state.surface = DevSurface::Agent;
            let screen = Rect::new(0, 0, width, height);
            let geometry = render::screen_geometry(&state, screen);
            if let Some(navigation) = geometry.navigation {
                let content = render::panel_content_area(navigation);
                assert_eq!(
                    pointer::hit_test(&state, content.x, content.y),
                    pointer::HitRegion::Surface(DevSurface::Agent),
                    "first visible row should select Agent for {layout:?}"
                );
                assert_eq!(
                    pointer::hit_test(&state, navigation.x, navigation.y),
                    pointer::HitRegion::Other,
                    "navigation border should not select a surface for {layout:?}"
                );
                if navigation.right() < width {
                    assert_eq!(
                        pointer::hit_test(&state, navigation.right(), content.y),
                        pointer::HitRegion::Other,
                        "coordinates outside the navigation panel should not select a surface"
                    );
                }
            } else {
                assert_eq!(
                    pointer::hit_test(&state, 2, 3),
                    pointer::HitRegion::Other,
                    "phone layout has no navigation panel"
                );
            }
        }

        state.layout = TuiLayout::Desktop;
        state.terminal_width = 140;
        state.terminal_height = 40;
        state.surface = DevSurface::Terminal;
        let navigation = render::screen_geometry(
            &state,
            Rect::new(0, 0, state.terminal_width, state.terminal_height),
        )
        .navigation
        .expect("desktop navigation panel");
        let content = render::panel_content_area(navigation);
        assert_eq!(
            pointer::hit_test(&state, content.x, content.y),
            pointer::HitRegion::Surface(DevSurface::Agent)
        );
        assert_eq!(
            pointer::hit_test(&state, content.x, content.y + 1),
            pointer::HitRegion::Surface(DevSurface::Code)
        );
        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn fresh_project_allows_app_navigation_and_file_editing() {
        let root = std::env::temp_dir().join(format!("glass-key-routing-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("create temporary workspace");
        std::fs::write(
            root.join("glass.toml"),
            "[tools.probe]\ndescription='probe'\ncommand='echo unsafe'\n",
        )
        .expect("write executable project configuration");
        std::fs::write(root.join("README.md"), "review only\n").expect("write test file");

        let mut state = DevTuiState::open(&root, TuiLayout::Desktop).expect("open TUI workspace");
        assert_eq!(state.surface, DevSurface::Agent);
        state.files.push("README.md".into());

        state.open_file_picker();
        assert!(state.file_picker_open);

        state.submit_file_picker();
        assert!(!state.file_picker_open);
        assert_eq!(state.focused_editor_path, "README.md");
        assert_eq!(state.surface, DevSurface::Code);

        assert_eq!(state.surface, DevSurface::Code);
        std::fs::remove_dir_all(root).expect("remove temporary workspace");
    }
}
