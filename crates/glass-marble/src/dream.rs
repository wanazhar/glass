//! Nightly consolidation: the dream routine.
//!
//! Once a night, inside the quiet window, the host folds what happened into
//! the canonical learning store. Every step here is deterministic host code:
//! no model decides what becomes a rule, and nothing in this module can grant,
//! widen, or remove a permission — learned rules are prompt context, never
//! control state. Raw owner text and raw tool output never enter a rule; rules
//! carry bounded redacted quotes or derived metadata only.
//!
//! The pass runs, in order:
//! 1. owner corrections captured in memory are canonicalized into the unified
//!    learning store, linked so undoing either side reverses both;
//! 2. duplicate rules merge;
//! 3. unused inferred rules decay after thirty days;
//! 4. repeated successful tool sequences become procedure drafts;
//! 5. repeated tool failures from the host journal become tool tips scoped per
//!    tool or origin;
//! 6. corroborated proposals promote;
//! 7. one short "what I learned" digest is written for the morning.

use crate::learning::{LearnedRule, LearningDigest, NewRule, RuleProvenance};
use crate::memory::Skill;
use crate::notify::QuietHours;
use crate::routine::{Routine, RoutineDelivery, Schedule};
use crate::state::ProductState;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

/// Durable id of the host-managed consolidation routine. A fixed id keeps the
/// routine idempotent across restarts: it is ensured once, never duplicated.
pub const DREAM_ROUTINE_ID: &str = "routine-nightly-dream";
/// Visible title of the host-managed consolidation routine.
pub const DREAM_ROUTINE_TITLE: &str = "Nightly consolidation";
/// What the routine row tells the owner it does. Execution is deterministic
/// host code in the worker; the prompt documents the routine wherever routine
/// prompts are shown.
pub const DREAM_ROUTINE_PROMPT: &str = "Host-managed nightly consolidation: fold owner corrections into the canonical rule store, merge duplicate rules, retire stale inferred rules, promote confirmed proposals, draft procedures from repeated successful workflows and tool tips from repeated failures, then write the morning digest of what was learned.";

/// Inferred rules that have not been applied, confirmed, or corroborated for
/// this long are retired as stale.
const DECAY_MS: u64 = 30 * 86_400_000;
/// Failures older than this do not count toward a tool-tip cluster.
const FAILURE_WINDOW_MS: u64 = 3 * 86_400_000;
/// A proposed rule activates on its own after this many distinct corroborating
/// observations, unless it would widen autonomy or conflicts with active rules.
const PROMOTION_OBSERVATIONS: usize = 3;
/// How many distinct tasks must show the same successful tool sequence before
/// it becomes a procedure draft.
const SEQUENCE_OBSERVATIONS: usize = 3;
/// How many same-class failures one tool needs inside the window before the
/// cluster becomes a tool tip.
const FAILURE_CLUSTER_SIZE: usize = 3;
/// New procedure drafts one night may create at most.
const NIGHTLY_PROCEDURE_CAP: usize = 4;
/// New tool tips one night may create at most.
const NIGHTLY_TOOL_TIP_CAP: usize = 4;
/// Proposed rules the digest batches for review at most.
const DIGEST_PROPOSAL_CAP: usize = 20;

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalized_key(text: &str) -> String {
    normalize(text).to_ascii_lowercase()
}

fn bounded(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut short: String = text.chars().take(limit.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// Minute-of-day in the quiet window's own local frame at the middle of the
/// window, so consolidation lands deep inside the night for any window shape.
fn quiet_midpoint_minute(quiet: &QuietHours) -> u16 {
    let start = quiet.start_minute % 1440;
    let end = quiet.end_minute % 1440;
    if start == end {
        return 3 * 60;
    }
    let length = if end > start {
        end - start
    } else {
        1440 - start + end
    };
    (start + length / 2) % 1440
}

/// Five-field cron expression (in the routine document's `local` frame) that
/// fires at the quiet window's midpoint. The quiet window and the routine
/// document keep independent UTC offsets, so the minute is converted exactly
/// rather than assumed to share one timezone.
pub fn dream_cron_expression(quiet: &QuietHours, routine_offset_minutes: i32) -> String {
    let quiet_local = i32::from(quiet_midpoint_minute(quiet));
    let utc = quiet_local - quiet.offset_minutes;
    let routine_local = (utc + routine_offset_minutes).rem_euclid(1440);
    format!("{} {} * * *", routine_local % 60, routine_local / 60)
}

/// Ensure the durable quiet-hours consolidation routine exists and tracks the
/// configured quiet window. The routine is host-managed infrastructure, like a
/// built-in skill: it is created when missing and its schedule follows the
/// quiet window, while the owner keeps control over enable, disable, and
/// deletion. Returns whether the document changed.
pub fn ensure_dream_routine(state: &mut ProductState) -> bool {
    let now = now_millis();
    let quiet = state.routines.quiet_hours.clone();
    let offset = state.routines.offset_minutes;
    let expression = dream_cron_expression(&quiet, offset);
    let mut changed = false;
    if let Some(index) = state
        .routines
        .routines
        .iter()
        .position(|routine| routine.id == DREAM_ROUTINE_ID)
    {
        let routine = &mut state.routines.routines[index];
        let wanted = Schedule::Cron {
            expression: expression.clone(),
            timezone: "local".into(),
        };
        if routine.schedule.as_ref() != Some(&wanted) {
            routine.schedule = Some(wanted);
            routine.expires_at = 0;
            if routine.enabled {
                routine.next_run_at = routine
                    .schedule
                    .as_ref()
                    .map(|schedule| schedule.initial_next(now, offset))
                    .unwrap_or(0);
            }
            routine.updated_at = now;
            changed = true;
        }
        if !routine.quiet_exempt {
            routine.quiet_exempt = true;
            routine.updated_at = now;
            changed = true;
        }
        return changed;
    }
    if state.routines.routines.len() >= crate::routine::ROUTINE_LIMIT {
        // The owner filled every routine slot. The dream is maintenance, not a
        // reason to evict their work; it is ensured again on the next start.
        return false;
    }
    let schedule = Schedule::Cron {
        expression,
        timezone: "local".into(),
    };
    let routine = Routine {
        id: DREAM_ROUTINE_ID.into(),
        marble_id: "marble".into(),
        title: DREAM_ROUTINE_TITLE.into(),
        prompt: DREAM_ROUTINE_PROMPT.into(),
        expires_at: 0,
        next_run_at: schedule.initial_next(now, offset),
        schedule: Some(schedule),
        conversation_id: None,
        enabled: true,
        catch_up: true,
        delivery: RoutineDelivery::on_result(),
        created_at: now,
        updated_at: now,
        last_run_at: 0,
        runs: 0,
        last_task_id: String::new(),
        last_status: "scheduled".into(),
        missed_runs: 0,
        missed_last_gap: 0,
        last_missed_at: 0,
        quiet_exempt: true,
    };
    state.routines.routines.push(routine);
    true
}

/// One tool execution row folded out of the host diagnostic journal. Only
/// derived metadata survives: tool name, outcome class, task, and origin —
/// never arguments, typed text, or result content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolExecution {
    pub task_id: String,
    pub tool: String,
    pub is_error: bool,
    pub refused: bool,
    pub status: String,
    pub origin: String,
    pub error_class: String,
    pub at: u64,
}

/// Coarse deterministic classification of one failure. The class drives both
/// clustering and the fixed advice text, so no raw error content is needed.
fn classify_error(result: &str) -> &'static str {
    let lower = result.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("deadline") {
        "timeout"
    } else if lower.contains("stale") {
        "stale-target"
    } else if lower.contains("resource temporarily unavailable")
        || lower.contains("os error 11")
        || lower.contains("eagain")
    {
        "transient-resource"
    } else if lower.contains("not found") || lower.contains("no such") || lower.contains("missing")
    {
        "not-found"
    } else if lower.contains("refused")
        || lower.contains("unreachable")
        || lower.contains("connection")
        || lower.contains("connect")
        || lower.contains("dns")
    {
        "connection"
    } else {
        "error"
    }
}

fn origin_of(url: &str) -> String {
    let without_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let host = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .split('@')
        .next_back()
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default();
    host.chars().take(120).collect()
}

/// Parse the host diagnostic journal into bounded execution rows. Rows that
/// are not tool executions, and fields that carry content rather than
/// metadata, are dropped on the floor.
pub fn parse_tool_executions(jsonl: &str) -> Vec<ToolExecution> {
    let mut executions = Vec::new();
    for line in jsonl.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row.get("kind").and_then(Value::as_str) != Some("tool_execution") {
            continue;
        }
        let Some(fields) = row.get("fields") else {
            continue;
        };
        let tool = fields
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if tool.is_empty() {
            continue;
        }
        let result_text = fields
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let is_error = fields
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let origin = fields
            .get("arguments")
            .and_then(|arguments| {
                arguments
                    .get("url")
                    .or_else(|| arguments.get("origin"))
                    .and_then(Value::as_str)
            })
            .map(origin_of)
            .unwrap_or_default();
        executions.push(ToolExecution {
            task_id: fields
                .get("taskId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tool,
            is_error,
            refused: fields
                .get("refused")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            status: fields
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            origin,
            error_class: if is_error {
                classify_error(result_text).to_string()
            } else {
                String::new()
            },
            at: row
                .get("timestampUnixMs")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
        });
    }
    executions
}

/// Read the current host journal (plus the newest rotation when present) into
/// execution rows. The journal is bounded by rotation, so this read is bounded
/// too; missing or unreadable journals simply mean no telemetry tonight.
pub fn read_tool_executions() -> Vec<ToolExecution> {
    let Some(dir) = crate::diagnostics::directory() else {
        return Vec::new();
    };
    let mut executions = Vec::new();
    for name in ["host.jsonl", "host.jsonl.1"] {
        let path = dir.join(name);
        if let Ok(contents) = std::fs::read_to_string(&path) {
            executions.extend(parse_tool_executions(&contents));
        }
    }
    executions
}

/// Whether a rule's text steers toward wider autonomy. Inferred rules like
/// these must wait for the owner in the batched review instead of activating
/// themselves, no matter how often they were corroborated.
fn widens_autonomy(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "permission",
        "approval",
        "grant",
        "without asking",
        "never ask",
        "no need to ask",
        "don't ask",
        "dont ask",
        "do not ask",
        "skip asking",
        "autonom",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn tokens(text: &str) -> std::collections::BTreeSet<String> {
    text.to_ascii_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| word.len() >= 2)
        .map(str::to_owned)
        .collect()
}

fn negation_count(tokens: &std::collections::BTreeSet<String>) -> usize {
    tokens
        .iter()
        .filter(|word| {
            matches!(
                word.as_str(),
                "never" | "not" | "dont" | "no" | "stop" | "avoid" | "without"
            )
        })
        .count()
}

/// Token overlap in `[0, 1]` used to spot the same rule written twice.
fn jaccard(
    left: &std::collections::BTreeSet<String>,
    right: &std::collections::BTreeSet<String>,
) -> f64 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let shared = left.intersection(right).count() as f64;
    let total = left.union(right).count() as f64;
    shared / total
}

/// What one consolidation pass changed, in counts the digest can quote.
#[derive(Debug, Clone, Default)]
pub struct DreamReport {
    pub corrections_canonicalized: usize,
    pub duplicates_merged: usize,
    pub decayed: usize,
    pub promoted: usize,
    pub procedures_drafted: usize,
    pub tool_tips_drafted: usize,
    pub proposals_waiting: usize,
    pub digest_text: String,
}

impl DreamReport {
    /// Whether the night produced anything worth posting into the chat. Quiet
    /// nights stay silent: the digest object still refreshes, but nothing
    /// nags.
    pub fn substantive(&self) -> bool {
        self.corrections_canonicalized > 0
            || self.duplicates_merged > 0
            || self.decayed > 0
            || self.promoted > 0
            || self.procedures_drafted > 0
            || self.tool_tips_drafted > 0
    }
}

fn provenance_from_metadata(metadata: &Value) -> Vec<RuleProvenance> {
    metadata
        .get("provenance")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|entry| RuleProvenance {
                    conversation_id: entry
                        .get("conversationId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    entry_id: entry
                        .get("entryId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    quote: entry
                        .get("quote")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    at: entry.get("at").and_then(Value::as_u64).unwrap_or_default(),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

fn confidence_from_metadata(metadata: &Value) -> f64 {
    match metadata
        .get("confidence")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "high" => 0.9,
        "medium" => 0.7,
        "low" => 0.5,
        _ => 0.85,
    }
}

/// Fold active owner-stated behavior corrections kept in memory into the
/// canonical learning store, linking each memory fact to its canonical rule so
/// undoing either side can reverse both. Memory stays the compatibility
/// mirror that applies a correction to the very next turn; the learning store
/// is the canonical shape consolidation and review read. Returns how many
/// facts were newly linked.
fn canonicalize_corrections(state: &mut ProductState) -> usize {
    struct CanonicalCandidate {
        index: usize,
        scope: String,
        text: String,
        provenance: Vec<RuleProvenance>,
        confidence: f64,
    }
    let mut candidates = Vec::new();
    for (index, fact) in state.memory.facts.iter().enumerate() {
        if fact.kind != "behaviorRule" {
            continue;
        }
        let status = fact
            .metadata
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("active");
        if status != "active" {
            continue;
        }
        let scope = fact
            .metadata
            .get("scope")
            .and_then(Value::as_str)
            .filter(|scope| crate::learning::valid_scope(scope))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if fact.owner.trim().is_empty() {
                    "team".to_string()
                } else {
                    format!("marble:{}", fact.owner.trim())
                }
            });
        let mut provenance = provenance_from_metadata(&fact.metadata);
        if provenance.is_empty() {
            // Corrections captured before structured provenance existed still
            // deserve a canonical rule. Quoting the persisted correction text
            // keeps the review honest without inventing an owner utterance.
            provenance.push(RuleProvenance {
                conversation_id: fact.conversation_id.clone(),
                entry_id: String::new(),
                quote: bounded(&fact.text, crate::learning::RULE_QUOTE_CHARS),
                at: fact.created_at.max(fact.updated_at),
            });
        }
        candidates.push(CanonicalCandidate {
            index,
            scope,
            text: fact.text.clone(),
            provenance,
            confidence: confidence_from_metadata(&fact.metadata),
        });
    }
    let mut linked = 0usize;
    for candidate in candidates {
        let already_linked = state.memory.facts[candidate.index]
            .metadata
            .get("canonicalRuleId")
            .and_then(Value::as_str)
            .is_some_and(|id| {
                !id.is_empty()
                    && state
                        .learning
                        .rules
                        .iter()
                        .any(|rule| rule.id == id && rule.status != "rejected")
            });
        // A correction already folded into a live canonical rule needs nothing:
        // corroborating it again every night would only pretend fresh evidence.
        if already_linked {
            continue;
        }
        let rule = state.learning.add_rule(NewRule {
            kind: "behaviorRule".into(),
            scope: candidate.scope,
            text: candidate.text,
            provenance: candidate.provenance,
            source: "ownerStated".into(),
            confidence: candidate.confidence,
            status: "active".into(),
        });
        if let Ok(rule) = rule {
            let fact = &mut state.memory.facts[candidate.index];
            let needs_link = fact.metadata.get("canonicalRuleId").and_then(Value::as_str)
                != Some(rule.id.as_str());
            if needs_link {
                if !fact.metadata.is_object() {
                    fact.metadata = Value::Object(serde_json::Map::new());
                }
                fact.metadata["canonicalRuleId"] = Value::String(rule.id.clone());
                fact.updated_at = now_millis();
            }
            linked += 1;
        }
    }
    linked
}

/// Merge duplicate rules inside one kind and scope. Exact duplicates cannot
/// exist (insertion corroborates them), so this pass catches the same rule
/// written twice with small wording differences. Oppositely negated rules are
/// never merged: they disagree, and disagreement is for contradiction handling
/// rather than deduplication.
fn merge_duplicates(state: &mut ProductState) -> usize {
    let mut merged = 0usize;
    let mut cursor = 0usize;
    while cursor < state.learning.rules.len() {
        if matches!(
            state.learning.rules[cursor].status.as_str(),
            "retired" | "rejected"
        ) {
            cursor += 1;
            continue;
        }
        let kind = state.learning.rules[cursor].kind.clone();
        let scope = state.learning.rules[cursor].scope.clone();
        let base_tokens = tokens(&state.learning.rules[cursor].text);
        let base_key = normalized_key(&state.learning.rules[cursor].text);
        let mut duplicate: Option<usize> = None;
        for other in (cursor + 1)..state.learning.rules.len() {
            let candidate = &state.learning.rules[other];
            if candidate.kind != kind
                || candidate.scope != scope
                || matches!(candidate.status.as_str(), "retired" | "rejected")
            {
                continue;
            }
            let candidate_key = normalized_key(&candidate.text);
            let candidate_tokens = tokens(&candidate.text);
            let exact = candidate_key == base_key;
            let similar = jaccard(&base_tokens, &candidate_tokens) >= 0.75;
            let negations_differ =
                negation_count(&base_tokens) != negation_count(&candidate_tokens);
            if (exact || similar) && !negations_differ {
                duplicate = Some(other);
                break;
            }
        }
        let Some(other) = duplicate else {
            cursor += 1;
            continue;
        };
        // Keep the stronger rule: active beats proposed, then confidence,
        // then evidence. The loser retires so its provenance stays auditable.
        let keep_cursor = {
            let left = &state.learning.rules[cursor];
            let right = &state.learning.rules[other];
            let rank = |rule: &LearnedRule| {
                let status = match rule.status.as_str() {
                    "active" => 3,
                    "proposed" => 2,
                    _ => 1,
                };
                (status, rule.confidence, rule.uses, rule.provenance.len())
            };
            let mut ordered = rank(left)
                .partial_cmp(&rank(right))
                .unwrap_or(std::cmp::Ordering::Equal);
            if ordered == std::cmp::Ordering::Equal {
                // Owner words outrank inference when everything else ties.
                ordered = (left.source == "ownerStated").cmp(&(right.source == "ownerStated"));
            }
            ordered != std::cmp::Ordering::Less
        };
        let (winner_index, loser_index) = if keep_cursor {
            (cursor, other)
        } else {
            (other, cursor)
        };
        let loser = state.learning.rules[loser_index].clone();
        {
            let winner = &mut state.learning.rules[winner_index];
            for entry in loser.provenance {
                if !winner.provenance.iter().any(|known| {
                    known.entry_id == entry.entry_id
                        && known.quote == entry.quote
                        && known.at == entry.at
                }) {
                    winner.provenance.push(entry);
                }
            }
            if winner.provenance.len() > crate::learning::RULE_PROVENANCE_LIMIT {
                let excess = winner.provenance.len() - crate::learning::RULE_PROVENANCE_LIMIT;
                winner.provenance.drain(..excess);
            }
            winner.confidence = winner.confidence.max(loser.confidence);
            winner.uses = winner.uses.max(loser.uses);
            winner.last_applied_at = winner.last_applied_at.max(loser.last_applied_at);
            winner.last_confirmed_at = winner.last_confirmed_at.max(loser.last_confirmed_at);
            if winner.created_at == 0
                || (loser.created_at != 0 && loser.created_at < winner.created_at)
            {
                winner.created_at = loser.created_at;
            }
            if loser.status == "active" && winner.status != "active" {
                winner.status = "active".into();
            }
        }
        {
            let loser = &mut state.learning.rules[loser_index];
            loser.status = "retired".into();
        }
        merged += 1;
        // Re-scan the same cursor: the winner may now match further duplicates.
    }
    merged
}

/// Retire inferred rules that have had no use, confirmation, or corroboration
/// for thirty days. Owner-stated rules never decay: the owner's words retire
/// when the owner says so, not when a clock says so.
fn decay_stale_rules(state: &mut ProductState, now: u64) -> usize {
    let mut decayed = 0usize;
    for rule in &mut state.learning.rules {
        if rule.source == "ownerStated" || !matches!(rule.status.as_str(), "active" | "proposed") {
            continue;
        }
        let newest_evidence = rule
            .provenance
            .iter()
            .map(|entry| entry.at)
            .max()
            .unwrap_or(0);
        if rule.created_at == 0 {
            // Legacy rows predate the creation timestamp. Anchor them in their
            // own evidence, or give them one fresh window rather than retiring
            // everything an old document ever learned in a single night.
            rule.created_at = newest_evidence
                .max(rule.last_confirmed_at)
                .max(rule.last_applied_at)
                .max(now);
        }
        let last_activity = rule
            .last_applied_at
            .max(rule.last_confirmed_at)
            .max(newest_evidence)
            .max(rule.created_at);
        if last_activity != 0 && now.saturating_sub(last_activity) > DECAY_MS {
            rule.status = "retired".into();
            decayed += 1;
        }
    }
    decayed
}

/// How long a fresh proposal waits before later behaviour can activate it.
/// Every proposal spends at least one digest cycle visible for review, so
/// auto-activation never outruns the owner's morning look at the digest.
const PROMOTION_REVIEW_MS: u64 = 20 * 3_600_000;

/// Promote proposed rules later behaviour keeps confirming. Three distinct
/// corroborating observations activate a proposal on their own — unless the
/// rule would widen autonomy or is already marked contradicted, in which case
/// it waits for the owner in the batched review. Rules drafted in the last few
/// hours are never promoted in the same breath that created them: their three
/// observations activate them on a later night, after the digest has shown
/// them once. Inferred tool tips are never self-promoted: the guardrails layer
/// keeps them proposed until the owner approves them in the batch, and
/// activating them here would only flap against that normalization.
fn promote_confirmed_rules(state: &mut ProductState, now: u64) -> usize {
    let mut promoted = 0usize;
    for rule in &mut state.learning.rules {
        if rule.status != "proposed" || !rule.contradicted_by.is_empty() {
            continue;
        }
        if rule.kind == "toolTip" && rule.source != "ownerStated" {
            continue;
        }
        if widens_autonomy(&rule.text) {
            continue;
        }
        if rule.created_at != 0 && now.saturating_sub(rule.created_at) < PROMOTION_REVIEW_MS {
            continue;
        }
        let observations = rule
            .provenance
            .iter()
            .map(|entry| (entry.entry_id.clone(), entry.at))
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        if observations >= PROMOTION_OBSERVATIONS {
            rule.status = "active".into();
            rule.last_confirmed_at = now;
            promoted += 1;
        }
    }
    promoted
}

fn collapse_sequence(rows: &[&ToolExecution]) -> Vec<String> {
    let mut sequence: Vec<String> = Vec::new();
    for row in rows {
        if sequence.last().map(String::as_str) != Some(row.tool.as_str()) {
            sequence.push(row.tool.clone());
        }
    }
    sequence
}

fn sequence_text(sequence: &[String]) -> String {
    format!(
        "When a similar task comes up, this tool sequence has succeeded repeatedly: {}. Prefer this order unless the task says otherwise.",
        sequence.join(" → ")
    )
}

fn sequence_quote(sequence: &[String]) -> String {
    sequence.join(" → ")
}

/// Turn tool sequences that succeed again and again into procedure drafts.
/// Only tool names ever form a sequence; arguments and results never leave
/// the journal. A sequence the owner already rejected or retired is not
/// drafted again.
fn draft_procedures(state: &mut ProductState, executions: &[ToolExecution]) -> usize {
    let mut tasks: std::collections::BTreeMap<String, Vec<&ToolExecution>> =
        std::collections::BTreeMap::new();
    for row in executions {
        if row.task_id.is_empty() {
            continue;
        }
        tasks.entry(row.task_id.clone()).or_default().push(row);
    }
    let mut counts: std::collections::BTreeMap<Vec<String>, Vec<(String, u64)>> =
        std::collections::BTreeMap::new();
    for (task_id, rows) in &tasks {
        let failed_outcome = state.learning.outcomes.iter().any(|outcome| {
            outcome.task_id == *task_id && matches!(outcome.result.as_str(), "failed" | "abandoned")
        });
        if failed_outcome {
            continue;
        }
        // Only executions that actually succeeded form the sequence. Refusals,
        // denials and stops are not steps, and an errored call cannot testify
        // for the order around it.
        let clean: Vec<&ToolExecution> = rows
            .iter()
            .filter(|row| {
                !row.is_error && !row.refused && row.status != "denied" && row.status != "stopped"
            })
            .copied()
            .collect();
        let sequence = collapse_sequence(&clean);
        if sequence.len() < 2 || sequence.len() > 16 {
            continue;
        }
        let at = clean.iter().map(|row| row.at).max().unwrap_or_default();
        let entry = counts.entry(sequence).or_default();
        if !entry.iter().any(|(known, _)| known == task_id) {
            entry.push((task_id.clone(), at));
        }
    }
    let mut candidates = counts
        .into_iter()
        .filter(|(_, occurrences)| occurrences.len() >= SEQUENCE_OBSERVATIONS)
        .collect::<Vec<_>>();
    candidates.sort_by_key(|(_, occurrences)| std::cmp::Reverse(occurrences.len()));
    let mut drafted = 0usize;
    for (sequence, occurrences) in candidates.into_iter().take(NIGHTLY_PROCEDURE_CAP) {
        let text = bounded(&sequence_text(&sequence), crate::learning::RULE_TEXT_CHARS);
        let key = normalized_key(&text);
        if state
            .learning
            .rules
            .iter()
            .any(|rule| rule.kind == "procedure" && normalized_key(&rule.text) == key)
        {
            continue;
        }
        let quote = bounded(
            &sequence_quote(&sequence),
            crate::learning::RULE_QUOTE_CHARS,
        );
        let provenance = occurrences
            .iter()
            .take(crate::learning::RULE_PROVENANCE_LIMIT)
            .map(|(task_id, at)| RuleProvenance {
                conversation_id: String::new(),
                entry_id: task_id.clone(),
                quote: quote.clone(),
                at: *at,
            })
            .collect::<Vec<_>>();
        if state
            .learning
            .add_rule(NewRule {
                kind: "procedure".into(),
                scope: "team".into(),
                text,
                provenance,
                source: "dream".into(),
                confidence: 0.55 + (occurrences.len().min(6) as f64) * 0.05,
                status: "proposed".into(),
            })
            .is_ok()
        {
            drafted += 1;
        }
    }
    drafted
}

fn tool_tip_advice(class: &str) -> &'static str {
    match class {
        "timeout" => {
            "calls have been timing out repeatedly; allow more time, retry once, and check whether the target is genuinely stuck before repeating the same call"
        }
        "stale-target" => {
            "targets keep going stale; re-observe the page or screen after navigation or changes before acting instead of reusing old references"
        }
        "not-found" => {
            "targets keep missing; verify the file, element, or page exists before acting on it"
        }
        "transient-resource" => {
            "the machine was temporarily out of resources; wait a moment and retry rather than treating the first failure as final"
        }
        "connection" => {
            "connections are failing repeatedly; check reachability first and prefer one retry over repeating identical calls"
        }
        _ => {
            "the same call shape keeps failing; verify inputs and preconditions before retrying instead of repeating it unchanged"
        }
    }
}

/// Turn repeated same-class tool failures into proposed tool tips scoped per
/// tool or, when one origin dominates the failures, per origin. Tips enter as
/// proposals: corroboration on later nights promotes them, and the owner
/// reviews them in the morning digest.
fn draft_tool_tips(state: &mut ProductState, executions: &[ToolExecution], now: u64) -> usize {
    let window_start = now.saturating_sub(FAILURE_WINDOW_MS);
    let mut totals: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut clusters: std::collections::BTreeMap<(String, String), Vec<&ToolExecution>> =
        std::collections::BTreeMap::new();
    for row in executions {
        if row.at < window_start {
            continue;
        }
        *totals.entry(row.tool.clone()).or_default() += 1;
        if !row.is_error || row.refused || row.status == "denied" || row.status == "stopped" {
            continue;
        }
        clusters
            .entry((row.tool.clone(), row.error_class.clone()))
            .or_default()
            .push(row);
    }
    let mut candidates = clusters
        .into_iter()
        .filter(|(_, rows)| rows.len() >= FAILURE_CLUSTER_SIZE)
        .collect::<Vec<_>>();
    candidates.sort_by_key(|(_, occurrences)| std::cmp::Reverse(occurrences.len()));
    let mut drafted = 0usize;
    for ((tool, class), rows) in candidates.into_iter().take(NIGHTLY_TOOL_TIP_CAP) {
        let mut origins: std::collections::BTreeMap<&str, usize> =
            std::collections::BTreeMap::new();
        for row in &rows {
            if !row.origin.is_empty() {
                *origins.entry(row.origin.as_str()).or_default() += 1;
            }
        }
        let dominant = origins
            .iter()
            .max_by_key(|(_, count)| *count)
            .filter(|(_, count)| **count >= 2 && **count * 5 >= rows.len() * 3)
            .map(|(origin, _)| (*origin).to_string());
        let (scope, subject) = match dominant {
            Some(origin) => (format!("origin:{origin}"), format!("working on {origin}")),
            None => (format!("tool:{tool}"), format!("using {tool}")),
        };
        let advice = tool_tip_advice(&class);
        let text = bounded(
            &format!("When {subject}: {advice}."),
            crate::learning::RULE_TEXT_CHARS,
        );
        let key = normalized_key(&text);
        if state
            .learning
            .rules
            .iter()
            .any(|rule| rule.kind == "toolTip" && normalized_key(&rule.text) == key)
        {
            continue;
        }
        let total = totals.get(&tool).copied().unwrap_or(rows.len());
        let quote = bounded(
            &format!(
                "{class} failures: {} of {total} recent {tool} calls",
                rows.len()
            ),
            crate::learning::RULE_QUOTE_CHARS,
        );
        let mut provenance = Vec::new();
        let mut seen_tasks = std::collections::BTreeSet::new();
        for row in &rows {
            if seen_tasks.insert(row.task_id.clone()) {
                provenance.push(RuleProvenance {
                    conversation_id: String::new(),
                    entry_id: row.task_id.clone(),
                    quote: quote.clone(),
                    at: row.at,
                });
            }
            if provenance.len() >= crate::learning::RULE_PROVENANCE_LIMIT {
                break;
            }
        }
        if state
            .learning
            .add_rule(NewRule {
                kind: "toolTip".into(),
                scope,
                text,
                provenance,
                source: "dream".into(),
                confidence: 0.55,
                status: "proposed".into(),
            })
            .is_ok()
        {
            drafted += 1;
        }
    }
    drafted
}

/// Steps of one procedure rule, recovered from the sequence evidence the draft
/// was built with. The quote is tool names only, so this is safe to surface.
fn procedure_steps(rule: &LearnedRule) -> Vec<String> {
    rule.provenance
        .first()
        .map(|entry| {
            entry
                .quote
                .split(" → ")
                .map(str::trim)
                .filter(|step| !step.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

/// Project one proposed procedure rule as a digest skill draft. Drafts are a
/// review view, not saved skills: they never land in memory or on disk until
/// the owner approves the underlying rule.
fn skill_draft(rule: &LearnedRule, now: u64) -> Skill {
    let short_scope = rule.scope.clone();
    Skill {
        id: rule.id.clone(),
        owner: short_scope,
        name: bounded(
            &format!(
                "Draft procedure: {}",
                procedure_steps(rule)
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "workflow".into())
            ),
            80,
        ),
        when_to_use: bounded(&rule.text, 200),
        steps: procedure_steps(rule),
        created_at: if rule.created_at != 0 {
            rule.created_at
        } else {
            now
        },
        conversation_id: String::new(),
        thread_id: None,
        source_entry_id: None,
        shared_with: Vec::new(),
        learned_from: Some(rule.id.clone()),
        files: Vec::new(),
        cli: Vec::new(),
        built_in: false,
    }
}

fn compose_sentence(count: usize, singular: &str, plural: &str) -> Option<String> {
    match count {
        0 => None,
        1 => Some(singular.to_string()),
        _ => Some(plural.replace("{n}", &count.to_string())),
    }
}

/// Write the single batched "what I learned" digest. Proposed rules appear
/// here — never as per-item prompt cards — and anything that needs the owner
/// waits in this one place for morning review.
fn write_digest(state: &mut ProductState, report: &mut DreamReport, now: u64) {
    let mut proposed = state
        .learning
        .rules
        .iter()
        .filter(|rule| rule.status == "proposed")
        .cloned()
        .collect::<Vec<_>>();
    proposed.sort_by(|left, right| {
        right
            .confidence
            .partial_cmp(&left.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| right.last_confirmed_at.cmp(&left.last_confirmed_at))
    });
    proposed.truncate(DIGEST_PROPOSAL_CAP);
    report.proposals_waiting = state
        .learning
        .rules
        .iter()
        .filter(|rule| rule.status == "proposed")
        .count();
    let drafts = proposed
        .iter()
        .filter(|rule| rule.kind == "procedure")
        .map(|rule| skill_draft(rule, now))
        .collect::<Vec<_>>();
    let mut sentences = Vec::new();
    if let Some(sentence) = compose_sentence(
        report.promoted,
        "1 rule proved itself and is now active",
        "{n} rules proved themselves and are now active",
    ) {
        sentences.push(sentence);
    }
    if let Some(sentence) = compose_sentence(
        report.procedures_drafted,
        "1 repeated workflow became a procedure draft",
        "{n} repeated workflows became procedure drafts",
    ) {
        sentences.push(sentence);
    }
    if let Some(sentence) = compose_sentence(
        report.tool_tips_drafted,
        "1 repeated failure became a tool tip draft",
        "{n} repeated failures became tool tip drafts",
    ) {
        sentences.push(sentence);
    }
    if let Some(sentence) = compose_sentence(
        report.corrections_canonicalized,
        "1 owner correction was folded into the rule store",
        "{n} owner corrections were folded into the rule store",
    ) {
        sentences.push(sentence);
    }
    let mut housekeeping = Vec::new();
    if let Some(sentence) = compose_sentence(
        report.duplicates_merged,
        "merged 1 duplicate",
        "merged {n} duplicates",
    ) {
        housekeeping.push(sentence);
    }
    if let Some(sentence) = compose_sentence(
        report.decayed,
        "retired 1 stale rule",
        "retired {n} stale rules",
    ) {
        housekeeping.push(sentence);
    }
    if !housekeeping.is_empty() {
        sentences.push(format!("housekeeping: {}", housekeeping.join(", ")));
    }
    if report.proposals_waiting > 0 {
        sentences.push(format!(
            "{} proposal{} waiting for your review",
            report.proposals_waiting,
            if report.proposals_waiting == 1 {
                " is"
            } else {
                "s are"
            }
        ));
    }
    let text = if sentences.is_empty() {
        String::new()
    } else {
        bounded(
            &format!("What I learned overnight: {}.", sentences.join(". ")),
            800,
        )
    };
    report.digest_text = text.clone();
    state.learning.digest = Some(LearningDigest {
        generated_at: now,
        text,
        proposed_rules: proposed,
        skill_drafts: drafts,
    });
}

/// One deterministic nightly consolidation pass over the learning store, the
/// memory corrections mirror, and bounded tool telemetry. Nothing in here
/// grants or widens permissions; the output is rules, drafts, and one digest.
pub fn consolidate(
    state: &mut ProductState,
    executions: &[ToolExecution],
    now: u64,
) -> DreamReport {
    let mut report = DreamReport {
        corrections_canonicalized: canonicalize_corrections(state),
        duplicates_merged: merge_duplicates(state),
        decayed: decay_stale_rules(state, now),
        procedures_drafted: draft_procedures(state, executions),
        tool_tips_drafted: draft_tool_tips(state, executions, now),
        promoted: promote_confirmed_rules(state, now),
        ..Default::default()
    };
    write_digest(state, &mut report, now);
    report
}

/// The chat the digest lands in: the routine's own conversation when one is
/// set, otherwise the most recently active plain chat with the default
/// assistant. Group and archived chats never receive it.
pub fn dream_conversation(state: &ProductState) -> Option<String> {
    if let Some(conversation) = state
        .routines
        .get(DREAM_ROUTINE_ID)
        .and_then(|routine| routine.conversation_id.clone())
        .filter(|id| !id.is_empty())
    {
        return Some(conversation);
    }
    state
        .conversations
        .iter()
        .filter(|record| {
            !record.archived
                && record.group_id.is_none()
                && matches!(record.marble_id.as_deref(), None | Some("marble"))
        })
        .max_by_key(|record| record.updated_at)
        .map(|record| record.id.clone())
}
