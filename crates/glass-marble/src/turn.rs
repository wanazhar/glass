//! One durable Glass marble turn: submit, stream, settle.

use crate::{
    MarbleError,
    conversation::{CancelToken, Conversation, RunBudget},
    live::LiveTurn,
};
use glass_runtime_client::TurnInput;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The same tool with the same arguments this many times in a row is a loop.
pub(crate) const REPEAT_LIMIT: usize = 3;
/// This many failed tool calls in a row, with none succeeding, is no progress.
pub(crate) const NO_PROGRESS_LIMIT: usize = 6;
/// Rounds of calls that all failed before a failure run counts as no
/// progress, so the model can react to the errors it was shown first.
pub(crate) const NO_PROGRESS_ROUNDS: usize = 3;

/// What the model is told about how long it may work, every turn.
pub fn budget_note() -> String {
    format!(
        "Working time: there is no tool-call or time limit. Keep going on your own through routine steps without asking permission. Finish only when the goal is met and you have checked the result yourself (re-read what you wrote, re-run the command, open the file or page); never report success you have not verified. A check counts only if it could have shown you were wrong: for anything \"latest\" or \"current\", read a source that would list a newer item, not one scoped to the answer you already have. If you are blocked on something only the person can give, say exactly what it is, ask once, clearly, and stop; if you repeat the same call {REPEAT_LIMIT} times or {NO_PROGRESS_LIMIT} calls in a row fail over {NO_PROGRESS_ROUNDS} rounds, the turn pauses, so change approach instead. If the provider rate-limits you, the turn waits and resumes by itself. Keep your plan and progress in your state notes and todo: long work is compacted in the background and they carry over. Asking, handing off and delegating return at once and never wait.\n"
    )
}

/// Turns have no wall-clock limit; this only fills waits that need an instant.
fn no_deadline() -> Instant {
    let now = Instant::now();
    now.checked_add(Duration::from_secs(u64::from(u32::MAX)))
        .unwrap_or(now)
}

/// Durable turn submitted to a Glass conversation.
#[derive(Debug, Clone)]
pub struct MarbleTurn {
    /// Durable conversation to submit to; `None` creates a fresh one.
    pub conversation_id: Option<String>,
    pub device_time_zone: Option<String>,
    /// Unique per turn; the durable request id is scoped to the conversation.
    pub request_id: String,
    /// Stable host task id when one was admitted through the product queue.
    /// Core still owns its engine task id internally; this is the durable id
    /// surfaces and routines can rely on before the engine accepts the turn.
    pub task_id: Option<String>,
    pub input: TurnInput,
}

/// Final delivered reply for one marble turn.
#[derive(Debug, Clone, PartialEq)]
pub struct MarbleReply {
    pub conversation_id: String,
    pub task_id: String,
    pub text: String,
    pub reasoning: String,
    pub usage: Option<Value>,
    pub cancelled: bool,
    pub group_action: Option<crate::threads::GroupAction>,
    pub knowledge_action: Option<crate::memory::AgentKnowledgeAction>,
}

impl MarbleReply {
    /// Short transcript preview for product surfaces and logs.
    pub fn preview(&self, limit: usize) -> String {
        let text = self.text.trim();
        if text.chars().count() <= limit {
            return text.to_string();
        }
        let mut preview: String = text.chars().take(limit).collect();
        preview.push('…');
        preview
    }
}

/// Durable identity callback: conversation id, then task id.
pub type AcceptedHook<'a> = &'a mut dyn FnMut(&str, &str);

/// Per-turn execution controls.
#[derive(Default)]
pub struct TurnOptions<'a> {
    pub group: bool,
    pub cancel: Option<&'a AtomicBool>,
    pub round_cancel: Option<&'a AtomicBool>,
    /// Called once the durable task id exists, before the model runs.
    pub on_accepted: Option<AcceptedHook<'a>>,
    /// Where to journal the turn while it runs, so a crash keeps the partial
    /// reply instead of losing everything written since admission.
    pub live: Option<&'a mut LiveTurn>,
    /// Contract total-token budget for this turn; zero or none is unlimited.
    pub max_turn_tokens: Option<u64>,
}

/// Run one durable turn, streaming every runtime event to the product bus.
/// Splits `<think>…</think>` / `<thinking>…</thinking>` blocks out of a text
/// stream into reasoning. Providers sometimes send their reasoning as plain
/// text deltas (no separate `reasoning` event), and a tag can straddle chunk
/// boundaries, so this keeps a pending tail that might be half a tag.
#[derive(Debug, Default)]
struct ThinkSplitter {
    pending: String,
    in_think: bool,
}

impl ThinkSplitter {
    const OPEN_TAGS: [&'static str; 4] = ["<thinking>", "<think>", "<thought>", "<reasoning>"];
    const CLOSE_TAGS: [&'static str; 4] = ["</thinking>", "</think>", "</thought>", "</reasoning>"];

    /// Feed one delta; returns (text, reasoning) produced by it.
    fn feed(&mut self, delta: &str) -> (String, String) {
        self.pending.push_str(delta);
        self.drain(false)
    }

    /// End of stream: unterminated input goes where the parser stood —
    /// inside an open think block it is reasoning, outside it is text.
    fn flush(&mut self) -> (String, String) {
        self.drain(true)
    }

    fn drain(&mut self, eof: bool) -> (String, String) {
        let mut text = String::new();
        let mut reasoning = String::new();
        loop {
            if self.in_think {
                match Self::find_tag(&self.pending, &Self::CLOSE_TAGS) {
                    Some((start, len)) => {
                        reasoning.push_str(&self.pending[..start]);
                        self.pending.drain(..start + len);
                        self.in_think = false;
                    }
                    None => {
                        let keep = Self::partial_tag_tail(&self.pending, &Self::CLOSE_TAGS);
                        if eof || keep == 0 {
                            reasoning.push_str(&self.pending);
                            self.pending.clear();
                        } else {
                            let cut = self.pending.len() - keep;
                            reasoning.push_str(&self.pending[..cut]);
                            self.pending.drain(..cut);
                        }
                        break;
                    }
                }
            } else {
                match Self::find_tag(&self.pending, &Self::OPEN_TAGS) {
                    Some((start, len)) => {
                        text.push_str(&self.pending[..start]);
                        self.pending.drain(..start + len);
                        self.in_think = true;
                    }
                    None => {
                        let keep = Self::partial_tag_tail(&self.pending, &Self::OPEN_TAGS);
                        if eof || keep == 0 {
                            text.push_str(&self.pending);
                            self.pending.clear();
                        } else {
                            let cut = self.pending.len() - keep;
                            text.push_str(&self.pending[..cut]);
                            self.pending.drain(..cut);
                        }
                        break;
                    }
                }
            }
        }
        (text, reasoning)
    }

    /// Earliest occurrence of any tag in `haystack` as (offset, length).
    fn find_tag(haystack: &str, tags: &[&str]) -> Option<(usize, usize)> {
        tags.iter()
            .filter_map(|tag| haystack.find(tag).map(|at| (at, tag.len())))
            .min_by_key(|(at, _)| *at)
    }

    /// Length of a trailing run that could still grow into a full tag, so it
    /// must be held for the next delta.
    fn partial_tag_tail(pending: &str, tags: &[&str]) -> usize {
        for cut in (1..=pending.len().min(10)).rev() {
            if !pending.is_char_boundary(pending.len() - cut) {
                continue;
            }
            let tail = &pending[pending.len() - cut..];
            if !tail.starts_with('<') {
                continue;
            }
            if tags.iter().any(|tag| tag.starts_with(tail)) {
                return cut;
            }
        }
        0
    }
}

pub fn run_turn(
    turn: &MarbleTurn,
    conversation: &mut Conversation,
    mut options: TurnOptions<'_>,
) -> Result<MarbleReply, MarbleError> {
    let result = (|| {
        if !conversation.can_scope_runtime() {
            conversation.sync_time_zone(turn.device_time_zone.as_deref())?;
            return run_with_retry(turn, conversation, &mut options);
        }
        let mut turn = turn.clone();
        let id = turn
            .conversation_id
            .take()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("chat-{}", crate::next_request_id()));
        let scoped = conversation.scoped_runtime(&id, turn.device_time_zone.as_deref())?;
        turn.conversation_id = Some(id.clone());
        if let Some(mut scoped) = scoped {
            let result = run_with_retry(&turn, &mut scoped, &mut options);
            conversation.close_scoped_runtime(scoped, &id);
            result
        } else {
            conversation.sync_time_zone(turn.device_time_zone.as_deref())?;
            run_with_retry(&turn, conversation, &mut options)
        }
    })();
    if let Some(live) = options.live {
        live.finish();
    }
    result
}

fn run_with_retry(
    turn: &MarbleTurn,
    conversation: &mut Conversation,
    options: &mut TurnOptions<'_>,
) -> Result<MarbleReply, MarbleError> {
    let product = conversation.product_state();
    let mut next = turn.clone();
    let mut logical_task: Option<String> = turn.task_id.clone();
    let mut budget = RunBudget::new().with_token_limit(options.max_turn_tokens);
    let mut attempt: u32 = 0;
    loop {
        if attempt > 0
            && let (Some(product), Some(task_id)) = (&product, logical_task.as_deref())
        {
            let mut state = product.lock().unwrap_or_else(|e| e.into_inner());
            state.note_task_retry(task_id);
        }
        let mut accepted = None;
        let mut on_accepted = |conversation_id: &str, task_id: &str| {
            accepted = Some((conversation_id.to_string(), task_id.to_string()));
            if let Some(hook) = options.on_accepted.as_deref_mut() {
                hook(conversation_id, task_id);
            }
        };
        let result = run_attempt(
            &next,
            conversation,
            logical_task.as_deref(),
            &mut budget,
            TurnOptions {
                group: options.group,
                cancel: options.cancel,
                round_cancel: options.round_cancel,
                on_accepted: Some(&mut on_accepted),
                live: options.live.as_deref_mut(),
                max_turn_tokens: options.max_turn_tokens,
            },
        );
        let Err(error) = &result else {
            return result;
        };
        let cancelled = || {
            options
                .cancel
                .into_iter()
                .chain(options.round_cancel)
                .any(|cancel| cancel.load(Ordering::Relaxed))
        };
        let error = error.to_string();
        if !crate::failure::transient(&error)
            || error.contains("waiting for runtime response")
            || cancelled()
        {
            return result;
        }
        let (Some(product), Some((conversation_id, task_id))) = (&product, accepted) else {
            return result;
        };
        {
            let mut state = product.lock().unwrap_or_else(|e| e.into_inner());
            if !task_tool_rows_allow_retry(&state, &conversation_id, &task_id) {
                return result;
            }
            if !state
                .conversation_mut(&conversation_id)
                .checkpoints
                .contains_key(&task_id)
            {
                return result;
            }
            state.conversation_mut(&conversation_id).retry_task_id = task_id.clone();
        }
        attempt += 1;
        let delay = provider_backoff(attempt);
        let limited = crate::failure::provider_limited(&error);
        conversation.publish(
            "task_retry",
            serde_json::json!({
                "attempt": attempt,
                "phase": "generation",
                "reason": if limited { "provider_limit" } else { "transient_failure" },
                "delaySeconds": delay.as_secs(),
                "taskId": task_id,
            }),
        );
        conversation.events().publish(
            &conversation_id,
            &task_id,
            "working",
            serde_json::json!({"text": format!(
                "{} Resuming in {} s.",
                if limited {
                    "Paused by the model provider's rate limit."
                } else {
                    "The model provider is not responding."
                },
                delay.as_secs()
            )}),
        );
        let resume_at = Instant::now() + delay;
        while Instant::now() < resume_at {
            if cancelled() {
                return result;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        conversation.ensure_runtime()?;
        next.conversation_id = Some(conversation_id);
        next.request_id = format!("{}-retry-{attempt}", turn.request_id);
        logical_task = Some(task_id);
    }
}

fn task_tool_rows_allow_retry(
    state: &crate::state::ProductState,
    conversation_id: &str,
    task_id: &str,
) -> bool {
    const READ_ONLY_BROWSER_TOOLS: &[&str] = &[
        "browser_snapshot",
        "browser_get_text",
        "browser_screenshot",
        "browser_find",
        "browser_extract",
        "browser_verify",
        "browser_console",
        "browser_network",
        "browser_wait_for",
        "glass.browser.snapshot",
        "glass.browser.get_text",
        "glass.browser.screenshot",
        "glass.browser.find",
        "glass.browser.extract",
        "glass.browser.verify",
        "glass.browser.observe",
    ];
    const READ_ONLY_HOST_TOOLS: &[&str] = &[
        "glass.screen.capture",
        crate::tools::TOOLS_LIST,
        crate::tools::TOOLS_DESCRIBE,
        "glass.workspace.list",
        "glass.workspace.read",
        "glass.workspace.search",
        "glass.marble.list",
    ];

    state
        .transcript
        .iter()
        .filter(|entry| {
            entry.conversation_id == conversation_id
                && entry.task_id == task_id
                && entry.kind == "tool"
        })
        .all(|entry| {
            let Some((tool, _)) = entry.text.split_once(" · ") else {
                return false;
            };
            let status = entry.text.rsplit(" · ").next().unwrap_or_default();
            if !matches!(status, "ok" | "failed" | "refused") {
                return false;
            }
            if crate::tools::CORE_WRITE_TOOLS.contains(&tool)
                || matches!(tool, "edit" | "write" | crate::tools::WORKSPACE_WRITE)
                || (tool.starts_with("glass.desktop.") && tool != "glass.desktop.windows")
                || (tool.starts_with("glass.")
                    && !READ_ONLY_HOST_TOOLS.contains(&tool)
                    && !tool.starts_with("glass.tools."))
            {
                return false;
            }
            if (tool.starts_with("browser_") || tool.starts_with("glass.browser."))
                && !READ_ONLY_BROWSER_TOOLS.contains(&tool)
            {
                return false;
            }
            true
        })
}

/// How long a provider pause waits before the same task resumes. Core has
/// already backed off inside the request, so the first resume is immediate;
/// later ones wait 15 s, doubling to at most five minutes. Pauses never end
/// the task.
fn provider_backoff(attempt: u32) -> Duration {
    match attempt {
        0 | 1 => Duration::ZERO,
        n => Duration::from_secs((15u64 << (n - 2).min(5)).min(300)),
    }
}

#[cfg(test)]
mod backoff_tests {
    use crate::state::{ProductState, TranscriptEntry};

    #[test]
    fn provider_pauses_back_off_without_a_final_attempt() {
        let waits: Vec<u64> = (1..=9)
            .map(|n| super::provider_backoff(n).as_secs())
            .collect();
        assert_eq!(waits, [0, 15, 30, 60, 120, 240, 300, 300, 300]);
    }

    #[test]
    fn usage_totals_sum_cache_reasoning_and_cost_without_hiding_incomplete_costs() {
        let first = serde_json::json!({
            "input": 1,
            "output": 2,
            "cacheRead": 4,
            "cacheWrite": 8,
            "reasoning": 1,
            "costMicros": 16,
            "costComplete": true,
        });
        let second = serde_json::json!({
            "input": 16,
            "output": 32,
            "cacheRead": 64,
            "cacheWrite": 128,
            "reasoning": 2,
            "costMicros": 256,
            "costComplete": false,
        });
        let total = super::add_usage(Some(super::add_usage(None, &first)), &second);
        assert_eq!(total["input"], 17);
        assert_eq!(total["output"], 34);
        assert_eq!(total["cacheRead"], 68);
        assert_eq!(total["cacheWrite"], 136);
        assert_eq!(total["reasoning"], 3);
        assert_eq!(total["costMicros"], 272);
        assert_eq!(total["costComplete"], false);
    }

    #[test]
    fn automatic_retry_is_refused_after_a_completed_bash_tool_row() {
        let mut state = ProductState::default();
        state.push_transcript(TranscriptEntry {
            conversation_id: "chat".into(),
            task_id: "task".into(),
            kind: "tool".into(),
            text: "bash · cargo test · ok".into(),
            ..Default::default()
        });
        assert!(!super::task_tool_rows_allow_retry(&state, "chat", "task"));
    }

    #[test]
    fn automatic_retry_is_allowed_after_only_read_only_tool_rows() {
        let mut state = ProductState::default();
        state.push_transcript(TranscriptEntry {
            conversation_id: "chat".into(),
            task_id: "task".into(),
            kind: "tool".into(),
            text: "web_search · glass marble · ok".into(),
            ..Default::default()
        });
        assert!(super::task_tool_rows_allow_retry(&state, "chat", "task"));
    }

    #[test]
    fn automatic_retry_is_refused_when_a_tool_outcome_is_unknown() {
        let mut state = ProductState::default();
        state.push_transcript(TranscriptEntry {
            conversation_id: "chat".into(),
            task_id: "task".into(),
            kind: "tool".into(),
            text: "web_search · glass marble · running".into(),
            ..Default::default()
        });
        assert!(!super::task_tool_rows_allow_retry(&state, "chat", "task"));
    }
}

fn run_attempt(
    turn: &MarbleTurn,
    conversation: &mut Conversation,
    logical_task: Option<&str>,
    budget: &mut RunBudget,
    options: TurnOptions<'_>,
) -> Result<MarbleReply, MarbleError> {
    let mut live = options.live;
    // Every path that returns finishes the journal entry: a leftover file is
    // read on the next start as "this turn was running", which a turn that
    // never reached the engine was not. A panic is the exception — dropping
    // without finish is exactly the crash the journal exists for.
    let conversation_id = match turn.conversation_id.as_deref() {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => conversation.create_for_turn()?,
    };
    // Durable request ids are scoped to the real durable conversation so a
    // resumed conversation keeps its submission identity, while each new turn
    // still carries a distinct id.
    let request_id = format!("marble-{conversation_id}-{}", turn.request_id);
    let small_talk = crate::normalize::is_small_talk(&turn.input.text);
    let engine_task_id = conversation.submit_with_tool_policy(
        &conversation_id,
        &request_id,
        &turn.input,
        small_talk,
    )?;
    let task_id = logical_task.unwrap_or(&engine_task_id).to_string();
    if logical_task.is_some()
        && let Some(product) = conversation.product_state()
    {
        let mut state = product.lock().unwrap_or_else(|e| e.into_inner());
        let record = state.conversation_mut(&conversation_id);
        if let Some(at) = record.checkpoint_at(&engine_task_id) {
            record.set_checkpoint(task_id.clone(), at);
        }
    }
    conversation.set_active(&conversation_id, &task_id);
    if let Some(on_accepted) = options.on_accepted {
        on_accepted(&conversation_id, &task_id);
    }
    if let Some(turn) = live.as_deref_mut() {
        turn.note_task(&conversation_id, &task_id);
    }
    let run_id = conversation.start(&engine_task_id)?;
    let deadline = no_deadline();
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut announced_replying = false;
    let mut reasoning_boundary = false;
    let mut splitter = ThinkSplitter::default();
    let mut working_line = None;
    let mut usage: Option<Value> = None;
    let events = conversation.events().clone();
    let text_block_boundaries = conversation.streams_text_blocks();
    let publish_reasoning = |delta: &str| {
        if !delta.is_empty() {
            events.publish(
                &conversation_id,
                &task_id,
                "reasoning",
                serde_json::json!({"text": delta}),
            );
        }
    };
    let uncancelled = AtomicBool::new(false);
    let cancel = CancelToken {
        requested: options.cancel.unwrap_or(&uncancelled),
        round_cancel: options.round_cancel,
        task_id: &engine_task_id,
        deadline: None,
    };
    budget.restart_attempt_preserving_tokens();
    let outcome =
        conversation.pump_run(&run_id, deadline, cancel, budget, &mut |event| match event
            .kind
            .as_str()
        {
            "text" => {
                if let Some(delta) = event.data.get("text").and_then(Value::as_str) {
                    // Providers may inline `<think>` blocks inside ordinary text
                    // deltas; split them out so reasoning never lands in replies.
                    let (visible, thought) = splitter.feed(delta);
                    text.push_str(&visible);
                    if !announced_replying && has_visible_reply_text(&text) {
                        events.publish(
                            &conversation_id,
                            &task_id,
                            "replying",
                            serde_json::json!({}),
                        );
                        announced_replying = true;
                    }
                    publish_reasoning(&append_reasoning(
                        &mut reasoning,
                        &mut reasoning_boundary,
                        &thought,
                    ));
                    if let Some(turn) = live.as_deref_mut() {
                        turn.progress("", &reasoning);
                    }
                }
            }
            "reasoning" => {
                if let Some(delta) = event.data.get("text").and_then(Value::as_str) {
                    publish_reasoning(&append_reasoning(
                        &mut reasoning,
                        &mut reasoning_boundary,
                        delta,
                    ));
                    if let Some(turn) = live.as_deref_mut() {
                        turn.progress("", &reasoning);
                    }
                }
            }
            "text_block_start" | "tool_start" => {
                if event.kind == "tool_start" {
                    announced_replying = false;
                }
                if event.kind == "text_block_start"
                    && (!text_block_boundaries
                        || event
                            .data
                            .get("blockId")
                            .and_then(Value::as_str)
                            .is_none_or(str::is_empty))
                {
                    return;
                }
                let (visible, thought) = splitter.flush();
                text.push_str(&visible);
                text = remove_working_lines(&text, &mut working_line);
                if event.kind == "tool_start"
                    && let Some(line) = working_line.take()
                {
                    events.publish(
                        &conversation_id,
                        &task_id,
                        "working",
                        serde_json::json!({"text": line}),
                    );
                }
                publish_reasoning(&append_reasoning(
                    &mut reasoning,
                    &mut reasoning_boundary,
                    &thought,
                ));
                let commentary = take_commentary(&mut text, &mut reasoning);
                if event.kind == "text_block_start" {
                    splitter = ThinkSplitter::default();
                }
                if let Some(turn) = live.as_deref_mut() {
                    turn.progress("", &reasoning);
                }
                publish_reasoning(&commentary);
                reasoning_boundary = true;
            }
            "usage" => usage = Some(add_usage(usage.take(), &event.data)),
            _ => {}
        });
    let limit_reply = budget.reply();
    let routed = conversation.take_routed();
    if let Err(error) = outcome
        && limit_reply.is_none()
        && !routed
        && !cancel.is_requested()
    {
        if let Some(turn) = live.as_deref_mut() {
            turn.progress("", &reasoning);
        }
        conversation.publish("error", serde_json::json!({ "message": error.to_string() }));
        return Err(error);
    }
    let (visible, thought) = splitter.flush();
    publish_reasoning(&append_reasoning(
        &mut reasoning,
        &mut reasoning_boundary,
        &thought,
    ));
    text.push_str(&visible);
    text = remove_working_lines(&text, &mut working_line);
    if let Some((plan, answer)) = split_plan_preamble(&text) {
        publish_reasoning(&append_reasoning(&mut reasoning, &mut true, plan));
        text = answer.to_string();
    }
    text = conversation.clean_reply(&text);
    if let Some(reply) = limit_reply {
        text = reply;
    }
    if !cancel.is_requested() && text.trim_start().starts_with("[Generation failed]") {
        return Err(MarbleError::Protocol(
            "provider_rejected: model returned a generation failure".into(),
        ));
    }
    let (group_action, text) = if options.group {
        crate::threads::GroupAction::extract(text)
    } else {
        (None, text)
    };
    let (knowledge_action, mut text) = crate::memory::extract_action(text);
    reasoning = crate::memory::strip_controls(&reasoning);
    if matches!(group_action, Some(crate::threads::GroupAction::Pass)) {
        reasoning.clear();
    }
    if let Some(turn) = live {
        turn.progress(&text, &reasoning);
    }
    if !text.is_empty() {
        conversation.publish("text", serde_json::json!({"text": text}));
    }
    let cancelled = cancel.is_requested();
    if routed {
        text.clear();
    }
    if !cancelled && !routed && text.trim().is_empty() && group_action.is_none() {
        return Err(MarbleError::Protocol(
            "provider returned an empty reply".into(),
        ));
    }
    let reply = MarbleReply {
        conversation_id,
        task_id,
        text,
        reasoning,
        usage,
        cancelled,
        group_action,
        knowledge_action,
    };
    conversation.publish(
        "settled",
        serde_json::json!({
            "taskId": reply.task_id,
            "cancelled": reply.cancelled,
            "usage": reply.usage,
        }),
    );
    Ok(reply)
}

/// Core reports usage once per model call; a turn's usage is their sum.
fn add_usage(total: Option<Value>, call: &Value) -> Value {
    let mut total = total.unwrap_or_else(|| serde_json::json!({"costComplete": true}));
    for key in [
        "input",
        "output",
        "cacheRead",
        "cacheWrite",
        "reasoning",
        "costMicros",
    ] {
        let sum = total[key]
            .as_u64()
            .unwrap_or(0)
            .saturating_add(call[key].as_u64().unwrap_or(0));
        total[key] = serde_json::json!(sum);
    }
    let complete = total["costComplete"].as_bool().unwrap_or(true)
        && call["costComplete"].as_bool().unwrap_or(false);
    total["costComplete"] = serde_json::json!(complete);
    total
}

fn has_visible_reply_text(text: &str) -> bool {
    const WORKING_TAG: &str = "<working>";
    let trimmed = text.trim();
    if WORKING_TAG.starts_with(trimmed) {
        return false;
    }
    if trimmed.starts_with(WORKING_TAG) {
        return !WORKING_TAG.starts_with(remove_working_lines(text, &mut None).trim());
    }
    true
}

fn remove_working_lines(text: &str, status: &mut Option<String>) -> String {
    let mut result = String::new();
    let mut fence: Option<(u8, usize, usize)> = None;
    let mut inline_end = 0;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start_matches(' ').len();
        if fence.is_some_and(|(_, _, list_indent)| indent < list_indent && !trimmed.is_empty()) {
            fence = None;
        }
        let list_indent = fence.map_or(0, |(_, _, indent)| indent);
        if let Some((marker, width, trailing, container)) =
            working_fence(line, list_indent, fence.is_none())
        {
            match fence {
                Some((open, minimum, _))
                    if marker == open && width >= minimum && trailing.is_empty() =>
                {
                    fence = None;
                    result.push_str(line);
                    continue;
                }
                None if marker != b'`' || !trailing.contains('`') => {
                    fence = Some((marker, width, container));
                    inline_end = 0;
                }
                _ => {}
            }
        }
        if fence.is_some() {
            result.push_str(line);
            continue;
        }
        if start >= inline_end
            && let Some(tag) = trimmed.strip_prefix("<working>")
        {
            if let Some(content) = tag.strip_suffix("</working>") {
                let content = content.trim();
                if content.ends_with('…')
                    && (1..=6).contains(&content.split_whitespace().count())
                    && content.chars().count() <= 100
                    && !content.contains(['<', '>'])
                {
                    *status = Some(content.to_owned());
                }
            }
            continue;
        }
        let bytes = text.as_bytes();
        let mut cursor = start.max(inline_end);
        while cursor < offset {
            match bytes[cursor] {
                b'\\' => cursor += 2,
                b'`' => {
                    let width = backtick_run(&bytes[cursor..]);
                    cursor += width;
                    if let Some(end) = closing_backticks(text, cursor, width) {
                        inline_end = end;
                        cursor = end;
                    }
                }
                _ => cursor += 1,
            }
        }
        if start >= inline_end && line.contains("<working>") && !line.contains('`') {
            result.push_str(&strip_inline_working(line, status));
        } else {
            result.push_str(line);
        }
    }
    result
}

/// Remove `<working>…</working>` lines a model ran into the reply text
/// without a line break, keeping the last one as the live status.
fn strip_inline_working(line: &str, status: &mut Option<String>) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(open) = rest.find("<working>") {
        let after = &rest[open + "<working>".len()..];
        let Some(close) = after.find("</working>") else {
            break;
        };
        let content = after[..close].trim();
        if content.contains(['<', '>']) {
            break;
        }
        out.push_str(&rest[..open]);
        if content.ends_with('…')
            && (1..=6).contains(&content.split_whitespace().count())
            && content.chars().count() <= 100
        {
            *status = Some(content.to_owned());
        }
        rest = &after[close + "</working>".len()..];
    }
    out.push_str(rest);
    out
}

fn working_fence(
    line: &str,
    mut container: usize,
    allow_list: bool,
) -> Option<(u8, usize, &str, usize)> {
    let mut content = line.get(container..)?;
    loop {
        let unindented = content.trim_start_matches(' ');
        let indent = content.len() - unindented.len();
        if indent > 3 {
            return None;
        }
        content = unindented;
        if !allow_list {
            break;
        }
        let bytes = content.as_bytes();
        let digits = bytes
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let marker = match (digits, bytes.get(digits)) {
            (0, Some(b'-' | b'+' | b'*')) => 1,
            (1..=9, Some(b'.' | b')')) => digits + 1,
            _ => break,
        };
        let padding = bytes[marker..]
            .iter()
            .take_while(|&&byte| byte == b' ')
            .count();
        if !(1..=4).contains(&padding) {
            break;
        }
        container += indent + marker + padding;
        content = &content[marker + padding..];
    }
    let marker = *content.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let width = content.bytes().take_while(|&byte| byte == marker).count();
    (width >= 3).then(|| (marker, width, content[width..].trim(), container))
}

fn backtick_run(bytes: &[u8]) -> usize {
    bytes.iter().take_while(|&&byte| byte == b'`').count()
}

fn closing_backticks(text: &str, start: usize, width: usize) -> Option<usize> {
    let mut offset = start;
    for (index, line) in text[start..].split_inclusive('\n').enumerate() {
        if index != 0 && (line.trim().is_empty() || working_fence(line, 0, true).is_some()) {
            break;
        }
        let mut cursor = 0;
        while let Some(at) = line.as_bytes()[cursor..]
            .iter()
            .position(|&byte| byte == b'`')
        {
            cursor += at;
            let closing = backtick_run(&line.as_bytes()[cursor..]);
            cursor += closing;
            if closing == width {
                return Some(offset + cursor);
            }
        }
        offset += line.len();
    }
    None
}

fn append_reasoning(reasoning: &mut String, boundary: &mut bool, delta: &str) -> String {
    if delta.is_empty() {
        return String::new();
    }
    let delta = if *boundary && !reasoning.is_empty() {
        format!("\n\n{delta}")
    } else {
        delta.to_string()
    };
    reasoning.push_str(&delta);
    *boundary = false;
    delta
}

fn take_commentary(text: &mut String, reasoning: &mut String) -> String {
    let segment = crate::memory::strip_controls(&std::mem::take(text));
    if segment.trim().is_empty() {
        return String::new();
    }
    let delta = if reasoning.is_empty() {
        segment
    } else {
        format!("\n\n{segment}")
    };
    reasoning.push_str(&delta);
    delta
}

fn split_plan_preamble(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let lowered = text.to_ascii_lowercase();
    if !lowered.starts_with("the user is asking ") {
        return None;
    }
    let marker = "i'll output only the final answer.";
    let at = lowered.find(marker)?;
    let preamble = &lowered[..at];
    let need = preamble.find(". i need to ")?;
    let should = preamble.find(". i should ")?;
    if need >= should {
        return None;
    }
    let end = at + marker.len();
    Some((text[..end].trim_end(), text[end..].trim_start()))
}

fn separate_legacy_reply(text: &str) -> Option<(String, String)> {
    split_plan_preamble(text).map(|(plan, answer)| (answer.into(), plan.into()))
}

pub(crate) fn separate_stored_reasoning(state: &mut crate::ProductState) {
    let mut thoughts = Vec::new();
    let mut split = |entry: &mut crate::state::TranscriptEntry| {
        if entry.kind != "assistant" {
            return;
        }
        let Some((answer, thought)) = separate_legacy_reply(&entry.text) else {
            return;
        };
        entry.text = answer;
        if entry.text.is_empty() {
            entry.kind = "reasoning".into();
            entry.text = thought;
        } else if !thought.is_empty() {
            thoughts.push(crate::state::TranscriptEntry {
                id: format!("thought-{}", entry.id),
                kind: "reasoning".into(),
                text: thought,
                thread: None,
                ..entry.clone()
            });
        }
    };
    state.transcript.iter_mut().for_each(&mut split);
    state.everyone_ready.values_mut().for_each(split);
    for thought in thoughts {
        let reply_id = thought.id.strip_prefix("thought-").unwrap();
        if let Some(index) = state
            .transcript
            .iter()
            .position(|entry| entry.id == reply_id)
        {
            state.transcript.insert(index, thought);
        } else {
            state.transcript.push(thought);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn working_lines_run_into_the_reply_are_removed() {
        let mut status = None;
        let text = "I'll check the calendars.<working>Cross-checking exchange notices…</working><working>Checking small tickers…</working>\n\nFound two.";
        let clean = crate::turn::remove_working_lines(text, &mut status);
        assert_eq!(clean, "I'll check the calendars.\n\nFound two.");
        assert_eq!(status.as_deref(), Some("Checking small tickers…"));
        let mut none = None;
        assert_eq!(
            crate::turn::remove_working_lines("Use `<working>x…</working>` literally.", &mut none),
            "Use `<working>x…</working>` literally."
        );
    }

    use super::ThinkSplitter;

    #[test]
    fn plan_detection_preserves_plain_and_quoted_answers() {
        for text in [
            "The user wants a budget. Final answer: 42.",
            "The user is asking about an idiom. I'll output only the final answer.",
            "An XML example: <think>an idea</think>",
        ] {
            assert!(super::split_plan_preamble(text).is_none(), "{text}");
            assert!(super::separate_legacy_reply(text).is_none(), "{text}");
        }
        let plan = "The user is asking about a leak. I need to respond. I should apologize. I'll output only the final answer.";
        let text = format!("{plan}My bad.");
        assert_eq!(super::split_plan_preamble(&text), Some((plan, "My bad.")));
    }

    #[test]
    fn working_lines_are_metadata_not_reply_text() {
        let mut status = None;
        let answer = super::remove_working_lines(
            "<working>Reading the report…</working>\nPublic answer.",
            &mut status,
        );
        assert_eq!(answer, "Public answer.");
        assert_eq!(status.as_deref(), Some("Reading the report…"));
        status = None;
        assert_eq!(
            super::remove_working_lines(
                "<working>One two three four five six seven…</working>\n",
                &mut status,
            ),
            ""
        );
        assert_eq!(status, None);
    }

    #[test]
    fn replying_waits_until_visible_text_follows_working_metadata() {
        use super::has_visible_reply_text;

        for thinking in [
            " \n",
            "<work",
            "<working>Checking",
            "<working>Checking the report…</working>\n",
            "<working>Checking the report…</working>\n<work",
        ] {
            assert!(!has_visible_reply_text(thinking), "{thinking:?}");
        }
        assert!(has_visible_reply_text("The answer"));
        assert!(has_visible_reply_text(
            "<working>Checking the report…</working>\nThe answer"
        ));
        assert!(has_visible_reply_text("`<working>` is a tag"));
    }

    #[test]
    fn working_tags_in_markdown_code_are_literal() {
        let literal = concat!(
            "````xml\n<working>Fenced example…</working>\n```\n",
            "<working>Still fenced…</working>\n````\n",
            "  ~~~xml\r\n<working>Tilde example…</working>\r\n  ~~~~\r\n",
            "Inline example: ``<working>Inline example…</working>``\n",
            "Multiline example: ``\n<working>Still inline…</working>\n` then ``\n",
            "Unmatched opener: `\n",
        );
        let mut status = None;
        let answer = super::remove_working_lines(
            &format!("{literal}<working>Checking the report…</working>\nPublic answer."),
            &mut status,
        );
        assert_eq!(answer, format!("{literal}Public answer."));
        assert_eq!(status.as_deref(), Some("Checking the report…"));
    }

    #[test]
    fn working_lines_after_list_fences_are_metadata() {
        for literal in [
            "- ```xml\n  <working>Bullet example…</working>\n  ```\n",
            "1. ```xml\n   <working>Numbered example…</working>\n   ```\n",
            "  12) ~~~xml\n      <working>Indented example…</working>\n      ~~~\n",
        ] {
            let mut status = None;
            let answer = super::remove_working_lines(
                &format!("{literal}<working>Checking the report…</working>\nPublic answer."),
                &mut status,
            );
            assert_eq!(answer, format!("{literal}Public answer."));
            assert_eq!(status.as_deref(), Some("Checking the report…"));
        }
    }

    #[test]
    fn tool_boundaries_separate_commentary() {
        let mut text = "Research info.".to_string();
        let mut reasoning = String::new();
        super::take_commentary(&mut text, &mut reasoning);
        assert!(text.is_empty());
        text.push_str("Checking sources.");
        super::take_commentary(&mut text, &mut reasoning);
        assert_eq!(reasoning, "Research info.\n\nChecking sources.");
        assert!(super::take_commentary(&mut text, &mut reasoning).is_empty());
        text.push_str("The answer.");
        assert_eq!(text, "The answer.");
        let mut boundary = true;
        super::append_reasoning(&mut reasoning, &mut boundary, "Private ");
        super::append_reasoning(&mut reasoning, &mut boundary, "thought.");
        assert_eq!(
            reasoning,
            "Research info.\n\nChecking sources.\n\nPrivate thought."
        );
    }

    fn split(deltas: &[&str]) -> (String, String) {
        let mut splitter = ThinkSplitter::default();
        let mut text = String::new();
        let mut reasoning = String::new();
        for delta in deltas {
            let (t, r) = splitter.feed(delta);
            text.push_str(&t);
            reasoning.push_str(&r);
        }
        let (t, r) = splitter.flush();
        text.push_str(&t);
        reasoning.push_str(&r);
        (text, reasoning)
    }

    #[test]
    fn plain_text_passes_through() {
        let (text, reasoning) = split(&["Hello ", "world."]);
        assert_eq!(text, "Hello world.");
        assert!(reasoning.is_empty());
    }

    #[test]
    fn think_block_becomes_reasoning() {
        let (text, reasoning) = split(&["ok <think>let me reason</think> done"]);
        assert_eq!(text, "ok  done");
        assert_eq!(reasoning, "let me reason");
    }

    #[test]
    fn thinking_block_becomes_reasoning() {
        let (text, reasoning) = split(&["a<thinking>plan</thinking>b"]);
        assert_eq!(text, "ab");
        assert_eq!(reasoning, "plan");
    }

    #[test]
    fn tags_split_across_deltas() {
        let (text, reasoning) = split(&["hel", "<th", "ink>rea", "soning</thi", "nk>", " lo"]);
        assert_eq!(text, "hel lo");
        assert_eq!(reasoning, "reasoning");
    }

    #[test]
    fn unterminated_block_is_reasoning_not_text() {
        let (text, reasoning) = split(&["start <think>never closed"]);
        assert_eq!(text, "start ");
        assert_eq!(reasoning, "never closed");
    }

    #[test]
    fn lone_angle_brackets_survive() {
        let (text, reasoning) = split(&["a < b and x < y <think>r</think>"]);
        assert_eq!(text, "a < b and x < y ");
        assert_eq!(reasoning, "r");
    }
}
