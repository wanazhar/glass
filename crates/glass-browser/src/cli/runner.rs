//! CLI command dispatch and session orchestration.
//!
//! Routes parsed CLI arguments to the appropriate runner: one-shot browser
//! commands, interactive TUI, or the MCP stdio server.

use super::args::{
    BackendCommand, CertifyCommand, CheckpointCommand, Cli, Commands, DaemonCommand, IrCommand,
    KnowledgeCommand, KnowledgeInvalidationState, McpClient, MemoryCommand, ProfileCommand,
    ReplayCommand, ResultCommand, SessionCommand, SnapshotCommand, SurfaceCommand, TaskCommand,
    TuiGraphics, TuiLayout, TuiLiveBackend, TuiLiveFit, TuiLiveMode, TuiLiveQuality, TuiTransport,
    WorkflowAuthoringCommand, WorkspaceCommand,
};
#[cfg(feature = "native-engine")]
use crate::browser::native_engine::{
    NATIVE_BEFOREUNLOAD_MESSAGE, NATIVE_DIALOG_TEXT_LIMIT_BYTES, NativeDialogResolution,
    NativeEngineConfig, NativeFile, NativePendingDialog,
};
use crate::browser::policy::{BrowserPolicy, PolicyCapability, PolicyPreset};
use crate::browser::profile::ProfileManager;
use crate::browser::runtime::{BrowserRuntime, BrowserRuntimeSession};
use crate::browser::session::BatchMode;
use crate::browser::session::{
    ActionKind, BatchStep, BrowserResult, CdpBrowserSession, CheckpointV1, Cookie, InteractionMode,
    KnowledgeConfidence, KnowledgeStore, Locator, MAX_WORKFLOW_SOURCE_BYTES, PdfOptions,
    ReconciliationOptions, SemanticIntentExecutionRequest, SemanticIntentRequest,
    SemanticObservationLevel, SessionOptions, SessionSnapshotStore, StructuredExtractionRequest,
    VerificationPredicate, VisualCaptureOptions, WaitCondition, WorkflowAuthoringFormat,
    WorkflowCheckpoint, WorkflowDefinition, WorkflowDiagnosticSeverity, WorkflowRecordingSession,
    compile_workflow, default_knowledge_store_path, diff_workflows, format_workflow_yaml,
    preview_workflow, record_semantic_events,
};
use crate::browser::{BackendFactory, CdpSessionBackend};
use crate::browser_backend::{
    ActionRequest, BackendProfile, BrowserBackendDispatcher, BrowserCapability, ClickModifiers,
    ContextRequest, EffectsRequest, EvidenceLevel, EvidenceRequest, NavigationRequest,
    SemanticAction,
};
use crate::capabilities::GlassCapabilityManifest;
use crate::extraction::ExtractionRequest;
use crate::protocol::{
    GLASS_PROTOCOL_VERSION, GlassRequest, TASK_COMPILE_OPERATION, TASK_EXECUTE_OPERATION,
    TASK_VALIDATE_OPERATION, WEB_IR_CONTINUITY_OPERATION, WEB_IR_INSPECT_OPERATION,
    WEB_IR_VALIDATE_OPERATION,
};
use crate::reliability::{
    MAX_RELIABILITY_SOURCE_BYTES, ReliabilityFixtureManifest, ReliabilityReplayBundle,
    ReliabilityScenario, ReliabilityScenarioObservation, build_reliability_scorecard,
};
use crate::reliability_runner::{ReliabilityRunOptions, run_reliability_scenario};
use crate::results::{
    ExperienceProvenance, ExperienceResult, ProvenanceSource, ResponseMode, ResultStore,
    project_and_store,
};
use crate::surfaces::SurfaceSet;
use crate::task_protocol::MAX_TASK_SOURCE_BYTES;
use crate::web_ir::MAX_WEB_IR_BYTES;
use crate::workspace::{ResourceReference, WorkspaceId, WorkspaceStore};
use base64::Engine;
#[cfg(feature = "native-engine")]
use clap::Parser;
use clap::ValueEnum;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
#[cfg(feature = "native-engine")]
use std::future::Future;
use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static CLI_JSON_OUTPUT: AtomicBool = AtomicBool::new(false);

/// Configure human versus machine output for this process after Glass has
/// extracted the position-independent `--json` switch from its Clap argv.
pub fn configure_json_output(enabled: bool) {
    CLI_JSON_OUTPUT.store(enabled, Ordering::Relaxed);
}

pub fn json_output_requested() -> bool {
    CLI_JSON_OUTPUT.load(Ordering::Relaxed)
}

/// Extract the global machine-output switch before Clap parsing. This keeps
/// `--json` available after any Glass command without colliding with the
/// command-local JSON flags retained for direct parser consumers.
pub fn take_json_flag(arguments: Vec<std::ffi::OsString>) -> (Vec<std::ffi::OsString>, bool) {
    let separator = arguments
        .iter()
        .position(|argument| argument == "--")
        .unwrap_or(arguments.len());
    let mut output = Vec::with_capacity(arguments.len());
    let mut json = false;
    for (index, argument) in arguments.into_iter().enumerate() {
        if index < separator && argument == "--json" {
            json = true;
        } else {
            output.push(argument);
        }
    }
    (output, json)
}

/// Record fixed-name, privacy-safe native CLI phase timings alongside the
/// content-process load trace. Never include the requested URL or page data.
fn trace_native_cli_phase(stage: &'static str, elapsed: Duration) {
    let Some(path) = std::env::var_os("GLASS_RUNTIME_DIAGNOSTIC_TRACE") else {
        return;
    };
    let path = std::path::PathBuf::from(path).with_extension("native_load.jsonl");
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = file.metadata() {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o600);
            let _ = file.set_permissions(permissions);
        }
    }
    let record = serde_json::json!({
        "component": "native_cli",
        "process_id": std::process::id(),
        "stage": stage,
        "elapsed_us": elapsed.as_micros(),
    });
    if let Ok(mut bytes) = serde_json::to_vec(&record) {
        bytes.push(b'\n');
        let _ = std::io::Write::write_all(&mut file, &bytes);
    }
}

#[cfg(feature = "native-engine")]
fn append_native_batch_progress(event: Value) {
    let Some(path) = std::env::var_os("GLASS_BROWSER_BATCH_PROGRESS_PATH") else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let Ok(mut encoded) = serde_json::to_vec(&event) else {
        return;
    };
    encoded.push(b'\n');
    let _ = file.write_all(&encoded);
    let _ = file.flush();
}
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub(crate) fn parse_viewport(value: &str) -> BrowserResult<(i64, i64)> {
    let (width, height) = value
        .split_once('x')
        .ok_or("viewport must use WIDTHxHEIGHT, for example 1280x800")?;
    let width = width
        .parse::<i64>()
        .map_err(|_| "viewport width must be an integer")?;
    let height = height
        .parse::<i64>()
        .map_err(|_| "viewport height must be an integer")?;
    if !(320..=10000).contains(&width) || !(240..=10000).contains(&height) {
        return Err("viewport dimensions must be width 320..10000 and height 240..10000".into());
    }
    Ok((width, height))
}

#[cfg(feature = "native-engine")]
pub(crate) fn native_config_from_cli(cli: &Cli) -> BrowserResult<NativeEngineConfig> {
    let mut config = NativeEngineConfig::default();
    if let Some(viewport) = cli.viewport.as_deref() {
        let (width, height) = parse_viewport(viewport)?;
        config = config.with_viewport(crate::browser::Viewport {
            width: u32::try_from(width)?,
            height: u32::try_from(height)?,
            device_scale_factor_milli: 1000,
        });
    }
    if !cli.incognito {
        config = config.with_storage_path(native_profile_storage_path(&cli.profile)?);
    }
    Ok(config)
}

#[cfg(feature = "native-engine")]
pub(crate) fn native_profile_storage_path(profile: &str) -> BrowserResult<std::path::PathBuf> {
    ProfileManager::validate_name(profile)?;
    let root = std::env::var_os("GLASS_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    Ok(root
        .join("glass")
        .join("native-profiles")
        .join(profile)
        .join("storage.json"))
}
fn should_run_tui(stdin_is_terminal: bool, stdout_is_terminal: bool) -> bool {
    stdin_is_terminal && stdout_is_terminal
}

fn start_here_message() -> &'static str {
    "Glass is ready for a first step; no browser was started.\n\nSTART HERE\n  glass \"navigate to https://example.com\"\n  glass doctor\n  glass --help\n\nFor the interactive terminal UI, run `glass tui` from a terminal."
}

fn print_start_here() {
    if std::io::stdout().is_terminal() {
        print_human_cli_report(
            "Browser",
            "ready",
            &[
                (
                    "Next",
                    "glass \"navigate to https://example.com\"".to_string(),
                ),
                ("Health", "glass doctor".to_string()),
                ("Help", "glass --help".to_string()),
                ("Interactive", "glass tui".to_string()),
            ],
        );
    } else {
        println!("{}", start_here_message());
    }
}

/// Top-level command-line entry point: parses CLI arguments and dispatches
/// to the appropriate runner (one-shot, TUI, or MCP server).
pub async fn dispatch(cli: Cli) -> BrowserResult<()> {
    dispatch_product(cli, false).await
}

/// Dispatch the browser-only product. Development commands and the
/// development workspace are intentionally unavailable from `glass-browser`.
pub async fn dispatch_browser(cli: Cli) -> BrowserResult<()> {
    dispatch_product(cli, false).await
}

async fn dispatch_product(mut cli: Cli, _development_enabled: bool) -> BrowserResult<()> {
    if let Some(Commands::Doctor { json, .. }) = &mut cli.command {
        *json |= json_output_requested();
    }
    if let Some(Commands::Logs { json, .. }) = &mut cli.command {
        *json |= json_output_requested();
    }
    let mut policy = policy_from_cli(&cli)?;
    if cli.experimental_extensions {
        eprintln!(concat!(
            "warning: experimental extensions are enabled; extension code is untrusted, ",
            "sandbox support is required, and behavior may break"
        ));
    }
    if cli.mcp {
        if cli.browser_runtime != BrowserRuntime::Chromium || cli.browser_endpoint.is_some() {
            return dispatch_alternative_runtime(&cli, &mut policy).await;
        }
        return crate::mcp::server::run_mcp_server(&cli).await;
    }

    match &cli.command {
        Some(Commands::Update {
            dry_run,
            version,
            force,
            registry,
        }) => {
            crate::update::run(crate::update::UpdateOptions {
                dry_run: *dry_run,
                version: version.clone(),
                force: *force,
                registry: registry.clone(),
            })?;
            return Ok(());
        }
        Some(Commands::InstallChromium { update }) => {
            let path = crate::browser::chrome::download_chromium(*update).await?;
            if CLI_JSON_OUTPUT.load(Ordering::Relaxed) {
                print_json(&serde_json::json!({
                    "status": "installed",
                    "chromium": path.display().to_string(),
                }))?;
            } else if std::io::stdout().is_terminal() {
                print_human_cli_report(
                    "Browser runtime",
                    "installed",
                    &[("Chromium", path.display().to_string())],
                );
            } else {
                println!("Chrome for Testing installed at {}", path.display());
            }
            return Ok(());
        }
        Some(Commands::Capabilities) => {
            print_json(
                &GlassCapabilityManifest::for_policy_with_experimental_extensions(
                    &policy,
                    cli.experimental_extensions,
                ),
            )?;
            return Ok(());
        }
        Some(Commands::Daemon { action }) => {
            dispatch_daemon(&cli, action).await?;
            return Ok(());
        }
        Some(Commands::Doctor {
            json,
            browser_discovery_only,
        }) => {
            if *browser_discovery_only {
                let path = crate::browser::chrome::resolve_chrome_path(cli.chrome_path.clone());
                print_json(
                    &serde_json::json!({"browser":{"chromeAvailable":path.is_some(),"chromePath":path,"defaultRuntime":cli.browser_runtime.browser_family()}}),
                )?;
                return Ok(());
            }
            dispatch_doctor(&cli, &policy, *json).await?;
            return Ok(());
        }
        Some(Commands::Logs {
            root,
            limit,
            json,
            catalog,
        }) => {
            crate::diagnostics::print_local(root, *limit, *json, *catalog)
                .map_err(|error| error.to_string())?;
            return Ok(());
        }
        Some(Commands::McpConfig { client, print }) => {
            dispatch_mcp_config(*client, *print)?;
            return Ok(());
        }
        Some(Commands::Certify { action }) if !matches!(action, CertifyCommand::Run { .. }) => {
            dispatch_certify(action)?;
            return Ok(());
        }
        Some(Commands::Profiles { action }) => {
            policy.require(PolicyCapability::PersistentProfile)?;
            dispatch_profiles(&cli, action.as_ref())?;
            return Ok(());
        }
        Some(Commands::DeleteProfile { name }) => {
            policy.require(PolicyCapability::PersistentProfile)?;
            profile_manager_for_cli(&cli).delete_profile(name)?;
            if CLI_JSON_OUTPUT.load(Ordering::Relaxed) {
                print_json(&serde_json::json!({"deleted": true, "profile": name}))?;
            } else if std::io::stdout().is_terminal() {
                print_human_cli_report("Browser profiles", "deleted", &[("Profile", name.clone())]);
            } else {
                println!("deleted profile {name}");
            }
            return Ok(());
        }
        Some(Commands::Knowledge { action }) => {
            policy.require(PolicyCapability::PersistentProfile)?;
            dispatch_knowledge(action, cli.knowledge_store.as_deref(), &cli.profile)?;
            return Ok(());
        }
        Some(Commands::Workspace { action }) => {
            dispatch_workspace(action)?;
            return Ok(());
        }
        Some(Commands::Project { action, .. }) => {
            let _ = action;
            return Err("project commands belong to the `glass` development product".into());
        }
        Some(Commands::Agent { action, .. }) => {
            let _ = action;
            return Err("agent harness commands belong to the `glass` development product".into());
        }
        Some(Commands::Harness { action, .. }) => {
            let _ = action;
            return Err("harness commands belong to the `glass` development product".into());
        }
        Some(Commands::Memory { action }) => {
            policy.require(PolicyCapability::PersistentProfile)?;
            dispatch_memory(action, cli.knowledge_store.as_deref(), &cli.profile)?;
            return Ok(());
        }
        Some(Commands::Surfaces { action }) => {
            dispatch_surfaces(action)?;
            return Ok(());
        }
        Some(Commands::Backend { action }) => {
            dispatch_backend(action).await?;
            return Ok(());
        }
        Some(Commands::Replay { action }) => {
            dispatch_replay(action)?;
            return Ok(());
        }
        Some(Commands::Snapshot { action }) if !matches!(action, SnapshotCommand::Create) => {
            dispatch_snapshot(action, &cli.profile)?;
            return Ok(());
        }
        Some(Commands::Result { action }) => {
            dispatch_result(action)?;
            return Ok(());
        }
        Some(Commands::Workflow {
            action: Some(action),
            ..
        }) => {
            dispatch_workflow_authoring(action)?;
            return Ok(());
        }
        Some(Commands::Task {
            action: TaskCommand::Validate { .. } | TaskCommand::Compile { .. },
        }) => {
            if let Some(Commands::Task { action }) = &cli.command {
                dispatch_task(action)?;
            }
            return Ok(());
        }
        Some(Commands::Task {
            action: TaskCommand::Execute { .. },
        }) => {}
        Some(Commands::Ir { action }) => {
            dispatch_ir(action)?;
            return Ok(());
        }
        Some(Commands::Browser { action }) if cli.prompt.is_none() => {
            if let Some(name) = cli.session.clone()
                && !cli.browser_runtime.is_native()
            {
                cli.port = persistent_session_port(&name)?;
                cli.attach = true;
            }
            let _ = action;
            return crate::tui::app::run_tui_for_product(&cli, false).await;
        }
        Some(Commands::Session { action }) => {
            dispatch_session(&cli, action, &policy).await?;
            return Ok(());
        }
        Some(Commands::Help { topic }) => {
            print_grouped_help(topic.as_deref());
            return Ok(());
        }
        Some(Commands::Tui) | None if cli.prompt.is_none() => {
            if should_run_tui(
                std::io::stdin().is_terminal(),
                std::io::stdout().is_terminal(),
            ) {
                return crate::tui::app::run_tui_for_product(&cli, false).await;
            }
            print_start_here();
            return Ok(());
        }
        _ => {}
    }

    if cli.browser_runtime != BrowserRuntime::Chromium || cli.browser_endpoint.is_some() {
        return dispatch_alternative_runtime(&cli, &mut policy).await;
    }

    if let Some(Commands::RecoverRun { execution_id }) = &cli.command {
        let result = crate::browser::session::recover_run(execution_id)?;
        print_json_mode(&result, cli.response_mode)?;
        return Ok(());
    }

    if let Some(Commands::SmokeSites {
        input,
        stop_on_error,
    }) = &cli.command
    {
        let viewport = cli.viewport.as_deref().map(parse_viewport).transpose()?;
        return super::site_smoke::run(&cli, policy, input, viewport, *stop_on_error).await;
    }

    let viewport = cli.viewport.as_deref().map(parse_viewport).transpose()?;
    let session_port = cli
        .session
        .as_deref()
        .map(persistent_session_port)
        .transpose()?;
    let options = SessionOptions {
        port: session_port.unwrap_or(cli.port),
        chrome_path: cli.chrome_path.clone(),
        profile: cli.profile.clone(),
        incognito: cli.incognito,
        attach: cli.attach || cli.session.is_some(),
        target_id: cli.target_id.clone(),
        frame_id: cli.frame_id.clone(),
        headed: cli.headed,
        interaction_mode: cli.interaction,
        audit: cli.audit,
        policy: None,
    };
    let session =
        CdpBrowserSession::start_with_policy_and_viewport(&options, policy, viewport).await?;
    let result = if let Some(prompt) = &cli.prompt {
        run_prompt(&session, prompt, cli.response_mode).await
    } else if let Some(command) = &cli.command {
        run_command(&session, command, cli.response_mode).await
    } else {
        Ok(())
    };
    if let Err(error) = &result
        && cli.trace_on_error
    {
        let trace = session
            .failure_trace_for(
                cli_trace_action(cli.command.as_ref(), cli.prompt.as_deref()),
                error.to_string(),
            )
            .await;
        eprintln!("{}", serde_json::to_string(&trace)?);
    }
    let close_result = session.close().await;
    result?;
    close_result
}

async fn dispatch_alternative_runtime(cli: &Cli, policy: &mut BrowserPolicy) -> BrowserResult<()> {
    if cli.browser_runtime == BrowserRuntime::Chromium {
        return Err(
            "--browser-endpoint is only valid with --browser-runtime firefox or safari".into(),
        );
    }
    let native = cli.browser_runtime.is_native();
    #[cfg(feature = "native-engine")]
    if native && cli.session.is_some() && !cli.mcp {
        return dispatch_native_persistent_command(cli).await;
    }
    validate_alternative_runtime_flags(cli, cli.browser_runtime)?;
    if cli.mcp {
        if native {
            return crate::mcp::server::run_mcp_server(cli).await;
        }
        return Err(
            "Firefox and Safari currently support the portable one-shot semantic session; MCP remains on the full Chromium session".into(),
        );
    }
    if !native
        && matches!(
            policy.preset(),
            PolicyPreset::Hardened | PolicyPreset::UntrustedMcp
        )
    {
        return Err(
            "hardened and untrusted-mcp network interception currently requires the full Chromium session"
                .into(),
        );
    }
    if !native && policy.is_polite() {
        return Err(
            "the polite robots and crawl-delay gate currently requires the full Chromium session"
                .into(),
        );
    }
    #[cfg(feature = "native-engine")]
    if native
        && cli.prompt.is_none()
        && matches!(
            cli.command.as_ref(),
            None | Some(Commands::Tui) | Some(Commands::Browser { .. })
        )
    {
        if should_run_tui(
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
        ) {
            return crate::tui::app::run_tui_for_product(cli, false).await;
        }
        print_start_here();
        return Ok(());
    }
    let command = cli.command.as_ref().ok_or_else(|| {
        format!(
            "an explicit browser command is required for {} runtime mode",
            cli.browser_runtime.browser_family()
        )
    })?;
    if cli.prompt.is_some() {
        return Err("natural-language prompts are not available on the portable runtime; use an explicit browser command".into());
    }
    validate_alternative_runtime_command(command, cli.browser_runtime)?;

    if let Commands::Navigate { url, .. } | Commands::NewTarget { url } = command {
        if native {
            #[cfg(feature = "native-engine")]
            validate_native_navigation_url(url)?;
        } else {
            policy
                .require_url(&crate::browser::session::normalize_url(url))
                .await?;
        }
    }

    if !native {
        // An externally managed BiDi/WebDriver endpoint is an attach operation.
        // Prepare the same host pinning state used by the CDP session before
        // the endpoint is contacted, so hardened policy cannot become a no-op.
        policy.require(PolicyCapability::Attach)?;
        policy.prepare_hardened_session(true).await?;
    }

    let native_connect_started = Instant::now();
    #[cfg(feature = "native-engine")]
    let interactive_native_dialogs = native && std::io::stdin().is_terminal();
    #[cfg(feature = "native-engine")]
    let session = if interactive_native_dialogs {
        BrowserRuntimeSession::connect_native_with_modal_dialogs(native_config_from_cli(cli)?)
            .await?
    } else if native {
        BrowserRuntimeSession::connect_native(native_config_from_cli(cli)?).await?
    } else {
        let endpoint = cli.browser_endpoint.as_deref().ok_or_else(|| {
            format!(
                "--browser-endpoint is required for --browser-runtime {}",
                cli.browser_runtime.browser_family()
            )
        })?;
        BrowserRuntimeSession::connect(cli.browser_runtime, endpoint).await?
    };
    #[cfg(not(feature = "native-engine"))]
    let session = {
        let endpoint = cli.browser_endpoint.as_deref().ok_or_else(|| {
            format!(
                "--browser-endpoint is required for --browser-runtime {}",
                cli.browser_runtime.browser_family()
            )
        })?;
        BrowserRuntimeSession::connect(cli.browser_runtime, endpoint).await?
    };
    if native {
        trace_native_cli_phase("runtime_connect", native_connect_started.elapsed());
    }
    let context_result = if !matches!(command, Commands::Navigate { .. }) && !native {
        validate_alternative_runtime_context(&session, policy).await
    } else {
        Ok(())
    };
    let command_started = Instant::now();
    let result = match context_result {
        Ok(()) => {
            let operation = run_alternative_runtime_command(
                &session,
                command,
                policy,
                &cli.profile,
                cli.response_mode,
            );
            #[cfg(feature = "native-engine")]
            let output = if interactive_native_dialogs {
                run_native_cli_dialog_host(&session, operation).await
            } else {
                operation.await
            };
            #[cfg(not(feature = "native-engine"))]
            let output = operation.await;
            output.and_then(print_alternative_runtime_output)
        }
        Err(error) => Err(error),
    };
    if native {
        trace_native_cli_phase("command_execution", command_started.elapsed());
    }
    let close_started = Instant::now();
    let close_result = session.close().await;
    if native {
        trace_native_cli_phase("runtime_close", close_started.elapsed());
    }
    result?;
    close_result
}

#[cfg(feature = "native-engine")]
async fn run_native_cli_dialog_host<T, F>(
    session: &BrowserRuntimeSession,
    operation: F,
) -> BrowserResult<T>
where
    F: Future<Output = BrowserResult<T>>,
{
    let controller = session.native_dialog_controller()?;
    let mut input = BufReader::new(tokio::io::stdin());
    tokio::pin!(operation);

    loop {
        if let Some(pending) = controller.pending_dialog()? {
            let resolution = prompt_native_cli_dialog(&pending, &mut input).await?;
            controller.resolve_dialog(&pending.id, resolution)?;
            continue;
        }

        tokio::select! {
            result = &mut operation => return result,
            () = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
}

#[cfg(feature = "native-engine")]
async fn prompt_native_cli_dialog(
    pending: &NativePendingDialog,
    input: &mut BufReader<tokio::io::Stdin>,
) -> BrowserResult<NativeDialogResolution> {
    loop {
        let message = escape_cli_dialog_text(&pending.dialog.message);
        match pending.dialog.dialog_type.as_str() {
            "alert" => {
                eprintln!("\nJavaScript alert: {message}");
                eprint!("Press Enter to continue: ");
            }
            "confirm" => {
                eprintln!("\nJavaScript confirm: {message}");
                eprint!("Accept? [y/N] ");
            }
            "prompt" => {
                eprintln!("\nJavaScript prompt: {message}");
                if let Some(default_value) = pending.dialog.default_value.as_deref() {
                    eprint!(
                        "Value [{}] (or :cancel): ",
                        escape_cli_dialog_text(default_value)
                    );
                } else {
                    eprint!("Value (or :cancel): ");
                }
            }
            "beforeunload" => {
                eprintln!("\nPage navigation confirmation");
                eprintln!("{NATIVE_BEFOREUNLOAD_MESSAGE}");
                eprint!("Leave this page? [y/N] ");
            }
            other => {
                return Err(format!(
                    "the native CLI cannot present the `{other}` JavaScript dialog yet"
                )
                .into());
            }
        }

        let max_bytes = if pending.dialog.dialog_type == "prompt" {
            NATIVE_DIALOG_TEXT_LIMIT_BYTES
        } else {
            4096
        };
        let line = match read_native_cli_dialog_line(input, max_bytes).await? {
            NativeCliDialogLine::EndOfInput => None,
            NativeCliDialogLine::Text(value) => Some(value),
            NativeCliDialogLine::TooLong => {
                eprintln!(
                    "Input exceeds the {}-byte dialog limit; try again.",
                    max_bytes
                );
                continue;
            }
        };
        if pending.dialog.dialog_type == "alert" {
            return Ok(NativeDialogResolution {
                accepted: true,
                prompt_value: None,
            });
        }
        if let Some(resolution) =
            parse_native_cli_dialog_response(&pending.dialog.dialog_type, line.as_deref())?
        {
            return Ok(resolution);
        }
        let choice = if pending.dialog.dialog_type == "beforeunload" {
            "leave or stay"
        } else {
            "resolve the confirm dialog"
        };
        eprintln!("Enter `y` or `n` to {choice}.");
    }
}

#[cfg(feature = "native-engine")]
enum NativeCliDialogLine {
    EndOfInput,
    Text(String),
    TooLong,
}

#[cfg(feature = "native-engine")]
async fn read_native_cli_dialog_line(
    input: &mut (impl tokio::io::AsyncBufRead + Unpin),
    max_bytes: usize,
) -> BrowserResult<NativeCliDialogLine> {
    let storage_limit = max_bytes.saturating_add(2);
    let mut bytes = Vec::with_capacity(storage_limit.min(1024));
    let mut overflow = false;

    loop {
        let (consumed, finished, is_eof) = {
            let available = input.fill_buf().await?;
            if available.is_empty() {
                (0, true, true)
            } else {
                let newline = available.iter().position(|byte| *byte == b'\n');
                let consumed = newline.map_or(available.len(), |index| index + 1);
                let content_len = newline.unwrap_or(consumed);
                let remaining = storage_limit.saturating_sub(bytes.len());
                let retained = content_len.min(remaining);
                bytes.extend_from_slice(&available[..retained]);
                overflow |= retained < content_len;
                (consumed, newline.is_some(), false)
            }
        };
        input.consume(consumed);
        if finished {
            if is_eof && bytes.is_empty() && !overflow {
                return Ok(NativeCliDialogLine::EndOfInput);
            }
            break;
        }
    }

    if overflow {
        return Ok(NativeCliDialogLine::TooLong);
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    if bytes.len() > max_bytes {
        return Ok(NativeCliDialogLine::TooLong);
    }
    String::from_utf8(bytes)
        .map(NativeCliDialogLine::Text)
        .map_err(|error| format!("dialog input is not valid UTF-8: {error}").into())
}

#[cfg(feature = "native-engine")]
fn parse_native_cli_dialog_response(
    dialog_type: &str,
    input: Option<&str>,
) -> BrowserResult<Option<NativeDialogResolution>> {
    let resolution = match dialog_type {
        "confirm" | "beforeunload" => match input
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "y" | "yes" => NativeDialogResolution {
                accepted: true,
                prompt_value: None,
            },
            "" | "n" | "no" => NativeDialogResolution {
                accepted: false,
                prompt_value: None,
            },
            _ => return Ok(None),
        },
        "prompt" => match input {
            None | Some(":cancel") => NativeDialogResolution {
                accepted: false,
                prompt_value: None,
            },
            Some(value) if value.len() > NATIVE_DIALOG_TEXT_LIMIT_BYTES => {
                return Err(format!(
                    "prompt response exceeds the {NATIVE_DIALOG_TEXT_LIMIT_BYTES}-byte limit"
                )
                .into());
            }
            Some(value) => NativeDialogResolution {
                accepted: true,
                prompt_value: (!value.is_empty()).then(|| value.to_owned()),
            },
        },
        other => return Err(format!("unsupported native CLI dialog type `{other}`").into()),
    };
    Ok(Some(resolution))
}

#[cfg(feature = "native-engine")]
fn escape_cli_dialog_text(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                character.escape_default().to_string()
            } else {
                character.to_string()
            }
        })
        .collect()
}

fn validate_alternative_runtime_flags(cli: &Cli, runtime: BrowserRuntime) -> BrowserResult<()> {
    let unsupported = if runtime.is_native() && cli.browser_endpoint.is_some() {
        Some("--browser-endpoint is not available with --browser-runtime native")
    } else if !runtime.is_native() && cli.profile != "default" {
        Some("--profile is only available on the full Chromium session")
    } else if !runtime.is_native() && cli.incognito {
        Some("--incognito is only available on the full Chromium session")
    } else if cli.attach {
        Some("alternative runtimes are already externally managed; omit --attach")
    } else if cli.session.is_some() && !(runtime.is_native() && cli.mcp) {
        Some("--session is only available on the full Chromium session")
    } else if cli.target_id.is_some() {
        Some("--target-id is only available on the full Chromium session")
    } else if cli.frame_id.is_some() {
        Some("--frame-id is only available on the full Chromium session")
    } else if cli.port != 9222 {
        Some(
            "--port is only available on the full Chromium session; put the port in --browser-endpoint",
        )
    } else if cli.headed {
        Some("--headed is only available when Glass launches Chromium")
    } else if cli.viewport.is_some() && !runtime.is_native() {
        Some("--viewport is only available on the full Chromium session")
    } else if cli.interaction != InteractionMode::Human {
        Some("--interaction is only available on the full Chromium session")
    } else if cli.audit {
        Some("--audit is only available on the full Chromium session")
    } else if cli.trace_on_error {
        Some("--trace-on-error is only available on the full Chromium session")
    } else if cli.chrome_path.is_some() {
        Some("--chrome-path is only available on the full Chromium session")
    } else if cli.experimental_extensions {
        Some("--experimental-extensions is only available on the full Chromium session")
    } else if !runtime.is_native()
        && (cli.tui_layout != TuiLayout::Auto
            || cli.tui_transport != TuiTransport::Auto
            || cli.tui_graphics != TuiGraphics::Auto
            || cli.tui_rtt_ms.is_some()
            || cli.tui_throughput_mbps.is_some()
            || cli.tui_live != TuiLiveMode::Off
            || cli.tui_live_backend != TuiLiveBackend::Auto
            || cli.tui_live_quality != TuiLiveQuality::Balanced
            || cli.tui_live_fit != TuiLiveFit::Contain)
    {
        Some("TUI presentation options are only available on the full Chromium session")
    } else if cli.knowledge_store.is_some() {
        Some("--knowledge-store is only available on the full Chromium session")
    } else {
        None
    };
    if let Some(message) = unsupported {
        return Err(message.into());
    }
    Ok(())
}

fn validate_alternative_runtime_command(
    command: &Commands,
    runtime: BrowserRuntime,
) -> BrowserResult<()> {
    let native = runtime.is_native();
    match command {
        Commands::Type { target, .. } if target.is_none() => Err(if native {
            "native type requires --target with a semantic locator".into()
        } else {
            "Firefox/Safari type requires --target with a CSS selector".into()
        }),
        Commands::Observe {
            deep_dom,
            screenshot,
            form_values,
            semantic_level,
            region,
            ..
        } => {
            if native {
                if semantic_level.is_some() && (*deep_dom || *screenshot || *form_values) {
                    return Err(
                        "semantic observation cannot be combined with deep DOM, screenshot, or form values".into(),
                    );
                }
                if region.is_some() && semantic_level.is_none() {
                    return Err("semantic region expansion requires --level".into());
                }
                Ok(())
            } else if *deep_dom
                || *screenshot
                || *form_values
                || semantic_level.is_some()
                || region.is_some()
            {
                Err("portable Firefox/Safari observation supports compact evidence only; DOM, screenshot, forms, and semantic regions require Chromium".into())
            } else {
                Ok(())
            }
        }
        Commands::Screenshot {
            format,
            quality,
            scale,
            full_page,
            clip,
            target,
            ..
        } if native => {
            crate::browser::session::validate_visual_options(&VisualCaptureOptions {
                format: *format,
                quality: *quality,
                scale: *scale,
                clip: *clip,
                full_page: *full_page,
                target: target.clone(),
            })?;
            Ok(())
        }
        Commands::Evaluate { .. } if native => Ok(()),
        Commands::Preflight { .. } if native => Ok(()),
        Commands::InspectPage | Commands::FindTarget { .. } | Commands::ExtractWebIr { .. }
            if native =>
        {
            Ok(())
        }
        Commands::ReconcileRefs { .. } if native => Ok(()),
        Commands::ClickExpectPopup { .. } if native => Ok(()),
        Commands::DoubleClick { .. } | Commands::Hover { .. } | Commands::Drag { .. } if native => {
            Ok(())
        }
        Commands::Verify { .. } | Commands::Wait { .. } if native => Ok(()),
        Commands::ActAndVerify { .. } if native => Ok(()),
        Commands::Cookies | Commands::ExportCookies { .. } | Commands::ImportCookies { .. }
            if native =>
        {
            Ok(())
        }
        Commands::ArchiveTargets { .. }
        | Commands::NewTarget { .. }
        | Commands::SelectTarget { .. }
        | Commands::CloseTarget { .. }
        | Commands::Frames
        | Commands::SelectFrame { .. }
            if native =>
        {
            Ok(())
        }
        Commands::Dom | Commands::ClickAt { .. } | Commands::Scroll { .. } if native => Ok(()),
        Commands::Clear { .. }
        | Commands::Check { .. }
        | Commands::Uncheck { .. }
        | Commands::Select { .. }
            if native =>
        {
            Ok(())
        }
        Commands::Key { .. } if native => Ok(()),
        Commands::KeyDown { .. } | Commands::KeyUp { .. } | Commands::Shortcut { .. } if native => {
            Ok(())
        }
        Commands::AcceptDialog | Commands::DismissDialog if native => Ok(()),
        Commands::DismissConsent
        | Commands::Pdf { .. }
        | Commands::FillForm { .. }
        | Commands::ClipboardRead
        | Commands::ClipboardWrite { .. }
            if native =>
        {
            Ok(())
        }
        Commands::Download { .. } if native => Ok(()),
        Commands::Upload { .. } if native => Ok(()),
        Commands::Snapshot {
            action: SnapshotCommand::Create,
        } if native => Ok(()),
        Commands::Task {
            action: TaskCommand::Execute { .. },
        } if native => Ok(()),
        Commands::Batch { .. } if native => Ok(()),
        Commands::Script { .. } if native => Ok(()),
        Commands::Script { .. } => {
            Err("scripted browser checks currently require the native or Chromium runtime".into())
        }
        Commands::Workflow { action: None, .. } if native => Ok(()),
        Commands::WorkflowResume { .. } if native => Ok(()),
        Commands::Navigate { .. }
        | Commands::Recover { .. }
        | Commands::Click { .. }
        | Commands::Type { .. }
        | Commands::Clear { .. }
        | Commands::Check { .. }
        | Commands::Uncheck { .. }
        | Commands::Select { .. }
        | Commands::KeyDown { .. }
        | Commands::KeyUp { .. }
        | Commands::Shortcut { .. }
        | Commands::Text
        | Commands::Targets => Ok(()),
        Commands::Evaluate { .. } => Ok(()),
        _ => Err(if native {
            "this native runtime does not implement the requested command in this build".into()
        } else {
            "this Firefox/Safari runtime slice supports navigate, click, type, text, observe, targets, and evaluate; use Chromium for the full session command set".into()
        }),
    }
}

async fn validate_alternative_runtime_context(
    session: &BrowserRuntimeSession,
    policy: &BrowserPolicy,
) -> BrowserResult<()> {
    let contexts = session.contexts().await?;
    let context = contexts
        .iter()
        .find(|context| context.active)
        .ok_or("alternative runtime returned no active context")?;
    policy.require_existing_target_url(&context.url)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub(crate) enum AlternativeRuntimeOutput {
    Json(Value),
    Text(String),
    Combined(Vec<Self>),
}

#[cfg(feature = "native-engine")]
async fn dispatch_native_persistent_command(cli: &Cli) -> BrowserResult<()> {
    let name = cli
        .session
        .as_deref()
        .ok_or("native persistent command is missing its session name")?;
    let raw_args = std::env::args().skip(1).collect::<Vec<_>>();
    let args = strip_native_session_arg(&raw_args, name)?;
    let response = crate::browser::persistent::execute_native(name, args).await?;
    let output = response
        .get("output")
        .cloned()
        .ok_or("native persistent session returned no command output")?;
    let output: AlternativeRuntimeOutput = serde_json::from_value(output)?;
    print_alternative_runtime_output(output)
}

#[cfg(feature = "native-engine")]
fn strip_native_session_arg(args: &[String], expected_name: &str) -> BrowserResult<Vec<String>> {
    let mut stripped = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        if argument == "--session" {
            let name = args.get(index + 1).ok_or("--session requires a name")?;
            if name != expected_name {
                return Err(
                    "native persistent session argument does not match the selected session".into(),
                );
            }
            index += 2;
            continue;
        }
        if let Some(name) = argument.strip_prefix("--session=") {
            if name != expected_name {
                return Err(
                    "native persistent session argument does not match the selected session".into(),
                );
            }
            index += 1;
            continue;
        }
        stripped.push(argument.clone());
        index += 1;
    }
    Ok(stripped)
}

#[cfg(feature = "native-engine")]
pub(crate) async fn run_native_persistent_request(
    session: &BrowserRuntimeSession,
    args: Vec<String>,
    owner_profile: &str,
    policy: &BrowserPolicy,
) -> BrowserResult<AlternativeRuntimeOutput> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push("glass".to_string());
    argv.extend(args);
    let cli = Cli::try_parse_from(argv)
        .map_err(|error| format!("invalid persistent native command: {error}"))?;
    if cli.browser_runtime != BrowserRuntime::Native {
        return Err("persistent native owner requires --browser-runtime native".into());
    }
    if cli.mcp {
        return Err(
            "MCP must use its long-lived native server session, not CLI session IPC".into(),
        );
    }
    if cli.prompt.is_some() {
        return Err("native persistent sessions require an explicit browser command".into());
    }
    if cli.session.is_some() {
        return Err("persistent native session routing removed --session before dispatch".into());
    }
    if cli.profile != owner_profile {
        return Err(format!(
            "persistent native session owns profile `{owner_profile}`; use that profile"
        )
        .into());
    }
    if cli.viewport.is_some() {
        return Err("persistent native sessions keep the owner's viewport; omit --viewport".into());
    }
    if cli.incognito {
        return Err(
            "persistent native sessions keep the owner's storage mode; omit --incognito".into(),
        );
    }
    let command = cli
        .command
        .as_ref()
        .ok_or("an explicit browser command is required for a persistent native session")?;
    validate_alternative_runtime_flags(&cli, BrowserRuntime::Native)?;
    validate_alternative_runtime_command(command, BrowserRuntime::Native)?;
    run_alternative_runtime_command(session, command, policy, owner_profile, cli.response_mode)
        .await
}

fn alternative_json_output<T: Serialize + ?Sized>(
    value: &T,
    response_mode: ResponseMode,
) -> BrowserResult<AlternativeRuntimeOutput> {
    let value = serde_json::to_value(value)?;
    Ok(AlternativeRuntimeOutput::Json(project_and_store(
        value,
        response_mode,
        "cli",
        default_result_store_path(),
    )?))
}

fn print_alternative_runtime_output(output: AlternativeRuntimeOutput) -> BrowserResult<()> {
    match output {
        AlternativeRuntimeOutput::Json(value) => print_json(&value)?,
        AlternativeRuntimeOutput::Text(value) => println!("{value}"),
        AlternativeRuntimeOutput::Combined(outputs) => {
            for output in outputs {
                print_alternative_runtime_output(output)?;
            }
        }
    }
    Ok(())
}

async fn run_alternative_runtime_command(
    session: &BrowserRuntimeSession,
    command: &Commands,
    policy: &BrowserPolicy,
    profile: &str,
    response_mode: ResponseMode,
) -> BrowserResult<AlternativeRuntimeOutput> {
    #[cfg(not(feature = "native-engine"))]
    let _ = profile;
    match command {
        Commands::Snapshot {
            action: SnapshotCommand::Create,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let observation = session.native_observe().await?;
                let snapshot = crate::browser::session::SessionSnapshot::from_observation(
                    profile.to_owned(),
                    observation,
                );
                let store = SessionSnapshotStore::new(
                    crate::browser::session::default_session_snapshot_path(profile),
                );
                store.save(&snapshot)?;
                alternative_json_output(&snapshot, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Task {
            action:
                TaskCommand::Execute {
                    input,
                    expected_revision,
                    confirm,
                },
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let request = read_task_execution_request(input, *expected_revision, *confirm)?;
                let payload = request.decode_task_execute()?;
                if payload.task.task == crate::task_protocol::TaskKind::NavigationFollow
                    && let Some(url) = payload.task.inputs.get("url")
                {
                    policy
                        .require_url(&crate::browser::session::normalize_url(url))
                        .await?;
                }
                let result = session
                    .native_execute_task(
                        &payload.task,
                        payload.expected_revision,
                        payload.confirmed,
                    )
                    .await?;
                alternative_json_output(&result, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Batch {
            input,
            atomic,
            mode,
            expected_revision,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let payload = read_json_input(input.as_ref())?;
                let steps_value = payload.get("steps").cloned().unwrap_or(payload);
                let steps: Vec<BatchStep> = serde_json::from_value(steps_value)
                    .map_err(|error| format!("invalid batch document: {error}"))?;
                crate::browser::native_batch::check_policy(policy, &steps).await?;
                alternative_json_output(
                    &session
                        .native_run_batch_with_progress(
                            &steps,
                            *atomic,
                            *mode,
                            *expected_revision,
                            append_native_batch_progress,
                        )
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Script { input } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let payload = read_json_input(input.as_ref())?;
                let steps_value = payload.get("steps").cloned().unwrap_or(payload);
                let steps: Vec<BatchStep> = serde_json::from_value(steps_value)
                    .map_err(|error| format!("invalid script document: {error}"))?;
                crate::browser::native_batch::check_policy(policy, &steps).await?;
                alternative_json_output(
                    &session
                        .native_run_batch_with_progress(
                            &steps,
                            false,
                            BatchMode::Unguarded,
                            None,
                            append_native_batch_progress,
                        )
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Workflow {
            action: None,
            input,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let payload = read_json_input(input.as_ref())?;
                let workflow_value = payload
                    .get("workflow")
                    .cloned()
                    .unwrap_or_else(|| payload.clone());
                let inputs_value = payload
                    .get("inputs")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                let workflow = WorkflowDefinition::from_value(workflow_value)
                    .map_err(|error| format!("invalid workflow: {error}"))?;
                let inputs: BTreeMap<String, Value> = serde_json::from_value(inputs_value)
                    .map_err(|error| format!("invalid workflow inputs: {error}"))?;
                alternative_json_output(
                    &session
                        .native_run_workflow(policy, &workflow, &inputs)
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::WorkflowResume {
            workflow,
            checkpoint,
            inputs,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let workflow = WorkflowDefinition::from_value(read_json_input(Some(workflow))?)
                    .map_err(|error| format!("invalid workflow: {error}"))?;
                let checkpoint: WorkflowCheckpoint =
                    serde_json::from_value(read_json_input(Some(checkpoint))?)
                        .map_err(|error| format!("invalid workflow checkpoint: {error}"))?;
                let inputs: BTreeMap<String, Value> = match inputs {
                    Some(path) => serde_json::from_value(read_json_input(Some(path))?)
                        .map_err(|error| format!("invalid workflow inputs: {error}"))?,
                    None => BTreeMap::new(),
                };
                alternative_json_output(
                    &session
                        .native_resume_workflow(policy, &workflow, &inputs, &checkpoint)
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Recover { expected_revision } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(
                    &session.native_recover(*expected_revision).await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Navigate {
            url,
            expected_revision,
            timeout_ms,
        } => {
            let url = if session.runtime().is_native() {
                crate::browser::session::normalize_url(url)
            } else {
                url.clone()
            };
            let result = match expected_revision {
                Some(expected_revision) => {
                    session
                        .navigate_with_revision_and_deadline(
                            url,
                            *expected_revision,
                            Duration::from_millis(*timeout_ms),
                        )
                        .await?
                }
                None => {
                    session
                        .navigate_with_deadline(url, Duration::from_millis(*timeout_ms))
                        .await?
                }
            };
            alternative_json_output(&result, response_mode)
        }
        Commands::Click {
            target,
            expected_revision,
            alt,
            control,
            meta,
            shift,
        } => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::ClickWithModifiers {
                    target: target.clone(),
                    modifiers: ClickModifiers {
                        alt: *alt,
                        control: *control,
                        meta: *meta,
                        shift: *shift,
                    },
                },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::DoubleClick {
            target,
            expected_revision,
        } if session.runtime().is_native() => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::DoubleClick {
                    target: target.clone(),
                },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::Hover { target } if session.runtime().is_native() => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::Hover {
                    target: target.clone(),
                },
                None,
            )
            .await?,
            response_mode,
        ),
        Commands::Drag {
            source,
            destination,
            expected_revision,
        } if session.runtime().is_native() => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::Drag {
                    source: source.clone(),
                    destination: destination.clone(),
                },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::ClickExpectPopup {
            target,
            expected_revision,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(
                    &session
                        .native_click_expect_popup(target, *expected_revision)
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Preflight { target, action } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let action = match action {
                    crate::browser::session::PreflightAction::Click => {
                        crate::browser::native_engine::NativePreflightAction::Click
                    }
                    crate::browser::session::PreflightAction::Hover => {
                        crate::browser::native_engine::NativePreflightAction::Hover
                    }
                    crate::browser::session::PreflightAction::Type => {
                        crate::browser::native_engine::NativePreflightAction::Type
                    }
                    crate::browser::session::PreflightAction::Check => {
                        crate::browser::native_engine::NativePreflightAction::Check
                    }
                    crate::browser::session::PreflightAction::Select => {
                        crate::browser::native_engine::NativePreflightAction::Select
                    }
                };
                alternative_json_output(
                    &session.native_preflight_target(target, action).await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::InspectPage if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(&session.native_inspect_page().await?, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::ExtractWebIr { input } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let request = read_extraction_request(input.as_ref())?;
                alternative_json_output(
                    &session.native_extract_web_ir(&request).await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::FindTarget { input } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let request = SemanticIntentRequest::from_json(&serde_json::to_string(
                    &read_json_input(Some(input))?,
                )?)?;
                alternative_json_output(&session.native_find_target(&request).await?, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::ReconcileRefs {
            from_revision,
            hints,
            scope,
            refs,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let options = ReconciliationOptions {
                    hints: hints
                        .iter()
                        .map(|hint| Locator::parse(hint))
                        .collect::<BrowserResult<Vec<_>>>()?,
                    scope_ref: scope.clone(),
                };
                alternative_json_output(
                    &session
                        .native_reconcile_references(*from_revision, refs, &options)
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Verify {
            predicate,
            timeout_ms,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let predicate: VerificationPredicate = serde_json::from_str(predicate)
                    .map_err(|error| format!("invalid verification predicate: {error}"))?;
                if native_predicate_uses_javascript(&predicate) {
                    policy.require(PolicyCapability::Evaluate)?;
                }
                alternative_json_output(
                    &session
                        .native_verify(predicate, Duration::from_millis(*timeout_ms))
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Wait {
            condition,
            timeout_ms,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let condition = WaitCondition::parse(condition)?;
                if matches!(condition, WaitCondition::JavaScript(_)) {
                    policy.require(PolicyCapability::Evaluate)?;
                }
                alternative_json_output(
                    &session
                        .native_wait(condition, Duration::from_millis(*timeout_ms))
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::ActAndVerify {
            input,
            predicate,
            timeout_ms,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let request = SemanticIntentExecutionRequest::from_json(&serde_json::to_string(
                    &read_json_input(Some(input))?,
                )?)?;
                let predicate = predicate
                    .as_deref()
                    .map(serde_json::from_str::<VerificationPredicate>)
                    .transpose()?;
                alternative_json_output(
                    &session
                        .native_act_and_verify(
                            &request,
                            predicate,
                            Duration::from_millis(*timeout_ms),
                        )
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Cookies if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(&session.native_cookies().await?, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::ExportCookies { output } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let output = policy.require_output_path(Path::new(output))?;
                let cookies = session.native_cookies().await?;
                let bytes = serde_json::to_vec_pretty(&cookies)?;
                tokio::fs::write(&output, bytes).await?;
                Ok(AlternativeRuntimeOutput::Text(format!(
                    "cookies exported to {}",
                    output.display()
                )))
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::ImportCookies { input } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                const MAX_COOKIE_FILE_BYTES: u64 = 512 * 1024;
                let input = policy.require_existing_path(input)?;
                let metadata = tokio::fs::metadata(&input).await?;
                if metadata.len() > MAX_COOKIE_FILE_BYTES {
                    return Err(format!(
                        "cookie file exceeds the {MAX_COOKIE_FILE_BYTES}-byte limit"
                    )
                    .into());
                }
                let bytes = tokio::fs::read(&input).await?;
                let cookies: Vec<Cookie> = serde_json::from_slice(&bytes)?;
                session.native_set_cookies(&cookies).await?;
                Ok(AlternativeRuntimeOutput::Text(format!(
                    "{} cookies imported",
                    cookies.len()
                )))
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Type {
            text,
            target,
            expected_revision,
        } => {
            let target = target.clone().ok_or_else(|| {
                if session.runtime().is_native() {
                    "native type requires --target with a semantic locator".to_string()
                } else {
                    "Firefox/Safari type requires --target with a CSS selector".to_string()
                }
            })?;
            alternative_json_output(
                &native_or_portable_action(
                    session,
                    SemanticAction::Type {
                        target,
                        text: text.clone(),
                    },
                    *expected_revision,
                )
                .await?,
                response_mode,
            )
        }
        Commands::Clear {
            target,
            expected_revision,
        } => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::Clear {
                    target: target.clone(),
                },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::Check {
            target,
            expected_revision,
        } => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::Check {
                    target: target.clone(),
                },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::Uncheck {
            target,
            expected_revision,
        } => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::Uncheck {
                    target: target.clone(),
                },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::Select {
            target,
            value,
            expected_revision,
        } => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::Select {
                    target: target.clone(),
                    value: value.clone(),
                },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::Upload {
            target,
            files,
            expected_revision,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                policy.require(PolicyCapability::Upload)?;
                let files = files
                    .iter()
                    .map(|path| {
                        let path = policy.require_existing_path(path)?;
                        NativeFile::from_path(&path).map_err(Into::into)
                    })
                    .collect::<BrowserResult<Vec<_>>>()?;
                alternative_json_output(
                    &session
                        .native_upload_files(target, files, *expected_revision)
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::ClickAt {
            x,
            y,
            alt,
            control,
            meta,
            shift,
        } if session.runtime().is_native() => {
            let target = native_point_locator(*x, *y)?;
            alternative_json_output(
                &session
                    .action(SemanticAction::ClickWithModifiers {
                        target,
                        modifiers: ClickModifiers {
                            alt: *alt,
                            control: *control,
                            meta: *meta,
                            shift: *shift,
                        },
                    })
                    .await?,
                response_mode,
            )
        }
        Commands::Key {
            key,
            expected_revision,
        } if session.runtime().is_native() => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::KeyPress { key: key.clone() },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::KeyDown {
            key,
            expected_revision,
        } if session.runtime().is_native() => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::KeyDown { key: key.clone() },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::KeyUp {
            key,
            expected_revision,
        } if session.runtime().is_native() => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::KeyUp { key: key.clone() },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::Shortcut {
            shortcut,
            expected_revision,
        } if session.runtime().is_native() => alternative_json_output(
            &native_or_portable_action(
                session,
                SemanticAction::Shortcut {
                    shortcut: shortcut.clone(),
                },
                *expected_revision,
            )
            .await?,
            response_mode,
        ),
        Commands::Text => {
            let evidence = session.evidence(EvidenceLevel::Compact).await?;
            Ok(AlternativeRuntimeOutput::Text(evidence.visible_text))
        }
        Commands::Dom if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let evidence = session.evidence(EvidenceLevel::Deep).await?;
                let nodes = session.native_semantic_nodes()?;
                alternative_json_output(
                    &serde_json::json!({
                        "contextId": evidence.context_id,
                        "revision": evidence.revision,
                        "url": evidence.url,
                        "title": evidence.title,
                        "visibleText": evidence.visible_text,
                        "nodes": nodes,
                    }),
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Observe {
            deep_dom,
            screenshot,
            form_values,
            semantic_level,
            region,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                if let Some(level_name) = semantic_level {
                    let level = parse_semantic_level(level_name)?;
                    let observation = if let Some(region_id) = region {
                        let page = session.native_semantic_observe(level).await?;
                        session
                            .native_semantic_expand_region(region_id, page.revision, level)
                            .await?
                    } else {
                        session.native_semantic_observe(level).await?
                    };
                    return alternative_json_output(&observation, response_mode);
                }
                if *form_values {
                    policy.require(PolicyCapability::ReadFormValues)?;
                }
                if !*deep_dom && !*screenshot && !*form_values {
                    return alternative_json_output(
                        &session.evidence(EvidenceLevel::Compact).await?,
                        response_mode,
                    );
                }
                let observation = session.native_observe().await?;
                let nodes = (*deep_dom)
                    .then(|| session.native_semantic_nodes())
                    .transpose()?;
                let screenshot = if *screenshot {
                    Some(
                        base64::engine::general_purpose::STANDARD
                            .encode(session.native_capture_png_async().await?),
                    )
                } else {
                    None
                };
                let form_values = if *form_values {
                    Some(
                        crate::browser::native_batch::read_form_values(
                            session,
                            policy.allow_sensitive_form_values(),
                        )
                        .await?,
                    )
                } else {
                    None
                };
                alternative_json_output(
                    &serde_json::json!({
                        "contextId": observation.route.target_id,
                        "revision": observation.revision,
                        "url": observation.page.url,
                        "title": observation.page.title,
                        "visibleText": observation.text,
                        "nodes": nodes,
                        "screenshotPngBase64": screenshot,
                        "formValues": form_values,
                    }),
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Observe { .. } => alternative_json_output(
            &session.evidence(EvidenceLevel::Compact).await?,
            response_mode,
        ),
        Commands::Targets if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(&session.native_list_targets().await?, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::NewTarget { url } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let url = crate::browser::session::normalize_url(url);
                alternative_json_output(&session.native_create_target(&url).await?, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::ArchiveTargets { output } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let targets = session.native_list_targets().await?;
                let target_count = targets.len();
                let archive = target_archive(&targets)?;
                let bytes = serde_json::to_vec_pretty(&archive)?;
                if let Some(output) = output {
                    let path = policy.require_output_path(output)?;
                    if path.is_dir() {
                        return Err("target archive output must name a file".into());
                    }
                    tokio::fs::write(&path, &bytes).await?;
                    let output = alternative_json_output(
                        &serde_json::json!({
                            "schemaVersion": "glass.target-archive.v1",
                            "targetCount": target_count,
                            "output": path,
                        }),
                        response_mode,
                    )?;
                    Ok(output)
                } else {
                    alternative_json_output(&archive, response_mode)
                }
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::SelectTarget { id } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(&session.native_select_target(id).await?, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::CloseTarget { id } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                session.native_close_target(id).await?;
                alternative_json_output(&serde_json::json!({"closed": id}), response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Frames if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(&session.native_list_frames().await?, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::SelectFrame { id } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(&session.native_select_frame(id).await?, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Evaluate { expression } => {
            policy.require(PolicyCapability::Evaluate)?;
            let result = session.script(expression).await?;
            alternative_json_output(&result.value, response_mode)
        }
        Commands::Screenshot {
            output,
            format,
            quality,
            scale,
            full_page,
            clip,
            target,
        } if session.runtime().is_native() => {
            policy.require(PolicyCapability::Screenshot)?;
            #[cfg(feature = "native-engine")]
            {
                let output = policy.require_output_path(std::path::Path::new(output))?;
                let capture = session
                    .native_capture_visual(&VisualCaptureOptions {
                        format: *format,
                        quality: *quality,
                        scale: *scale,
                        clip: *clip,
                        full_page: *full_page,
                        target: target.clone(),
                    })
                    .await?;
                let bytes =
                    base64::engine::general_purpose::STANDARD.decode(capture.data.as_bytes())?;
                tokio::fs::write(&output, bytes).await?;
                Ok(AlternativeRuntimeOutput::Combined(vec![
                    AlternativeRuntimeOutput::Text(format!("wrote {}", output.display())),
                    alternative_json_output(
                        &serde_json::json!({
                            "format": capture.metadata.format,
                            "output": output,
                            "metadata": capture.metadata,
                        }),
                        response_mode,
                    )?,
                ]))
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::AcceptDialog if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let result = session
                    .native_resolve_dialog(crate::browser_backend::PromptDecision::Accept)
                    .await?;
                alternative_json_output(&result, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::DismissDialog if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let result = session
                    .native_resolve_dialog(crate::browser_backend::PromptDecision::Dismiss)
                    .await?;
                alternative_json_output(&result, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::DismissConsent if session.runtime().is_native() => {
            policy.require(PolicyCapability::ConsentDismissal)?;
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(&session.native_dismiss_consent().await?, response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Pdf { output, background } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let output = policy.require_output_path(std::path::Path::new(output))?;
                let mut options = PdfOptions::letter();
                options.print_background = Some(*background);
                let data = session.native_print_to_pdf(&options).await?;
                let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
                tokio::fs::write(&output, &bytes).await?;
                Ok(AlternativeRuntimeOutput::Text(format!(
                    "PDF saved to {} ({} bytes)",
                    output.display(),
                    bytes.len()
                )))
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::FillForm {
            fields,
            expected_revision,
        } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                let parsed: Vec<serde_json::Value> = serde_json::from_str(fields)?;
                let field_refs = parsed
                    .iter()
                    .map(|value| {
                        let target = value["target"]
                            .as_str()
                            .ok_or("fill-form field target is required")?;
                        let field_value = value["value"]
                            .as_str()
                            .ok_or("fill-form field value is required")?;
                        Ok((target.to_owned(), field_value.to_owned()))
                    })
                    .collect::<BrowserResult<Vec<_>>>()?;
                let field_refs = field_refs
                    .iter()
                    .map(|(target, value)| (target.as_str(), value.as_str()))
                    .collect::<Vec<_>>();
                alternative_json_output(
                    &session
                        .native_fill_form(&field_refs, *expected_revision)
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::ClipboardRead if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(
                    &serde_json::json!({"text": session.native_clipboard_read().await?}),
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::ClipboardWrite { text } if session.runtime().is_native() => {
            #[cfg(feature = "native-engine")]
            {
                session.native_clipboard_write(text).await?;
                alternative_json_output(&serde_json::json!({"ok": true}), response_mode)
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Download {
            destination,
            timeout_ms,
        } if session.runtime().is_native() => {
            policy.require(PolicyCapability::Download)?;
            let destination = policy.require_existing_path(destination)?;
            if !destination.is_dir() {
                return Err("native download destination must be an existing directory".into());
            }
            #[cfg(feature = "native-engine")]
            {
                alternative_json_output(
                    &session
                        .native_wait_for_download(&destination, Duration::from_millis(*timeout_ms))
                        .await?,
                    response_mode,
                )
            }
            #[cfg(not(feature = "native-engine"))]
            unreachable!("native runtime is feature-gated")
        }
        Commands::Scroll {
            dx,
            dy,
            expected_revision,
        } if session.runtime().is_native() => {
            let (delta_x, delta_y) = native_scroll_deltas(*dx, *dy)?;
            alternative_json_output(
                &native_or_portable_action(
                    session,
                    SemanticAction::Scroll { delta_x, delta_y },
                    *expected_revision,
                )
                .await?,
                response_mode,
            )
        }
        _ => unreachable!("alternative runtime command was validated before dispatch"),
    }
}

async fn native_or_portable_action(
    session: &BrowserRuntimeSession,
    action: SemanticAction,
    expected_revision: Option<u64>,
) -> BrowserResult<crate::browser_backend::ActionResult> {
    match expected_revision {
        Some(expected_revision) => {
            session
                .action_with_revision(action, expected_revision)
                .await
        }
        None => session.action(action).await,
    }
}

#[cfg(feature = "native-engine")]
fn native_point_locator(x: f64, y: f64) -> BrowserResult<String> {
    if !x.is_finite()
        || !y.is_finite()
        || x < 0.0
        || y < 0.0
        || x.fract() != 0.0
        || y.fract() != 0.0
    {
        return Err("native click-at coordinates must be finite unsigned integers".into());
    }
    Ok(format!("point={x:.0},{y:.0}"))
}

#[cfg(not(feature = "native-engine"))]
fn native_point_locator(_x: f64, _y: f64) -> BrowserResult<String> {
    Err("native runtime is unavailable in this build".into())
}

fn native_scroll_deltas(dx: f64, dy: f64) -> BrowserResult<(i32, i32)> {
    if !dx.is_finite()
        || !dy.is_finite()
        || dx.fract() != 0.0
        || dy.fract() != 0.0
        || dx < f64::from(i32::MIN)
        || dx > f64::from(i32::MAX)
        || dy < f64::from(i32::MIN)
        || dy > f64::from(i32::MAX)
    {
        return Err("native scroll deltas must be finite 32-bit integers".into());
    }
    Ok((dx as i32, dy as i32))
}

#[cfg(feature = "native-engine")]
fn native_predicate_uses_javascript(predicate: &VerificationPredicate) -> bool {
    match predicate {
        VerificationPredicate::All { all } => all.iter().any(native_predicate_uses_javascript),
        VerificationPredicate::Any { any } => any.iter().any(native_predicate_uses_javascript),
        VerificationPredicate::Not { not } => native_predicate_uses_javascript(not),
        VerificationPredicate::UrlEquals { .. }
        | VerificationPredicate::TitleContains { .. }
        | VerificationPredicate::Visible { .. }
        | VerificationPredicate::TextContains { .. }
        | VerificationPredicate::PopupOpened { .. }
        | VerificationPredicate::DialogOpen { .. }
        | VerificationPredicate::DownloadStarted { .. }
        | VerificationPredicate::RevisionEquals { .. } => false,
    }
}

#[cfg(feature = "native-engine")]
fn validate_native_navigation_url(value: &str) -> BrowserResult<()> {
    let url = crate::browser::session::normalize_url(value);
    NativeEngineConfig::default()
        .with_initial_url(url)
        .validate()?;
    Ok(())
}

async fn dispatch_daemon(cli: &Cli, action: &DaemonCommand) -> BrowserResult<()> {
    match action {
        DaemonCommand::Start { socket, status } => {
            print_json(
                &crate::daemon::start(
                    socket.as_deref(),
                    status.as_deref(),
                    &cli.session_cli_flags(),
                )
                .await?,
            )?;
        }
        DaemonCommand::Status { socket, status } => {
            print_json(&crate::daemon::status(
                socket.as_deref(),
                status.as_deref(),
            )?)?;
        }
        DaemonCommand::Stop { socket, status } => {
            crate::daemon::stop(socket.as_deref(), status.as_deref())?;
            print_json(&serde_json::json!({"status": "stopped"}))?;
        }
        DaemonCommand::Doctor { socket, status } => {
            print_json(&crate::daemon::doctor(
                socket.as_deref(),
                status.as_deref(),
            )?)?;
        }
        DaemonCommand::Logs { status } => {
            print_json(&crate::daemon::logs(status.as_deref())?)?;
        }
        DaemonCommand::AcknowledgeRecovery {
            status,
            request_ids,
        } => {
            print_json(&crate::daemon::acknowledge_recovery(
                status.as_deref(),
                request_ids,
            )?)?;
        }
        DaemonCommand::Serve { socket, status } => {
            crate::daemon::serve(socket, status, cli).await?;
        }
    }
    Ok(())
}

async fn dispatch_session(
    cli: &Cli,
    action: &SessionCommand,
    policy: &BrowserPolicy,
) -> BrowserResult<()> {
    if cli.browser_runtime != BrowserRuntime::Chromium && !cli.browser_runtime.is_native() {
        return Err("persistent sessions support only Chromium and native runtimes".into());
    }
    if cli.browser_endpoint.is_some() {
        return Err("persistent sessions do not accept --browser-endpoint".into());
    }
    validate_native_persistent_settings(cli, action)?;
    match action {
        SessionCommand::Start { name } => {
            if cli.attach {
                return Err("session start launches Chrome; remove `--attach`".into());
            }
            if cli.browser_runtime.is_native() && cli.headed {
                return Err("native persistent sessions do not support --headed".into());
            }
            if cli.browser_runtime.is_native() && cli.chrome_path.is_some() {
                return Err("native persistent sessions do not accept --chrome-path".into());
            }
            #[cfg(feature = "native-engine")]
            let native_config = if cli.browser_runtime.is_native() {
                Some(native_config_from_cli(cli)?)
            } else {
                None
            };
            let record = crate::browser::persistent::start(
                crate::browser::persistent::PersistentSessionConfig {
                    name: name.clone(),
                    runtime: cli.browser_runtime,
                    port: if cli.browser_runtime.is_native() {
                        0
                    } else {
                        cli.port
                    },
                    profile: cli.profile.clone(),
                    headed: cli.headed,
                    chrome_path: cli.chrome_path.clone(),
                    policy_args: policy_forward_args(cli),
                    runtime_args: persistent_runtime_args(cli),
                    #[cfg(feature = "native-engine")]
                    native_config,
                },
            )
            .await?;
            print_json(&serde_json::to_value(record)?)?;
        }
        SessionCommand::Status { name } => {
            print_json(&crate::browser::persistent::status(name)?)?;
        }
        SessionCommand::Stop { name } => {
            print_json(&crate::browser::persistent::stop(name).await?)?;
        }
        SessionCommand::Open { name } => {
            println!("{}", crate::browser::persistent::open_message(name)?);
        }
        SessionCommand::Serve {
            name,
            socket,
            status,
        } => {
            #[cfg(feature = "native-engine")]
            let native_config = if cli.browser_runtime.is_native() {
                Some(native_config_from_cli(cli)?)
            } else {
                None
            };
            crate::browser::persistent::serve(
                crate::browser::persistent::PersistentSessionServeConfig {
                    name: name.clone(),
                    socket: socket.clone(),
                    status_path: status.clone(),
                    runtime: cli.browser_runtime,
                    port: cli.port,
                    profile: cli.profile.clone(),
                    headed: cli.headed,
                    chrome_path: cli.chrome_path.clone(),
                    policy: policy.clone(),
                    interaction_mode: cli.interaction,
                    audit: cli.audit,
                    viewport: cli.viewport.as_deref().map(parse_viewport).transpose()?,
                    #[cfg(feature = "native-engine")]
                    native_config,
                },
            )
            .await?;
        }
    }
    Ok(())
}

fn validate_native_persistent_settings(cli: &Cli, action: &SessionCommand) -> BrowserResult<()> {
    if cli.browser_runtime.is_native()
        && matches!(
            action,
            SessionCommand::Start { .. } | SessionCommand::Serve { .. }
        )
    {
        for (unsupported, flag) in [
            (cli.interaction != InteractionMode::Human, "--interaction"),
            (cli.audit, "--audit"),
            (cli.trace_on_error, "--trace-on-error"),
            (cli.experimental_extensions, "--experimental-extensions"),
        ] {
            if unsupported {
                return Err(format!("{flag} is only available on Chromium sessions").into());
            }
        }
    }
    Ok(())
}

fn persistent_session_port(name: &str) -> BrowserResult<u16> {
    let value = crate::browser::persistent::status(name)?;
    if value.get("state").and_then(Value::as_str) != Some("running") {
        return Err(format!(
            "persistent session `{name}` is not running; start it with `glass session start {name}`"
        )
        .into());
    }
    value
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .ok_or_else(|| "persistent session has no valid verified port".into())
}

fn persistent_runtime_args(cli: &Cli) -> Vec<String> {
    let mut args = vec![
        "--interaction".into(),
        cli.interaction
            .to_possible_value()
            .expect("interaction value")
            .get_name()
            .into(),
    ];
    for (enabled, flag) in [
        (cli.audit, "--audit"),
        (cli.trace_on_error, "--trace-on-error"),
        (cli.experimental_extensions, "--experimental-extensions"),
    ] {
        if enabled {
            args.push(flag.into());
        }
    }
    if let Some(viewport) = &cli.viewport {
        args.extend(["--viewport".into(), viewport.clone()]);
    }
    args
}

fn policy_forward_args(cli: &Cli) -> Vec<String> {
    let mut args = vec![
        cli.policy
            .to_possible_value()
            .map(|value| value.get_name().to_string())
            .unwrap_or_else(|| "development".into()),
    ];
    for (flag, values) in [
        ("--policy-allow", &cli.policy_allow),
        ("--policy-confirm", &cli.policy_confirm),
        ("--policy-confirm-once", &cli.policy_confirm_once),
    ] {
        for value in values {
            if let Some(value) = value.to_possible_value() {
                args.push(flag.into());
                args.push(value.get_name().into());
            }
        }
    }
    for (flag, values) in [
        ("--policy-allow-host", &cli.policy_allow_host),
        ("--policy-deny-host", &cli.policy_deny_host),
    ] {
        for value in values {
            args.push(flag.into());
            args.push(value.clone());
        }
    }
    args
}

fn print_grouped_help(topic: Option<&str>) {
    match topic.unwrap_or("overview") {
        "browser" => println!(
            "BROWSER\n\n  glass browser                 launch the browser-first terminal\n  glass observe --level interactive\n                               inspect the current semantic page\n  glass navigate URL            open one page in a bounded operation\n  glass --session NAME observe  attach to a persistent session\n"
        ),
        "session" => println!(
            "SESSION\n\n  glass session start [NAME]    launch a persistent local browser\n  glass session status [NAME]   inspect owner and browser health\n  glass session open [NAME]     print attach commands\n  glass session stop [NAME]     close the owned browser\n"
        ),
        "skills" => println!(
            "SKILLS\n\n  browser-observe               semantic observation and stable refs\n  browser-actions               guarded navigation, click, type, and scroll\n  workflow                      bounded workflows with checkpoints\n  evidence                      redacted revisions and replayable results\n\nResident development agents run on the standalone Glass Core engine.\n"
        ),
        _ => println!(
            "GLASS START HERE\n\n  glass browser                 start the browser-first terminal\n  glass session start           keep one browser alive between commands\n  glass help browser            browser commands\n  glass help session            persistent session commands\n  glass help skills             embedded agent workflow skills\n  glass doctor                  check local browser/runtime support\n\nStructured observation is the default. Use `glass <command> --help` for exact flags.\n"
        ),
    }
}

async fn dispatch_doctor(cli: &Cli, policy: &BrowserPolicy, json: bool) -> BrowserResult<()> {
    let executable = std::env::current_exe()
        .ok()
        .map(|path| path.display().to_string());
    let resolved_chrome = crate::browser::chrome::resolve_chrome_path(cli.chrome_path.clone());
    let chrome_path = resolved_chrome
        .as_ref()
        .map(|path| path.display().to_string());
    let profile_manager = ProfileManager::for_browser(resolved_chrome.as_deref());
    let profile_path = profile_manager.profile_dir(&cli.profile);
    let runtime_path = default_result_store_path();
    let profile_writable = path_is_writable(profile_path.parent());
    let runtime_writable = path_is_writable(runtime_path.parent());
    let browser_version = chrome_path.as_deref().and_then(|path| {
        std::process::Command::new(path)
            .arg("--version")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|version| version.trim().to_string())
    });
    let mcp_initialized = probe_mcp_initialization(executable.as_deref()).await;
    let (daemon_socket, daemon_status) = crate::daemon::default_paths();
    let daemon = crate::daemon::doctor(Some(&daemon_socket), Some(&daemon_status))?;
    let profiles = profile_manager.list_profiles().unwrap_or_default();
    let knowledge_path = cli
        .knowledge_store
        .clone()
        .unwrap_or_else(|| default_knowledge_store_path(&cli.profile));
    let knowledge_exists = knowledge_path.is_file();
    let manifest = GlassCapabilityManifest::for_policy_with_experimental_extensions(
        policy,
        cli.experimental_extensions,
    );
    let platform_supported = manifest.constraints.platform != "unsupported";
    let config_root = dirs::config_dir();
    let config_writable = path_is_writable(config_root.as_deref());
    let browser_available = chrome_path.is_some();
    let status = if platform_supported
        && browser_available
        && config_writable
        && profile_writable
        && runtime_writable
        && mcp_initialized
    {
        "ready"
    } else {
        "degraded"
    };
    let findings = serde_json::json!([
        {
            "severity": "info",
            "code": "runtime.executable",
            "message": executable.as_deref().unwrap_or("unable to resolve executable path"),
            "remediation": null
        },
        {
            "severity": if browser_available { "info" } else { "warning" },
            "code": if browser_available { "browser.found" } else { "browser.missing" },
            "message": if browser_available { "Chrome or Chromium was discovered" } else { "Chrome or Chromium was not discovered" },
            "remediation": if browser_available { Value::Null } else { Value::String("install Chromium or pass --chrome-path".into()) }
        },
        {
            "severity": if browser_version.is_some() { "info" } else { "warning" },
            "code": if browser_version.is_some() { "browser.version" } else { "browser.versionUnavailable" },
            "message": browser_version.as_deref().unwrap_or("browser version could not be queried"),
            "remediation": if browser_version.is_some() { Value::Null } else { Value::String("verify the browser executable is runnable".into()) }
        },
        {
            "severity": if profile_writable { "info" } else { "warning" },
            "code": if profile_writable { "runtime.profileWritable" } else { "runtime.profileNotWritable" },
            "message": profile_path.display().to_string(),
            "remediation": if profile_writable { Value::Null } else { Value::String("choose a writable profile parent directory".into()) }
        },
        {
            "severity": if runtime_writable { "info" } else { "warning" },
            "code": if runtime_writable { "runtime.artifactStoreWritable" } else { "runtime.artifactStoreNotWritable" },
            "message": runtime_path.display().to_string(),
            "remediation": if runtime_writable { Value::Null } else { Value::String("choose a writable cache directory".into()) }
        },
        {
            "severity": if config_writable { "info" } else { "warning" },
            "code": if config_writable { "runtime.configWritable" } else { "runtime.configNotWritable" },
            "message": if config_writable { "Glass configuration directory is writable" } else { "Glass configuration directory is unavailable or not writable" },
            "remediation": if config_writable { Value::Null } else { Value::String("choose a writable HOME/XDG config directory".into()) }
        },
        {
            "severity": "info",
            "code": "mcp.stdoutClean",
            "message": "MCP uses stdout for protocol frames and diagnostics use stderr",
            "remediation": null
        },
        {
            "severity": if mcp_initialized { "info" } else { "warning" },
            "code": if mcp_initialized { "mcp.initialized" } else { "mcp.initializationFailed" },
            "message": if mcp_initialized { "MCP initialize completed with clean stdout" } else { "MCP initialize did not return a valid response" },
            "remediation": if mcp_initialized { Value::Null } else { Value::String("run the installed executable with --mcp and inspect stderr".into()) }
        },
        {
            "severity": "info",
            "code": "capability.manifest",
            "message": "capability statuses are included in the report",
            "remediation": null
        }
    ]);
    let report = serde_json::json!({
        "status": status,
        "version": env!("CARGO_PKG_VERSION"),
        "platform": manifest.constraints.platform,
        "executable": executable,
        "browser": {
            "defaultRuntime": cli.browser_runtime.browser_family(),
            "family": manifest.constraints.browser_family,
            "version": browser_version,
            "chromeAvailable": browser_available,
            "chromePath": chrome_path,
            "cdpPort": cli.port,
            "cdpReachable": crate::browser::chrome::check_chrome_health(cli.port).await,
        },
        "profile": {"path": profile_path, "writable": profile_writable},
        "runtime": {"artifactStore": runtime_path, "writable": runtime_writable},
        "daemon": daemon,
        "profiles": {"count": profiles.len(), "names": profiles},
        "policy": {
            "preset": manifest.constraints.policy,
            "capabilities": manifest.capabilities,
            "capabilityStatuses": manifest.capability_statuses,
        },
        "knowledgeStore": {"path": knowledge_path, "exists": knowledge_exists},
        "extensions": {
            "enabled": manifest.capabilities.get("extensions").copied().unwrap_or(false),
            "status": manifest.capability_statuses.get("extensions"),
            "loader": "disabled",
        },
        "findings": findings,
    });
    if json {
        print_json(&report)?;
    } else if std::io::stdout().is_terminal() {
        let mut rows = vec![
            (
                "Version".to_string(),
                report["version"].as_str().unwrap_or("unknown").to_string(),
            ),
            (
                "Platform".to_string(),
                report["platform"].as_str().unwrap_or("unknown").to_string(),
            ),
        ];
        for finding in report["findings"].as_array().into_iter().flatten() {
            let code = finding["code"].as_str().unwrap_or("runtime.unknown");
            let severity = finding["severity"].as_str().unwrap_or("info");
            let label = doctor_finding_label(code, severity);
            let mut message = finding["message"]
                .as_str()
                .unwrap_or("No details available")
                .to_string();
            if let Some(remediation) = finding["remediation"].as_str() {
                message.push_str(" · Next: ");
                message.push_str(remediation);
            }
            rows.push((label, message));
        }
        print_human_cli_report("Doctor", status, &rows);
    } else {
        println!("Glass doctor: {status}");
        for finding in report["findings"].as_array().into_iter().flatten() {
            println!(
                "{} {}: {}",
                finding["severity"].as_str().unwrap_or("info"),
                finding["code"].as_str().unwrap_or("runtime.unknown"),
                finding["message"].as_str().unwrap_or("unknown")
            );
        }
    }
    Ok(())
}

fn doctor_finding_label(code: &str, severity: &str) -> String {
    let label = match code {
        "runtime.executable" => "Executable",
        "browser.found" | "browser.missing" => "Browser",
        "browser.version" | "browser.versionUnavailable" => "Browser version",
        "runtime.profileWritable" | "runtime.profileNotWritable" => "Profile directory",
        "runtime.artifactStoreWritable" | "runtime.artifactStoreNotWritable" => "Artifact store",
        "runtime.configWritable" | "runtime.configNotWritable" => "Configuration",
        "mcp.stdoutClean" => "MCP output",
        "mcp.initialized" | "mcp.initializationFailed" => "MCP service",
        "capability.manifest" => "Capabilities",
        _ => code,
    };
    match severity {
        "warning" => format!("Warning · {label}"),
        "error" => format!("Error · {label}"),
        _ => label.to_string(),
    }
}

fn path_is_writable(path: Option<&Path>) -> bool {
    let Some(path) = path else {
        return false;
    };
    let candidate = if path.exists() {
        path.to_path_buf()
    } else {
        path.ancestors()
            .find(|ancestor| ancestor.exists())
            .unwrap_or(path)
            .to_path_buf()
    };
    candidate.is_dir()
        && std::fs::metadata(&candidate)
            .map(|metadata| !metadata.permissions().readonly())
            .unwrap_or(false)
}

async fn probe_mcp_initialization(executable: Option<&str>) -> bool {
    let Some(executable) = executable else {
        return false;
    };
    let mut child = match tokio::process::Command::new(executable)
        .arg("--mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let request = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"glass-doctor","version":"0.2.2"}}}"#;
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill().await;
        return false;
    };
    if stdin.write_all(request).await.is_err() || stdin.write_all(b"\n").await.is_err() {
        let _ = child.kill().await;
        return false;
    }
    drop(stdin);
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return false;
    };
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let success = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|bytes| bytes > 0 && line.contains("\"result\""));
    let _ = child.kill().await;
    success
}

fn dispatch_mcp_config(client: McpClient, _print: bool) -> BrowserResult<()> {
    let executable = std::env::current_exe()?;
    let command = executable.display().to_string();
    let value = match client {
        McpClient::Generic => serde_json::json!({
            "command": command,
            "args": ["--mcp"]
        }),
        McpClient::ClaudeCode => serde_json::json!({
            "mcpServers": {"glass": {"command": command, "args": ["--mcp"]}}
        }),
        McpClient::Codex => serde_json::json!({
            "mcp_servers": {"glass": {"command": command, "args": ["--mcp"]}}
        }),
    };
    print_json(&value)?;
    Ok(())
}

fn dispatch_result(action: &ResultCommand) -> BrowserResult<()> {
    let root = default_result_store_path();
    let store = ResultStore::new(root);
    match action {
        ResultCommand::Show { result_id, section } => {
            let artifact = store.load(result_id)?;
            let value = if let Some(section) = section {
                artifact
                    .details
                    .get(section)
                    .cloned()
                    .ok_or_else(|| format!("result section not found: {section}"))?
            } else {
                serde_json::to_value(artifact)?
            };
            print_json(&value)?;
        }
        ResultCommand::Purge { older_than } => {
            let age = parse_result_age(older_than)?;
            print_json(&serde_json::json!({
                "removed": store.purge_older_than(age)?,
                "olderThan": older_than,
            }))?;
        }
    }
    Ok(())
}

fn default_result_store_path() -> std::path::PathBuf {
    std::env::var_os("GLASS_CACHE_HOME")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(std::path::PathBuf::from)
        .or_else(dirs::cache_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("glass")
        .join("results")
}

fn parse_result_age(value: &str) -> BrowserResult<Duration> {
    let (number, suffix) = value.split_at(
        value
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(value.len()),
    );
    let amount: u64 = number
        .parse()
        .map_err(|_| "older-than must be a positive duration such as 7d or 24h")?;
    if amount == 0 {
        return Err("older-than must be positive".into());
    }
    let seconds = match suffix {
        "s" => amount,
        "m" => amount.saturating_mul(60),
        "h" => amount.saturating_mul(60 * 60),
        "d" => amount.saturating_mul(24 * 60 * 60),
        _ => return Err("older-than must end in s, m, h, or d".into()),
    };
    Ok(Duration::from_secs(seconds))
}

fn cli_trace_action(command: Option<&Commands>, prompt: Option<&str>) -> ActionKind {
    if let Some(prompt) = prompt {
        let lower = prompt.trim().to_ascii_lowercase();
        return if lower.starts_with("double click ") {
            ActionKind::DoubleClick
        } else if lower.starts_with("click ") {
            ActionKind::Click
        } else if lower.starts_with("type ") {
            ActionKind::Type
        } else {
            ActionKind::Click
        };
    }
    match command {
        Some(Commands::DoubleClick { .. }) => ActionKind::DoubleClick,
        Some(Commands::ClickExpectPopup { .. }) => ActionKind::ClickExpectPopup,
        Some(Commands::Click { .. })
        | Some(Commands::Preflight { .. })
        | Some(Commands::ClickAt { .. }) => ActionKind::Click,
        Some(Commands::Hover { .. }) => ActionKind::Hover,
        Some(Commands::Drag { .. }) => ActionKind::Drag,
        Some(Commands::Type { .. }) => ActionKind::Type,
        Some(Commands::Key { .. }) => ActionKind::KeyPress,
        Some(Commands::KeyDown { .. }) => ActionKind::KeyDown,
        Some(Commands::KeyUp { .. }) => ActionKind::KeyUp,
        Some(Commands::Shortcut { .. }) => ActionKind::Shortcut,
        Some(Commands::Clear { .. }) => ActionKind::Clear,
        Some(Commands::Check { .. }) => ActionKind::Check,
        Some(Commands::Uncheck { .. }) => ActionKind::Uncheck,
        Some(Commands::Select { .. }) => ActionKind::Select,
        Some(Commands::Upload { .. }) => ActionKind::Upload,
        Some(Commands::Scroll { .. }) => ActionKind::Scroll,
        _ => ActionKind::Click,
    }
}

fn profile_manager_for_cli(cli: &Cli) -> ProfileManager {
    let chrome_path = crate::browser::chrome::resolve_chrome_path(cli.chrome_path.clone());
    ProfileManager::for_browser(chrome_path.as_deref())
}

fn dispatch_profiles(cli: &Cli, action: Option<&ProfileCommand>) -> BrowserResult<()> {
    let manager = profile_manager_for_cli(cli);
    match action {
        None | Some(ProfileCommand::List) => {
            let profiles = manager.list_profiles()?;
            if CLI_JSON_OUTPUT.load(Ordering::Relaxed) {
                print_json(&serde_json::json!({"profiles": profiles}))?;
            } else if std::io::stdout().is_terminal() {
                let rows = if profiles.is_empty() {
                    vec![("Profiles", "No saved browser profiles".to_string())]
                } else {
                    profiles
                        .iter()
                        .map(|profile| ("Profile", profile.clone()))
                        .collect()
                };
                print_human_cli_report(
                    "Browser profiles",
                    if profiles.is_empty() {
                        "none saved"
                    } else {
                        "ready"
                    },
                    &rows,
                );
            } else if profiles.is_empty() {
                println!("no saved profiles");
            } else {
                for profile in profiles {
                    println!("{profile}");
                }
            }
        }
        Some(ProfileCommand::Create { name }) => {
            manager.create_profile(name)?;
            if CLI_JSON_OUTPUT.load(Ordering::Relaxed) {
                print_json(&serde_json::json!({"created": true, "profile": name}))?;
            } else if std::io::stdout().is_terminal() {
                print_human_cli_report("Browser profiles", "created", &[("Profile", name.clone())]);
            } else {
                println!("created profile {name}");
            }
        }
        Some(ProfileCommand::Delete { name }) => {
            manager.delete_profile(name)?;
            if CLI_JSON_OUTPUT.load(Ordering::Relaxed) {
                print_json(&serde_json::json!({"deleted": true, "profile": name}))?;
            } else if std::io::stdout().is_terminal() {
                print_human_cli_report("Browser profiles", "deleted", &[("Profile", name.clone())]);
            } else {
                println!("deleted profile {name}");
            }
        }
    }
    Ok(())
}

fn print_human_cli_report<L: AsRef<str>>(title: &str, status: &str, rows: &[(L, String)]) {
    let width = glass_tui::crossterm::terminal::size()
        .map(|(width, _)| usize::from(width))
        .unwrap_or(80)
        .clamp(24, 120);
    let color = !glass_tui::theme::no_color() && std::env::var("TERM").as_deref() != Ok("dumb");
    let refs = rows
        .iter()
        .map(|(label, value)| (label.as_ref(), value.clone()))
        .collect::<Vec<_>>();
    let rendered = glass_tui::cli::report("Glass", title, status, &refs, width, color);
    let _ = std::io::stdout().lock().write_all(rendered.as_bytes());
}

fn dispatch_certify(action: &CertifyCommand) -> BrowserResult<()> {
    match action {
        CertifyCommand::Run { .. } => {
            unreachable!("browser-backed reliability runs are handled after startup")
        }
        CertifyCommand::Plan { scenario, fixture } => {
            let scenario_source = read_bounded_text_file(
                scenario,
                "reliability scenario JSON",
                MAX_RELIABILITY_SOURCE_BYTES,
            )?;
            let fixture_source = read_bounded_text_file(
                fixture,
                "reliability fixture JSON",
                MAX_RELIABILITY_SOURCE_BYTES,
            )?;
            let scenario = ReliabilityScenario::from_json(&scenario_source)?;
            let fixture = ReliabilityFixtureManifest::from_json(&fixture_source)?;
            let plan = scenario.execution_plan(&fixture)?;
            print_json(&serde_json::json!({
                "status": "valid",
                "plan": plan,
            }))?;
        }
        CertifyCommand::Release {
            version,
            scenarios,
            observations,
            replays,
        } => {
            let scenario_value = read_json_input(Some(scenarios))?;
            let scenarios: Vec<ReliabilityScenario> = if scenario_value.is_array() {
                serde_json::from_value(scenario_value)?
            } else {
                vec![serde_json::from_value(scenario_value)?]
            };
            let observations: Vec<ReliabilityScenarioObservation> =
                serde_json::from_value(read_json_input(Some(observations))?)?;
            let replays_validated = if let Some(replays) = replays {
                let replay_value = read_json_input(Some(replays))?;
                let replay_values: Vec<Value> = if replay_value.is_array() {
                    serde_json::from_value(replay_value)?
                } else {
                    vec![replay_value]
                };
                let mut replay_by_id = BTreeMap::new();
                for replay_value in replay_values {
                    let scenario_id = replay_value
                        .get("scenarioId")
                        .and_then(Value::as_str)
                        .ok_or("replay bundle is missing scenarioId")?
                        .to_string();
                    let scenario = scenarios
                        .iter()
                        .find(|scenario| scenario.id == scenario_id)
                        .ok_or_else(|| {
                            format!("replay references unknown scenario {scenario_id}")
                        })?;
                    let bundle = ReliabilityReplayBundle::from_value(replay_value, scenario)?;
                    if replay_by_id.insert(scenario_id.clone(), bundle).is_some() {
                        return Err(format!("duplicate replay for scenario {scenario_id}").into());
                    }
                }
                if replay_by_id.len() != scenarios.len() {
                    return Err("replay evidence must cover every scenario".into());
                }
                let observations_by_id: BTreeMap<_, _> = observations
                    .iter()
                    .map(|observation| (observation.scenario_id.as_str(), observation))
                    .collect();
                for (scenario_id, replay) in &replay_by_id {
                    let observation =
                        observations_by_id
                            .get(scenario_id.as_str())
                            .ok_or_else(|| {
                                format!("replay has no matching observation for {scenario_id}")
                            })?;
                    if serde_json::to_value(&replay.observation)?
                        != serde_json::to_value(observation)?
                    {
                        return Err(format!("replay observation differs for {scenario_id}").into());
                    }
                }
                true
            } else {
                false
            };
            let scorecard = build_reliability_scorecard(&scenarios, &observations)?;
            let certified = scorecard.certified;
            print_json(&serde_json::json!({
                "status": if certified { "certified" } else { "blocked" },
                "version": version,
                "tool": {"name": "glass", "version": env!("CARGO_PKG_VERSION")},
                "replaysValidated": replays_validated,
                "gate": &scorecard.gate,
                "scorecard": &scorecard,
            }))?;
            if !certified {
                return Err("reliability certification blocked".into());
            }
        }
        CertifyCommand::Replay { scenario, input } => {
            let scenario = ReliabilityScenario::from_value(read_json_input(Some(scenario))?)?;
            let bundle =
                ReliabilityReplayBundle::from_value(read_json_input(Some(input))?, &scenario)?;
            print_json(&serde_json::json!({
                "status": "valid",
                "scenarioId": &bundle.scenario_id,
                "replayHash": bundle.content_hash(&scenario)?,
            }))?;
        }
        CertifyCommand::ReplayDiff {
            scenario,
            before,
            after,
        } => {
            let scenario = ReliabilityScenario::from_value(read_json_input(Some(scenario))?)?;
            let before =
                ReliabilityReplayBundle::from_value(read_json_input(Some(before))?, &scenario)?;
            let after =
                ReliabilityReplayBundle::from_value(read_json_input(Some(after))?, &scenario)?;
            let comparison = before.compare(&after, &scenario)?;
            print_json(&serde_json::json!({
                "status": if comparison.equivalent { "equivalent" } else { "changed" },
                "comparison": comparison,
            }))?;
        }
    }
    Ok(())
}

async fn dispatch_certify_run(
    session: &CdpBrowserSession,
    scenario_path: &std::path::Path,
    fixture_path: &std::path::Path,
    url: &str,
    workflow_root: &std::path::Path,
    inputs_path: Option<&std::path::Path>,
    output: Option<&std::path::Path>,
) -> BrowserResult<()> {
    let scenario_source = read_bounded_text_file(
        scenario_path,
        "reliability scenario JSON",
        MAX_RELIABILITY_SOURCE_BYTES,
    )?;
    let fixture_source = read_bounded_text_file(
        fixture_path,
        "reliability fixture JSON",
        MAX_RELIABILITY_SOURCE_BYTES,
    )?;
    let scenario = ReliabilityScenario::from_json(&scenario_source)?;
    let fixture = ReliabilityFixtureManifest::from_json(&fixture_source)?;
    let inputs: BTreeMap<String, Value> = match inputs_path {
        Some(path) => serde_json::from_str(&read_bounded_text_file(
            path,
            "reliability workflow inputs JSON",
            MAX_RELIABILITY_SOURCE_BYTES,
        )?)
        .map_err(|error| format!("invalid workflow inputs: {error}"))?,
        None => BTreeMap::new(),
    };
    session.navigate(url).await?;
    let evidence = run_reliability_scenario(
        session,
        &scenario,
        &fixture,
        &ReliabilityRunOptions {
            workflow_root: workflow_root.to_path_buf(),
            inputs,
        },
    )
    .await?;
    let value = serde_json::json!({
        "observation": evidence.observation,
        "replay": evidence.replay,
    });
    if let Some(output) = output {
        tokio::fs::write(output, serde_json::to_vec_pretty(&value)?).await?;
    }
    print_json(&value)?;
    Ok(())
}
fn experience(operation: &str, result: Value) -> BrowserResult<()> {
    experience_with_refs(operation, result, Vec::new())
}

fn experience_with_refs(
    operation: &str,
    result: Value,
    resource_refs: Vec<ResourceReference>,
) -> BrowserResult<()> {
    let provenance = ExperienceProvenance {
        source: ProvenanceSource::Cli,
        authoritative: false,
        resource_ref: resource_refs.first().cloned(),
        revision: None,
        observed_at: Some(
            jiff::Timestamp::now()
                .display_with_offset(jiff::tz::Offset::UTC)
                .to_string(),
        ),
    };
    let mut envelope = ExperienceResult::new(operation, "ok", result).with_provenance(provenance);
    for resource_ref in resource_refs {
        envelope = envelope.with_resource_ref(resource_ref);
    }
    envelope.validate()?;
    print_json(&envelope)
}
fn dispatch_workspace(action: &WorkspaceCommand) -> BrowserResult<()> {
    let store = WorkspaceStore::open_default()?;
    match action {
        WorkspaceCommand::List => {
            let ids = store.list()?;
            let refs = ids
                .iter()
                .cloned()
                .map(ResourceReference::workspace)
                .collect();
            experience_with_refs("workspace.list", serde_json::to_value(ids)?, refs)
        }
        WorkspaceCommand::Inspect { id } => {
            let id = WorkspaceId::new(id)?;
            let workspace = store.open(&id)?;
            experience_with_refs(
                "workspace.inspect",
                serde_json::to_value(&workspace)?,
                vec![workspace.resource_reference()],
            )
        }
        WorkspaceCommand::Suspend { id } => {
            let id = WorkspaceId::new(id)?;
            let workspace = store.suspend(&id)?;
            experience_with_refs(
                "workspace.suspend",
                serde_json::to_value(&workspace)?,
                vec![workspace.resource_reference()],
            )
        }
        WorkspaceCommand::Resume { id } => {
            let id = WorkspaceId::new(id)?;
            let workspace = store.resume(&id)?;
            experience_with_refs(
                "workspace.resume",
                serde_json::to_value(&workspace)?,
                vec![workspace.resource_reference()],
            )
        }
        WorkspaceCommand::Delete { id } => {
            let id = WorkspaceId::new(id)?;
            let reference = ResourceReference::workspace(id.clone());
            store.delete(&id)?;
            experience_with_refs(
                "workspace.delete",
                serde_json::json!({"id": id, "deleted": true}),
                vec![reference],
            )
        }
    }
}

fn dispatch_memory(
    action: &MemoryCommand,
    explicit_path: Option<&Path>,
    profile: &str,
) -> BrowserResult<()> {
    ProfileManager::validate_name(profile)?;
    let path = explicit_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_knowledge_store_path(profile));
    let mut store = KnowledgeStore::open(path)?;
    match action {
        MemoryCommand::Status => experience("memory.status", serde_json::to_value(store.stats()?)?),
        MemoryCommand::Inspect { record_id } => {
            let record = store
                .get(record_id)
                .ok_or_else(|| format!("memory record not found: {record_id}"))?;
            experience("memory.inspect", serde_json::to_value(record)?)
        }
        MemoryCommand::Explain { record_id } => {
            let record = store
                .get(record_id)
                .ok_or_else(|| format!("memory record not found: {record_id}"))?;
            experience(
                "memory.explain",
                serde_json::json!({
                    "recordId": record.record_id,
                    "scope": record.scope,
                    "source": record.source,
                    "confidence": record.confidence,
                    "history": record.history,
                    "advisoryOnly": true,
                    "contentHash": record.content_hash()?,
                }),
            )
        }
        MemoryCommand::Forget { record_id } => experience(
            "memory.forget",
            serde_json::to_value(store.remove(record_id)?)?,
        ),
        MemoryCommand::Export { output } => {
            let canonical = store.snapshot().to_canonical_json()?;
            if let Some(output) = output {
                std::fs::write(output, canonical)?;
                experience(
                    "memory.export",
                    serde_json::json!({"output": output, "records": store.records().len()}),
                )
            } else {
                experience("memory.export", serde_json::from_str(&canonical)?)
            }
        }
        MemoryCommand::Prune => {
            let ids = store
                .records()
                .iter()
                .filter(|record| {
                    matches!(
                        record.confidence,
                        KnowledgeConfidence::Stale
                            | KnowledgeConfidence::Contradicted
                            | KnowledgeConfidence::Quarantined
                    )
                })
                .map(|record| record.record_id.clone())
                .collect::<Vec<_>>();
            let mut removed = Vec::new();
            for id in ids {
                let change = store.remove(&id)?;
                if change.removed {
                    removed.push(id);
                }
            }
            experience(
                "memory.prune",
                serde_json::json!({"removedRecordIds": removed}),
            )
        }
        MemoryCommand::Reindex => {
            store.refresh()?;
            experience("memory.reindex", serde_json::to_value(store.stats()?)?)
        }
    }
}

fn dispatch_surfaces(action: &SurfaceCommand) -> BrowserResult<()> {
    let input = match action {
        SurfaceCommand::Inspect { input } | SurfaceCommand::Coverage { input } => {
            read_json_input(Some(input))?
        }
    };
    let set: SurfaceSet = serde_json::from_value(input)?;
    set.validate()?;
    match action {
        SurfaceCommand::Inspect { .. } => {
            experience("surfaces.inspect", serde_json::to_value(set)?)
        }
        SurfaceCommand::Coverage { .. } => experience(
            "surfaces.coverage",
            serde_json::json!({
                "surfaceCount": set.surfaces.len(),
                "surfaces": set.surfaces.iter().map(|surface| serde_json::json!({
                    "surfaceId": surface.surface_id,
                    "kind": surface.kind,
                    "understanding": surface.understanding,
                    "coverage": surface.coverage,
                    "capabilities": surface.capabilities,
                    "evidenceCount": surface.evidence.len(),
                    "provenance": surface.evidence.iter().map(|evidence| &evidence.provenance).collect::<Vec<_>>(),
                })).collect::<Vec<_>>()
            }),
        ),
    }
}

async fn dispatch_backend(action: &BackendCommand) -> BrowserResult<()> {
    let input = match action {
        BackendCommand::Status { input }
        | BackendCommand::Capabilities { input }
        | BackendCommand::Test { input } => input,
    };
    let profile: BackendProfile = serde_json::from_value(read_json_input(Some(input))?)?;
    profile.validate()?;
    match action {
        BackendCommand::Status { .. } => experience(
            "backend.status",
            serde_json::json!({
                "identity": profile.identity.clone(),
                "certification": profile.identity.certification.clone(),
                "capabilities": profile.capabilities.clone(),
                "declaredCapabilities": profile.capabilities.len(),
            }),
        ),
        BackendCommand::Capabilities { .. } => experience(
            "backend.capabilities",
            serde_json::to_value(profile.capabilities)?,
        ),
        BackendCommand::Test { .. } => {
            if profile.identity.backend_id == "semantic-proof" {
                let backend = BackendFactory::proof()?;
                if backend.profile() != &profile {
                    return Err(
                        "semantic-proof input profile does not match the built-in proof profile"
                            .into(),
                    );
                }
                let dispatcher = BrowserBackendDispatcher::new(&backend);
                dispatcher.initialize().await?;
                let navigation = dispatcher
                    .navigate(NavigationRequest {
                        url: "proof://cli-test".into(),
                    })
                    .await?;
                let contexts = dispatcher
                    .contexts(ContextRequest {
                        include_background: false,
                    })
                    .await?;
                let context_id = contexts
                    .first()
                    .map(|context| context.context_id.clone())
                    .ok_or("proof backend returned no context")?;
                let evidence = dispatcher
                    .evidence(EvidenceRequest {
                        context_id: context_id.clone(),
                        level: EvidenceLevel::Deep,
                    })
                    .await?;
                let action = dispatcher
                    .action(ActionRequest {
                        context_id: context_id.clone(),
                        action: SemanticAction::Click {
                            target: "proof.button".into(),
                        },
                    })
                    .await?;
                let effects = dispatcher
                    .effects(EffectsRequest {
                        context_id,
                        since_revision: navigation.revision,
                    })
                    .await?;
                experience(
                    "backend.test",
                    serde_json::json!({
                        "valid": true,
                        "backend": {
                            "identity": profile.identity.clone(),
                            "certification": profile.identity.certification.clone(),
                            "capabilities": profile.capabilities.clone(),
                        },
                        "proof": {
                            "navigation": navigation,
                            "evidence": evidence,
                            "action": action,
                            "effects": effects,
                        },
                    }),
                )
            } else {
                let gates = BrowserCapability::ALL
                    .iter()
                    .map(|capability| {
                        let descriptor = profile.capability(*capability);
                        serde_json::json!({
                            "capability": capability,
                            "declared": profile.capabilities.contains_key(capability),
                            "level": descriptor.level,
                            "portability": descriptor.portability,
                        })
                    })
                    .collect::<Vec<_>>();
                experience(
                    "backend.test",
                    serde_json::json!({"valid": true, "gates": gates}),
                )
            }
        }
    }
}

fn dispatch_replay(action: &ReplayCommand) -> BrowserResult<()> {
    let scenario_path = match action {
        ReplayCommand::Inspect { scenario, .. }
        | ReplayCommand::Attach { scenario, .. }
        | ReplayCommand::Diff { scenario, .. } => scenario,
    };
    let scenario: ReliabilityScenario =
        ReliabilityScenario::from_value(read_json_input(Some(scenario_path))?)?;
    match action {
        ReplayCommand::Inspect { input, .. } | ReplayCommand::Attach { input, .. } => {
            let replay =
                ReliabilityReplayBundle::from_value(read_json_input(Some(input))?, &scenario)?;
            let operation = if matches!(action, ReplayCommand::Attach { .. }) {
                "replay.attach"
            } else {
                "replay.inspect"
            };
            experience(
                operation,
                serde_json::json!({
                    "scenarioId": replay.scenario_id,
                    "fixtureId": replay.fixture_id,
                    "eventCount": replay.events.len(),
                    "contentHash": replay.content_hash(&scenario)?,
                    "attached": matches!(action, ReplayCommand::Attach { .. }),
                }),
            )
        }
        ReplayCommand::Diff { before, after, .. } => {
            let left =
                ReliabilityReplayBundle::from_value(read_json_input(Some(before))?, &scenario)?;
            let right =
                ReliabilityReplayBundle::from_value(read_json_input(Some(after))?, &scenario)?;
            experience(
                "replay.diff",
                serde_json::to_value(left.compare(&right, &scenario)?)?,
            )
        }
    }
}

fn dispatch_knowledge(
    action: &KnowledgeCommand,
    explicit_path: Option<&std::path::Path>,
    profile: &str,
) -> BrowserResult<()> {
    ProfileManager::validate_name(profile)?;
    let path = explicit_path
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| default_knowledge_store_path(profile));
    let mut store = KnowledgeStore::open(path)?;
    match action {
        KnowledgeCommand::List => print_json(store.snapshot())?,
        KnowledgeCommand::Show { record_id } => {
            let record = store
                .get(record_id)
                .ok_or_else(|| format!("knowledge record not found: {record_id}"))?;
            print_json(record)?;
        }
        KnowledgeCommand::Explain { record_id } => {
            let record = store
                .get(record_id)
                .ok_or_else(|| format!("knowledge record not found: {record_id}"))?;
            print_json(&serde_json::json!({
                "recordId": &record.record_id,
                "kind": record.kind,
                "confidence": record.confidence,
                "scope": &record.scope,
                "source": &record.source,
                "invalidation": &record.invalidation,
                "history": &record.history,
                "contentHash": record.content_hash()?,
                "assessment": "requires a fresh observation; stored knowledge is never an authorization",
            }))?;
        }
        KnowledgeCommand::Stats => print_json(&store.stats()?)?,
        KnowledgeCommand::Export { output } => {
            let canonical = store.snapshot().to_canonical_json()?;
            if let Some(output) = output {
                std::fs::write(output, canonical)?;
                println!("exported knowledge to {}", output.display());
            } else {
                println!("{canonical}");
            }
        }
        KnowledgeCommand::Import { input } => {
            let snapshot = serde_json::from_value(read_json_input(Some(input))?)
                .map_err(|error| format!("invalid knowledge snapshot: {error}"))?;
            store.replace_snapshot(snapshot)?;
            print_json(&store.stats()?)?;
        }
        KnowledgeCommand::Invalidate {
            record_id,
            state,
            reason,
            observed_at,
        } => {
            let next = match state {
                KnowledgeInvalidationState::Stale => KnowledgeConfidence::Stale,
                KnowledgeInvalidationState::Contradicted => KnowledgeConfidence::Contradicted,
                KnowledgeInvalidationState::Quarantined => KnowledgeConfidence::Quarantined,
            };
            let change = store.transition(
                record_id,
                next,
                reason
                    .clone()
                    .unwrap_or_else(|| "caller invalidated record".into()),
                observed_at.clone().unwrap_or_else(|| {
                    jiff::Timestamp::now()
                        .display_with_offset(jiff::tz::Offset::UTC)
                        .to_string()
                }),
                false,
            )?;
            print_json(&change)?;
        }
        KnowledgeCommand::Purge { origin } => print_json(&store.purge_origin(origin)?)?,
    }
    Ok(())
}

fn dispatch_snapshot(action: &SnapshotCommand, profile: &str) -> BrowserResult<()> {
    ProfileManager::validate_name(profile)?;
    let store = SessionSnapshotStore::new(crate::browser::session::default_session_snapshot_path(
        profile,
    ));
    match action {
        SnapshotCommand::Create => unreachable!("snapshot creation requires a browser session"),
        SnapshotCommand::List => print_json(&store.list()?)?,
        SnapshotCommand::Inspect { snapshot_id } => print_json(&store.load(snapshot_id)?)?,
        SnapshotCommand::Diff { from, to } => print_json(&store.diff(from, to)?)?,
        SnapshotCommand::Purge => print_json(&serde_json::json!({"removed": store.purge()?}))?,
    }
    Ok(())
}

fn dispatch_task(action: &TaskCommand) -> BrowserResult<()> {
    match action {
        TaskCommand::Validate { input } => {
            let request = read_task_request(input, TASK_VALIDATE_OPERATION)?;
            let result = crate::protocol::validate_task_result(&request)?;
            print_json(&result)?;
        }
        TaskCommand::Compile {
            input,
            ir,
            output,
            explain,
        } => {
            let request = read_task_compile_request(input, ir)?;
            let task = request.decode_task_compile()?.task;
            let result = crate::protocol::compile_task_result(&request)?;
            if let Some(output) = output {
                std::fs::write(output, serde_json::to_vec_pretty(&result.plan)?)?;
                println!("compiled task to {}", output.display());
            } else {
                print_json(&result.plan)?;
            }
            if *explain {
                eprintln!("{}", explain_task(&task, &result.plan)?);
            }
        }
        TaskCommand::Execute { .. } => {
            unreachable!("browser task commands are handled after session startup")
        }
    }
    Ok(())
}

fn read_task_request(path: &Path, operation: &str) -> BrowserResult<GlassRequest> {
    let source = read_bounded_text_file(path, "Task Protocol JSON", MAX_TASK_SOURCE_BYTES)?;
    let task: Value = serde_json::from_str(&source)?;
    let request = GlassRequest {
        protocol_version: GLASS_PROTOCOL_VERSION,
        request_id: format!("cli-{}", operation.replace('.', "-")),
        correlation_id: None,
        session_id: None,
        mutation_lease: None,
        operation: operation.into(),
        payload: serde_json::json!({"task": task}),
        deadline_ms: None,
    };
    request.validate()?;
    Ok(request)
}

fn read_task_compile_request(task_path: &Path, ir_path: &Path) -> BrowserResult<GlassRequest> {
    let task: Value = serde_json::from_str(&read_bounded_text_file(
        task_path,
        "Task Protocol JSON",
        MAX_TASK_SOURCE_BYTES,
    )?)?;
    let ir: Value = serde_json::from_str(&read_bounded_text_file(
        ir_path,
        "Glass Web IR JSON",
        MAX_WEB_IR_BYTES,
    )?)?;
    let request = GlassRequest {
        protocol_version: GLASS_PROTOCOL_VERSION,
        request_id: "cli-task-compile".into(),
        correlation_id: None,
        session_id: None,
        mutation_lease: None,
        operation: TASK_COMPILE_OPERATION.into(),
        payload: serde_json::json!({"task": task, "ir": ir}),
        deadline_ms: None,
    };
    request.validate()?;
    Ok(request)
}

fn read_task_execution_request(
    path: &Path,
    expected_revision: u64,
    confirmed: bool,
) -> BrowserResult<GlassRequest> {
    let source = read_bounded_text_file(path, "Task Protocol JSON", MAX_TASK_SOURCE_BYTES)?;
    let task: Value = serde_json::from_str(&source)?;
    let request = GlassRequest {
        protocol_version: GLASS_PROTOCOL_VERSION,
        request_id: "cli-task-execute".into(),
        correlation_id: None,
        session_id: None,
        mutation_lease: None,
        operation: TASK_EXECUTE_OPERATION.into(),
        payload: serde_json::json!({
            "task": task,
            "expectedRevision": expected_revision,
            "confirmed": confirmed,
        }),
        deadline_ms: None,
    };
    request.validate()?;
    Ok(request)
}

fn dispatch_ir(action: &IrCommand) -> BrowserResult<()> {
    match action {
        IrCommand::Validate { input } => {
            let request = read_web_ir_request(input, WEB_IR_VALIDATE_OPERATION)?;
            let result = crate::protocol::web_ir_validate_result(&request)?;
            print_json(&result)?;
        }
        IrCommand::Inspect { input } => {
            let request = read_web_ir_request(input, WEB_IR_INSPECT_OPERATION)?;
            let result = crate::protocol::web_ir_inspect_result(&request)?;
            print_json(&result)?;
        }
        IrCommand::Diff {
            before,
            after,
            summary,
        } => {
            let before = read_web_ir(before)?;
            let after = read_web_ir(after)?;
            let diff = before.diff(&after)?;
            if *summary {
                print_json(&crate::protocol::WebIrDiffResult::from_diff(&diff))?;
            } else {
                print_json(&diff)?;
            }
        }
        IrCommand::Continuity {
            before,
            after,
            entity_id,
        } => {
            let request = read_web_ir_continuity_request(before, after, entity_id)?;
            let result = crate::protocol::web_ir_continuity_result(&request)?;
            print_json(&result)?;
        }
        IrCommand::Canonical { input } => {
            let draft = read_web_ir(input)?;
            println!("{}", draft.to_canonical_json()?);
        }
    }
    Ok(())
}

fn read_web_ir_request(path: &Path, operation: &str) -> BrowserResult<GlassRequest> {
    let source = read_bounded_text_file(path, "Glass Web IR JSON", MAX_WEB_IR_BYTES)?;
    let draft: Value = serde_json::from_str(&source)?;
    let request = GlassRequest {
        protocol_version: GLASS_PROTOCOL_VERSION,
        request_id: format!("cli-{}", operation.replace('.', "-")),
        correlation_id: None,
        session_id: None,
        mutation_lease: None,
        operation: operation.into(),
        payload: serde_json::json!({"ir": draft}),
        deadline_ms: None,
    };
    request.validate()?;
    Ok(request)
}

fn read_web_ir_continuity_request(
    before: &Path,
    after: &Path,
    entity_id: &str,
) -> BrowserResult<GlassRequest> {
    let before_source = read_bounded_text_file(before, "Glass Web IR JSON", MAX_WEB_IR_BYTES)?;
    let after_source = read_bounded_text_file(after, "Glass Web IR JSON", MAX_WEB_IR_BYTES)?;
    let request = GlassRequest {
        protocol_version: GLASS_PROTOCOL_VERSION,
        request_id: "cli-web-ir-continuity".into(),
        correlation_id: None,
        session_id: None,
        mutation_lease: None,
        operation: WEB_IR_CONTINUITY_OPERATION.into(),
        payload: serde_json::json!({
            "before": serde_json::from_str::<Value>(&before_source)?,
            "after": serde_json::from_str::<Value>(&after_source)?,
            "entityId": entity_id,
        }),
        deadline_ms: None,
    };
    request.validate()?;
    Ok(request)
}

fn read_web_ir(path: &Path) -> BrowserResult<crate::web_ir::GlassWebIrV1> {
    let source = read_bounded_text_file(path, "Glass Web IR JSON", MAX_WEB_IR_BYTES)?;
    let ir: crate::web_ir::GlassWebIrV1 = serde_json::from_str(&source)?;
    ir.validate()?;
    Ok(ir)
}

pub(super) fn read_bounded_text_file(
    path: &Path,
    label: &str,
    max_bytes: usize,
) -> BrowserResult<String> {
    let file = std::fs::File::open(path)?;
    let max_bytes_u64 =
        u64::try_from(max_bytes).map_err(|_| "input limit exceeds the platform file size range")?;
    if file.metadata()?.len() > max_bytes_u64 {
        return Err(format!("{label} exceeds the {max_bytes}-byte input limit").into());
    }
    let read_limit = max_bytes_u64.saturating_add(1);
    let mut source = String::new();
    file.take(read_limit).read_to_string(&mut source)?;
    if source.len() > max_bytes {
        return Err(format!("{label} exceeds the {max_bytes}-byte input limit").into());
    }
    Ok(source)
}

fn explain_task(
    task: &crate::task_protocol::GlassTask,
    plan: &crate::task_compiler::TaskExecutionPlan,
) -> BrowserResult<String> {
    let task_name = serde_json::to_string(&task.task)?
        .trim_matches('"')
        .to_owned();
    let risk = serde_json::to_string(&task.risk)?
        .trim_matches('"')
        .to_owned();
    let steps = plan
        .steps
        .iter()
        .map(|step| {
            let operation = serde_json::to_string(&step.operation)
                .expect("task plan operations are always serializable")
                .trim_matches('"')
                .to_owned();
            let inputs = if step.input_names.is_empty() {
                String::new()
            } else {
                format!(
                    " inputNames={}",
                    serde_json::to_string(&step.input_names)
                        .expect("task input names are always serializable")
                )
            };
            format!(
                "  {}. {}{} confirmationRequired={}",
                step.ordinal, operation, inputs, step.requires_confirmation
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(format!(
        "task: {task_name}\nscope: {}\nrisk: {risk}\nconfirmationRequired: {}\nsteps:\n{steps}\npostconditions: {}\n",
        serde_json::to_string(&task.scope)?,
        plan.confirmation_required,
        serde_json::to_string(&plan.postconditions)?
    ))
}

fn dispatch_workflow_authoring(action: &WorkflowAuthoringCommand) -> BrowserResult<()> {
    match action {
        WorkflowAuthoringCommand::Templates { name, output } => {
            let names = [
                "account-search",
                "checkout-submit",
                "profile-update",
                "report-download",
                "support-ticket",
            ];
            let Some(name) = name else {
                print_json(&names)?;
                return Ok(());
            };
            let source = workflow_template(name)
                .ok_or_else(|| format!("unknown workflow template: {name}"))?;
            let document = compile_workflow(source, WorkflowAuthoringFormat::Yaml)?;
            if document
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == WorkflowDiagnosticSeverity::Error)
            {
                return Err(format!("workflow template {name} failed compilation").into());
            }
            if let Some(output) = output {
                std::fs::write(output, source)?;
            } else {
                print!("{source}");
            }
        }
        WorkflowAuthoringCommand::Init { name, output } => {
            let template = match name.as_str() {
                "search" => "account-search",
                "form-submit" => "checkout-submit",
                "paginated-extraction" => "report-download",
                "authenticated-session" => "profile-update",
                "dialog-and-download" => "support-ticket",
                _ => return Err(format!("unknown workflow starter: {name}").into()),
            };
            let source = workflow_template(template)
                .ok_or_else(|| format!("missing workflow starter: {template}"))?;
            let document = compile_workflow(source, WorkflowAuthoringFormat::Yaml)?;
            if document
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == WorkflowDiagnosticSeverity::Error)
            {
                return Err(format!("workflow starter {name} failed compilation").into());
            }
            if let Some(output) = output {
                std::fs::write(output, source)?;
            } else {
                print!("{source}");
            }
        }
        WorkflowAuthoringCommand::Compile { input, output } => {
            let source =
                read_bounded_text_file(input, "workflow source", MAX_WORKFLOW_SOURCE_BYTES)?;
            let document = compile_workflow(&source, authoring_format(input))?;
            if let Some(output) = output {
                std::fs::write(output, &document.canonical_json)?;
                println!("compiled workflow to {}", output.display());
            } else {
                println!("{}", document.canonical_json);
            }
            if document
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == WorkflowDiagnosticSeverity::Error)
            {
                return Err("workflow compilation produced error diagnostics".into());
            }
        }
        WorkflowAuthoringCommand::Format { input, output } => {
            let source =
                read_bounded_text_file(input, "workflow source", MAX_WORKFLOW_SOURCE_BYTES)?;
            let document = compile_workflow(&source, authoring_format(input))?;
            let formatted = format_workflow_yaml(&document.definition)?;
            if let Some(output) = output {
                std::fs::write(output, formatted)?;
                println!("formatted workflow to {}", output.display());
            } else {
                print!("{formatted}");
            }
        }
        WorkflowAuthoringCommand::Preview { input } => {
            let source =
                read_bounded_text_file(input, "workflow source", MAX_WORKFLOW_SOURCE_BYTES)?;
            let document = compile_workflow(&source, authoring_format(input))?;
            let preview = preview_workflow(&document.definition)?;
            print_json(&serde_json::json!({
                "preview": preview,
                "diagnostics": document.diagnostics,
            }))?;
        }
        WorkflowAuthoringCommand::Diff { before, after } => {
            let before_source =
                read_bounded_text_file(before, "workflow source", MAX_WORKFLOW_SOURCE_BYTES)?;
            let after_source =
                read_bounded_text_file(after, "workflow source", MAX_WORKFLOW_SOURCE_BYTES)?;
            let before_document = compile_workflow(&before_source, authoring_format(before))?;
            let after_document = compile_workflow(&after_source, authoring_format(after))?;
            let diff = diff_workflows(&before_document.definition, &after_document.definition)?;
            print_json(&serde_json::json!({
                "diff": diff,
                "beforeDiagnostics": before_document.diagnostics,
                "afterDiagnostics": after_document.diagnostics,
            }))?;
        }
        WorkflowAuthoringCommand::Record { input, output } => {
            let value = read_json_input(input.as_ref())?;
            let session: WorkflowRecordingSession = serde_json::from_value(value)?;
            let draft = record_semantic_events(session)?;
            let serialized = serde_json::to_string_pretty(&draft)?;
            if let Some(output) = output {
                std::fs::write(output, serialized)?;
                println!("recorded workflow draft to {}", output.display());
            } else {
                println!("{serialized}");
            }
        }
        WorkflowAuthoringCommand::Validate { input } => {
            let source =
                read_bounded_text_file(input, "workflow source", MAX_WORKFLOW_SOURCE_BYTES)?;
            let document = compile_workflow(&source, authoring_format(input))?;
            print_json(&document)?;
        }
        WorkflowAuthoringCommand::Lint {
            input,
            warnings_as_errors,
        } => {
            let source =
                read_bounded_text_file(input, "workflow source", MAX_WORKFLOW_SOURCE_BYTES)?;
            let document = compile_workflow(&source, authoring_format(input))?;
            let failed = document.diagnostics.iter().any(|diagnostic| {
                diagnostic.severity == WorkflowDiagnosticSeverity::Error
                    || (*warnings_as_errors
                        && diagnostic.severity == WorkflowDiagnosticSeverity::Warning)
            });
            print_json(&document.diagnostics)?;
            if failed {
                return Err("workflow lint failed".into());
            }
        }
    }
    Ok(())
}

fn authoring_format(path: &std::path::Path) -> WorkflowAuthoringFormat {
    if path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
    {
        WorkflowAuthoringFormat::Json
    } else {
        WorkflowAuthoringFormat::Yaml
    }
}

fn workflow_template(name: &str) -> Option<&'static str> {
    Some(match name {
        "account-search" => include_str!("templates/account-search.yaml"),
        "checkout-submit" => include_str!("templates/checkout-submit.yaml"),
        "profile-update" => include_str!("templates/profile-update.yaml"),
        "report-download" => include_str!("templates/report-download.yaml"),
        "support-ticket" => include_str!("templates/support-ticket.yaml"),
        _ => return None,
    })
}
async fn run_command(
    session: &CdpBrowserSession,
    command: &Commands,
    response_mode: ResponseMode,
) -> BrowserResult<()> {
    match command {
        Commands::Certify {
            action:
                CertifyCommand::Run {
                    scenario,
                    fixture,
                    url,
                    workflow_root,
                    inputs,
                    output,
                },
        } => {
            dispatch_certify_run(
                session,
                scenario,
                fixture,
                url,
                workflow_root,
                inputs.as_deref(),
                output.as_deref(),
            )
            .await?;
        }
        Commands::Task {
            action:
                TaskCommand::Execute {
                    input,
                    expected_revision,
                    confirm,
                },
        } => {
            let request = read_task_execution_request(input, *expected_revision, *confirm)?;
            let payload = request.decode_task_execute()?;
            let result = session
                .execute_task(&payload.task, payload.expected_revision, payload.confirmed)
                .await?;
            print_json_mode(&result, response_mode)?;
        }
        Commands::Snapshot {
            action: SnapshotCommand::Create,
        } => {
            let observation = session
                .semantic_observe(SemanticObservationLevel::Structured)
                .await?;
            let snapshot = crate::browser::session::SessionSnapshot::from_observation(
                session.profile.clone(),
                observation,
            );
            let store = SessionSnapshotStore::new(
                crate::browser::session::default_session_snapshot_path(&session.profile),
            );
            store.save(&snapshot)?;
            print_json(&snapshot)?;
        }
        Commands::Update { .. }
        | Commands::Capabilities
        | Commands::Daemon { .. }
        | Commands::Doctor { .. }
        | Commands::Logs { .. }
        | Commands::McpConfig { .. }
        | Commands::Result { .. }
        | Commands::Certify { .. }
        | Commands::Knowledge { .. }
        | Commands::Snapshot { .. }
        | Commands::Workspace { .. }
        | Commands::Project { .. }
        | Commands::Agent { .. }
        | Commands::Harness { .. }
        | Commands::Memory { .. }
        | Commands::Surfaces { .. }
        | Commands::Backend { .. }
        | Commands::Replay { .. } => {
            unreachable!("offline commands are handled before browser startup")
        }
        Commands::Task {
            action: TaskCommand::Validate { .. } | TaskCommand::Compile { .. },
        } => unreachable!("offline task commands are handled before browser startup"),
        Commands::Navigate {
            url,
            timeout_ms,
            expected_revision,
        } => {
            if let Some(expected_revision) = expected_revision {
                print_json(
                    &session
                        .navigate_with_revision(
                            url,
                            Duration::from_millis(*timeout_ms),
                            *expected_revision,
                        )
                        .await?,
                )?;
            } else if *timeout_ms == 20_000 {
                // The typed adapter contract currently carries URL only;
                // retain the direct deadline path for custom timeouts.
                let backend = CdpSessionBackend::new(session)?;
                let dispatcher = BrowserBackendDispatcher::new(&backend);
                dispatcher
                    .navigate(NavigationRequest { url: url.clone() })
                    .await?;
                print_json(&session.page_info().await?)?;
            } else {
                let page = session
                    .navigate_with_deadline(url, Duration::from_millis(*timeout_ms))
                    .await?;
                print_json(&page)?;
            }
        }
        Commands::Recover { .. } => {
            return Err("recover is only available with --browser-runtime native".into());
        }
        Commands::Click {
            target,
            expected_revision,
            alt,
            control,
            meta,
            shift,
        } => {
            if *alt || *control || *meta || *shift {
                return Err("modifier-aware clicks require the native browser runtime".into());
            }
            if let Some(expected_revision) = expected_revision {
                print_json(
                    &session
                        .click_with_revision(target, *expected_revision)
                        .await?,
                )?;
            } else {
                print_json(&session.click(target).await?)?;
            }
        }
        Commands::Preflight { target, action } => {
            print_json(&session.preflight_with_action(target, *action).await)?;
        }
        Commands::ClickAt {
            x,
            y,
            alt,
            control,
            meta,
            shift,
        } => {
            if *alt || *control || *meta || *shift {
                return Err("modifier-aware clicks require the native browser runtime".into());
            }
            print_json(&session.click_at(*x, *y).await?)?;
        }
        Commands::ClickExpectPopup {
            target,
            expected_revision,
        } => {
            print_json(
                &session
                    .click_expect_popup_with_revision(target, *expected_revision)
                    .await?,
            )?;
        }
        Commands::DoubleClick {
            target,
            expected_revision,
        } => {
            print_json(
                &session
                    .double_click_with_revision(target, *expected_revision)
                    .await?,
            )?;
        }
        Commands::Hover { target } => print_json(&session.hover(target).await?)?,
        Commands::Drag {
            source,
            destination,
            expected_revision,
        } => {
            print_json(
                &session
                    .drag_with_revision(source, destination, *expected_revision)
                    .await?,
            )?;
        }
        Commands::Type {
            text,
            target,
            expected_revision,
        } => {
            print_json(
                &session
                    .type_text_with_expected_revision(text, target.as_deref(), *expected_revision)
                    .await?,
            )?;
        }
        Commands::Key {
            key,
            expected_revision,
        } => print_json(
            &session
                .key_press_with_revision(key, *expected_revision)
                .await?,
        )?,
        Commands::KeyDown {
            key,
            expected_revision,
        } => print_json(
            &session
                .key_down_with_revision(key, *expected_revision)
                .await?,
        )?,
        Commands::KeyUp {
            key,
            expected_revision,
        } => print_json(
            &session
                .key_up_with_revision(key, *expected_revision)
                .await?,
        )?,
        Commands::Shortcut {
            shortcut,
            expected_revision,
        } => print_json(
            &session
                .shortcut_with_revision(shortcut, *expected_revision)
                .await?,
        )?,
        Commands::Clear {
            target,
            expected_revision,
        } => print_json(
            &session
                .clear_with_revision(target, *expected_revision)
                .await?,
        )?,
        Commands::Check {
            target,
            expected_revision,
        } => print_json(
            &session
                .check_with_revision(target, *expected_revision)
                .await?,
        )?,
        Commands::Uncheck {
            target,
            expected_revision,
        } => print_json(
            &session
                .uncheck_with_revision(target, *expected_revision)
                .await?,
        )?,
        Commands::Select {
            target,
            value,
            expected_revision,
        } => {
            print_json(
                &session
                    .select_option_with_revision(target, value, *expected_revision)
                    .await?,
            )?;
        }
        Commands::Upload {
            target,
            files,
            expected_revision,
        } => {
            print_json(
                &session
                    .upload_files_with_revision(target, files, *expected_revision)
                    .await?,
            )?;
        }
        Commands::Screenshot {
            output,
            format,
            quality,
            scale,
            full_page,
            clip,
            target,
        } => {
            let output = session
                .policy()
                .require_output_path(std::path::Path::new(output))?;
            let capture = session
                .capture_visual(&VisualCaptureOptions {
                    format: *format,
                    quality: *quality,
                    scale: *scale,
                    clip: *clip,
                    full_page: *full_page,
                    target: target.clone(),
                })
                .await?;
            let mut source = base64::read::DecoderReader::new(
                capture.data.as_bytes(),
                &base64::engine::general_purpose::STANDARD,
            );
            let mut file = std::fs::File::create(&output)?;
            std::io::copy(&mut source, &mut file)?;
            println!("wrote {}", output.display());
            print_json(&capture.metadata)?;
        }
        Commands::Text => println!("{}", session.text().await?),
        Commands::Dom => print_json(&session.deep_dom().await?)?,
        Commands::Observe {
            deep_dom,
            screenshot,
            form_values,
            semantic_level,
            region,
        } => {
            if let Some(level_name) = semantic_level {
                if *deep_dom || *screenshot || *form_values {
                    return Err(
                        "semantic observation cannot be combined with deep DOM, screenshot, or form values"
                            .into(),
                    );
                }
                let level = parse_semantic_level(level_name)?;
                if let Some(region_id) = region {
                    let page = session.semantic_observe(level).await?;
                    print_json(
                        &session
                            .semantic_expand_region(region_id, page.revision, level)
                            .await?,
                    )?;
                } else {
                    print_json(&session.semantic_observe(level).await?)?;
                }
                return Ok(());
            }
            let context = match (*deep_dom, *screenshot, *form_values) {
                (false, false, false) => session.observe().await?,
                (true, false, false) => session.observe_with_dom().await?,
                (false, true, false) => session.observe_with_screenshot().await?,
                (true, true, false) => session.observe_with_dom_and_screenshot().await?,
                (false, false, true) => session.observe_with_form_values().await?,
                _ => return Err("form values can only be combined with compact observe".into()),
            };
            print_json_mode(&context, response_mode)?;
        }
        Commands::InspectPage => print_json_mode(&session.inspect_page().await?, response_mode)?,
        Commands::FindTarget { input } => {
            let request = SemanticIntentRequest::from_json(&serde_json::to_string(
                &read_json_input(Some(input))?,
            )?)?;
            print_json_mode(&session.find_target(&request).await?, response_mode)?;
        }
        Commands::ActAndVerify {
            input,
            predicate,
            timeout_ms,
        } => {
            let request = SemanticIntentExecutionRequest::from_json(&serde_json::to_string(
                &read_json_input(Some(input))?,
            )?)?;
            let predicate = predicate
                .as_deref()
                .map(serde_json::from_str::<VerificationPredicate>)
                .transpose()?;
            print_json_mode(
                &session
                    .act_and_verify(&request, predicate, Duration::from_millis(*timeout_ms))
                    .await?,
                response_mode,
            )?;
        }
        Commands::ExtractStructured { input } => {
            let request: StructuredExtractionRequest =
                serde_json::from_value(read_json_input(Some(input))?)?;
            print_json_mode(&session.extract_structured(&request).await?, response_mode)?;
        }
        Commands::ExtractWebIr { input } => {
            let request = read_extraction_request(input.as_ref())?;
            print_json_mode(&session.extract_web_ir(&request).await?, response_mode)?;
        }
        Commands::RecoverRun { execution_id } => {
            print_json_mode(&session.recover_run(execution_id)?, response_mode)?;
        }
        Commands::Scroll {
            dx,
            dy,
            expected_revision,
        } => {
            print_json(
                &session
                    .scroll_with_revision(*dx, *dy, *expected_revision)
                    .await?,
            )?;
        }
        Commands::Wait {
            condition,
            timeout_ms,
        } => {
            print_json(
                &session
                    .wait(
                        WaitCondition::parse(condition)?,
                        Duration::from_millis(*timeout_ms),
                    )
                    .await?,
            )?;
        }
        Commands::Diagnostics { duration_ms } => print_json(
            &session
                .diagnostics(Duration::from_millis(*duration_ms))
                .await?,
        )?,
        Commands::AcceptDialog => {
            session.accept_dialog().await?;
            print_json(&serde_json::json!({"dialog": "accepted"}))?;
        }
        Commands::DismissDialog => {
            session.dismiss_dialog().await?;
            print_json(&serde_json::json!({"dialog": "dismissed"}))?;
        }
        Commands::DismissConsent => print_json(&session.dismiss_consent().await?)?,
        Commands::Download {
            destination,
            timeout_ms,
        } => print_json(
            &session
                .wait_for_download(destination, Duration::from_millis(*timeout_ms))
                .await?,
        )?,
        Commands::Targets => print_json(&session.list_targets().await?)?,
        Commands::ArchiveTargets { output } => {
            let targets = session.list_targets().await?;
            let target_count = targets.len();
            let archive = target_archive(&targets)?;
            let bytes = serde_json::to_vec_pretty(&archive)?;
            if let Some(output) = output {
                let path = session.policy().require_output_path(output)?;
                if path.is_dir() {
                    return Err("target archive output must name a file".into());
                }
                tokio::fs::write(&path, &bytes).await?;
                print_json(&serde_json::json!({
                    "schemaVersion": "glass.target-archive.v1",
                    "targetCount": target_count,
                    "output": path,
                }))?;
            } else {
                print_json(&archive)?;
            }
        }
        Commands::NewTarget { url } => print_json(&session.create_target(url).await?)?,
        Commands::SelectTarget { id } => print_json(&session.select_target(id).await?)?,
        Commands::CloseTarget { id } => {
            session.close_target(id).await?;
            print_json(&serde_json::json!({"closed": id}))?;
        }
        Commands::Frames => print_json(&session.list_frames().await?)?,
        Commands::SelectFrame { id } => print_json(&session.select_frame(id).await?)?,
        Commands::Evaluate { expression } => {
            print_json(&session.evaluate(expression).await?)?;
        }
        Commands::Cookies => print_json(&session.cookies().await?)?,
        Commands::ExportCookies { output } => {
            let output = session.policy().require_output_path(output)?;
            let cookies = session.cookies().await?;
            let bytes = serde_json::to_vec_pretty(&cookies)?;
            tokio::fs::write(&output, bytes).await?;
            println!("cookies exported to {}", output.display());
        }
        Commands::ImportCookies { input } => {
            const MAX_COOKIE_FILE_BYTES: u64 = 512 * 1024;
            let input = session.policy().require_existing_path(input)?;
            let metadata = tokio::fs::metadata(&input).await?;
            if metadata.len() > MAX_COOKIE_FILE_BYTES {
                return Err(format!(
                    "cookie file exceeds the {}-byte limit",
                    MAX_COOKIE_FILE_BYTES
                )
                .into());
            }
            let bytes = tokio::fs::read(&input).await?;
            let cookies: Vec<Cookie> = serde_json::from_slice(&bytes)?;
            session.set_cookies(&cookies).await?;
            println!("{} cookies imported", cookies.len());
        }
        Commands::Pdf { output, background } => {
            let output = session
                .policy()
                .require_output_path(std::path::Path::new(output))?;
            let mut opts = PdfOptions::letter();
            if *background {
                opts.print_background = Some(true);
            }
            let data = session.print_to_pdf(&opts).await?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(&data)?;
            tokio::fs::write(&output, &bytes).await?;
            println!("PDF saved to {} ({} bytes)", output.display(), bytes.len());
        }
        Commands::FillForm {
            fields,
            expected_revision,
        } => {
            let parsed: Vec<serde_json::Value> = serde_json::from_str(fields)?;
            let field_refs: Vec<(String, String)> = parsed
                .iter()
                .map(|v| {
                    (
                        v["target"].as_str().unwrap_or("").to_string(),
                        v["value"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect();
            let field_slices: Vec<(&str, &str)> = field_refs
                .iter()
                .map(|(t, v)| (t.as_str(), v.as_str()))
                .collect();
            print_json(
                &session
                    .fill_form_with_expected_revision(&field_slices, *expected_revision)
                    .await?,
            )?;
        }
        Commands::Batch {
            input,
            atomic,
            mode,
            expected_revision,
        } => {
            let payload = read_json_input(input.as_ref())?;
            let steps_value = payload.get("steps").cloned().unwrap_or(payload);
            let steps: Vec<BatchStep> = serde_json::from_value(steps_value)
                .map_err(|error| format!("invalid batch document: {error}"))?;
            print_json(
                &session
                    .run_batch_with_mode(&steps, *atomic, *mode, *expected_revision)
                    .await?,
            )?;
        }
        Commands::Script { input } => {
            let payload = read_json_input(input.as_ref())?;
            let steps_value = payload.get("steps").cloned().unwrap_or(payload);
            let steps: Vec<BatchStep> = serde_json::from_value(steps_value)
                .map_err(|error| format!("invalid script document: {error}"))?;
            print_json(
                &session
                    .run_batch_with_mode(&steps, false, BatchMode::Unguarded, None)
                    .await?,
            )?;
        }
        Commands::Workflow {
            action: None,
            input,
        } => {
            let payload = read_json_input(input.as_ref())?;
            let workflow_value = payload
                .get("workflow")
                .cloned()
                .unwrap_or_else(|| payload.clone());
            let inputs_value = payload
                .get("inputs")
                .cloned()
                .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
            let workflow = WorkflowDefinition::from_value(workflow_value)
                .map_err(|error| format!("invalid workflow: {error}"))?;
            let inputs: BTreeMap<String, Value> = serde_json::from_value(inputs_value)
                .map_err(|error| format!("invalid workflow inputs: {error}"))?;
            print_json(&session.run_workflow(&workflow, &inputs).await?)?;
        }
        Commands::Workflow {
            action: Some(_), ..
        } => unreachable!("offline workflow authoring commands are handled before browser startup"),
        Commands::WorkflowResume {
            workflow,
            checkpoint,
            inputs,
        } => {
            let workflow = WorkflowDefinition::from_value(read_json_input(Some(workflow))?)
                .map_err(|error| format!("invalid workflow: {error}"))?;
            let checkpoint: WorkflowCheckpoint =
                serde_json::from_value(read_json_input(Some(checkpoint))?)
                    .map_err(|error| format!("invalid workflow checkpoint: {error}"))?;
            let inputs: BTreeMap<String, Value> = match inputs {
                Some(path) => serde_json::from_value(read_json_input(Some(path))?)
                    .map_err(|error| format!("invalid workflow inputs: {error}"))?,
                None => BTreeMap::new(),
            };
            print_json(
                &session
                    .resume_workflow(&workflow, &inputs, &checkpoint)
                    .await?,
            )?;
        }
        Commands::ResolveIntent { input } => {
            let request = SemanticIntentRequest::from_json(&serde_json::to_string(
                &read_json_input(input.as_ref())?,
            )?)?;
            print_json(&session.resolve_intent(&request).await?)?;
        }
        Commands::ExecuteIntent { input } => {
            let execution = SemanticIntentExecutionRequest::from_json(&serde_json::to_string(
                &read_json_input(input.as_ref())?,
            )?)?;
            print_json(&session.execute_intent(&execution).await?)?;
        }
        Commands::Verify {
            predicate,
            timeout_ms,
        } => {
            let predicate: VerificationPredicate = serde_json::from_str(predicate)
                .map_err(|error| format!("invalid verification predicate: {error}"))?;
            print_json(
                &session
                    .verify(predicate, Duration::from_millis(*timeout_ms))
                    .await?,
            )?;
        }
        Commands::ReconcileRefs {
            from_revision,
            hints,
            scope,
            refs,
        } => {
            let options = ReconciliationOptions {
                hints: hints
                    .iter()
                    .map(|hint| Locator::parse(hint))
                    .collect::<BrowserResult<Vec<_>>>()?,
                scope_ref: scope.clone(),
            };
            print_json(
                &session
                    .reconcile_references_with_options(*from_revision, refs, &options)
                    .await?,
            )?;
        }
        Commands::ObserveDelta => {
            print_json(&session.observe_delta().await?)?;
        }
        Commands::Checkpoint { action } => match action {
            CheckpointCommand::Export => print_json(&session.export_checkpoint().await?)?,
            CheckpointCommand::Import { input } => {
                let checkpoint: CheckpointV1 =
                    serde_json::from_value(read_json_input(input.as_ref())?)
                        .map_err(|error| format!("invalid checkpoint: {error}"))?;
                session.import_checkpoint(&checkpoint).await?;
                print_json(&serde_json::json!({"status": "checkpoint_imported"}))?;
            }
        },
        Commands::ClipboardRead => {
            let text = session.clipboard_read().await?;
            println!("{text}");
        }
        Commands::ClipboardWrite { text } => {
            session.clipboard_write(text).await?;
            println!("Text written to clipboard");
        }
        Commands::SmokeSites { .. } => {
            unreachable!("handled before starting a browser session")
        }
        Commands::Tui
        | Commands::Browser { .. }
        | Commands::Session { .. }
        | Commands::Help { .. }
        | Commands::Ir { .. }
        | Commands::InstallChromium { .. }
        | Commands::Profiles { .. }
        | Commands::DeleteProfile { .. } => {
            unreachable!("handled before starting a browser session")
        }
    }
    Ok(())
}

fn parse_semantic_level(value: &str) -> BrowserResult<SemanticObservationLevel> {
    match value {
        "summary" => Ok(SemanticObservationLevel::Summary),
        "interactive" => Ok(SemanticObservationLevel::Interactive),
        "structured" => Ok(SemanticObservationLevel::Structured),
        "detailed" => Ok(SemanticObservationLevel::Detailed),
        "raw" => Ok(SemanticObservationLevel::Raw),
        _ => Err("expected summary, interactive, structured, detailed, or raw".into()),
    }
}

const MAX_EXPERIENCE_INPUT_BYTES: u64 = 4 * 1024 * 1024;

fn read_json_input(path: Option<&std::path::PathBuf>) -> BrowserResult<serde_json::Value> {
    let mut input = String::new();
    match path {
        Some(path) if path.as_os_str() == "-" => {
            std::io::stdin()
                .take(MAX_EXPERIENCE_INPUT_BYTES + 1)
                .read_to_string(&mut input)
                .map_err(|error| format!("could not read JSON input from stdin: {error}"))?;
        }
        Some(path) => {
            let text = path.to_string_lossy();
            if text.trim_start().starts_with('{') || text.trim_start().starts_with('[') {
                return Err(
                    "JSON input expects a file path; omit the path or use '-' to read stdin".into(),
                );
            }
            let file = std::fs::File::open(path).map_err(|error| {
                format!("could not read JSON input '{}': {error}", path.display())
            })?;
            if file.metadata()?.len() > MAX_EXPERIENCE_INPUT_BYTES {
                return Err(format!(
                    "JSON input exceeds the {}-byte bound",
                    MAX_EXPERIENCE_INPUT_BYTES
                )
                .into());
            }
            file.take(MAX_EXPERIENCE_INPUT_BYTES + 1)
                .read_to_string(&mut input)
                .map_err(|error| {
                    format!("could not read JSON input '{}': {error}", path.display())
                })?;
        }
        None => {
            std::io::stdin()
                .take(MAX_EXPERIENCE_INPUT_BYTES + 1)
                .read_to_string(&mut input)
                .map_err(|error| format!("could not read JSON input from stdin: {error}"))?;
        }
    };
    if input.len() as u64 > MAX_EXPERIENCE_INPUT_BYTES {
        return Err(format!(
            "JSON input exceeds the {}-byte bound",
            MAX_EXPERIENCE_INPUT_BYTES
        )
        .into());
    }
    serde_json::from_str(&input).map_err(|error| format!("invalid JSON input: {error}").into())
}

fn read_extraction_request(path: Option<&std::path::PathBuf>) -> BrowserResult<ExtractionRequest> {
    let request = match path {
        Some(path) => serde_json::from_value(read_json_input(Some(path))?)?,
        None => ExtractionRequest::default_document(),
    };
    request.validate()?;
    Ok(request)
}

pub fn policy_from_cli(cli: &Cli) -> BrowserResult<BrowserPolicy> {
    let mut policy = BrowserPolicy::new(
        cli.policy,
        std::env::current_dir()?,
        cli.policy_allow.iter().copied(),
        cli.policy_confirm.iter().copied(),
    )?
    .with_host_rules(
        cli.policy_allow_host.iter().cloned(),
        cli.policy_deny_host.iter().cloned(),
    )?
    .with_confirmation_tokens(cli.policy_confirm_once.iter().copied())?;
    policy.set_target_session_mode(cli.isolate_target, cli.target_control_only);
    Ok(policy)
}

async fn run_prompt(
    session: &CdpBrowserSession,
    prompt: &str,
    response_mode: ResponseMode,
) -> BrowserResult<()> {
    let trimmed = prompt.trim();
    let lower = trimmed.to_lowercase();

    for prefix in ["navigate to ", "go to ", "open "] {
        if lower.starts_with(prefix) {
            let page = session.navigate(trimmed[prefix.len()..].trim()).await?;
            print_json_mode(&page, response_mode)?;
            return Ok(());
        }
    }
    if let Some(rest) = lower.strip_prefix("click ") {
        let target = &trimmed[trimmed.len() - rest.len()..];
        print_json_mode(
            &session.click(target.trim_matches('"')).await?,
            response_mode,
        )?;
        return Ok(());
    }
    if let Some(rest) = lower.strip_prefix("double click ") {
        let target = &trimmed[trimmed.len() - rest.len()..];
        print_json_mode(
            &session.double_click(target.trim_matches('"')).await?,
            response_mode,
        )?;
        return Ok(());
    }
    if let Some(rest) = lower.strip_prefix("type ") {
        let text = &trimmed[trimmed.len() - rest.len()..];
        print_json_mode(
            &session.type_text(text.trim_matches('"'), None).await?,
            response_mode,
        )?;
        return Ok(());
    }
    if lower.starts_with("screenshot") {
        let output = trimmed
            .split_once(char::is_whitespace)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
            .unwrap_or("screenshot.png");
        let output = session
            .policy()
            .require_output_path(std::path::Path::new(output))?;
        std::fs::write(&output, session.screenshot_png().await?)?;
        println!("wrote {}", output.display());
        return Ok(());
    }
    if matches!(
        lower.as_str(),
        "text" | "get text" | "page text" | "get content"
    ) {
        println!("{}", session.text().await?);
        return Ok(());
    }
    if matches!(lower.as_str(), "dom" | "snapshot" | "get dom") {
        print_json_mode(&session.deep_dom().await?, response_mode)?;
        return Ok(());
    }
    if matches!(lower.as_str(), "observe" | "context") {
        print_json_mode(&session.observe().await?, response_mode)?;
        return Ok(());
    }

    print_json_mode(&session.evaluate(trimmed).await?, response_mode)?;
    Ok(())
}

const MAX_TARGET_ARCHIVE_BYTES: usize = 64 * 1024;

fn target_archive<T: Serialize>(targets: &[T]) -> BrowserResult<Value> {
    let archive = serde_json::json!({
        "schemaVersion": "glass.target-archive.v1",
        "targets": targets,
    });
    if serde_json::to_vec(&archive)?.len() > MAX_TARGET_ARCHIVE_BYTES {
        return Err("target archive exceeds the 64 KiB output bound".into());
    }
    Ok(archive)
}
fn print_json_mode<T: Serialize + ?Sized>(value: &T, mode: ResponseMode) -> BrowserResult<()> {
    let value = serde_json::to_value(value)?;
    let projected = project_and_store(value, mode, "cli", default_result_store_path())?;
    if CLI_JSON_OUTPUT.load(Ordering::Relaxed) || !std::io::stdout().is_terminal() {
        println!("{}", compact_json(&projected)?);
    } else {
        print_human_browser_result(current_browser_command(), &projected);
    }
    Ok(())
}

pub fn print_cli_result<T: Serialize + ?Sized>(value: &T) -> BrowserResult<()> {
    print_json(value)
}

fn print_json<T: Serialize + ?Sized>(value: &T) -> BrowserResult<()> {
    if CLI_JSON_OUTPUT.load(Ordering::Relaxed) || !std::io::stdout().is_terminal() {
        println!("{}", compact_json(value)?);
    } else {
        let value = serde_json::to_value(value)?;
        print_human_browser_result(current_browser_command(), &value);
    }
    Ok(())
}

fn current_browser_command() -> String {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    let roots = [
        "navigate",
        "recover",
        "click",
        "preflight",
        "click-at",
        "click-expect-popup",
        "double-click",
        "hover",
        "drag",
        "type",
        "key",
        "key-down",
        "key-up",
        "shortcut",
        "clear",
        "check",
        "uncheck",
        "select",
        "upload",
        "screenshot",
        "text",
        "dom",
        "observe",
        "inspect-page",
        "smoke-sites",
        "find-target",
        "act-and-verify",
        "extract-structured",
        "extract-web-ir",
        "recover-run",
        "scroll",
        "wait",
        "diagnostics",
        "accept-dialog",
        "dismiss-dialog",
        "dismiss-consent",
        "download",
        "targets",
        "archive-targets",
        "new-target",
        "select-target",
        "close-target",
        "frames",
        "select-frame",
        "evaluate",
        "cookies",
        "export-cookies",
        "import-cookies",
        "pdf",
        "fill-form",
        "batch",
        "script",
        "workflow",
        "task",
        "ir",
        "workflow-resume",
        "resolve-intent",
        "execute-intent",
        "verify",
        "reconcile-refs",
        "observe-delta",
        "checkpoint",
        "snapshot",
        "clipboard-read",
        "clipboard-write",
        "agent",
        "session",
        "profiles",
        "knowledge",
        "result",
        "doctor",
        "logs",
        "daemon",
        "capabilities",
        "certify",
        "workspace",
        "backend",
        "surfaces",
        "replay",
        "mcp-config",
        "update",
        "install-chromium",
    ];
    let value_options = [
        "--policy",
        "--policy-allow",
        "--policy-confirm",
        "--policy-confirm-once",
        "--policy-allow-host",
        "--policy-deny-host",
        "--profile",
        "--session",
        "--target-id",
        "--frame-id",
        "--port",
        "--viewport",
        "--interaction",
        "--chrome-path",
        "--browser-runtime",
        "--browser-endpoint",
        "--tui-layout",
        "--tui-transport",
        "--tui-graphics",
        "--tui-rtt-ms",
        "--tui-throughput-mbps",
        "--tui-live",
        "--tui-live-backend",
        "--tui-live-quality",
        "--tui-live-fit",
        "--knowledge-store",
        "--response-mode",
    ];
    let mut index = 0;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        if value_options.contains(&argument) {
            index += 2;
            continue;
        }
        if argument.starts_with('-') {
            index += 1;
            continue;
        }
        if roots.contains(&argument) {
            break;
        }
        index += 1;
    }
    if index == arguments.len() {
        return "Browser command".into();
    }
    let root = arguments[index].as_str();
    let child = arguments.get(index + 1).filter(|arg| {
        matches!(
            (root, arg.as_str()),
            ("session", "start" | "status" | "stop" | "open")
                | (
                    "workflow",
                    "compile"
                        | "format"
                        | "preview"
                        | "diff"
                        | "record"
                        | "validate"
                        | "lint"
                        | "templates"
                        | "init"
                )
                | ("task", "validate" | "compile" | "execute")
                | (
                    "ir",
                    "validate" | "inspect" | "diff" | "continuity" | "canonical"
                )
                | ("checkpoint", "export" | "import")
                | ("snapshot", "create" | "list" | "inspect" | "diff" | "purge")
                | ("profiles", "list" | "create" | "delete")
                | (
                    "knowledge",
                    "list"
                        | "show"
                        | "explain"
                        | "stats"
                        | "export"
                        | "import"
                        | "invalidate"
                        | "purge"
                )
                | ("result", "show" | "purge")
                | (
                    "daemon",
                    "start" | "status" | "stop" | "doctor" | "logs" | "acknowledge-recovery"
                )
                | (
                    "workspace",
                    "list" | "inspect" | "suspend" | "resume" | "delete"
                )
                | ("backend", "status" | "capabilities" | "test")
                | ("surfaces", "inspect" | "coverage")
                | ("replay", "inspect" | "diff" | "attach")
                | (
                    "certify",
                    "run" | "plan" | "release" | "replay" | "replay-diff"
                )
                | (
                    "agent",
                    "tool" | "tool-file" | "doctor" | "status" | "hello" | "prompt" | "steer"
                )
        )
    });
    match child {
        Some(child) => format!("{} · {}", cli_title(root), cli_title(child)),
        None => cli_title(root),
    }
}

fn cli_title(command: &str) -> String {
    let known = match command {
        "start" => "Start",
        "status" => "Status",
        "stop" => "Stop",
        "open" => "Attach command",
        "list" => "List",
        "inspect" => "Inspect",
        "create" => "Create",
        "delete" => "Delete",
        "show" => "Show",
        "explain" => "Explain",
        "stats" => "Statistics",
        "export" => "Export",
        "import" => "Import",
        "invalidate" => "Invalidate",
        "purge" => "Purge",
        "diff" => "Compare",
        "compile" => "Compile",
        "format" => "Format",
        "preview" => "Preview",
        "record" => "Record",
        "validate" => "Validate",
        "lint" => "Lint",
        "templates" => "Templates",
        "init" => "Initialize",
        "execute" => "Execute",
        "continuity" => "Continuity",
        "canonical" => "Canonical form",
        "suspend" => "Suspend",
        "resume" => "Resume",
        "coverage" => "Coverage",
        "test" => "Test",
        "attach" => "Attach",
        "run" => "Run",
        "plan" => "Plan",
        "release" => "Release",
        "replay" => "Replay",
        "replay-diff" => "Replay comparison",
        "navigate" => "Navigate",
        "observe" => "Observe",
        "text" => "Page text",
        "dom" => "DOM inspection",
        "doctor" => "Doctor",
        "logs" => "Logs",
        "agent" => "Agent",
        "session" => "Browser session",
        "profiles" => "Profiles",
        "knowledge" => "Knowledge",
        "result" => "Results",
        "click" | "click-at" | "click-expect-popup" | "double-click" | "hover" | "drag"
        | "type" | "key" | "key-down" | "key-up" | "shortcut" | "clear" | "check" | "uncheck"
        | "select" | "upload" | "scroll" | "accept-dialog" | "dismiss-dialog"
        | "dismiss-consent" => "Browser action",
        "capabilities" => "Capabilities",
        "mcp-config" => "MCP configuration",
        "update" => "Update",
        "install-chromium" => "Install Chromium",
        "smoke-sites" => "Site journeys",
        "inspect-page" => "Page inspection",
        "find-target" => "Find target",
        "act-and-verify" => "Verified action",
        "extract-structured" => "Structured extraction",
        "extract-web-ir" => "Web IR extraction",
        "recover-run" => "Run recovery",
        "diagnostics" => "Diagnostics",
        "archive-targets" => "Target archive",
        "new-target" => "New target",
        "select-target" => "Select target",
        "close-target" => "Close target",
        "frames" => "Frames",
        "select-frame" => "Select frame",
        "evaluate" => "Evaluate",
        "cookies" => "Cookies",
        "export-cookies" => "Export cookies",
        "import-cookies" => "Import cookies",
        "pdf" => "PDF export",
        "fill-form" => "Fill form",
        "batch" => "Batch actions",
        "workflow-resume" => "Resume workflow",
        "resolve-intent" => "Resolve intent",
        "execute-intent" => "Execute intent",
        "verify" => "Verify",
        "reconcile-refs" => "Reconcile references",
        "observe-delta" => "Observation changes",
        "clipboard-read" => "Clipboard read",
        "clipboard-write" => "Clipboard write",
        "daemon" => "Daemon",
        "workspace" => "Workspace",
        "backend" => "Backend",
        "surfaces" => "Surfaces",
        "certify" => "Certification",
        "task" => "Task protocol",
        "ir" => "Web IR",
        "workflow" => "Workflow",
        _ => return title_case_command(command),
    };
    known.to_owned()
}

fn title_case_command(value: &str) -> String {
    value
        .split(['-', '_'])
        .flat_map(|part| {
            let mut start = 0;
            let mut words = Vec::new();
            for (index, character) in part.char_indices() {
                if character.is_ascii_uppercase() && index > start {
                    words.push(part[start..index].to_owned());
                    start = index;
                }
            }
            if start < part.len() {
                words.push(part[start..].to_owned());
            }
            words
        })
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn append_capability_rows(value: &Value, rows: &mut Vec<(String, String)>) {
    for (key, label) in [
        ("glassVersion", "Glass version"),
        ("protocolVersion", "Protocol"),
    ] {
        if let Some(item) = value.get(key).filter(|item| !item.is_null()) {
            rows.push((label.into(), human_scalar(item)));
        }
    }
    if let Some(constraints) = value.get("constraints") {
        for (key, label) in [
            ("browserFamily", "Browser family"),
            ("platform", "Platform"),
            ("policy", "Policy"),
            ("maxSessions", "Session limit"),
        ] {
            if let Some(item) = constraints.get(key).filter(|item| !item.is_null()) {
                rows.push((label.into(), human_scalar(item)));
            }
        }
    }
    let capabilities = value.get("capabilities").and_then(Value::as_object);
    let statuses = value.get("capabilityStatuses").and_then(Value::as_object);
    if let Some(capabilities) = capabilities {
        let enabled = capabilities
            .values()
            .filter(|item| **item == Value::Bool(true))
            .count();
        rows.push((
            "Capabilities".into(),
            format!("{enabled} available · {} total", capabilities.len()),
        ));
        for (name, enabled) in capabilities {
            let state = statuses
                .and_then(|statuses| statuses.get(name))
                .and_then(Value::as_str)
                .unwrap_or(if enabled == true {
                    "available"
                } else {
                    "disabled"
                });
            rows.push((title_case_command(name), state.into()));
        }
    }
}

fn print_human_browser_result(title: String, value: &Value) {
    let status = if value["success"] == false {
        "failed"
    } else {
        value["status"].as_str().unwrap_or("complete")
    };
    let mut rows = Vec::<(String, String)>::new();
    if title == "Capabilities" {
        append_capability_rows(value, &mut rows);
    } else {
        match value {
            Value::String(body) => rows.push(("Result".into(), body.clone())),
            Value::Array(items) => {
                rows.push(("Items".into(), items.len().to_string()));
                rows.extend(
                    items
                        .iter()
                        .take(12)
                        .map(|item| ("Entry".into(), human_list_entry(item))),
                );
                if items.len() > 12 {
                    rows.push((
                        "More".into(),
                        format!("{} additional entries", items.len() - 12),
                    ));
                }
            }
            Value::Object(object) => {
                for (key, label) in [
                    ("url", "URL"),
                    ("pageUrl", "Page"),
                    ("title", "Title"),
                    ("pageTitle", "Page title"),
                    ("action", "Action"),
                    ("target", "Target"),
                    ("targetId", "Target ID"),
                    ("frameId", "Frame ID"),
                    ("revision", "Revision"),
                    ("state", "State"),
                    ("status", "Status"),
                    ("success", "Succeeded"),
                    ("message", "Message"),
                    ("reason", "Reason"),
                    ("profile", "Profile"),
                    ("engine", "Engine"),
                    ("runtime", "Runtime"),
                    ("backend", "Backend"),
                    ("name", "Name"),
                    ("id", "ID"),
                    ("count", "Count"),
                    ("durationMs", "Duration"),
                    ("bytes", "Size"),
                    ("output", "Output"),
                    ("readyState", "Document"),
                ] {
                    if let Some(value) = object.get(key).filter(|value| !value.is_null()) {
                        let display = if key == "success" {
                            if value == true { "yes" } else { "no" }.into()
                        } else {
                            human_scalar(value)
                        };
                        rows.push((label.into(), display));
                    }
                }
                for key in ["text", "summary"] {
                    if let Some(body) = object.get(key).and_then(Value::as_str)
                        && !body.trim().is_empty()
                    {
                        rows.push((
                            if key == "text" {
                                "Page content"
                            } else {
                                "Summary"
                            }
                            .into(),
                            body.into(),
                        ));
                    }
                }
                for (key, label) in [
                    ("checks", "Checks"),
                    ("items", "Items"),
                    ("targets", "Targets"),
                    ("frames", "Frames"),
                    ("records", "Records"),
                    ("results", "Results"),
                ] {
                    if let Some(items) = object.get(key).and_then(Value::as_array) {
                        rows.push((label.into(), items.len().to_string()));
                        rows.extend(items.iter().take(8).map(|item| {
                            (label.trim_end_matches('s').into(), human_list_entry(item))
                        }));
                        if items.len() > 8 {
                            rows.push(("More".into(), format!("{} additional", items.len() - 8)));
                        }
                    }
                }
            }
            _ => rows.push(("Result".into(), human_scalar(value))),
        }
    }
    if rows.is_empty() {
        rows.push(("Result".into(), "Completed".into()));
    }
    let width = glass_tui::crossterm::terminal::size()
        .map(|(width, _)| usize::from(width))
        .unwrap_or(80)
        .clamp(24, 120);
    let color = !glass_tui::theme::no_color() && std::env::var("TERM").as_deref() != Ok("dumb");
    let output = render_human_browser_result_at(&title, status, &rows, width, color);
    let _ = std::io::stdout().lock().write_all(output.as_bytes());
}

fn render_human_browser_result_at(
    title: &str,
    status: &str,
    rows: &[(String, String)],
    width: usize,
    color: bool,
) -> String {
    let refs = rows
        .iter()
        .map(|(label, value)| (label.as_str(), value.clone()))
        .collect::<Vec<_>>();
    glass_tui::cli::report("Glass", title, status, &refs, width, color)
}

fn human_scalar(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Bool(value) => if *value { "yes" } else { "no" }.into(),
        Value::Number(value) => value.to_string(),
        Value::Array(values) => format!("{} items", values.len()),
        Value::Object(values) => format!("{} details", values.len()),
        Value::Null => "Not set".into(),
    }
}

fn human_list_entry(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    ["label", "title", "name", "url", "id", "path"]
        .into_iter()
        .find_map(|key| value.get(key).and_then(Value::as_str))
        .map(|primary| {
            let status = value.get("status").and_then(Value::as_str);
            status.map_or_else(|| primary.into(), |status| format!("{primary} · {status}"))
        })
        .unwrap_or_else(|| "Entry available in --json output".into())
}

fn compact_json<T: Serialize + ?Sized>(value: &T) -> BrowserResult<String> {
    let mut value = serde_json::to_value(value)?;
    let payload = serde_json::to_vec(&value)?;
    let payload_bytes = payload.len();
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "contextCost".to_string(),
            serde_json::json!({
                "payloadBytes": payload_bytes,
                "estimatedTokens": payload_bytes.div_ceil(4)
            }),
        );
    }

    Ok(serde_json::to_string(&value)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "native-engine")]
    use clap::Parser;

    #[test]
    fn global_json_switch_is_removed_before_clap_and_stops_at_separator() {
        let (arguments, json) = take_json_flag(
            ["glass", "navigate", "--json", "https://example.com"]
                .into_iter()
                .map(Into::into)
                .collect(),
        );
        assert!(json);
        assert_eq!(
            arguments,
            ["glass", "navigate", "https://example.com"]
                .into_iter()
                .map(Into::into)
                .collect::<Vec<std::ffi::OsString>>()
        );

        let (arguments, json) = take_json_flag(
            ["glass", "--", "--json"]
                .into_iter()
                .map(Into::into)
                .collect(),
        );
        assert!(!json);
        assert_eq!(arguments.last().unwrap(), "--json");
    }

    #[test]
    fn human_browser_report_uses_typed_labels_and_width_without_json_dump() {
        let value = serde_json::json!({
            "success": true,
            "url": "https://example.com",
            "title": "Example Domain",
            "revision": 3,
            "internalTrace": {"private": "must not be displayed"}
        });
        let text = render_human_browser_result_at(
            "Navigate",
            "complete",
            &[
                ("URL".into(), value["url"].as_str().unwrap().into()),
                ("Page title".into(), value["title"].as_str().unwrap().into()),
                ("Revision".into(), value["revision"].to_string()),
            ],
            58,
            false,
        );
        assert!(text.contains("Glass · Navigate"));
        assert!(text.contains("Example Domain"));
        assert!(!text.contains("internalTrace"));
        assert!(!text.contains("{\""));
        for line in text.lines() {
            assert!(glass_tui::text::width(line) <= 58);
        }
    }

    #[test]
    fn capability_human_report_names_available_and_policy_disabled_features() {
        let value = serde_json::json!({
            "glassVersion": "0.3.14",
            "protocolVersion": 1,
            "constraints": {"browserFamily":"native","platform":"linux-arm64","policy":"development","maxSessions":4},
            "capabilities": {"action":true,"extensions":false,"webIr":true},
            "capabilityStatuses": {"action":"available","extensions":"disabledByPolicy","webIr":"available"}
        });
        let mut rows = Vec::new();
        append_capability_rows(&value, &mut rows);
        for width in [58, 80, 120] {
            let report =
                render_human_browser_result_at("Capabilities", "complete", &rows, width, false);
            assert!(report.contains("Glass version"));
            assert!(report.contains("3 total"));
            assert!(report.contains("disabledByPolicy"));
            assert!(!report.contains("{\""));
            assert!(
                report
                    .lines()
                    .all(|line| glass_tui::text::width(line) <= width)
            );
        }
    }

    #[test]
    fn cli_source_reader_rejects_oversized_file_before_json_parse() {
        let path = std::env::temp_dir().join(format!(
            "glass-cli-bounded-source-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, vec![b' '; MAX_TASK_SOURCE_BYTES + 1]).unwrap();
        let error = read_bounded_text_file(&path, "Task Protocol JSON", MAX_TASK_SOURCE_BYTES)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Task Protocol JSON"));
        assert!(error.contains("262144-byte input limit"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn doctor_labels_are_readable_and_keep_warning_severity() {
        assert_eq!(
            doctor_finding_label("runtime.profileWritable", "info"),
            "Profile directory"
        );
        assert_eq!(
            doctor_finding_label("browser.missing", "warning"),
            "Warning · Browser"
        );
        assert_eq!(
            doctor_finding_label("mcp.initialized", "info"),
            "MCP service"
        );
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_persistent_owner_reports_unsupported_chromium_settings() {
        // Clap's generated parser for this large CLI needs more stack than
        // the Rust test harness's default worker thread. The actual `glass`
        // process has a normal main-thread stack; run the same parse and
        // validation on an explicit 8 MiB test worker instead of aborting the
        // whole test binary with a misleading runtime stack overflow.
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                for flag in ["--audit", "--trace-on-error", "--experimental-extensions"] {
                    let cli = Cli::try_parse_from([
                        "glass",
                        "--browser-runtime",
                        "native",
                        flag,
                        "session",
                        "start",
                        "review",
                    ])
                    .unwrap();
                    let Some(Commands::Session { action }) = cli.command.as_ref() else {
                        panic!("session command expected");
                    };
                    let error = validate_native_persistent_settings(&cli, action).unwrap_err();
                    assert!(error.to_string().contains(flag), "{error}");
                    assert!(error.to_string().contains("Chromium"), "{error}");
                }
            })
            .expect("spawn CLI parser test worker")
            .join()
            .expect("CLI parser test worker panicked");
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn persistent_owner_runtime_flags_round_trip_without_dropping_configuration() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let cli = Cli::try_parse_from([
                    "glass",
                    "--interaction",
                    "fast",
                    "--audit",
                    "--trace-on-error",
                    "--experimental-extensions",
                    "--viewport",
                    "1600x900",
                    "session",
                    "start",
                    "review",
                ])
                .unwrap();
                let mut argv = vec!["glass".to_string()];
                argv.extend(persistent_runtime_args(&cli));
                argv.extend(["session".into(), "start".into(), "review".into()]);
                let owner = Cli::try_parse_from(argv).unwrap();
                assert_eq!(owner.interaction, cli.interaction);
                assert!(owner.audit);
                assert!(owner.trace_on_error);
                assert!(owner.experimental_extensions);
                assert_eq!(owner.viewport.as_deref(), Some("1600x900"));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn default_dispatch_requires_both_terminal_streams_for_tui() {
        assert!(should_run_tui(true, true));
        assert!(!should_run_tui(false, true));
        assert!(!should_run_tui(true, false));
        assert!(!should_run_tui(false, false));
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_cli_dialog_responses_preserve_web_dialog_semantics() {
        assert_eq!(
            parse_native_cli_dialog_response("confirm", Some(" YES "))
                .unwrap()
                .unwrap(),
            NativeDialogResolution {
                accepted: true,
                prompt_value: None,
            }
        );
        assert!(
            !parse_native_cli_dialog_response("confirm", Some("n"))
                .unwrap()
                .unwrap()
                .accepted
        );
        assert!(
            parse_native_cli_dialog_response("confirm", Some("maybe"))
                .unwrap()
                .is_none()
        );
        assert!(
            parse_native_cli_dialog_response("beforeunload", Some("yes"))
                .unwrap()
                .unwrap()
                .accepted
        );
        assert!(
            !parse_native_cli_dialog_response("beforeunload", None)
                .unwrap()
                .unwrap()
                .accepted
        );
        assert_eq!(
            parse_native_cli_dialog_response("prompt", Some("Ada"))
                .unwrap()
                .unwrap()
                .prompt_value
                .as_deref(),
            Some("Ada")
        );
        assert_eq!(
            parse_native_cli_dialog_response("prompt", Some(""))
                .unwrap()
                .unwrap()
                .prompt_value,
            None
        );
        assert!(
            !parse_native_cli_dialog_response("prompt", None)
                .unwrap()
                .unwrap()
                .accepted
        );
        assert!(
            parse_native_cli_dialog_response(
                "prompt",
                Some(&"é".repeat(NATIVE_DIALOG_TEXT_LIMIT_BYTES / 2 + 1))
            )
            .is_err()
        );
    }

    #[cfg(feature = "native-engine")]
    #[tokio::test]
    async fn native_cli_dialog_input_is_utf8_and_byte_bounded() {
        let mut input = BufReader::new(std::io::Cursor::new("é\r\n".as_bytes().to_vec()));
        assert!(matches!(
            read_native_cli_dialog_line(&mut input, 2).await.unwrap(),
            NativeCliDialogLine::Text(value) if value == "é"
        ));

        let mut input = BufReader::new(std::io::Cursor::new("éx\n".as_bytes().to_vec()));
        assert!(matches!(
            read_native_cli_dialog_line(&mut input, 2).await.unwrap(),
            NativeCliDialogLine::TooLong
        ));

        let mut input = BufReader::new(std::io::Cursor::new("é\r\nnext\n".as_bytes().to_vec()));
        assert!(matches!(
            read_native_cli_dialog_line(&mut input, 2).await.unwrap(),
            NativeCliDialogLine::Text(value) if value == "é"
        ));
        assert!(matches!(
            read_native_cli_dialog_line(&mut input, 4).await.unwrap(),
            NativeCliDialogLine::Text(value) if value == "next"
        ));

        let mut input = BufReader::new(std::io::Cursor::new(Vec::<u8>::new()));
        assert!(matches!(
            read_native_cli_dialog_line(&mut input, 2).await.unwrap(),
            NativeCliDialogLine::EndOfInput
        ));
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_cli_dialog_terminal_text_cannot_inject_control_sequences() {
        assert_eq!(
            escape_cli_dialog_text("alert\n\u{1b}[31m"),
            "alert\\n\\u{1b}[31m"
        );
    }

    #[test]
    fn alternative_runtime_rejects_flags_that_would_be_ignored() {
        let cli = Cli::try_parse_from_on_dedicated_stack([
            "glass",
            "--browser-runtime",
            "firefox",
            "--browser-endpoint",
            "ws://127.0.0.1:9222/session",
            "--profile",
            "work",
            "text",
        ])
        .unwrap();
        let error = validate_alternative_runtime_flags(&cli, cli.browser_runtime)
            .unwrap_err()
            .to_string();
        assert!(error.contains("--profile"));
    }

    #[test]
    fn alternative_runtime_rejects_unsupported_commands_before_connecting() {
        let cli = Cli::try_parse_from_on_dedicated_stack([
            "glass",
            "--browser-runtime",
            "safari",
            "--browser-endpoint",
            "http://127.0.0.1:4444",
            "screenshot",
        ])
        .unwrap();
        let error = validate_alternative_runtime_command(
            cli.command.as_ref().unwrap(),
            cli.browser_runtime,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("supports navigate"));
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_runtime_rejects_endpoint_before_startup() {
        let cli = Cli::try_parse_from_on_dedicated_stack([
            "glass",
            "--browser-runtime",
            "native",
            "--browser-endpoint",
            "http://127.0.0.1:4444",
            "observe",
        ])
        .unwrap();
        let error = validate_alternative_runtime_flags(&cli, cli.browser_runtime)
            .unwrap_err()
            .to_string();
        assert!(error.contains("not available with --browser-runtime native"));
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_runtime_accepts_script_before_startup() {
        let cli = Cli::try_parse_from_on_dedicated_stack([
            "glass",
            "--browser-runtime",
            "native",
            "evaluate",
            "1 + 1",
        ])
        .unwrap();
        validate_alternative_runtime_command(cli.command.as_ref().unwrap(), cli.browser_runtime)
            .unwrap();
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_persistent_session_arg_is_removed_only_when_it_matches() {
        let args = vec![
            "--browser-runtime".into(),
            "native".into(),
            "--session".into(),
            "work".into(),
            "observe".into(),
        ];
        assert_eq!(
            strip_native_session_arg(&args, "work").unwrap(),
            vec!["--browser-runtime", "native", "observe"]
        );

        let equals = vec!["--session=work".into(), "text".into()];
        assert_eq!(
            strip_native_session_arg(&equals, "work").unwrap(),
            vec!["text"]
        );
        assert!(strip_native_session_arg(&args, "other").is_err());
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_cli_config_owns_profile_storage_and_viewport() {
        std::thread::Builder::new()
            .name("native-cli-config-test".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let cli = Cli::try_parse_from_on_dedicated_stack([
                    "glass",
                    "--browser-runtime",
                    "native",
                    "--profile",
                    "work",
                    "--viewport",
                    "640x480",
                    "observe",
                ])
                .unwrap();
                let config = native_config_from_cli(&cli).unwrap();
                assert_eq!(config.viewport.width, 640);
                assert_eq!(config.viewport.height, 480);
                assert!(config.storage_path.unwrap().ends_with(std::path::Path::new(
                    "glass/native-profiles/work/storage.json"
                )));

                let incognito = Cli::try_parse_from_on_dedicated_stack([
                    "glass",
                    "--browser-runtime",
                    "native",
                    "--incognito",
                    "observe",
                ])
                .unwrap();
                assert!(
                    native_config_from_cli(&incognito)
                        .unwrap()
                        .storage_path
                        .is_none()
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_runtime_accepts_revision_guards_before_startup() {
        for arguments in [
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "navigate",
                "about:blank",
                "--expected-revision",
                "1",
            ],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "click",
                "id=save",
                "--expected-revision",
                "1",
            ],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "shortcut",
                "Control+A",
                "--expected-revision",
                "1",
            ],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "scroll",
                "--dy",
                "20",
                "--expected-revision",
                "1",
            ],
        ] {
            let cli = Cli::try_parse_from_on_dedicated_stack(arguments).unwrap();
            validate_alternative_runtime_command(
                cli.command.as_ref().unwrap(),
                cli.browser_runtime,
            )
            .unwrap();
        }
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_runtime_accepts_mapped_inspection_commands_only_for_native() {
        for arguments in [
            vec!["glass", "--browser-runtime", "native", "dom"],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "observe",
                "--deep-dom",
            ],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "observe",
                "--screenshot",
            ],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "click-at",
                "10",
                "20",
            ],
            vec!["glass", "--browser-runtime", "native", "key", "Enter"],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "scroll",
                "--dy",
                "20",
            ],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "screenshot",
                "--output",
                "native.png",
            ],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "preflight",
                "id=save",
            ],
            vec!["glass", "--browser-runtime", "native", "inspect-page"],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "find-target",
                "intent.json",
            ],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "verify",
                r#"{"textContains":"Save"}"#,
            ],
            vec!["glass", "--browser-runtime", "native", "wait", "text=Save"],
            vec![
                "glass",
                "--browser-runtime",
                "native",
                "act-and-verify",
                "intent.json",
            ],
        ] {
            let cli = Cli::try_parse_from_on_dedicated_stack(arguments).unwrap();
            validate_alternative_runtime_command(
                cli.command.as_ref().unwrap(),
                cli.browser_runtime,
            )
            .unwrap();
        }

        let cli = Cli::try_parse_from_on_dedicated_stack([
            "glass",
            "--browser-runtime",
            "firefox",
            "--browser-endpoint",
            "ws://127.0.0.1:9222/session",
            "observe",
            "--deep-dom",
        ])
        .unwrap();
        assert!(
            validate_alternative_runtime_command(
                cli.command.as_ref().unwrap(),
                cli.browser_runtime,
            )
            .is_err()
        );

        let cli = Cli::try_parse_from_on_dedicated_stack([
            "glass",
            "--browser-runtime",
            "firefox",
            "--browser-endpoint",
            "ws://127.0.0.1:9222/session",
            "key",
            "Enter",
        ])
        .unwrap();
        assert!(
            validate_alternative_runtime_command(
                cli.command.as_ref().unwrap(),
                cli.browser_runtime,
            )
            .is_err()
        );
    }

    #[cfg(feature = "native-engine")]
    #[test]
    fn native_navigation_validation_accepts_supported_urls() {
        validate_native_navigation_url(
            "data:text/html,%3Ctitle%3ELocal%3C%2Ftitle%3E%3Cp%3EGlass%3C%2Fp%3E",
        )
        .unwrap();
        validate_native_navigation_url("https://example.com").unwrap();
        let error = validate_native_navigation_url("javascript:alert(1)")
            .unwrap_err()
            .to_string();
        assert!(error.contains("native navigation accepts"));
    }

    #[test]
    fn explicit_policy_flags_control_capabilities_without_global_bypass() {
        let cli = Cli::try_parse_from_on_dedicated_stack([
            "glass",
            "--policy",
            "hardened",
            "--policy-allow",
            "evaluate",
            "doctor",
        ])
        .unwrap();
        let policy = policy_from_cli(&cli).unwrap();
        assert!(matches!(
            policy.decide(PolicyCapability::Evaluate),
            crate::browser::policy::PolicyDecision::Allow
        ));
        assert!(matches!(
            policy.decide(PolicyCapability::RawCdp),
            crate::browser::policy::PolicyDecision::Deny { .. }
        ));
    }

    #[test]
    fn policy_from_cli_preserves_exact_host_rules_and_preset() {
        std::thread::Builder::new()
            .name("glass-cli-policy-test".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let cli = Cli::try_parse_from_on_dedicated_stack([
                    "glass",
                    "--policy",
                    "development",
                    "--policy-allow-host",
                    "allowed.example.test",
                    "--policy-deny-host",
                    "denied.example.test",
                    "doctor",
                ])
                .unwrap();

                let policy = policy_from_cli(&cli).unwrap();

                assert_eq!(policy.preset(), PolicyPreset::Development);
                assert_eq!(
                    policy
                        .preflight_navigation("https://allowed.example.test/path")
                        .decision,
                    crate::browser::policy::NavigationPreflightDecision::Allow
                );
                assert_eq!(
                    policy
                        .preflight_navigation("https://denied.example.test/path")
                        .decision,
                    crate::browser::policy::NavigationPreflightDecision::Deny
                );
                assert_eq!(
                    policy
                        .preflight_navigation("https://sub.allowed.example.test/path")
                        .decision,
                    crate::browser::policy::NavigationPreflightDecision::Deny
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn non_interactive_default_has_concise_start_here_guidance() {
        let message = start_here_message();

        assert!(message.contains("START HERE"));
        assert!(message.contains("glass \"navigate to https://example.com\""));
        assert!(message.contains("glass doctor"));
        assert!(message.contains("glass --help"));
    }
    use serde_json::json;

    #[test]
    fn structured_cli_output_is_compact_json() {
        let output = compact_json(&json!({
            "page": {"title": "Glass", "url": "https://example.com"},
            "items": [1, 2]
        }))
        .unwrap();

        let parsed = serde_json::from_str::<serde_json::Value>(&output).unwrap();
        assert!(!output.contains('\n'));
        assert_eq!(parsed["items"], json!([1, 2]));
        assert!(parsed["contextCost"]["payloadBytes"].as_u64().unwrap() > 0);
        assert!(parsed["contextCost"]["estimatedTokens"].as_u64().unwrap() > 0);
    }

    #[test]
    fn target_archive_is_versioned_and_bounded() {
        let archive = target_archive(&[json!({
            "id": "page-1",
            "url": "https://example.test/docs",
            "title": "Docs",
            "active": true
        })])
        .unwrap();
        assert_eq!(archive["schemaVersion"], "glass.target-archive.v1");
        assert_eq!(archive["targets"].as_array().unwrap().len(), 1);

        let oversized = vec!["x".repeat(MAX_TARGET_ARCHIVE_BYTES)];
        let error = target_archive(&oversized).unwrap_err().to_string();
        assert!(error.contains("64 KiB"));
    }

    #[test]
    fn path_writability_accepts_missing_child_under_writable_parent() {
        let root = std::env::temp_dir().join(format!("glass-doctor-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let missing_child = root.join("future").join("artifact");

        assert!(path_is_writable(Some(&missing_child)));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn path_writability_rejects_missing_path_without_parent() {
        assert!(!path_is_writable(None));
    }

    #[test]
    fn workflow_starter_templates_compile_without_coordinate_actions() {
        for name in [
            "account-search",
            "checkout-submit",
            "profile-update",
            "report-download",
            "support-ticket",
        ] {
            let source = workflow_template(name).unwrap();
            let document = compile_workflow(source, WorkflowAuthoringFormat::Yaml).unwrap();
            assert!(
                !document
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.severity == WorkflowDiagnosticSeverity::Error),
                "{name} diagnostics: {:?}",
                document.diagnostics
            );
            assert!(!source.contains("clickAt"));
        }
    }
    #[test]
    fn task_explanation_contains_metadata_without_input_values() {
        let task = crate::task_protocol::GlassTask::from_json(
            r#"{
                "schemaVersion": 1,
                "task": "form.fill",
                "scope": {"regionName": "Checkout"},
                "inputs": {"email": "Kuching-secret"},
                "limits": {"maxActions": 4, "timeoutMs": 2000, "maxItems": 16},
                "risk": "localMutation"
            }"#,
        )
        .unwrap();
        let plan =
            crate::task_compiler::compile_task(&task, &crate::task_compiler::test_compiler_ir())
                .unwrap();

        let explanation = explain_task(&task, &plan).unwrap();

        assert!(explanation.contains("task: form.fill"));
        assert!(explanation.contains("scope: {\"regionName\":\"Checkout\"}"));
        assert!(explanation.contains("inputNames=[\"email\"]"));
        assert!(!explanation.contains("Kuching-secret"));
    }
    #[test]
    fn cli_task_requests_use_canonical_protocol_helpers() {
        let path = std::env::temp_dir().join(format!(
            "glass-cli-task-protocol-{}.json",
            std::process::id()
        ));
        let ir_path = std::env::temp_dir().join(format!(
            "glass-cli-task-protocol-ir-{}.json",
            std::process::id()
        ));
        std::fs::write(
            &ir_path,
            serde_json::to_vec(&crate::task_compiler::test_compiler_ir()).unwrap(),
        )
        .unwrap();
        std::fs::write(
            &path,
            r#"{
                "schemaVersion": 1,
                "task": "region.extract",
                "scope": {"regionName": "Checkout", "entityKind": "region"},
                "limits": {"maxActions": 4, "timeoutMs": 2000, "maxItems": 16},
                "risk": "readOnly"
            }"#,
        )
        .unwrap();

        let validate = read_task_request(&path, TASK_VALIDATE_OPERATION).unwrap();
        assert_eq!(validate.operation, TASK_VALIDATE_OPERATION);
        assert!(crate::protocol::validate_task_result(&validate).is_ok());

        let compile = read_task_compile_request(&path, &ir_path).unwrap();
        assert_eq!(compile.operation, TASK_COMPILE_OPERATION);
        assert!(crate::protocol::compile_task_result(&compile).is_ok());

        let execute = read_task_execution_request(&path, 7, true).unwrap();
        assert_eq!(execute.operation, TASK_EXECUTE_OPERATION);
        let payload = execute.decode_task_execute().unwrap();
        assert_eq!(payload.expected_revision, 7);
        assert!(payload.confirmed);

        std::fs::write(
            &path,
            r#"{
                "schemaVersion": 1,
                "task": "form.fill",
                "scope": {"regionName": "Checkout"},
                "limits": {"maxActions": 4, "timeoutMs": 2000, "maxItems": 16},
                "risk": "readOnly"
            }"#,
        )
        .unwrap();
        let invalid = read_task_compile_request(&path, &ir_path).unwrap();
        assert!(matches!(
            crate::protocol::compile_task_result(&invalid),
            Err(crate::protocol::ProtocolError::TaskCompilation(_))
        ));

        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(ir_path).unwrap();
    }
    #[test]
    fn cli_web_ir_requests_use_canonical_protocol_helpers() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/protocol-golden-v1.json"))
                .unwrap();
        let draft = fixture["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|request| request["operation"] == WEB_IR_INSPECT_OPERATION)
            .and_then(|request| request["payload"]["ir"].as_object())
            .cloned()
            .map(Value::Object)
            .unwrap();
        let path = std::env::temp_dir().join(format!(
            "glass-cli-web-ir-protocol-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, serde_json::to_vec(&draft).unwrap()).unwrap();

        let validate = read_web_ir_request(&path, WEB_IR_VALIDATE_OPERATION).unwrap();
        assert_eq!(validate.operation, WEB_IR_VALIDATE_OPERATION);
        assert!(crate::protocol::web_ir_validate_result(&validate).is_ok());

        let inspect = read_web_ir_request(&path, WEB_IR_INSPECT_OPERATION).unwrap();
        assert_eq!(inspect.operation, WEB_IR_INSPECT_OPERATION);
        assert!(crate::protocol::web_ir_inspect_result(&inspect).is_ok());
        let before = read_web_ir(&path).unwrap();
        let diff = before.diff(&before).unwrap();
        let summary = crate::protocol::WebIrDiffResult::from_diff(&diff);
        assert_eq!(summary.from_revision, diff.from_revision);
        assert_eq!(summary.to_revision, diff.to_revision);
        assert_eq!(summary.entity_added_count, 0);
        assert_eq!(summary.entity_removed_count, 0);
        assert_eq!(summary.entity_changed_count, 0);
        assert_eq!(summary.relationship_added_count, 0);
        assert_eq!(summary.relationship_removed_count, 0);

        let continuity = read_web_ir_continuity_request(&path, &path, "page").unwrap();
        assert_eq!(continuity.operation, WEB_IR_CONTINUITY_OPERATION);
        let result = crate::protocol::web_ir_continuity_result(&continuity).unwrap();
        assert_eq!(
            result.status,
            crate::web_ir::WebIrEntityContinuityStatus::Unchanged
        );

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn batch_input_rejects_inline_json_and_missing_paths_clearly() {
        let inline = std::path::PathBuf::from(r#"{"steps":[]}"#);
        let error = read_json_input(Some(&inline)).unwrap_err().to_string();
        assert!(error.contains("expects a file path"));

        let missing = std::env::temp_dir().join(format!(
            "glass-batch-missing-input-{}.json",
            std::process::id()
        ));
        let error = read_json_input(Some(&missing)).unwrap_err().to_string();
        assert!(error.contains("could not read JSON input"));
    }
}
