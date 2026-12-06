//! Human-readable projections for Development TUI surfaces.
//!
//! Raw tool results remain available behind explicit inspect toggles, but the
//! primary presentation for every core surface is a designed projection, never
//! pretty-printed JSON.

use serde_json::Value;
use std::collections::BTreeSet;

/// Project the resident browser workflow state.
pub fn workflow(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "idle · no workflow run in this workspace".into();
    };
    let state = value
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let active = value.get("active").and_then(Value::as_str);
    let last = value.get("last").and_then(Value::as_str);
    let steps = value.get("steps").and_then(Value::as_u64);
    match (active, last) {
        (Some(active), _) => format!(
            "→ {active} · {state}{}",
            steps
                .map(|steps| format!(" · {steps} recorded steps"))
                .unwrap_or_default()
        ),
        (None, Some(last)) => format!("✓ last {last} · {state}"),
        (None, None) => format!("{state} · no workflow selected"),
    }
}

/// Project `glass.git.*` results without replacing the status projection.
pub fn git(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if let Some(staged) = value.get("staged").and_then(Value::as_array) {
        return format!("✓ staged {} path(s)", staged.len());
    }
    if let Some(unstaged) = value.get("unstaged").and_then(Value::as_array) {
        return format!("✓ unstaged {} path(s)", unstaged.len());
    }
    if let Some(branch) = value.get("branch").and_then(Value::as_str) {
        let ahead = value.get("ahead").and_then(Value::as_u64).unwrap_or(0);
        let behind = value.get("behind").and_then(Value::as_u64).unwrap_or(0);
        return format!("{branch} · ↑{ahead} ↓{behind}");
    }
    first_meaningful(value)
}

/// Project `glass.test.*` results as pass/fail/case counts.
pub fn tests(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    let mut lines = Vec::new();
    if let Some(finished) = value.get("finished").and_then(Value::as_array) {
        for run in finished.iter().rev().take(8) {
            lines.push(format!(
                "{} {} · {} ms · {} case(s)",
                match run.get("exitCode").and_then(Value::as_i64) {
                    Some(0) => "✓",
                    Some(_) => "×",
                    None => "○",
                },
                run.get("suiteId")
                    .and_then(Value::as_str)
                    .unwrap_or("suite"),
                run.get("durationMs").and_then(Value::as_u64).unwrap_or(0),
                run.get("cases")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len),
            ));
        }
    }
    if let Some(running) = value.get("running").and_then(Value::as_array) {
        for run in running {
            lines.push(format!(
                "→ {} running",
                run.get("suiteId")
                    .and_then(Value::as_str)
                    .unwrap_or("suite")
            ));
        }
    }
    if lines.is_empty() {
        lines.push("no finished runs in this result".into());
    }
    lines.join("\n")
}

/// Project debugger snapshots as session lines.
pub fn debugger(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    let state = value
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let breakpoints = value
        .get("breakpoints")
        .and_then(Value::as_object)
        .map(|files| {
            files
                .values()
                .filter_map(|lines| lines.as_array())
                .map(Vec::len)
                .sum::<usize>()
        })
        .unwrap_or(0);
    let watches = value
        .get("watches")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    format!(
        "● {} · pid {} · {} breakpoints · {} watches",
        state,
        value
            .get("adapterProcessId")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        breakpoints,
        watches
    )
}

/// Project kernel results.
pub fn kernels(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if let Some(name) = value.get("name").and_then(Value::as_str) {
        return format!("● kernel {name} ready");
    }
    first_meaningful(value)
}

/// Project LSP responses; diagnostics get a dedicated count projection.
pub fn lsp(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if let Some(diagnostics) = value.get("diagnostics").and_then(Value::as_array) {
        if diagnostics.is_empty() {
            return "✓ no diagnostics".into();
        }
        let mut lines = vec![format!("! {} diagnostic(s)", diagnostics.len())];
        for diagnostic in diagnostics.iter().take(8) {
            let line = diagnostic
                .get("start")
                .and_then(|start| start.get("line"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            lines.push(format!(
                "  {}:{} · {}",
                diagnostic
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("?"),
                line.saturating_add(1),
                diagnostic
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("message unavailable")
            ));
        }
        return lines.join("\n");
    }
    first_meaningful(value)
}

/// Project the bounded browser evidence emitted after an agent tool call.
pub fn browser_evidence(value: &Value) -> String {
    let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let tool = value
        .get("toolName")
        .and_then(Value::as_str)
        .unwrap_or("browser tool");
    let mut lines = vec![format!(
        "{} {} · browser evidence",
        if ok { "✓" } else { "×" },
        tool
    )];
    if let Some(backend) = value.get("backend").and_then(Value::as_str) {
        lines.push(format!("  backend {backend}"));
    }
    if let Some(title) = value.get("title").and_then(Value::as_str) {
        lines.push(format!("  page {title}"));
    }
    if let Some(url) = value.get("url").and_then(Value::as_str) {
        let url = url.split(['?', '#']).next().unwrap_or(url);
        lines.push(format!("  url {url}"));
    }
    if let Some(revision) = value
        .get("browserRevision")
        .or_else(|| value.get("currentRevision"))
        .and_then(Value::as_u64)
    {
        lines.push(format!("  browser revision {revision}"));
    }
    if let Some(target) = value.get("targetId").and_then(Value::as_str) {
        lines.push(format!("  target {target}"));
    }
    if let Some(state) = value.get("workflowState").and_then(Value::as_str) {
        lines.push(format!("  workflow {state}"));
    }
    if let Some(count) = value.get("semanticEntityCount").and_then(Value::as_u64) {
        lines.push(format!("  semantic entities {count}"));
    }
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        lines.push(format!("  error {}", trimmed_lines(error, 2)));
    }
    lines.join("\n")
}

/// Project browser tool results. Screenshots never inline base64 payloads.
pub fn browser_result(tool: &str, value: &Value) -> String {
    if tool == "glass.browser.screenshot" {
        let bytes = value.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        return format!(
            "✓ screenshot captured · {} KB · raw payload available in Inspect",
            bytes / 1024
        );
    }
    if tool == "glass.browser.observe" {
        let title = value
            .pointer("/page/title")
            .and_then(Value::as_str)
            .unwrap_or("Untitled");
        let interactive = value
            .pointer("/accessibility/interactive")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let revision = value
            .get("browserRevision")
            .and_then(Value::as_u64)
            .or_else(|| {
                value
                    .pointer("/accessibility/revision")
                    .and_then(Value::as_u64)
            });
        return format!(
            "✓ observed {title} · {interactive} interactive · rev {}",
            revision.map_or_else(|| "—".into(), |revision| revision.to_string())
        );
    }
    if tool == "glass.browser.targets" {
        let targets = value.get("targets").and_then(Value::as_array);
        let mut lines = targets
            .map(|targets| {
                targets
                    .iter()
                    .map(|target| {
                        format!(
                            "{} {} · {}",
                            if target.get("active").and_then(Value::as_bool) == Some(true) {
                                "◆"
                            } else {
                                "○"
                            },
                            target.get("title").and_then(Value::as_str).unwrap_or("?"),
                            target.get("url").and_then(Value::as_str).unwrap_or(""),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if lines.is_empty() {
            lines.push("no page targets".into());
        }
        return lines.join("\n");
    }
    first_meaningful(value)
}

/// First meaningful scalar lines of a result for generic projections.
pub fn first_meaningful(value: &Value) -> String {
    match value {
        Value::Null => "no result".into(),
        Value::String(text) => trimmed_lines(text, 8),
        Value::Array(items) => items
            .iter()
            .take(8)
            .map(first_meaningful)
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            let mut lines = Vec::new();
            for (key, inner) in map.iter().take(8) {
                match inner {
                    Value::String(text) => lines.push(format!("{key}: {text}")),
                    Value::Number(number) => lines.push(format!("{key}: {number}")),
                    Value::Bool(flag) => lines.push(format!("{key}: {flag}")),
                    Value::Null => lines.push(format!("{key}: —")),
                    Value::Array(items) => lines.push(format!("{key}: {} item(s)", items.len())),
                    Value::Object(inner) => {
                        if let Some(text) = inner.get("text").and_then(Value::as_str) {
                            lines.push(format!("{key}: {}", trimmed_lines(text, 1)));
                        } else {
                            lines.push(format!("{key}: {} field(s)", inner.len()));
                        }
                    }
                }
            }
            lines.join("\n")
        }
        other => other.to_string(),
    }
}

pub fn trimmed_lines(text: &str, limit: usize) -> String {
    text.lines()
        .take(limit)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Extract a useful final line from a bounded external-agent event stream.
pub fn external_agent_output(value: &Value) -> String {
    let output = value.get("output").and_then(Value::as_str).unwrap_or("");
    let detail = external_stream_text(output)
        .or_else(|| {
            value
                .get("stderr")
                .and_then(Value::as_str)
                .filter(|stderr| !stderr.trim().is_empty())
                .map(|stderr| trimmed_lines(stderr, 1))
        })
        .or_else(|| (!output.trim().is_empty()).then(|| trimmed_lines(output, 1)))
        .unwrap_or_else(|| "no output".into());
    detail.chars().take(240).collect()
}

fn external_stream_text(output: &str) -> Option<String> {
    let mut messages: Vec<String> = Vec::new();
    for line in output.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
        let text = match kind {
            "item.completed" => event
                .get("item")
                .and_then(|item| item.get("text").and_then(Value::as_str)),
            "assistant" => event
                .get("message")
                .and_then(|message| message.get("content"))
                .and_then(stream_content_text),
            "result" => event.get("result").and_then(Value::as_str),
            "text" | "message" => event.get("text").and_then(Value::as_str).or_else(|| {
                event
                    .get("part")
                    .and_then(|part| part.get("text").and_then(Value::as_str))
            }),
            "content_block_delta" => event
                .get("delta")
                .and_then(|delta| delta.get("text").and_then(Value::as_str)),
            "error" | "api_error" => event
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| event.get("message").and_then(Value::as_str)),
            "system" if event.get("subtype").and_then(Value::as_str) == Some("api_retry") => {
                event.get("error").and_then(Value::as_str)
            }
            _ => None,
        };
        if let Some(text) = text.filter(|text| !text.trim().is_empty())
            && !messages.iter().any(|message| message == text)
        {
            messages.push(text.to_string());
        }
    }
    (!messages.is_empty()).then(|| messages.join("\n"))
}

fn stream_content_text(content: &Value) -> Option<&str> {
    content
        .as_array()?
        .iter()
        .find_map(|item| item.get("text").and_then(Value::as_str))
}

/// Visual role of one Agent-surface conversation bubble.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationKind {
    User,
    Assistant,
    System,
    Alert,
    Error,
}

/// One rendered transcript bubble, optionally pinned to a Core session entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationEntry {
    pub kind: ConversationKind,
    pub text: String,
    pub streaming: bool,
    pub entry_id: Option<String>,
    pub client_message_id: Option<String>,
    pub tool_name: Option<String>,
    /// Shared Core tool details, including the stable runtime call ID.
    pub tool_card: Option<glass_tui::ToolCard>,
    /// Core-owned presentation for a UI command; never rendered as transcript text.
    pub(super) core_ui: Option<CoreUiPresentation>,
    /// Verified, read-only metadata for one real Core child session.
    pub(super) subagent_activity: Option<SubagentActivityCard>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SubagentActivityCard {
    pub parent_session_id: String,
    pub parent_turn_id: String,
    pub task_id: String,
    pub parent_call_id: String,
    pub child_session_id: String,
    pub task_index: usize,
    pub task_count: usize,
    pub handoff: ChildHandoff,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(super) struct ChildHandoff {
    pub result: String,
    pub evidence: String,
    pub blocker: String,
}

impl ChildHandoff {
    pub fn from_row(row: &Value) -> Self {
        let handoff = &row["handoff"];
        let read = |key, cap| bounded_display_text(handoff[key].as_str().unwrap_or_default(), cap);
        let mut result = read("result", 1024);
        let mut blocker = read("blocker", 1024);
        if handoff["truncated"].as_bool() == Some(true) {
            if !result.is_empty() {
                result = append_truncated(result, true);
            } else if !blocker.is_empty() {
                blocker = append_truncated(blocker, true);
            }
        }
        Self {
            result,
            blocker,
            evidence: read("evidence", 512),
        }
    }

    pub fn record_evidence(&mut self, summary: &str, output: &str) {
        let detail = if summary.trim().is_empty() {
            output
        } else {
            summary
        };
        let detail = bounded_display_text(detail, 512);
        if !detail.is_empty() {
            self.evidence = detail;
        }
    }

    pub fn finish(&mut self, state: &str, result: &str, error: &str, truncated: bool) {
        if state == "failed" && error.trim().is_empty() {
            self.blocker = append_truncated(bounded_display_text(result, 1024), truncated);
        } else {
            self.result = append_truncated(bounded_display_text(result, 1024), truncated);
            self.blocker = bounded_display_text(error, 1024);
        }
    }

    pub fn lines(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("Child report", self.result.as_str()),
            ("Blocker", self.blocker.as_str()),
            ("Evidence", self.evidence.as_str()),
        ]
        .into_iter()
        .filter(|(_, text)| !text.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SubagentActivityEvent {
    parent_session_id: String,
    parent_turn_id: String,
    task_id: String,
    parent_call_id: String,
    child_session_id: String,
    task_index: usize,
    task_count: usize,
    sequence: u64,
    kind: SubagentActivityEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SubagentActivityEventKind {
    Started {
        task_text: String,
        truncated: bool,
    },
    Text {
        text: String,
        truncated: bool,
    },
    ToolStart {
        tool_name: String,
    },
    ToolEnd {
        tool_name: String,
        summary: String,
        text: String,
        truncated: bool,
        is_error: bool,
    },
    Finished {
        state: String,
        result: String,
        error: String,
        truncated: bool,
    },
}

#[derive(Debug, Default)]
struct ActivityAccumulator {
    parent_session_id: String,
    parent_turn_id: String,
    task_id: String,
    parent_call_id: String,
    child_session_id: String,
    task_index: usize,
    task_count: usize,
    last_sequence: u64,
    started: bool,
    finished: bool,
    state: String,
    task_text: String,
    updates: Vec<String>,
    handoff: ChildHandoff,
}

impl SubagentActivityEvent {
    fn key(&self) -> String {
        format!(
            "{}\0{}\0{}\0{}\0{}",
            self.parent_session_id,
            self.parent_turn_id,
            self.task_id,
            self.parent_call_id,
            self.child_session_id
        )
    }
}

impl ActivityAccumulator {
    fn apply(&mut self, event: SubagentActivityEvent) -> bool {
        if self.finished || event.sequence <= self.last_sequence {
            return false;
        }
        if self.started
            && (self.parent_session_id != event.parent_session_id
                || self.parent_turn_id != event.parent_turn_id
                || self.task_id != event.task_id
                || self.parent_call_id != event.parent_call_id
                || self.child_session_id != event.child_session_id
                || self.task_index != event.task_index
                || self.task_count != event.task_count)
        {
            return false;
        }
        if !self.started && !matches!(event.kind, SubagentActivityEventKind::Started { .. }) {
            return false;
        }
        if let SubagentActivityEventKind::Finished { state, .. } = &event.kind
            && !matches!(state.as_str(), "completed" | "failed" | "cancelled")
        {
            return false;
        }
        self.parent_session_id = event.parent_session_id;
        self.parent_turn_id = event.parent_turn_id;
        self.task_id = event.task_id;
        self.parent_call_id = event.parent_call_id;
        self.child_session_id = event.child_session_id;
        self.task_index = event.task_index;
        self.task_count = event.task_count;
        self.last_sequence = event.sequence;
        match event.kind {
            SubagentActivityEventKind::Started {
                task_text,
                truncated,
            } => {
                self.started = true;
                self.state = "running".into();
                self.task_text = bounded_display_text(&task_text, 640);
                if truncated {
                    self.task_text.push_str(" … [truncated]");
                }
            }
            SubagentActivityEventKind::Text { text, truncated } => {
                self.state = "running".into();
                self.push_update("Child", &append_truncated(text, truncated));
            }
            SubagentActivityEventKind::ToolStart { tool_name } => {
                self.state = "running".into();
                self.push_update("Tool started", &tool_name);
            }
            SubagentActivityEventKind::ToolEnd {
                tool_name,
                summary,
                text,
                truncated,
                is_error,
            } => {
                self.state = "running".into();
                if !is_error {
                    self.handoff.record_evidence(&summary, &text);
                }
                let status = if is_error { "failed" } else { "completed" };
                let preview = bounded_display_text(&text, 320);
                let detail = if preview.is_empty() {
                    summary
                } else if summary.is_empty() {
                    preview
                } else {
                    format!("{summary} · {preview}")
                };
                self.push_update(
                    "Tool",
                    &format!(
                        "{tool_name} · {status} · {}",
                        append_truncated(detail, truncated)
                    ),
                );
            }
            SubagentActivityEventKind::Finished {
                state,
                result,
                error,
                truncated,
            } => {
                self.handoff.finish(&state, &result, &error, truncated);
                self.state = state;
                self.finished = true;
            }
        }
        true
    }

    fn push_update(&mut self, label: &str, text: &str) {
        let text = bounded_display_text(text, 512);
        if text.is_empty() {
            return;
        }
        let line = format!("{label}: {text}");
        if label == "Child"
            && let Some(previous) = self.updates.last_mut()
            && let Some(previous_text) = previous.strip_prefix("Child: ")
        {
            let remaining = 2_048_usize.saturating_sub(previous_text.len());
            if remaining > 0 {
                previous.push_str(&text.chars().take(remaining).collect::<String>());
            }
            return;
        }
        if self.updates.len() == 12 {
            self.updates.remove(0);
        }
        self.updates.push(line);
    }

    fn into_conversation_entry(self) -> ConversationEntry {
        let position = format!("{}/{}", self.task_index.saturating_add(1), self.task_count);
        let task = if self.task_text.is_empty() {
            "task details unavailable".into()
        } else {
            self.task_text.clone()
        };
        let mut output = vec![format!("Assigned task · {task}")];
        output.extend(self.updates);
        output.extend(
            self.handoff
                .lines()
                .map(|(label, text)| format!("{label} · {text}")),
        );
        let call_id = format!("subagent:{}:{}", self.task_id, self.child_session_id);
        let tool_card = glass_tui::ToolCard {
            expanded: false,
            call_id,
            command: format!("Subagent {position} · {}", bounded_display_text(&task, 88)),
            output: output.join("\n"),
            status: self.state.clone(),
            elapsed_ms: None,
            spill: None,
            truncated: false,
        };
        ConversationEntry {
            kind: ConversationKind::System,
            text: format!(
                "Delegated · {position} · {} · e exchange · Enter watch",
                self.state
            ),
            streaming: false,
            entry_id: Some(format!("subagent:{}", self.task_id)),
            client_message_id: None,
            tool_name: Some("subagent".into()),
            tool_card: Some(tool_card),
            core_ui: None,
            subagent_activity: Some(SubagentActivityCard {
                parent_session_id: self.parent_session_id,
                parent_turn_id: self.parent_turn_id,
                task_id: self.task_id,
                parent_call_id: self.parent_call_id,
                child_session_id: self.child_session_id,
                task_index: self.task_index,
                task_count: self.task_count,
                handoff: self.handoff,
            }),
        }
    }
}

fn parse_subagent_activity_event(event: &crate::AgentEvent) -> Option<SubagentActivityEvent> {
    let payload = &event.payload;
    let data = payload.get("data")?;
    let parent_session = payload.get("parentSessionId")?.as_str()?;
    let parent_turn = payload
        .get("parentTurnId")?
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .filter(|value| !value.chars().any(char::is_control))?
        .to_owned();
    if parent_session.is_empty()
        || parent_session.len() > 128
        || parent_session.chars().any(char::is_control)
    {
        return None;
    }
    let id = |key: &str| -> Option<String> {
        payload_string(data, key)
            .filter(|value| !value.is_empty() && value.len() <= 128)
            .filter(|value| !value.chars().any(char::is_control))
    };
    let task_id = id("taskId")?;
    let parent_call_id = id("parentCallId")?;
    let child_session_id = id("childSessionId")?;
    let sequence = data.get("seq")?.as_u64()?;
    let task_index = usize::try_from(data.get("taskIndex")?.as_u64()?).ok()?;
    let task_count = usize::try_from(data.get("taskCount")?.as_u64()?).ok()?;
    if sequence == 0 || task_count == 0 || task_count > 100 || task_index >= task_count {
        return None;
    }
    let text = |key: &str, cap: usize| {
        data.get(key)
            .and_then(Value::as_str)
            .map(|value| bounded_display_text(value, cap))
            .unwrap_or_default()
    };
    let kind = match data.get("kind")?.as_str()? {
        "started" => SubagentActivityEventKind::Started {
            task_text: text("taskText", 4_096),
            truncated: data
                .get("taskTextTruncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "text" => SubagentActivityEventKind::Text {
            text: text("text", 1_024),
            truncated: data
                .get("textTruncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "tool_start" => SubagentActivityEventKind::ToolStart {
            tool_name: text("toolName", 128),
        },
        "tool_end" => SubagentActivityEventKind::ToolEnd {
            tool_name: text("toolName", 128),
            summary: text("summary", 512),
            text: text("text", 1_024),
            truncated: data
                .get("summaryTruncated")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || data
                    .get("textTruncated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            is_error: data
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "finished" => SubagentActivityEventKind::Finished {
            state: text("state", 32),
            result: text("result", 4_096),
            error: text("error", 1_024),
            truncated: data
                .get("resultTruncated")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || data
                    .get("errorTruncated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
        },
        _ => return None,
    };
    Some(SubagentActivityEvent {
        parent_session_id: parent_session.to_string(),
        parent_turn_id: parent_turn,
        task_id,
        parent_call_id,
        child_session_id,
        task_index,
        task_count,
        sequence,
        kind,
    })
}

fn payload_string(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

fn bounded_display_text(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn append_truncated(text: String, truncated: bool) -> String {
    if truncated && !text.is_empty() {
        format!("{text} … [truncated]")
    } else {
        text
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CoreUiPresentation {
    pub version: u16,
    pub surface: String,
    pub kind: String,
    pub title: String,
    pub command: String,
    pub content: String,
    pub sequence: u64,
    pub error: bool,
}

const NATIVE_GC_UI_TOOL_PREFIX: &str = "glass-core.native-ui/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NativeGcUiEntry {
    pub sequence: u64,
    pub command: String,
    pub scope: String,
    pub title: String,
    pub kind: String,
    pub error: bool,
}

pub(super) fn native_gc_ui_entry(entry: &ConversationEntry) -> Option<NativeGcUiEntry> {
    if let Some(presentation) = &entry.core_ui {
        return Some(NativeGcUiEntry {
            sequence: presentation.sequence,
            command: presentation.command.clone(),
            scope: presentation.surface.clone(),
            title: presentation.title.clone(),
            kind: presentation.kind.clone(),
            error: presentation.error,
        });
    }
    let metadata = entry
        .tool_name
        .as_deref()?
        .strip_prefix(NATIVE_GC_UI_TOOL_PREFIX)?;
    let (command, scope) = metadata.split_once('/')?;
    let sequence = entry
        .entry_id
        .as_deref()?
        .strip_prefix("core-ui:")?
        .parse()
        .ok()?;
    Some(NativeGcUiEntry {
        sequence,
        command: command.to_string(),
        scope: scope.to_string(),
        title: format!("Glass Core /{command}"),
        kind: "result".into(),
        error: false,
    })
}

impl ConversationEntry {
    pub(super) fn user(
        text: impl Into<String>,
        entry_id: Option<String>,
        client_message_id: Option<String>,
    ) -> Self {
        Self {
            kind: ConversationKind::User,
            text: text.into(),
            streaming: false,
            entry_id,
            client_message_id,
            tool_name: None,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        }
    }

    pub(super) fn assistant(
        text: impl Into<String>,
        streaming: bool,
        entry_id: Option<String>,
    ) -> Self {
        Self {
            kind: ConversationKind::Assistant,
            text: text.into(),
            streaming,
            entry_id,
            client_message_id: None,
            tool_name: None,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        }
    }

    pub(super) fn system(text: impl Into<String>, tool_name: Option<String>) -> Self {
        Self {
            kind: ConversationKind::System,
            text: text.into(),
            streaming: false,
            entry_id: None,
            client_message_id: None,
            tool_name,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        }
    }

    pub(super) fn error(text: impl Into<String>, tool_name: Option<String>) -> Self {
        Self {
            kind: ConversationKind::Error,
            text: text.into(),
            streaming: false,
            entry_id: None,
            client_message_id: None,
            tool_name,
            tool_card: None,
            core_ui: None,
            subagent_activity: None,
        }
    }

    /// Flatten one bubble to the Agent transcript heading format.
    pub fn render(&self) -> String {
        let body = trimmed_lines(&self.text, 24);
        match self.kind {
            ConversationKind::User => format!("YOU\n{body}"),
            ConversationKind::Assistant if self.text.is_empty() => "GLASS AGENT\nThinking…".into(),
            ConversationKind::Assistant if self.streaming => {
                format!("GLASS AGENT\n{body}\n… streaming")
            }
            ConversationKind::Assistant => format!("GLASS AGENT\n{body}"),
            ConversationKind::System => format!("SYSTEM\n{body}"),
            ConversationKind::Alert => format!("ALERT\n{body}"),
            ConversationKind::Error => format!("ERROR\n× {body}"),
        }
    }

    /// Compact one-line card used while a tool bubble is collapsed.
    pub fn card_line(&self) -> String {
        if let Some(name) = &self.tool_name {
            return match self.kind {
                ConversationKind::Alert => format!("⚠ {name} · approval required"),
                ConversationKind::Error => format!("× {name}"),
                _ => self
                    .text
                    .lines()
                    .next()
                    .unwrap_or(name.as_str())
                    .to_string(),
            };
        }
        self.text.lines().next().unwrap_or_default().to_string()
    }
}

#[derive(Default)]
struct SharedConversationProjection {
    timeline: glass_tui::Conversation,
    local_indices: Vec<usize>,
    latest_local: Option<usize>,
}

impl SharedConversationProjection {
    fn apply(
        &mut self,
        event: glass_tui::ConversationEvent,
        items: &mut Vec<ConversationEntry>,
        entry_id: Option<String>,
    ) -> Option<usize> {
        let shared_index = self.timeline.apply(event)?;
        while self.local_indices.len() <= shared_index {
            let item = &self.timeline.items()[self.local_indices.len()];
            let local_index = items.len();
            items.push(Self::local_entry(item, None));
            self.local_indices.push(local_index);
        }
        let local_index = self.local_indices[shared_index];
        let existing = items.get(local_index).cloned();
        items[local_index] =
            Self::local_entry(&self.timeline.items()[shared_index], existing.as_ref());
        if items[local_index].entry_id.is_none() {
            items[local_index].entry_id = entry_id;
        }
        self.latest_local = Some(local_index);
        Some(local_index)
    }

    fn finish_streaming(&mut self, items: &mut [ConversationEntry]) {
        self.timeline.apply(glass_tui::ConversationEvent::Finish);
        for (shared_index, local_index) in self.local_indices.iter().copied().enumerate() {
            if let Some(local) = items.get_mut(local_index)
                && let Some(shared) = self.timeline.items().get(shared_index)
                && local.kind == ConversationKind::Assistant
            {
                local.text.clone_from(&shared.entry.text);
                local.streaming = shared.streaming;
            }
        }
    }

    fn latest_local_index(&self) -> Option<usize> {
        self.latest_local
    }

    fn has_tool_call(&self, call_id: &str) -> bool {
        self.timeline.items().iter().any(|item| {
            item.entry
                .tool_card
                .as_ref()
                .is_some_and(|card| card.call_id == call_id)
        })
    }

    fn local_entry(
        shared: &glass_tui::ConversationItem,
        previous: Option<&ConversationEntry>,
    ) -> ConversationEntry {
        let entry_id = previous.and_then(|entry| entry.entry_id.clone());
        let client_message_id = previous.and_then(|entry| entry.client_message_id.clone());
        if let Some(card) = &shared.entry.tool_card {
            let name = shared
                .entry
                .text
                .lines()
                .next()
                .unwrap_or(&card.command)
                .to_string();
            let failed = card.status == "error"
                || card.status.starts_with("exit ") && card.status != "exit 0";
            let summary = if card.status == "running" {
                format!("→ {name} · running")
            } else if failed {
                format!("× {name}")
            } else {
                format!("✓ {name} · done")
            };
            let body = if card.output.is_empty() {
                summary
            } else {
                format!("{summary}\n{}", card.output)
            };
            let mut entry = if failed {
                ConversationEntry::error(body, Some(name))
            } else {
                ConversationEntry::system(body, Some(name))
            };
            entry.tool_card = Some(card.clone());
            entry.entry_id = entry_id;
            entry.client_message_id = client_message_id;
            entry
        } else {
            match shared.entry.role {
                glass_tui::Role::User => {
                    let mut entry = ConversationEntry::user(
                        shared.entry.text.clone(),
                        entry_id,
                        client_message_id,
                    );
                    entry.streaming = shared.streaming;
                    entry
                }
                glass_tui::Role::Assistant => ConversationEntry::assistant(
                    shared.entry.text.clone(),
                    shared.streaming,
                    entry_id,
                ),
                glass_tui::Role::System | glass_tui::Role::Meta => {
                    let mut entry = ConversationEntry::system(shared.entry.text.clone(), None);
                    entry.entry_id = entry_id;
                    entry.client_message_id = client_message_id;
                    entry
                }
                glass_tui::Role::Bash | glass_tui::Role::Tool => {
                    let mut entry = ConversationEntry::system(shared.entry.text.clone(), None);
                    entry.entry_id = entry_id;
                    entry.client_message_id = client_message_id;
                    entry
                }
            }
        }
    }
}

/// Project agent events into structured transcript bubbles.
pub fn conversation_entries(events: &[crate::AgentEvent]) -> Vec<ConversationEntry> {
    let mut items = Vec::new();
    let mut shared = SharedConversationProjection::default();
    let mut host_tool_calls = BTreeSet::new();
    let mut subagent_cards = std::collections::BTreeMap::<String, ActivityAccumulator>::new();
    let mut subagent_positions = std::collections::BTreeMap::<String, usize>::new();
    let mut subagent_parent_calls = BTreeSet::<(String, String, String)>::new();
    let mut parent_subagent_calls = BTreeSet::<(String, String, String)>::new();
    let mut parent_tool_scopes =
        std::collections::BTreeMap::<String, (String, String, String)>::new();
    let mut turn = 0_usize;
    let mut rail: Vec<ConversationEntry> = Vec::new();
    for event in events {
        let entry_id = event_entry_id(event);
        match event.kind.as_str() {
            "subagent_event" => {
                let Some(activity) = parse_subagent_activity_event(event) else {
                    continue;
                };
                let scope = (
                    activity.parent_session_id.clone(),
                    activity.parent_turn_id.clone(),
                );
                let parent_call = (
                    activity.parent_call_id.clone(),
                    scope.0.clone(),
                    scope.1.clone(),
                );
                if !parent_subagent_calls.contains(&parent_call) {
                    continue;
                }
                shared.finish_streaming(&mut items);
                let key = activity.key();
                if !subagent_cards.contains_key(&key)
                    && !matches!(&activity.kind, SubagentActivityEventKind::Started { .. })
                {
                    continue;
                }
                let card = subagent_cards.entry(key.clone()).or_default();
                if !card.apply(activity.clone()) {
                    continue;
                }
                subagent_parent_calls.insert(parent_call);
                if let Some(text) = subagent_event_rail_line(&activity) {
                    rail.push(ConversationEntry::system(text, None));
                }
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    subagent_positions.entry(key)
                {
                    let index = items.len();
                    items.push(ConversationEntry::system(
                        "",
                        Some("subagent_activity".into()),
                    ));
                    entry.insert(index);
                }
            }
            "starting" | "ready" | "turn_end" | "message_start" | "agent_settled" => {}
            "turn_start" => {
                turn = turn.saturating_add(1);
                shared.finish_streaming(&mut items);
                shared.apply(
                    glass_tui::ConversationEvent::TurnStart { turn },
                    &mut items,
                    None,
                );
            }
            "agent_end" => shared.finish_streaming(&mut items),
            // The composer already shows the active turn state. Keep the
            // transcript reserved for messages and actionable tool results.
            "requestStarted" | "agent_start" | "waiting" => {}
            "reasoning" => {
                if let Some(text) = event_text(event) {
                    shared.apply(
                        glass_tui::ConversationEvent::ReasoningDelta(text),
                        &mut items,
                        None,
                    );
                }
            }
            "notice" | "status" => {
                if let Some(text) = event_text(event)
                    .or_else(|| event.payload.as_str().map(str::to_string))
                    .or_else(|| {
                        event
                            .payload
                            .get("status")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                {
                    shared.finish_streaming(&mut items);
                    items.push(ConversationEntry::system(text, None));
                }
            }
            "error" => {
                if let Some(text) =
                    event_text(event).or_else(|| event.payload.get("message").and_then(text_value))
                {
                    shared.finish_streaming(&mut items);
                    items.push(ConversationEntry::error(text, None));
                }
            }
            "message_update" => {
                if let Some(delta) = message_delta(&event.payload) {
                    shared.apply(
                        glass_tui::ConversationEvent::AssistantDelta(delta),
                        &mut items,
                        entry_id,
                    );
                }
            }
            "message_end" if hidden_custom_message(&event.payload) => {}
            "message_end" => {
                if let Some(text) = event_text(event) {
                    shared.apply(
                        glass_tui::ConversationEvent::AssistantFinal(text),
                        &mut items,
                        entry_id,
                    );
                } else {
                    shared.finish_streaming(&mut items);
                }
            }
            "glass_browser_evidence" => {
                shared.finish_streaming(&mut items);
                let evidence = browser_evidence(&event.payload);
                let tool = Some("glass.browser".into());
                if event
                    .payload
                    .get("ok")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    items.push(ConversationEntry::system(evidence, tool));
                } else {
                    items.push(ConversationEntry::error(evidence, tool));
                }
            }
            "glass_tool_evidence" => {
                shared.finish_streaming(&mut items);
                let name = tool_name(&event.payload);
                if event
                    .payload
                    .get("ok")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    items.push(ConversationEntry::system(
                        format!("✓ {name} · done"),
                        Some(name),
                    ));
                } else {
                    items.push(ConversationEntry::error(
                        format!(
                            "{name} · {}",
                            event
                                .payload
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("tool failed")
                        ),
                        Some(name),
                    ));
                }
            }
            "glass_tool_rejected" => {
                shared.finish_streaming(&mut items);
                let recoverable = event
                    .payload
                    .get("recoverable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let name = tool_name(&event.payload);
                items.push(ConversationEntry::error(
                    format!(
                        "{} · {}{}",
                        name,
                        event
                            .payload
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("tool rejected"),
                        if recoverable {
                            " · retrying with registered Glass tools"
                        } else {
                            " · turn stopped"
                        }
                    ),
                    Some(name),
                ));
            }
            "tool_execution_start" => {
                let name = tool_name(&event.payload);
                let call_id = event
                    .payload
                    .get("callId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("legacy-{}", event.sequence));
                let parent_call_scope = (name == "run_subagents")
                    .then(|| {
                        Some((
                            call_id.clone(),
                            event
                                .payload
                                .get("parentSessionId")
                                .and_then(Value::as_str)?
                                .to_string(),
                            event
                                .payload
                                .get("parentTurnId")
                                .and_then(Value::as_str)?
                                .to_string(),
                        ))
                    })
                    .flatten()
                    .filter(|(_, session_id, turn_id)| {
                        !session_id.is_empty() && !turn_id.is_empty()
                    });
                if let Some(scope) = parent_call_scope.as_ref() {
                    parent_subagent_calls.insert(scope.clone());
                }
                // Core owns the lifecycle of every call, but the resident
                // runtime also returns an attributed Glass integration
                // evidence event with the authoritative host result. Avoid
                // showing a second, potentially contradictory Core row for
                // the same host call.
                if name.starts_with("glass.") {
                    host_tool_calls.insert(call_id);
                    continue;
                }
                shared.apply(
                    glass_tui::ConversationEvent::ToolStart {
                        call_id: call_id.clone(),
                        name,
                        command: event
                            .payload
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    },
                    &mut items,
                    None,
                );
                if let Some(scope) = parent_call_scope
                    && let Some(entry) = items.iter_mut().rev().find(|entry| {
                        entry
                            .tool_card
                            .as_ref()
                            .is_some_and(|card| card.call_id == call_id)
                    })
                {
                    let scope_id = format!(
                        "parent-call:{}:{}:{}:{}:{}",
                        event.agent_id.as_str(),
                        scope.1,
                        scope.2,
                        scope.0,
                        event.sequence
                    );
                    entry.entry_id = Some(scope_id.clone());
                    parent_tool_scopes.insert(scope_id, scope);
                }
                if tool_name(&event.payload) == "run_subagents"
                    && let Some(text) = delegation_tool_rail_line(event)
                {
                    rail.push(ConversationEntry::system(text, None));
                }
            }
            "tool_progress" => {
                if let Some(call_id) = event
                    .payload
                    .get("callId")
                    .or_else(|| event.payload.pointer("/text/callId"))
                    .and_then(Value::as_str)
                {
                    if host_tool_calls.contains(call_id) {
                        continue;
                    }
                    let text = event_text(event).unwrap_or_default();
                    shared.apply(
                        glass_tui::ConversationEvent::ToolProgress {
                            call_id: call_id.to_string(),
                            text,
                        },
                        &mut items,
                        None,
                    );
                }
            }
            "tool_execution_end" => {
                let call_id = event
                    .payload
                    .get("callId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("legacy-{}", event.sequence));
                if host_tool_calls.remove(&call_id) {
                    continue;
                }
                let output = event_text(event).unwrap_or_default();
                // Core reports completion of its provider-side tool call, while
                // Glass separately reports the governed host execution as
                // glass_tool_evidence. If no matching start was projected,
                // suppress the empty completion row and let host evidence be
                // the visible result.
                if output.is_empty() && !shared.has_tool_call(&call_id) {
                    continue;
                }
                let status = if event.payload.get("isError").and_then(Value::as_bool) == Some(true)
                {
                    "error"
                } else {
                    "completed"
                };
                shared.apply(
                    glass_tui::ConversationEvent::ToolEnd {
                        call_id,
                        output,
                        status: status.into(),
                        elapsed_ms: None,
                    },
                    &mut items,
                    None,
                );
                if tool_name(&event.payload) == "run_subagents"
                    && let Some(text) = delegation_tool_rail_line(event)
                {
                    rail.push(ConversationEntry::system(text, None));
                }
            }
            "completed" => {
                if let Some(text) = event_text(event) {
                    shared.apply(
                        glass_tui::ConversationEvent::AssistantFinal(text),
                        &mut items,
                        entry_id,
                    );
                } else {
                    shared.finish_streaming(&mut items);
                    items.push(ConversationEntry::system("✓ done", None));
                }
            }
            "failed" | "workerPanicked" | "budgetExceeded" => {
                shared.finish_streaming(&mut items);
                items.push(ConversationEntry::error(
                    event_text(event)
                        .or_else(|| {
                            event
                                .payload
                                .get("error")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| "failed".into()),
                    None,
                ));
            }
            "cancelled" => {
                shared.finish_streaming(&mut items);
                items.push(ConversationEntry::error("cancelled", None));
            }
            "user" => {
                if let Some(text) = event_text(event) {
                    shared.apply(
                        glass_tui::ConversationEvent::User(
                            if event
                                .payload
                                .get("contextAttached")
                                .and_then(Value::as_bool)
                                == Some(true)
                            {
                                strip_legacy_composer_prefix(&text)
                            } else {
                                text
                            },
                        ),
                        &mut items,
                        entry_id.clone(),
                    );
                    if let Some(local) = shared.latest_local_index() {
                        items[local].entry_id = entry_id;
                        items[local].client_message_id = event_client_message_id(event);
                    }
                }
            }
            "response" => {
                if matches!(
                    event.payload.get("operation").and_then(Value::as_str),
                    Some("coreCommands" | "models" | "hello")
                ) {
                    // `commands/list` is UI discovery for the slash palette.
                    // Its complete catalogue is cached separately in the
                    // snapshot and must not become transcript text or split a
                    // currently streaming assistant message. Model discovery is
                    // also palette UI data; the user selects from its in-Glass
                    // picker instead of receiving a catalogue dump in chat.
                    // `session/describe` is rendered through the safe settings
                    // projection and never serialized into transcript text.
                } else if matches!(
                    event.payload.get("operation").and_then(Value::as_str),
                    Some("coreCommand" | "coreTaskGraph" | "coreTaskAbort")
                ) {
                    shared.finish_streaming(&mut items);
                    let operation = event.payload["operation"].as_str().unwrap_or("coreCommand");
                    if event.payload.get("ok").and_then(Value::as_bool) == Some(false) {
                        if operation != "coreCommand" {
                            continue;
                        }
                        let error = event
                            .payload
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .or_else(|| event.payload.get("error").and_then(Value::as_str))
                            .unwrap_or("Core command request failed");
                        let mut entry = ConversationEntry::error(
                            if operation == "coreCommand" {
                                error.to_string()
                            } else {
                                format!("Glass Core {operation} failed · {error}")
                            },
                            Some(operation.into()),
                        );
                        if operation == "coreCommand" {
                            let command = event
                                .payload
                                .get("commandName")
                                .and_then(Value::as_str)
                                .or_else(|| {
                                    event
                                        .payload
                                        .pointer("/request/name")
                                        .and_then(Value::as_str)
                                })
                                .unwrap_or("command")
                                .trim_start_matches('/')
                                .to_string();
                            entry.entry_id = Some(format!("core-ui-error:{}", event.sequence));
                            entry.core_ui = Some(CoreUiPresentation {
                                version: 1,
                                surface: "panel".into(),
                                kind: "error".into(),
                                title: format!("Glass Core /{command} failed"),
                                command,
                                content: error.to_string(),
                                sequence: event.sequence,
                                error: true,
                            });
                        }
                        items.push(entry);
                    } else if let Some(result) = event.payload.get("result") {
                        if operation == "coreCommand" {
                            let presentation = native_gc_ui_result(result, event.sequence);
                            let command = presentation.command.clone();
                            let mut entry = ConversationEntry::system(
                                presentation.content.clone(),
                                Some(format!(
                                    "{NATIVE_GC_UI_TOOL_PREFIX}{command}/{}",
                                    presentation.surface
                                )),
                            );
                            entry.entry_id = Some(format!("core-ui:{}", event.sequence));
                            entry.core_ui = Some(presentation);
                            items.push(entry);
                            continue;
                        }
                        // Task graph/abort responses are UI state, not transcript content.
                        if matches!(operation, "coreTaskGraph" | "coreTaskAbort") {
                            continue;
                        }
                        let text = if operation == "coreTaskGraph" {
                            core_task_graph_text(result)
                        } else if operation == "coreTaskAbort" {
                            if result.get("accepted").and_then(Value::as_bool) == Some(true) {
                                "Glass Core accepted the durable task abort request".into()
                            } else {
                                result.to_string()
                            }
                        } else {
                            result
                                .get("message")
                                .and_then(Value::as_str)
                                .or_else(|| result.get("text").and_then(Value::as_str))
                                .map(str::to_owned)
                                .unwrap_or_else(|| result.to_string())
                        };
                        let text = if result.get("requiresInteractive").and_then(Value::as_bool)
                            == Some(true)
                        {
                            format!(
                                "{}\nGlass has no in-workspace control for this Core command, so Core did not run it. Use `glass core …` at the shell for the standalone Core interface.",
                                text
                            )
                        } else {
                            text
                        };
                        let mut entry = if operation == "coreCommand" {
                            let command = result
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown");
                            ConversationEntry::system(text, Some(format!("coreCommand/{command}")))
                        } else {
                            ConversationEntry::system(text, Some(operation.into()))
                        };
                        if operation == "coreCommand" {
                            entry.entry_id = Some(format!("core-command:{}", event.sequence));
                        }
                        items.push(entry);
                    }
                } else if event.payload.get("ok").and_then(Value::as_bool) == Some(false)
                    && matches!(
                        event.payload.get("operation").and_then(Value::as_str),
                        Some("prompt" | "followUp")
                    )
                {
                    shared.finish_streaming(&mut items);
                    let error = &event.payload["error"];
                    let kind = error
                        .pointer("/data/kind")
                        .and_then(Value::as_str)
                        .filter(|kind| {
                            matches!(
                                *kind,
                                "authentication"
                                    | "provider"
                                    | "protocol"
                                    | "unsupported_method"
                                    | "invalid_input"
                                    | "busy"
                                    | "limit"
                                    | "operation"
                            )
                        })
                        .unwrap_or("request");
                    // A provider error event already carries the visible failure.
                    // Its settlement response should not add a second transport-error card.
                    if !items
                        .last()
                        .is_some_and(|item| item.kind == ConversationKind::Error)
                    {
                        let message = match kind {
                            "authentication" => {
                                "Sign in to your provider, then send your message again."
                            }
                            "provider" => {
                                "The provider could not complete this response. Your message is saved; try again or choose another model."
                            }
                            "busy" => {
                                "This conversation is already working. Wait for it to finish or stop the current response."
                            }
                            "limit" => {
                                "This request reached a configured limit. Check the conversation allowance before retrying."
                            }
                            "invalid_input" => {
                                "The request could not be accepted. Check your message and try again."
                            }
                            _ => {
                                "The response could not be completed. Your message is saved; try again."
                            }
                        };
                        items.push(ConversationEntry::error(message, None));
                    }
                } else if let Some(text) = event_text(event) {
                    shared.apply(
                        glass_tui::ConversationEvent::AssistantFinal(text),
                        &mut items,
                        entry_id,
                    );
                }
            }
            // Unknown and private event kinds are protocol details, not
            // transcript messages. Only explicitly handled public event kinds
            // above may create visible rows.
            _ => {}
        }
    }
    for (key, card) in subagent_cards {
        if let Some(index) = subagent_positions.get(&key).copied()
            && let Some(entry) = items.get_mut(index)
        {
            *entry = card.into_conversation_entry();
        }
    }
    if !subagent_parent_calls.is_empty() {
        items.retain(|entry| {
            !(entry.tool_name.as_deref() == Some("run_subagents")
                && entry.tool_card.as_ref().is_some_and(|card| {
                    entry
                        .entry_id
                        .as_ref()
                        .and_then(|entry_id| parent_tool_scopes.get(entry_id))
                        .is_some_and(|scope| {
                            scope.0 == card.call_id && subagent_parent_calls.contains(scope)
                        })
                }))
        });
    }
    let mut projected = items;
    projected.extend(rail);
    projected
}

/// Bounded user-visible event rail for delegated subagent work.
///
/// Subagent start, stop, and tool events fold into ordered transcript rows so
/// hosts render delegation activity without re-deriving child state. The event
/// family list is closed for this slice; later families can extend the same
/// rail without changing the shared projection contract.
#[cfg(test)]
fn conversation_event_rail(events: &[crate::AgentEvent]) -> Vec<ConversationEntry> {
    const RAIL_LIMIT: usize = 8;
    let mut rows = Vec::new();
    for event in events {
        if let Some(text) = event_rail_line(event) {
            rows.push(ConversationEntry::system(text, None));
        }
    }
    rows.truncate(RAIL_LIMIT);
    rows
}

#[cfg(test)]
fn event_rail_line(event: &crate::AgentEvent) -> Option<String> {
    if event.kind == "subagent_event" {
        let activity = parse_subagent_activity_event(event)?;
        return subagent_event_rail_line(&activity);
    }
    delegation_tool_rail_line(event)
}

fn delegation_tool_rail_line(event: &crate::AgentEvent) -> Option<String> {
    if event.kind != "tool_execution_start" && event.kind != "tool_execution_end" {
        return None;
    }
    let name = tool_name(&event.payload);
    if name != "run_subagents" {
        return None;
    }
    Some(if event.kind == "tool_execution_start" {
        format!("Delegated · tool {name} started")
    } else {
        format!("Delegated · tool {name} stopped")
    })
}

fn subagent_event_rail_line(activity: &SubagentActivityEvent) -> Option<String> {
    let task_position = format!("{}/{}", activity.task_index + 1, activity.task_count);
    let line = match &activity.kind {
        SubagentActivityEventKind::Started {
            task_text,
            truncated,
        } => {
            let task = task_text.trim();
            let task = if task.is_empty() {
                "task details unavailable"
            } else {
                task
            };
            let task = if *truncated {
                format!("{task} … [truncated]")
            } else {
                task.to_string()
            };
            format!("Delegated · subagent {task_position} started · {task}")
        }
        SubagentActivityEventKind::ToolStart { tool_name } => {
            format!("Delegated · subagent {task_position} tool {tool_name} started")
        }
        SubagentActivityEventKind::ToolEnd {
            tool_name,
            is_error,
            ..
        } => format!(
            "Delegated · subagent {task_position} tool {tool_name} {}",
            if *is_error { "failed" } else { "completed" }
        ),
        SubagentActivityEventKind::Finished { state, .. } => {
            format!("Delegated · subagent {task_position} stopped · {state}")
        }
        SubagentActivityEventKind::Text { .. } => return None,
    };
    Some(line)
}

fn core_task_graph_text(result: &Value) -> String {
    let sequence = result.get("sequence").and_then(Value::as_u64).unwrap_or(0);
    let Some(tasks) = result.get("tasks").and_then(Value::as_array) else {
        return format!("Glass Core durable task graph · sequence {sequence} · invalid response");
    };
    if tasks.is_empty() {
        return format!("Glass Core durable task graph · sequence {sequence} · no live tasks");
    }
    let mut lines = vec![format!(
        "Glass Core durable task graph · sequence {sequence} · {} live tasks",
        tasks.len()
    )];
    for task in tasks.iter().take(40) {
        let id = task.get("id").and_then(Value::as_str).unwrap_or("?");
        let kind = task.get("kind").and_then(Value::as_str).unwrap_or("?");
        let status = task.get("status").and_then(Value::as_str).unwrap_or("?");
        let owner = task.get("owner").and_then(Value::as_str);
        let background = task
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let waiting = task
            .get("dependencyCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ownership = owner.map_or_else(String::new, |owner| format!(" · parent {owner}"));
        let state = if background {
            " · background".to_string()
        } else if waiting > 0 {
            format!(" · waiting on {waiting}")
        } else {
            String::new()
        };
        lines.push(format!("{id} · {kind} · {status}{ownership}{state}"));
    }
    if tasks.len() > 40 {
        lines.push(format!("… and {} more", tasks.len() - 40));
    }
    lines.join("\n")
}

/// Accumulated provider reasoning for the explicit reasoning-only view.
/// Reasoning is never folded into normal conversation entries.
pub fn conversation_reasoning(events: &[crate::AgentEvent]) -> String {
    let mut reasoning = String::new();
    let mut segment_open = false;
    for event in events {
        if event.kind == "reasoning" {
            if let Some(text) = event_text(event) {
                if !segment_open && !reasoning.is_empty() {
                    reasoning.push_str("\n\n");
                }
                reasoning.push_str(&text);
                segment_open = true;
            }
        } else {
            segment_open = false;
        }
    }
    reasoning
}

pub fn conversation(events: &[crate::AgentEvent]) -> String {
    conversation_entries(events)
        .into_iter()
        .filter(|item| native_gc_ui_entry(item).is_none())
        .map(|item| item.render())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn native_gc_ui_result(result: &Value, sequence: u64) -> CoreUiPresentation {
    let command = result
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("command");
    let legacy_text = result
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| result.get("text").and_then(Value::as_str))
        .map(str::to_owned)
        .unwrap_or_else(|| result.to_string());
    let wire = result.get("presentation");
    let wire_version = wire.and_then(|p| p.get("version")).and_then(Value::as_u64);
    let supported = wire_version == Some(1)
        && wire.and_then(|p| p.get("surface")).and_then(Value::as_str) == Some("panel");
    let title = if supported {
        wire.and_then(|p| p.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("Glass Core result")
    } else {
        "Glass Core result"
    };
    let kind = if supported {
        wire.and_then(|p| p.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("result")
    } else if result.get("requiresInteractive").and_then(Value::as_bool) == Some(true) {
        "unsupported"
    } else {
        "result"
    };
    let content = if supported {
        wire.and_then(|p| p.pointer("/content/text"))
            .and_then(Value::as_str)
            .unwrap_or(&legacy_text)
    } else {
        &legacy_text
    };
    CoreUiPresentation {
        version: if supported { 1 } else { 0 },
        surface: "panel".into(),
        kind: kind.into(),
        title: title.into(),
        command: command.into(),
        content: content.into(),
        sequence,
        error: false,
    }
}

fn event_entry_id(event: &crate::AgentEvent) -> Option<String> {
    [
        "/entryId",
        "/entry/id",
        "/message/id",
        "/id",
        "/assistantMessageEvent/id",
    ]
    .iter()
    .filter_map(|pointer| event.payload.pointer(pointer))
    .find_map(Value::as_str)
    .filter(|value| !value.is_empty())
    .map(str::to_string)
}

fn event_client_message_id(event: &crate::AgentEvent) -> Option<String> {
    event
        .payload
        .get("clientMessageId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .map(str::to_string)
}

/// Older Glass builds put surface playbooks into the user message. Remove only
/// those exact generated prefixes when projecting stored events.
fn strip_legacy_composer_prefix(text: &str) -> String {
    let mut prefixes = Vec::new();
    for surface in super::state::DevSurface::ALL {
        let playbook = super::playbooks::playbook(surface);
        prefixes.push(format!("{playbook}\n\n"));
    }
    prefixes
        .into_iter()
        .find_map(|prefix| text.strip_prefix(&prefix).map(str::to_string))
        .unwrap_or_else(|| text.to_string())
}

fn hidden_custom_message(payload: &serde_json::Value) -> bool {
    let Some(message) = payload.get("message") else {
        return false;
    };
    message.get("role").and_then(serde_json::Value::as_str) == Some("custom")
        && (message.get("display").and_then(serde_json::Value::as_bool) == Some(false)
            || message
                .get("customType")
                .and_then(serde_json::Value::as_str)
                == Some("glass.context"))
}

fn event_text(event: &crate::AgentEvent) -> Option<String> {
    let pointers = match event.kind.as_str() {
        "message_update" => &[
            "/assistantMessageEvent/delta",
            "/assistantMessageEvent/text",
            "/delta",
            "/text",
        ][..],
        _ => &[
            "/message/content",
            "/message/text",
            "/result/text",
            "/result/message/content",
            "/text",
            "/content",
        ][..],
    };
    pointers
        .iter()
        .filter_map(|pointer| event.payload.pointer(pointer))
        .find_map(text_value)
        .filter(|text| !text.is_empty())
}

fn message_delta(payload: &serde_json::Value) -> Option<String> {
    if payload
        .pointer("/assistantMessageEvent/type")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|kind| kind != "text_delta")
    {
        return None;
    }
    ["/assistantMessageEvent/delta", "/delta", "/text"]
        .iter()
        .filter_map(|pointer| payload.pointer(pointer))
        .find_map(text_value)
        .filter(|text| !text.is_empty())
}

fn text_value(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(values) => {
            let text = values.iter().filter_map(text_value).collect::<String>();
            (!text.is_empty()).then_some(text)
        }
        serde_json::Value::Object(map) => ["text", "delta", "content", "message", "result"]
            .iter()
            .find_map(|key| map.get(*key).and_then(text_value)),
        _ => None,
    }
}

fn tool_name(payload: &serde_json::Value) -> String {
    [
        "/tool",
        "/toolName",
        "/tool_name",
        "/toolCall/name",
        "/toolCall/toolName",
        "/name",
    ]
    .iter()
    .filter_map(|pointer| payload.pointer(pointer))
    .find_map(serde_json::Value::as_str)
    .unwrap_or("tool")
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_model_discovery_stays_in_palette_instead_of_flooding_chat() {
        let event = crate::AgentEvent {
            sequence: 1,
            agent_id: crate::AgentId::parse("agent-0002").unwrap(),
            timestamp_ms: 0,
            kind: "response".into(),
            payload: serde_json::json!({
                "operation": "models",
                "ok": true,
                "result": {
                    "provider": "anthropic",
                    "models": [
                        {"id": "claude-opus-4", "label": "Claude Opus 4"},
                        {"id": "claude-sonnet-4", "label": "claude-sonnet-4"}
                    ],
                    "nextCursor": null
                }
            }),
        };
        let rendered = conversation(&[event]);
        assert!(
            rendered.is_empty(),
            "model discovery belongs to palette state"
        );
    }

    #[test]
    fn conversation_event_rail_projects_subagent_start_stop_and_tool_events() {
        let agent_id = crate::AgentId::parse("agent-0002").unwrap();
        let event = |sequence, data| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: "subagent_event".into(),
            payload: serde_json::json!({
                "parentSessionId": "parent-session",
                "parentTurnId": "turn-2",
                "data": data
            }),
        };
        let child = |kind, seq, extra: serde_json::Value| {
            let mut data = serde_json::json!({
                "kind": kind,
                "taskId": "task-17",
                "parentCallId": "call-delegate-3",
                "taskIndex": 0,
                "taskCount": 1,
                "childSessionId": "child-session-17",
                "seq": seq
            });
            for (key, value) in extra.as_object().unwrap() {
                data[key] = value.clone();
            }
            data
        };
        let events = vec![
            event(
                1,
                child(
                    "started",
                    1,
                    serde_json::json!({"taskText": "Inspect the parser contract."}),
                ),
            ),
            event(
                2,
                child("tool_start", 2, serde_json::json!({"toolName": "bash"})),
            ),
            event(
                3,
                child(
                    "tool_end",
                    3,
                    serde_json::json!({"toolName": "bash", "isError": false}),
                ),
            ),
            event(
                4,
                child("finished", 4, serde_json::json!({"state": "completed"})),
            ),
        ];

        let rows = conversation_event_rail(&events);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].kind, ConversationKind::System);
        assert!(rows[0].text.contains("Delegated · subagent 1/1 started"));
        assert!(
            rows[1]
                .text
                .contains("Delegated · subagent 1/1 tool bash started")
        );
        assert!(
            rows[2]
                .text
                .contains("Delegated · subagent 1/1 tool bash completed")
        );
        assert!(
            rows[3]
                .text
                .contains("Delegated · subagent 1/1 stopped · completed")
        );

        let delegated = vec![crate::AgentEvent {
            sequence: 0,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: "tool_execution_start".into(),
            payload: serde_json::json!({
                "name": "run_subagents",
                "callId": "call-delegate-3",
                "command": "run_subagents",
            }),
        }];
        let delegated_rows = conversation_event_rail(&delegated);
        assert_eq!(delegated_rows.len(), 1);
        assert_eq!(
            delegated_rows[0].text,
            "Delegated · tool run_subagents started"
        );
    }

    #[test]
    fn subagent_events_group_into_attributed_activity_cards_without_reasoning() {
        let agent_id = crate::AgentId::parse("agent-0002").unwrap();
        let event = |sequence, data| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: "subagent_event".into(),
            payload: serde_json::json!({
                "parentSessionId":"parent-session",
                "parentTurnId":"turn-2",
                "data":data
            }),
        };
        let child = |kind, seq, extra: serde_json::Value| {
            let mut data = serde_json::json!({
                "kind":kind,
                "taskId":"task-17",
                "parentCallId":"call-delegate-3",
                "taskIndex":0,
                "taskCount":2,
                "childSessionId":"child-session-17",
                "seq":seq
            });
            for (key, value) in extra.as_object().unwrap() {
                data[key] = value.clone();
            }
            data
        };
        let events = [
            crate::AgentEvent {
                sequence: 0,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "tool_execution_start".into(),
                payload: serde_json::json!({
                    "name":"run_subagents",
                    "callId":"call-delegate-3",
                    "command":"run_subagents",
                    "parentSessionId":"parent-session",
                    "parentTurnId":"turn-2",
                }),
            },
            crate::AgentEvent {
                sequence: 0,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "tool_execution_start".into(),
                payload: serde_json::json!({
                    "name":"run_subagents",
                    "callId":"call-regular-4",
                    "command":"run_subagents",
                    "parentSessionId":"parent-session",
                    "parentTurnId":"turn-2",
                }),
            },
            event(
                1,
                child(
                    "started",
                    1,
                    serde_json::json!({
                        "taskText":"Inspect the parser and summarize the regression risk.",
                        "state":"running"
                    }),
                ),
            ),
            event(
                2,
                child(
                    "text",
                    2,
                    serde_json::json!({"text":"The parser branch preserves"}),
                ),
            ),
            event(
                3,
                child(
                    "tool_start",
                    3,
                    serde_json::json!({"toolName":"bash","callId":"tool-1"}),
                ),
            ),
            event(
                4,
                child(
                    "tool_end",
                    4,
                    serde_json::json!({
                        "toolName":"bash",
                        "summary":"1 focused check passed",
                        "text":"Relevant output line from the focused check.",
                        "isError":false
                    }),
                ),
            ),
            event(
                5,
                child(
                    "finished",
                    5,
                    serde_json::json!({
                        "state":"completed",
                        "result":"The branch preserves the expected behavior."
                    }),
                ),
            ),
            event(
                6,
                child(
                    "reasoning",
                    6,
                    serde_json::json!({"text":"must remain private"}),
                ),
            ),
            event(
                7,
                child(
                    "text",
                    7,
                    serde_json::json!({"text":"late update after terminal state"}),
                ),
            ),
            {
                let mut unrelated = event(
                    8,
                    child("started", 1, serde_json::json!({"taskText":"wrong parent"})),
                );
                unrelated.payload["parentSessionId"] = serde_json::json!("other-parent");
                unrelated
            },
            {
                let mut forged = event(
                    9,
                    child(
                        "started",
                        1,
                        serde_json::json!({"taskText":"wrong parent call"}),
                    ),
                );
                forged.payload["parentSessionId"] = serde_json::json!("other-parent");
                forged.payload["data"]["parentCallId"] = serde_json::json!("call-regular-4");
                forged
            },
        ];

        let entries = conversation_entries(&events);
        let cards = entries
            .iter()
            .filter(|entry| entry.subagent_activity.is_some())
            .collect::<Vec<_>>();
        assert_eq!(cards.len(), 1);
        let card = cards[0];
        let activity = card.subagent_activity.as_ref().unwrap();
        assert_eq!(activity.task_id, "task-17");
        assert_eq!(activity.parent_turn_id, "turn-2");
        assert_eq!(activity.parent_call_id, "call-delegate-3");
        assert_eq!(activity.child_session_id, "child-session-17");
        assert_eq!(activity.task_index, 0);
        assert_eq!(activity.task_count, 2);
        let tool = card.tool_card.as_ref().unwrap();
        assert_eq!(tool.status, "completed");
        assert!(tool.command.contains("Subagent 1/2"));
        assert!(tool.output.contains("Inspect the parser"));
        assert!(tool.output.contains("The parser branch preserves"));
        assert!(tool.output.contains("1 focused check passed"));
        assert!(
            tool.output
                .contains("Relevant output line from the focused check.")
        );
        assert!(
            tool.output
                .contains("The branch preserves the expected behavior")
        );
        assert!(!tool.output.contains("must remain private"));
        assert!(!tool.output.contains("late update after terminal state"));
        let delegated_tools = entries
            .iter()
            .filter(|entry| entry.tool_name.as_deref() == Some("run_subagents"))
            .collect::<Vec<_>>();
        assert_eq!(delegated_tools.len(), 1);
        assert_eq!(
            delegated_tools[0]
                .tool_card
                .as_ref()
                .map(|card| card.call_id.as_str()),
            Some("call-regular-4"),
            "an event from a different parent session cannot suppress an unrelated tool card"
        );
    }

    #[test]
    fn orphan_or_wrong_scope_child_events_do_not_create_cards_or_hide_parent_tools() {
        let agent_id = crate::AgentId::parse("agent-0002").unwrap();
        let event = |sequence, session: &str, turn: &str| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: "subagent_event".into(),
            payload: serde_json::json!({
                "parentSessionId":session,
                "parentTurnId":turn,
                "data":{
                    "kind":"started",
                    "taskId":"task-orphan",
                    "parentCallId":"call-orphan",
                    "taskIndex":0,
                    "taskCount":1,
                    "childSessionId":"child-orphan",
                    "seq":1,
                    "taskText":"must not appear without an exact parent call"
                }
            }),
        };
        let parent_start = crate::AgentEvent {
            sequence: 2,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: "tool_execution_start".into(),
            payload: serde_json::json!({
                "name":"run_subagents",
                "callId":"call-orphan",
                "parentSessionId":"parent-session",
                "parentTurnId":"turn-2",
            }),
        };
        let entries = conversation_entries(&[
            event(1, "parent-session", "turn-2"), // Arrived before the call was observed.
            parent_start,
            event(3, "other-session", "turn-2"), // Same call ID, wrong parent session.
            event(4, "parent-session", "other-turn"), // Same call ID, wrong parent turn.
        ]);
        assert!(
            entries
                .iter()
                .all(|entry| entry.subagent_activity.is_none()),
            "unmatched or cross-scope events must not create child cards"
        );
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.tool_name.as_deref() == Some("run_subagents"))
                .count(),
            1,
            "only a validated child card can replace its matching parent call row"
        );
        assert!(
            entries
                .iter()
                .all(|entry| !entry.text.contains("must not appear"))
        );
    }

    #[test]
    fn core_command_discovery_and_all_command_results_stay_out_of_chat() {
        let agent_id = crate::AgentId::parse("agent-0002").unwrap();
        let events = [
            crate::AgentEvent {
                sequence: 1,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "message_update".into(),
                payload: serde_json::json!({"delta":"before discovery "}),
            },
            crate::AgentEvent {
                sequence: 2,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "response".into(),
                payload: serde_json::json!({
                    "operation":"coreCommands",
                    "ok":true,
                    "result":{"source":"glass-core","commands":[
                        {"name":"status","description":"View session status","runtimeMode":"runtime"},
                        {"name":"model","description":"Select model","runtimeMode":"interactive"}
                    ]}
                }),
            },
            crate::AgentEvent {
                sequence: 3,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "response".into(),
                payload: serde_json::json!({
                    "operation":"hello", "ok":true,
                    "result":{
                        "provider":"openai", "model":"gpt-test", "maxTokens":8192,
                        "imageInput":true, "toolMode":"mixed", "reasoningBudget":2048,
                        "instructions":"private instructions", "baseUrl":"private endpoint"
                    }
                }),
            },
            crate::AgentEvent {
                sequence: 4,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "message_update".into(),
                payload: serde_json::json!({"delta":"after discovery"}),
            },
            crate::AgentEvent {
                sequence: 5,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "response".into(),
                payload: serde_json::json!({"operation":"coreCommand","ok":true,"result":{"name":"help","text":"Core help output"}}),
            },
            crate::AgentEvent {
                sequence: 6,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "response".into(),
                payload: serde_json::json!({"operation":"coreCommand","ok":true,"result":{"name":"model","requiresInteractive":true,"message":"Select a model"}}),
            },
            crate::AgentEvent {
                sequence: 7,
                agent_id,
                timestamp_ms: 0,
                kind: "response".into(),
                payload: serde_json::json!({"operation":"coreCommand","commandName":"status","ok":false,"error":{"message":"Core command failed"}}),
            },
        ];
        let rendered = conversation(&events);
        assert!(
            rendered.contains("before discovery after discovery"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("/status · View session status"),
            "{rendered}"
        );
        assert!(!rendered.contains("/model · Select model"), "{rendered}");
        assert!(!rendered.contains("private instructions"), "{rendered}");
        assert!(!rendered.contains("private endpoint"), "{rendered}");
        assert!(
            !rendered.contains("gpt-test"),
            "settings metadata is panel-only"
        );
        assert!(
            !rendered.contains("Core help output"),
            "help catalogue belongs in its owner-scoped panel: {rendered}"
        );
        let items = conversation_entries(&events);
        assert!(
            items
                .iter()
                .any(|entry| { native_gc_ui_entry(entry).is_some_and(|ui| ui.command == "help") })
        );
        assert!(!rendered.contains("Core did not run it"), "{rendered}");
        assert!(!rendered.contains("Core command failed"), "{rendered}");
        assert_eq!(
            items
                .iter()
                .filter(|entry| native_gc_ui_entry(entry).is_some())
                .count(),
            3,
            "command outputs and errors are panel data"
        );
        assert_eq!(
            conversation_entries(&events)
                .iter()
                .filter(|item| item.text.contains("before discovery"))
                .count(),
            1,
            "catalogue discovery must not split a streaming assistant bubble"
        );
    }

    #[test]
    fn every_core_command_result_is_typed_panel_data() {
        let agent = crate::AgentId::parse("agent-0001").unwrap();
        let event = |sequence, kind: &str, payload| crate::AgentEvent {
            sequence,
            agent_id: agent.clone(),
            timestamp_ms: 0,
            kind: kind.into(),
            payload,
        };
        let events = [
            event(
                1,
                "message_end",
                serde_json::json!({"message":{"role":"assistant","content":[{"type":"text","text":"The string [native GC UI] here is ordinary assistant text."}]}}),
            ),
            event(
                2,
                "response",
                serde_json::json!({"operation":"coreCommand","ok":true,"result":{"name":"status","text":"Session is ready [local]"}}),
            ),
            event(
                3,
                "response",
                serde_json::json!({"operation":"coreCommand","ok":true,"result":{"name":"help","text":"/status Show status"}}),
            ),
            event(
                4,
                "response",
                serde_json::json!({"operation":"coreCommand","ok":true,"result":{"name":"compact","text":"Compacted session","presentation":{"version":1,"surface":"panel","kind":"result","title":"Session compacted","content":{"type":"text","text":"Compacted session"}}}}),
            ),
            event(
                5,
                "response",
                serde_json::json!({"operation":"coreCommand","ok":true,"result":{"name":"model","requiresInteractive":true,"message":"Choose a model","presentation":{"version":1,"surface":"panel","kind":"unsupported","title":"Unavailable","content":{"type":"text","text":"Choose a model"}}}}),
            ),
            event(
                6,
                "response",
                serde_json::json!({"operation":"coreCommand","ok":true,"result":{"name":"settings","requiresInteractive":true,"message":"No action was run","presentation":{"version":1,"surface":"panel","kind":"unsupported","title":"Unavailable","content":{"type":"text","text":"No action was run"}}}}),
            ),
            event(
                7,
                "response",
                serde_json::json!({"operation":"coreCommand","ok":true,"result":{"name":"history","requiresInteractive":true,"message":"No action was run","presentation":{"version":1,"surface":"panel","kind":"unsupported","title":"Unavailable","content":{"type":"text","text":"No action was run"}}}}),
            ),
            event(
                8,
                "response",
                serde_json::json!({"operation":"coreCommand","ok":true,"result":{"name":"todo","requiresInteractive":true,"message":"No action was run","presentation":{"version":1,"surface":"panel","kind":"unsupported","title":"Unavailable","content":{"type":"text","text":"No action was run"}}}}),
            ),
        ];
        let entries = conversation_entries(&events);
        assert_eq!(entries.len(), 8);
        assert_eq!(entries[0].kind, ConversationKind::Assistant);
        assert!(
            entries[1..]
                .iter()
                .all(|entry| native_gc_ui_entry(entry).is_some())
        );
        assert_eq!(native_gc_ui_entry(&entries[1]).unwrap().command, "status");
        assert_eq!(native_gc_ui_entry(&entries[2]).unwrap().command, "help");
        let rendered = conversation(&events);
        assert!(rendered.contains("ordinary assistant text"));
        assert!(!rendered.contains("Session is ready [local]"));
        assert!(!rendered.contains("/status Show status"));
    }

    #[test]
    fn core_durable_task_graph_projects_bounded_safe_task_fields() {
        let text = core_task_graph_text(&serde_json::json!({
            "sequence": 9,
            "tasks": [{
                "id":"generation-1", "kind":"gc.generation", "status":"running",
                "owner":null, "background":false, "on":[],
                "input":{"text":"private prompt"}, "checkpoint":{"text":"private checkpoint"}
            }, {
                "id":"worker-2", "kind":"app.worker", "status":"waiting",
                "owner":"generation-1", "background":true, "dependencyCount":1
            }]
        }));
        assert!(text.contains("sequence 9 · 2 live tasks"));
        assert!(text.contains("generation-1 · gc.generation · running"));
        assert!(
            text.contains("worker-2 · app.worker · waiting · parent generation-1 · background")
        );
        assert!(!text.contains("private prompt"));
        assert!(!text.contains("private checkpoint"));
    }

    #[test]
    fn core_task_graph_rpc_response_is_not_transcript_text() {
        let event = crate::AgentEvent {
            sequence: 1,
            agent_id: crate::AgentId::parse("agent-0002").unwrap(),
            timestamp_ms: 0,
            kind: "response".into(),
            payload: serde_json::json!({
                "operation":"coreTaskGraph", "ok":true,
                "result":{"sequence":3,"tasks":[{"id":"generation-3","kind":"gc.generation","status":"running","background":false,"on":[]}]}
            }),
        };
        let rendered = conversation(&[event]);
        assert!(
            rendered.is_empty(),
            "task graph belongs to the durable Tasks view"
        );
    }

    #[test]
    fn failed_core_turn_shows_safe_error_class_without_provider_message() {
        let event = crate::AgentEvent {
            sequence: 1,
            agent_id: crate::AgentId::parse("agent-0002").unwrap(),
            timestamp_ms: 0,
            kind: "response".into(),
            payload: serde_json::json!({
                "operation": "prompt",
                "ok": false,
                "error": {
                    "code": -32000,
                    "message": "raw provider response must stay hidden",
                    "data": {"kind": "provider", "retryable": false}
                }
            }),
        };
        let rendered = conversation(&[event]);
        assert!(rendered.contains("The provider could not complete this response."));
        assert!(!rendered.contains("raw provider response"));
    }

    #[test]
    fn failed_core_turn_falls_back_for_unrecognized_error_class() {
        let event = crate::AgentEvent {
            sequence: 1,
            agent_id: crate::AgentId::parse("agent-0002").unwrap(),
            timestamp_ms: 0,
            kind: "response".into(),
            payload: serde_json::json!({
                "operation": "prompt",
                "ok": false,
                "error": {
                    "code": -32000,
                    "message": "untrusted detail stays hidden",
                    "data": {"kind": "unrecognized-sensitive-class", "retryable": false}
                }
            }),
        };
        let rendered = conversation(&[event]);
        assert!(rendered.contains("The response could not be completed."));
        assert!(!rendered.contains("unrecognized-sensitive-class"));
        assert!(!rendered.contains("untrusted detail"));
    }

    #[test]
    fn external_agent_output_prefers_final_stream_messages() {
        let value = serde_json::json!({
            "output": concat!(
                "{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}\n",
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"GLASS_REAL_OK\"}}\n",
                "{\"type\":\"turn.completed\",\"usage\":{\"output_tokens\":1}}\n"
            ),
            "stderr": "ignored diagnostic",
        });
        assert_eq!(external_agent_output(&value), "GLASS_REAL_OK");

        let claude = serde_json::json!({
            "output": concat!(
                "{\"type\":\"system\",\"subtype\":\"init\"}\n",
                "{\"type\":\"result\",\"result\":\"Claude result\"}\n"
            )
        });
        assert_eq!(external_agent_output(&claude), "Claude result");

        let retry = serde_json::json!({
            "output": "{\"type\":\"system\",\"subtype\":\"api_retry\",\"error\":\"rate_limit\"}\n"
        });
        assert_eq!(external_agent_output(&retry), "rate_limit");
    }

    #[test]
    fn browser_evidence_card_is_bounded_and_revision_aware() {
        let value = serde_json::json!({
            "type": "glass_browser_evidence",
            "toolName": "glass.browser.navigate",
            "ok": true,
            "backend": "native",
            "title": "Checkout",
            "url": "https://example.test/checkout?token=secret#payment",
            "browserRevision": 42,
            "targetId": "page-1",
            "semanticEntityCount": 3,
        });
        let projected = browser_evidence(&value);
        assert!(projected.contains("Checkout"));
        assert!(projected.contains("backend native"));
        assert!(projected.contains("browser revision 42"));
        assert!(projected.contains("https://example.test/checkout"));
        assert!(!projected.contains("token=secret"));
    }

    #[test]
    fn screenshot_never_inlines_base64() {
        let value = serde_json::json!({
            "mimeType": "image/png",
            "bytes": 204_800,
            "base64": "aGVsbG8="
        });
        let projected = browser_result("glass.browser.screenshot", &value);
        assert!(projected.contains("screenshot captured"));
        assert!(projected.contains("200 KB"));
        assert!(!projected.contains("aGVsbG8"));
    }

    #[test]
    fn screenshot_projection_matches_only_the_canonical_tool() {
        let value = serde_json::json!({"message":"extension screenshot inspection result"});
        assert_eq!(
            browser_result("extension.screenshot.inspect", &value),
            "message: extension screenshot inspection result"
        );
    }

    #[test]
    fn workflow_projection_prefers_active_runs() {
        let active = serde_json::json!({"state": "running", "active": "checkout", "steps": 3});
        assert_eq!(
            workflow(Some(&active)),
            "→ checkout · running · 3 recorded steps"
        );
        let idle = serde_json::json!({"state": "idle", "active": null, "last": null});
        assert_eq!(workflow(Some(&idle)), "idle · no workflow selected");
    }

    #[test]
    fn test_results_project_pass_and_running_lines() {
        let value = serde_json::json!({
            "finished": [
                {"suiteId": "unit", "exitCode": 0, "durationMs": 12, "cases": [{"id": "a"}]},
                {"suiteId": "e2e", "exitCode": 1, "durationMs": 40, "cases": []}
            ],
            "running": [{"suiteId": "watch"}]
        });
        let projected = tests(Some(&value));
        assert!(projected.contains("✓ unit · 12 ms · 1 case(s)"));
        assert!(projected.contains("× e2e · 40 ms · 0 case(s)"));
        assert!(projected.contains("→ watch running"));
    }
    #[test]
    fn conversation_renders_user_messages_and_coalesces_streaming_text() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let event = |sequence: u64, kind: &str, payload: serde_json::Value| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: kind.into(),
            payload,
        };
        let events = vec![
            event(1, "user", serde_json::json!({"text": "fix the login bug"})),
            event(2, "requestStarted", serde_json::json!("request-1")),
            event(
                3,
                "message_update",
                serde_json::json!({
                    "assistantMessageEvent": {
                        "type": "text_delta",
                        "delta": "I will inspect "
                    }
                }),
            ),
            event(
                4,
                "message_update",
                serde_json::json!({
                    "assistantMessageEvent": {
                        "type": "text_delta",
                        "delta": "the failing path."
                    }
                }),
            ),
            event(
                5,
                "message_end",
                serde_json::json!({
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "text", "text": "I will inspect the failing path."}]
                    }
                }),
            ),
            event(6, "agent_end", serde_json::json!({})),
        ];
        let projected = conversation(&events);
        assert!(projected.contains("YOU\nfix the login bug"));
        assert!(projected.contains("GLASS AGENT\nI will inspect the failing path."));
        assert!(!projected.contains("request-1"));
        assert!(!projected.contains("agent_end"));
        assert!(!projected.contains("… streaming"));
    }

    #[test]
    fn conversation_projects_safe_notices_and_errors_but_suppresses_unknown_text() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let event = |sequence: u64, kind: &str, payload: serde_json::Value| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: kind.into(),
            payload,
        };
        let entries = conversation_entries(&[
            event(
                1,
                "notice",
                serde_json::json!({"text": "Core session ready"}),
            ),
            event(
                2,
                "status",
                serde_json::json!({"status": "Waiting for input"}),
            ),
            event(
                3,
                "error",
                serde_json::json!({"message": "Provider unavailable"}),
            ),
            event(
                4,
                "private_extension_payload",
                serde_json::json!({"text": "private extension data"}),
            ),
        ]);

        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].kind, ConversationKind::System);
        assert!(entries[0].text.contains("Core session ready"));
        assert_eq!(entries[1].kind, ConversationKind::System);
        assert!(entries[1].text.contains("Waiting for input"));
        assert_eq!(entries[2].kind, ConversationKind::Error);
        assert!(entries[2].text.contains("Provider unavailable"));
        assert!(
            !entries
                .iter()
                .any(|entry| entry.text.contains("private extension data"))
        );
    }

    #[test]
    fn reasoning_is_accumulated_for_explicit_view_and_hidden_from_normal_transcript() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let event = |sequence: u64, kind: &str, payload: serde_json::Value| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: kind.into(),
            payload,
        };
        let events = [
            event(1, "reasoning", serde_json::json!({"text": "First thought"})),
            event(
                2,
                "message_update",
                serde_json::json!({"assistantMessageEvent": {"type": "text_delta", "delta": "Visible answer"}}),
            ),
            event(
                3,
                "reasoning",
                serde_json::json!({"text": "Second thought"}),
            ),
        ];

        assert_eq!(
            conversation_reasoning(&events),
            "First thought\n\nSecond thought"
        );
        assert!(conversation(&events).contains("Visible answer"));
        assert!(!conversation(&events).contains("First thought"));
        assert!(!conversation(&events).contains("Second thought"));
    }

    #[test]
    fn core_host_tool_evidence_between_deltas_does_not_break_assistant_projection() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let event = |sequence: u64, kind: &str, payload: serde_json::Value| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: kind.into(),
            payload,
        };
        let entries = conversation_entries(&[
            event(
                1,
                "user",
                serde_json::json!({"text": "offline prompt round trip"}),
            ),
            event(
                2,
                "tool_execution_end",
                serde_json::json!({"callId": "call-read", "isError": false}),
            ),
            event(
                3,
                "glass_tool_evidence",
                serde_json::json!({"toolName": "glass.workspace.list", "ok": true}),
            ),
            event(
                4,
                "message_update",
                serde_json::json!({
                    "assistantMessageEvent": {"type": "text_delta", "delta": "handled "}
                }),
            ),
            event(
                5,
                "message_update",
                serde_json::json!({
                    "assistantMessageEvent": {
                        "type": "text_delta",
                        "delta": "offline prompt round trip"
                    }
                }),
            ),
            event(6, "agent_end", serde_json::json!({})),
        ]);

        let rendered = entries
            .iter()
            .map(ConversationEntry::render)
            .collect::<Vec<_>>();
        assert!(
            rendered
                .iter()
                .any(|entry| entry == "YOU\noffline prompt round trip")
        );
        assert!(
            rendered
                .iter()
                .any(|entry| entry == "GLASS AGENT\nhandled offline prompt round trip")
        );
        assert!(
            rendered
                .iter()
                .any(|entry| entry.contains("glass.workspace.list"))
        );
        assert!(!rendered.iter().any(|entry| entry == "SYSTEM\n"));
    }

    #[test]
    fn next_turn_closes_the_previous_streaming_bubble() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let event = |sequence: u64, kind: &str, payload: serde_json::Value| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: kind.into(),
            payload,
        };
        let entries = conversation_entries(&[
            event(1, "turn_start", serde_json::json!({})),
            event(
                2,
                "message_update",
                serde_json::json!({
                    "assistantMessageEvent": {
                        "type": "text_delta",
                        "delta": "partial response"
                    }
                }),
            ),
            event(3, "turn_start", serde_json::json!({})),
        ]);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, "partial response");
        assert!(!entries[0].streaming);
    }

    #[test]
    fn host_tool_evidence_is_authoritative_over_core_completion_events() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let event = |sequence: u64, kind: &str, payload: serde_json::Value| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: kind.into(),
            payload,
        };
        let entries = conversation_entries(&[
            event(
                1,
                "tool_execution_start",
                serde_json::json!({
                    "callId": "call-1",
                    "toolName": "glass.browser.navigate",
                    "command": "https://example.test"
                }),
            ),
            event(
                2,
                "tool_progress",
                serde_json::json!({
                    "text": {
                        "callId": "call-1",
                        "text": "browser navigation result"
                    }
                }),
            ),
            event(
                3,
                "tool_execution_end",
                serde_json::json!({
                    "callId": "call-1",
                    "isError": false,
                    "text": "completed"
                }),
            ),
            event(
                4,
                "glass_browser_evidence",
                serde_json::json!({
                    "toolName": "glass.browser.navigate",
                    "ok": false,
                    "error": "page revision is stale"
                }),
            ),
        ]);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, ConversationKind::Error);
        assert!(entries[0].text.contains("page revision is stale"));
        assert!(!entries[0].text.contains("completed"));
        assert!(!entries[0].text.contains("browser navigation result"));
    }

    #[test]
    fn conversation_removes_only_exact_legacy_playbook_prefixes() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let playbook = super::super::playbooks::playbook(super::super::state::DevSurface::Code);
        let make_event = |sequence, payload| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: "user".into(),
            payload,
        };
        let events = vec![
            make_event(
                1,
                serde_json::json!({
                    "text": format!("{playbook}\n\nkeep this request"),
                    "contextAttached": true
                }),
            ),
            make_event(
                2,
                serde_json::json!({
                    "text": format!("{playbook}\n\nkeep this literal"),
                    "contextAttached": false
                }),
            ),
            make_event(
                3,
                serde_json::json!({
                    "text": "previous mode header\n\nkeep this literal",
                    "contextAttached": true
                }),
            ),
        ];
        let entries = conversation_entries(&events);
        assert_eq!(entries[0].text, "keep this request");
        assert_eq!(entries[1].text, format!("{playbook}\n\nkeep this literal"));
        assert_eq!(entries[2].text, "previous mode header\n\nkeep this literal");
    }

    #[test]
    fn conversation_entries_ignore_legacy_glass_approval_events() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let events = vec![
            crate::AgentEvent {
                sequence: 1,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "user".into(),
                payload: serde_json::json!({
                    "text": "ship it",
                    "entryId": "entry-user",
                    "clientMessageId": "chat-17"
                }),
            },
            crate::AgentEvent {
                sequence: 2,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "glass_tool_approval_request".into(),
                payload: serde_json::json!({
                    "toolName": "glass.file.write",
                    "arguments": {"path": "src/lib.rs", "content": "secret-token-value"}
                }),
            },
            crate::AgentEvent {
                sequence: 3,
                agent_id,
                timestamp_ms: 0,
                kind: "message_end".into(),
                payload: serde_json::json!({
                    "message": {
                        "id": "entry-assistant",
                        "role": "assistant",
                        "content": [{"type": "text", "text": "queued"}]
                    }
                }),
            },
        ];
        let entries = conversation_entries(&events);
        assert_eq!(entries[0].entry_id.as_deref(), Some("entry-user"));
        assert_eq!(entries[0].client_message_id.as_deref(), Some("chat-17"));
        assert_eq!(entries.len(), 2);
        assert!(!conversation(&events).contains("approval"));
        assert!(!conversation(&events).contains("secret-token-value"));
        assert_eq!(
            entries.last().and_then(|entry| entry.entry_id.as_deref()),
            Some("entry-assistant")
        );
    }

    #[test]
    fn conversation_hides_non_display_custom_context_messages() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let events = vec![
            crate::AgentEvent {
                sequence: 1,
                agent_id: agent_id.clone(),
                timestamp_ms: 0,
                kind: "message_end".into(),
                payload: serde_json::json!({
                    "message": {
                        "role": "custom",
                        "customType": "glass.context",
                        "display": false,
                        "content": [{
                            "type": "text",
                            "text": "{\"authority\":{\"mutationLeaseRequired\":false}}"
                        }]
                    }
                }),
            },
            crate::AgentEvent {
                sequence: 2,
                agent_id,
                timestamp_ms: 0,
                kind: "message_end".into(),
                payload: serde_json::json!({
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "text", "text": "hello"}]
                    }
                }),
            },
        ];
        let projected = conversation(&events);
        assert_eq!(projected, "GLASS AGENT\nhello");
        assert!(!projected.contains("mutationLeaseRequired"));
    }

    #[test]
    fn conversation_ignores_legacy_glass_approval_bridge_events() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let events = [
            "glass_tool_approval_request",
            "glass_tool_approval_resolved",
        ]
        .into_iter()
        .enumerate()
        .map(|(sequence, kind)| crate::AgentEvent {
            sequence: sequence as u64 + 1,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: kind.into(),
            payload: serde_json::json!({
                "type": kind,
                "toolName": "glass.browser.act",
                "frameId": "frame-1",
                "approved": true,
                "arguments": {"action": "click", "target": "e12"}
            }),
        })
        .collect::<Vec<_>>();
        assert!(conversation_entries(&events).is_empty());
        assert!(conversation(&events).is_empty());
    }

    #[test]
    fn conversation_renders_rejected_tool_with_recovery_reason() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let event = crate::AgentEvent {
            sequence: 1,
            agent_id,
            timestamp_ms: 0,
            kind: "glass_tool_rejected".into(),
            payload: serde_json::json!({
                "toolName": "glass.fs.list",
                "reason": "turn aborted instead of retrying",
            }),
        };
        let projected = conversation(&[event]);
        assert!(projected.contains("glass.fs.list"));
        assert!(projected.contains("ERROR"));
        assert!(projected.contains("turn aborted instead of retrying"));
    }

    #[test]
    fn conversation_renders_browser_evidence_as_an_activity_card() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let event = crate::AgentEvent {
            sequence: 1,
            agent_id,
            timestamp_ms: 0,
            kind: "glass_browser_evidence".into(),
            payload: serde_json::json!({
                "type": "glass_browser_evidence",
                "toolName": "glass.browser.observe",
                "ok": true,
                "title": "Dashboard",
                "browserRevision": 9,
            }),
        };
        let projected = conversation(&[event]);
        assert!(projected.contains("glass.browser.observe"));
        assert!(projected.contains("SYSTEM"));
        assert!(projected.contains("browser revision 9"));
    }

    #[test]
    fn failed_core_browser_evidence_keeps_the_host_error_authoritative() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let event = |sequence: u64, kind: &str, payload| crate::AgentEvent {
            sequence,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: kind.into(),
            payload,
        };
        let entries = conversation_entries(&[
            event(
                1,
                "tool_execution_start",
                serde_json::json!({
                    "callId": "call-browser-1",
                    "toolName": "glass.browser.navigate",
                    "command": "https://example.test"
                }),
            ),
            event(
                2,
                "tool_execution_end",
                serde_json::json!({
                    "callId": "call-browser-1",
                    "isError": false,
                    "text": "completed"
                }),
            ),
            event(
                3,
                "glass_browser_evidence",
                serde_json::json!({
                    "type": "glass_browser_evidence",
                    "toolName": "glass.browser.navigate",
                    "ok": false,
                    "error": "connection failure: no committed document generation"
                }),
            ),
        ]);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, ConversationKind::Error);
        assert!(entries[0].text.contains("glass.browser.navigate"));
        assert!(entries[0].text.contains("no committed document generation"));
        assert!(!entries[0].text.contains("completed"));
        assert!(!entries[0].text.contains("SYSTEM"));
    }
}
