//! Authoritative overlay precedence for TUI input, rendering, and redraws.

use super::state::DevTuiState;

/// The single overlay that owns the current TUI frame and input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum ActiveOverlay {
    QuitConfirmation = 0,
    SecretPrompt = 1,
    ApprovalPrompt = 46,
    ToolOutputInspector = 2,
    EditorExitPrompt = 3,
    BrowserDialog = 4,
    Help = 5,
    CommandCenterMenu = 6,
    BrowserTargetPicker = 7,
    FilePicker = 8,
    SessionPicker = 9,
    FollowUpQueue = 10,
    MutationConfirmation = 11,
    FullscreenEditor = 12,
    Composer = 13,
    ThemePreview = 45,
    CommandPalette = 14,
    BrowserRecovery = 15,
    AttentionInbox = 16,
    ThreadPicker = 17,
    SendAttemptRetryConfirmation = 18,
    GcCommandMenu = 19,
    NativeGcUiPanel = 20,
    SubagentsViewer = 21,
    TranscriptSearch = 22,
    ThreadGitReview = 23,
    CodeSearch = 24,
    GitHistory = 25,
    GitRecovery = 26,
    Problems = 27,
    RunMenu = 28,
    CodeDebug = 29,
    CodeAssist = 30,
    GitTools = 31,
    RepoManager = 32,
    PrReview = 33,
    CodeHierarchy = 34,
    DebugAdvanced = 35,
    RepositoryAssets = 36,
    TestExplorer = 37,
    CodeStructure = 38,
    DebugConsole = 39,
    Coverage = 40,
    DebugWorkflows = 41,
    GitResolve = 42,
    SelectiveStash = 43,
    GitSigning = 44,
}

impl ActiveOverlay {
    /// Whether this overlay covers the surface's full visual area.
    ///
    /// The composer owns input in its dock while leaving the Browser surface's
    /// browser pane visible behind it.
    pub(super) fn occludes_surface(self) -> bool {
        !matches!(self, Self::Composer)
    }
}

/// Select the highest-priority active overlay, independent of surface state.
pub(super) fn active_overlay(state: &DevTuiState) -> Option<ActiveOverlay> {
    if state.quit_confirmation {
        Some(ActiveOverlay::QuitConfirmation)
    } else if state.secret_prompt_active() {
        Some(ActiveOverlay::SecretPrompt)
    } else if state.approval_prompt_active() {
        Some(ActiveOverlay::ApprovalPrompt)
    } else if state.subagents_viewer.is_some() {
        Some(ActiveOverlay::SubagentsViewer)
    } else if state.tool_output_inspector_call_id.is_some() {
        Some(ActiveOverlay::ToolOutputInspector)
    } else if state.send_attempt_retry_confirmation.is_some() {
        Some(ActiveOverlay::SendAttemptRetryConfirmation)
    } else if state.editor_exit_prompt.is_some() {
        Some(ActiveOverlay::EditorExitPrompt)
    } else if state.browser_dialog.is_some() {
        Some(ActiveOverlay::BrowserDialog)
    } else if state.native_gc_ui_panel.is_some() {
        Some(ActiveOverlay::NativeGcUiPanel)
    } else if state.help_open {
        Some(ActiveOverlay::Help)
    } else if state.menu_open {
        Some(ActiveOverlay::CommandCenterMenu)
    } else if state.browser_target_picker {
        Some(ActiveOverlay::BrowserTargetPicker)
    } else if state.file_picker_open {
        Some(ActiveOverlay::FilePicker)
    } else if state.session_picker_open {
        Some(ActiveOverlay::SessionPicker)
    } else if state.attention_inbox_open {
        Some(ActiveOverlay::AttentionInbox)
    } else if state.thread_picker_open {
        Some(ActiveOverlay::ThreadPicker)
    } else if state.follow_up_queue_open {
        Some(ActiveOverlay::FollowUpQueue)
    } else if state.pending_confirmation.is_some() {
        Some(ActiveOverlay::MutationConfirmation)
    } else if state.thread_git_review.is_some() {
        Some(ActiveOverlay::ThreadGitReview)
    } else if state.git_signing.open {
        Some(ActiveOverlay::GitSigning)
    } else if state.selective_stash.open {
        Some(ActiveOverlay::SelectiveStash)
    } else if state.git_resolve.open {
        Some(ActiveOverlay::GitResolve)
    } else if state.git_recovery.open {
        Some(ActiveOverlay::GitRecovery)
    } else if state.debug_workflows.open {
        Some(ActiveOverlay::DebugWorkflows)
    } else if state.coverage.open {
        Some(ActiveOverlay::Coverage)
    } else if state.debug_console.open {
        Some(ActiveOverlay::DebugConsole)
    } else if state.code_structure.focus {
        Some(ActiveOverlay::CodeStructure)
    } else if state.test_explorer.open {
        Some(ActiveOverlay::TestExplorer)
    } else if state.repository_assets.open {
        Some(ActiveOverlay::RepositoryAssets)
    } else if state.debug_advanced.open {
        Some(ActiveOverlay::DebugAdvanced)
    } else if state.code_hierarchy.open {
        Some(ActiveOverlay::CodeHierarchy)
    } else if state.pr_review.open {
        Some(ActiveOverlay::PrReview)
    } else if state.repository_manager.open {
        Some(ActiveOverlay::RepoManager)
    } else if state.git_tools.open {
        Some(ActiveOverlay::GitTools)
    } else if state.git_history.open {
        Some(ActiveOverlay::GitHistory)
    } else if state.run_menu.open {
        Some(ActiveOverlay::RunMenu)
    } else if state.code_assist.open {
        Some(ActiveOverlay::CodeAssist)
    } else if state.code_debug.panel.is_some() {
        Some(ActiveOverlay::CodeDebug)
    } else if state.problems.open {
        Some(ActiveOverlay::Problems)
    } else if state.code_search.open {
        Some(ActiveOverlay::CodeSearch)
    } else if state.transcript_search.open || state.project_search.open {
        Some(ActiveOverlay::TranscriptSearch)
    } else if state.theme_preview.is_some() {
        Some(ActiveOverlay::ThemePreview)
    } else if state.command_mode {
        Some(ActiveOverlay::CommandPalette)
    } else if state.surface == super::state::DevSurface::Code
        && state.code_edit_mode
        && !state.composer_mode
    {
        Some(ActiveOverlay::FullscreenEditor)
    } else if state.browser_recovery.is_some() {
        Some(ActiveOverlay::BrowserRecovery)
    } else if state.composer_mode {
        if state.gc_command_menu_open {
            Some(ActiveOverlay::GcCommandMenu)
        } else {
            Some(ActiveOverlay::Composer)
        }
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glass_browser::cli::args::TuiLayout;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

    fn state() -> (DevTuiState, std::path::PathBuf) {
        let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "glass-overlay-priority-{}-{sequence}",
            std::process::id(),
        ));
        std::fs::create_dir_all(&root).expect("create test workspace");
        (
            DevTuiState::open(&root, TuiLayout::Desktop).expect("open TUI state"),
            root,
        )
    }

    #[test]
    fn composer_owns_input_over_the_editor_while_editor_exit_prompt_stays_topmost() {
        let (mut state, root) = state();
        state.code_edit_mode = true;
        state.composer_mode = true;
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::Composer));

        state.editor_exit_prompt = Some(super::super::state::EditorExitPrompt::Unsaved);
        assert_eq!(
            active_overlay(&state),
            Some(ActiveOverlay::EditorExitPrompt)
        );
        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn fullscreen_editor_yields_to_other_surfaces_and_returns_with_its_mode() {
        use super::super::state::DevSurface;
        let (mut state, root) = state();
        state.surface = DevSurface::Code;
        state.code_edit_mode = true;
        state.composer_mode = false;
        assert_eq!(
            active_overlay(&state),
            Some(ActiveOverlay::FullscreenEditor)
        );
        for surface in [
            DevSurface::Git,
            DevSurface::Debug,
            DevSurface::Terminal,
            DevSurface::App,
        ] {
            state.show_surface(surface);
            assert_ne!(
                active_overlay(&state),
                Some(ActiveOverlay::FullscreenEditor)
            );
            assert!(
                state.code_edit_mode,
                "retain the editor for the return trip"
            );
            state.show_surface(DevSurface::Code);
            assert_eq!(
                active_overlay(&state),
                Some(ActiveOverlay::FullscreenEditor)
            );
        }
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn browser_recovery_waits_behind_every_active_overlay() {
        let (mut state, root) = state();
        state.browser_recovery = Some(super::super::state::BrowserRecoveryOffer::from_error(
            "browser endpoint crashed",
            9222,
        ));
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::BrowserRecovery));

        state.open_palette();
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::CommandPalette));
        state.close_palette();
        state.composer_mode = true;
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::BrowserRecovery));
        state.composer_mode = false;
        state.surface = super::super::state::DevSurface::Code;
        state.code_edit_mode = true;
        assert_eq!(
            active_overlay(&state),
            Some(ActiveOverlay::FullscreenEditor)
        );
        state.code_edit_mode = false;
        state.editor_exit_prompt = Some(super::super::state::EditorExitPrompt::Unsaved);
        assert_eq!(
            active_overlay(&state),
            Some(ActiveOverlay::EditorExitPrompt)
        );
        state.editor_exit_prompt = None;
        let (call, context) = state
            .tool_request("glass.git.stage", serde_json::json!({}), true)
            .expect("build pending mutation request");
        state.pending_confirmation = Some(super::super::state::PendingConfirmation {
            call,
            context,
            summary: "Stage file".into(),
            scroll: 0,
        });
        assert_eq!(
            active_overlay(&state),
            Some(ActiveOverlay::MutationConfirmation)
        );
        state.pending_confirmation = None;
        state.session_picker_open = true;
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::SessionPicker));
        state.session_picker_open = false;
        state.file_picker_open = true;
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::FilePicker));
        state.file_picker_open = false;
        state.browser_target_picker = true;
        assert_eq!(
            active_overlay(&state),
            Some(ActiveOverlay::BrowserTargetPicker)
        );
        state.browser_target_picker = false;
        state.menu_open = true;
        assert_eq!(
            active_overlay(&state),
            Some(ActiveOverlay::CommandCenterMenu)
        );
        state.menu_open = false;
        state.browser_dialog = Some(super::super::state::BrowserDialogPrompt {
            pending: glass_browser::browser::NativePendingDialog {
                id: "dialog-1".into(),
                context_id: "context-1".into(),
                frame_id: "frame-1".into(),
                dialog: glass_browser::browser::session::PendingDialog {
                    dialog_type: "confirm".into(),
                    message: "Continue?".into(),
                    default_value: None,
                    url: "https://example.test".into(),
                },
            },
            prompt_input: String::new(),
            prompt_cursor: 0,
            error: None,
        });
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::BrowserDialog));
        state.browser_dialog = None;
        state.help_open = true;
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::Help));
        state.help_open = false;
        state.quit_confirmation = true;
        assert_eq!(
            active_overlay(&state),
            Some(ActiveOverlay::QuitConfirmation)
        );
        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[test]
    fn native_core_ui_panel_owns_input_and_rendering_until_closed() {
        let (mut state, root) = state();
        let owner = crate::AgentId::parse("agent-0001").unwrap();
        state.composer_mode = true;
        state.open_native_gc_ui_pending(owner, "help");
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::NativeGcUiPanel));
        state.close_native_gc_ui_panel();
        assert_eq!(active_overlay(&state), Some(ActiveOverlay::Composer));
        drop(state);
        std::fs::remove_dir_all(root).expect("remove test workspace");
    }
}
