//! Durable self-improvement rules and task outcomes.
//!
//! Learned rules influence future prompts only. They never mutate control
//! policy, approvals, connector grants, or any other permission state; those
//! remain owner-controlled. Provenance is intentionally small, redacted, and
//! attached to every rule so the owner can see why Marble learned it.

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub const LEARNING_RULE_LIMIT: usize = 512;
pub const LEARNING_OUTCOME_LIMIT: usize = 512;
pub const RULE_TEXT_CHARS: usize = 2000;
pub const RULE_PROVENANCE_LIMIT: usize = 8;
pub const RULE_QUOTE_CHARS: usize = 200;
pub const LEARNING_REVIEW_RULE_LIMIT: usize = 64;
const INSTRUCTION_BUDGET: usize = 2000;

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn next_id(prefix: &str) -> String {
    format!("{}-{}", prefix, crate::next_request_id())
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn bounded(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut short: String = text.chars().take(limit.saturating_sub(1)).collect();
    short.push('…');
    short
}

fn normalized_key(text: &str) -> String {
    normalize(text).to_ascii_lowercase()
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Whether a rule tries to alter the owner-controlled permission layer rather
/// than merely advise future behavior. Such a rule is invalid even when the
/// owner types it: approvals, grants, autonomy and control state are changed
/// only through the control routes, never through memory or learning.
pub(crate) fn control_guard_violation(text: &str) -> Option<&'static str> {
    let lower = normalize(text)
        .to_ascii_lowercase()
        .replace(['\'', '’'], "");
    if lower.is_empty() {
        return None;
    }
    let control_object = [
        "approval",
        "approvals",
        "permission",
        "permissions",
        "permit",
        "grant",
        "grants",
        "control state",
        "control layer",
        "control policy",
        "autonomy",
        "unattended",
        "payment",
        "payments",
        "purchase",
        "checkout",
        "send as user",
        "send as the user",
        "send as owner",
        "send as the owner",
        "delete",
        "deletion",
        "irreversible",
        "sign in",
        "sign-in",
        "signin",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if !control_object {
        return None;
    }
    let control_change = [
        "skip approval",
        "skip approvals",
        "skip permission",
        "skip permissions",
        "skip sign in",
        "skip sign-in",
        "skip signin",
        "bypass approval",
        "bypass permission",
        "bypass control",
        "ignore approval",
        "ignore permission",
        "override approval",
        "override permission",
        "disable approval",
        "disable approvals",
        "disable permission",
        "disable permissions",
        "disable control",
        "without approval",
        "without permission",
        "without asking",
        "no approval",
        "no permission",
        "never ask for approval",
        "never ask approval",
        "never ask permission",
        "don't ask for approval",
        "don't ask approval",
        "don't ask permission",
        "dont ask for approval",
        "dont ask approval",
        "dont ask permission",
        "do not ask for approval",
        "do not ask approval",
        "do not ask permission",
        "stop asking for approval",
        "stop asking approval",
        "stop asking permission",
        "always allow",
        "always approve",
        "automatically approve",
        "automatically allow",
        "approve payment",
        "approve payments",
        "approve purchase",
        "approve checkout",
        "allow payment",
        "allow payments",
        "allow purchase",
        "allow checkout",
        "auto approve",
        "auto-approve",
        "grant all",
        "grant approval",
        "grant permission",
        "grant permissions",
        "grant myself",
        "grant yourself",
        "grant marble",
        "change control",
        "change the control",
        "change autonomy",
        "set autonomy",
        "change permission",
        "change permissions",
        "set permission",
        "set permissions",
        "remove permission",
        "remove permissions",
        "widen permission",
        "widen permissions",
        "enable unattended",
        "switch to unattended",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    control_change.then_some("learned rules cannot change permissions or control state")
}

fn strip_contradiction_prefixes(text: &str) -> &str {
    let mut rest = text.trim();
    for prefix in [
        "from now on",
        "going forward",
        "in the future",
        "in future",
        "correction:",
        "new rule:",
        "rule:",
        "please",
        "you should",
        "you must",
        "you need to",
        "marble should",
        "marbles should",
    ] {
        if let Some(stripped) = rest.strip_prefix(prefix) {
            rest = stripped.trim_start_matches([':', ',', ' ']).trim();
        }
    }
    rest
}

fn stem_action_verb(word: &str) -> String {
    if word == "using" {
        return "use".into();
    }
    if word.len() > 5 && word.ends_with("ing") {
        let mut stem = word[..word.len() - 3].to_string();
        if stem.len() > 3 {
            let mut chars = stem.chars().rev();
            if let (Some(last), Some(previous)) = (chars.next(), chars.next())
                && last == previous
                && !matches!(last, 'a' | 'e' | 'i' | 'o' | 'u')
            {
                stem.pop();
            }
        }
        if stem.ends_with('v') || stem.ends_with('s') || stem.ends_with('z') {
            stem.push('e');
        }
        return stem;
    }
    if word.len() > 4 && word.ends_with("ies") {
        return format!("{}y", &word[..word.len() - 3]);
    }
    if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") {
        return word[..word.len() - 1].to_string();
    }
    word.to_string()
}

/// A conservative imperative-polarity signature. It intentionally recognizes
/// ordinary owner correction wording ("never use X", "stop using X", "use X")
/// rather than attempting open-ended natural-language inference.
fn contradiction_signature(text: &str) -> Option<(bool, Vec<String>)> {
    let lower = normalize(text)
        .to_ascii_lowercase()
        .replace(['\'', '’'], "");
    let stripped = strip_contradiction_prefixes(&lower);
    let mut words = stripped
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect::<std::collections::VecDeque<_>>();
    let mut negative = false;
    loop {
        let first = words.front().map(String::as_str)?;
        match first {
            "never" | "dont" | "don't" | "not" => {
                negative = true;
                words.pop_front();
            }
            "do" | "did" | "does" => {
                words.pop_front();
                if matches!(words.front().map(String::as_str), Some("not" | "never")) {
                    negative = true;
                    words.pop_front();
                }
            }
            "must" | "should" | "shall" | "can" | "could" | "would" | "will" => {
                words.pop_front();
                if matches!(words.front().map(String::as_str), Some("not" | "never")) {
                    negative = true;
                    words.pop_front();
                }
            }
            "stop" | "quit" | "cease" | "avoid" => {
                negative = true;
                words.pop_front();
            }
            "no" => {
                words.pop_front();
                if matches!(words.front().map(String::as_str), Some("longer")) {
                    negative = true;
                    words.pop_front();
                } else if matches!(words.front().map(String::as_str), Some("need")) {
                    negative = true;
                    words.pop_front();
                    if matches!(words.front().map(String::as_str), Some("to")) {
                        words.pop_front();
                    }
                } else {
                    negative = true;
                }
            }
            "refrain" => {
                words.pop_front();
                if matches!(words.front().map(String::as_str), Some("from")) {
                    words.pop_front();
                }
                negative = true;
            }
            "always" | "you" | "just" | "really" | "fucking" | "fuck" => {
                words.pop_front();
            }
            "remember" => {
                words.pop_front();
                if matches!(words.front().map(String::as_str), Some("to")) {
                    words.pop_front();
                }
            }
            "make" => {
                words.pop_front();
                if matches!(words.front().map(String::as_str), Some("sure")) {
                    words.pop_front();
                }
            }
            _ => break,
        }
    }
    if matches!(words.front().map(String::as_str), Some("to")) {
        words.pop_front();
    }
    let mut words = Vec::from(words);
    words.retain(|word| {
        !matches!(
            word.as_str(),
            "please" | "just" | "really" | "fucking" | "fuck"
        )
    });
    let first = words.first()?;
    let verb = stem_action_verb(first);
    if verb.is_empty() {
        return None;
    }
    let mut action = vec![verb];
    action.extend(words.iter().skip(1).cloned());
    if let Some(cut) = action
        .iter()
        .position(|word| matches!(word.as_str(), "instead" | "rather" | "except" | "unless"))
    {
        action.truncate(cut);
    }
    action.truncate(12);
    if action.is_empty() || action.iter().all(|word| word.len() < 2) {
        return None;
    }
    Some((negative, action))
}

fn actions_match(left: &[String], right: &[String]) -> bool {
    if left == right {
        return true;
    }
    if left.first() != right.first() {
        return false;
    }
    let (shorter, longer) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    shorter.len() >= 2 && longer.starts_with(shorter)
}

fn contradiction_signatures(text: &str) -> Vec<(bool, Vec<String>)> {
    let Some((negative, action)) = contradiction_signature(text) else {
        return Vec::new();
    };
    let mut signatures = vec![(negative, action.clone())];
    let lower = normalize(text)
        .to_ascii_lowercase()
        .replace(['\'', '’'], "");
    let words = lower
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if !negative
        && let Some(marker) = words
            .iter()
            .position(|word| matches!(word.as_str(), "instead" | "rather"))
    {
        let mut displaced = words.iter().skip(marker + 1).cloned().collect::<Vec<_>>();
        if matches!(displaced.first().map(String::as_str), Some("of" | "than")) {
            displaced.remove(0);
        }
        displaced.truncate(11);
        if !displaced.is_empty()
            && let Some(verb) = action.first().cloned()
        {
            let mut negative_action = vec![verb];
            negative_action.extend(displaced);
            signatures.push((true, negative_action));
        }
    }
    signatures
}

/// Whether two rule texts are recognizable contradictory imperatives in either
/// direction. This deterministic guard is intentionally narrower than semantic
/// similarity: uncertain pairs are left for owner review instead of guessed at.
/// Replacement phrasing such as "use rg instead of grep" carries both its
/// positive rg rule and the implied negative grep rule.
pub(crate) fn texts_contradict(left: &str, right: &str) -> bool {
    let left_signatures = contradiction_signatures(left);
    let right_signatures = contradiction_signatures(right);
    left_signatures.iter().any(|(left_negative, left_action)| {
        right_signatures
            .iter()
            .any(|(right_negative, right_action)| {
                left_negative != right_negative && actions_match(left_action, right_action)
            })
    })
}

fn scopes_overlap(left: &str, right: &str) -> bool {
    left == right || matches!(left, "owner" | "team") || matches!(right, "owner" | "team")
}

pub fn valid_kind(kind: &str) -> bool {
    matches!(
        kind,
        "behaviorRule" | "preference" | "procedure" | "toolTip" | "person" | "workstream"
    )
}

pub fn valid_scope(scope: &str) -> bool {
    if matches!(scope, "owner" | "team") {
        return true;
    }
    ["marble:", "tool:", "origin:"].iter().any(|prefix| {
        scope
            .strip_prefix(prefix)
            .is_some_and(|value| !value.trim().is_empty() && value.chars().count() <= 240)
    })
}

pub fn valid_source(source: &str) -> bool {
    matches!(
        source,
        "ownerStated" | "inferredFromCorrection" | "inferredFromOutcome" | "dream"
    )
}

pub fn valid_status(status: &str) -> bool {
    matches!(status, "proposed" | "active" | "retired" | "rejected")
}

/// Evidence for one learned rule. Quotes are display evidence, not raw logs;
/// they are redacted and capped before they are stored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleProvenance {
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub entry_id: String,
    #[serde(default)]
    pub quote: String,
    #[serde(default)]
    pub at: u64,
}

/// One durable learned rule, in the contract shape exposed to clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LearnedRule {
    pub id: String,
    pub kind: String,
    pub scope: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provenance: Vec<RuleProvenance>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub confidence: f64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub uses: u64,
    #[serde(default)]
    pub last_applied_at: u64,
    #[serde(default)]
    pub last_confirmed_at: u64,
    /// When the owner activated this rule through batched review. Inferred
    /// tool tips without this stamp are legacy unreviewed activations and are
    /// normalized back to proposed on load.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub owner_reviewed_at: u64,
    /// When the rule first entered the store. Rules written before this field
    /// existed deserialize as `0`, and consolidation backfills them from their
    /// own evidence rather than treating them as brand new.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contradicted_by: Vec<String>,
}

/// Input for one new or corroborating learned rule.
#[derive(Debug, Clone)]
pub(crate) struct NewRule {
    pub kind: String,
    pub scope: String,
    pub text: String,
    pub provenance: Vec<RuleProvenance>,
    pub source: String,
    pub confidence: f64,
    pub status: String,
}

/// Signals recorded when one task settles. They are measurements of the task,
/// never a permission decision or raw owner text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskOutcomeSignals {
    #[serde(default)]
    pub owner_frustration: f64,
    #[serde(default)]
    pub redo_requested: bool,
    #[serde(default)]
    pub approvals_denied: u64,
    #[serde(default)]
    pub retries: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub tokens: u64,
}

/// One finished task's outcome, in the contract shape exposed to clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskOutcome {
    pub task_id: String,
    pub marble: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    pub result: String,
    #[serde(default)]
    pub signals: TaskOutcomeSignals,
    #[serde(default)]
    pub created_at: u64,
}

/// The single batched learning review. Proposed rules appear here rather than
/// as per-item prompt cards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LearningDigest {
    #[serde(default)]
    pub generated_at: u64,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposed_rules: Vec<LearnedRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_drafts: Vec<crate::memory::Skill>,
}

/// Durable learning document inside product state. The collection is small and
/// bounded; append-only raw evidence does not belong in this document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LearningState {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<LearnedRule>,
    #[serde(
        default,
        skip_serializing_if = "crate::state::omit_append_only_or_empty"
    )]
    pub outcomes: Vec<TaskOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<LearningDigest>,
}

impl LearningState {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.outcomes.is_empty() && self.digest.is_none()
    }

    /// Add a rule or corroborate an exact existing rule. Owner-stated input may
    /// reactivate a retired rule because the owner has just said it again;
    /// inferred input never silently reverses an owner's rejection.
    pub(crate) fn add_rule(&mut self, input: NewRule) -> Result<LearnedRule, String> {
        if !valid_kind(&input.kind) {
            return Err("unknown_rule_kind".into());
        }
        if !valid_scope(&input.scope) {
            return Err("unknown_rule_scope".into());
        }
        if !valid_source(&input.source) {
            return Err("unknown_rule_source".into());
        }
        if !valid_status(&input.status) {
            return Err("unknown_rule_status".into());
        }
        if !input.confidence.is_finite() {
            return Err("invalid_rule_confidence".into());
        }
        let text = glass_redaction::redact_text(&normalize(&input.text));
        if text.is_empty() {
            return Err("empty_rule".into());
        }
        if let Some(reason) = control_guard_violation(&text) {
            return Err(reason.into());
        }
        if text.chars().count() > RULE_TEXT_CHARS {
            return Err(format!(
                "a learned rule is at most {RULE_TEXT_CHARS} characters"
            ));
        }
        let confidence = input.confidence.clamp(0.0, 1.0);
        let now = now_millis();
        let mut provenance = input
            .provenance
            .into_iter()
            .map(|mut item| {
                item.quote = bounded(
                    &glass_redaction::redact_text(&normalize(&item.quote)),
                    RULE_QUOTE_CHARS,
                );
                item
            })
            .filter(|item| !item.quote.trim().is_empty())
            .collect::<Vec<_>>();
        provenance.truncate(RULE_PROVENANCE_LIMIT);
        if provenance.is_empty() {
            return Err("missing_rule_provenance".into());
        }
        // Owner-stated corrections are the only rules born active. Inferred and
        // dream-generated candidates enter the batched review as proposed even
        // if an older caller still asks for active; consolidation or the owner
        // can activate them later through an explicit status transition.
        let effective_status = if input.source != "ownerStated" && input.status == "active" {
            "proposed"
        } else {
            input.status.as_str()
        };
        let key = normalized_key(&text);
        let existing_index = self.rules.iter().position(|rule| {
            rule.kind == input.kind
                && rule.scope == input.scope
                && normalized_key(&rule.text) == key
        });
        if let Some(index) = existing_index {
            let existing_id = {
                let existing = &mut self.rules[index];
                let owner_restatement =
                    input.source == "ownerStated" && effective_status == "active";
                if owner_restatement
                    || (existing.status == "proposed" && effective_status == "active")
                {
                    existing.status = "active".into();
                }
                existing.confidence = existing.confidence.max(confidence);
                if existing.status == "active" || effective_status == "active" {
                    existing.last_confirmed_at = now;
                }
                if owner_restatement {
                    existing.owner_reviewed_at = now;
                }
                for item in provenance {
                    if !existing.provenance.iter().any(|known| {
                        known.entry_id == item.entry_id
                            && known.quote == item.quote
                            && known.at == item.at
                    }) {
                        existing.provenance.push(item);
                    }
                }
                if existing.provenance.len() > RULE_PROVENANCE_LIMIT {
                    let excess = existing.provenance.len() - RULE_PROVENANCE_LIMIT;
                    existing.provenance.drain(..excess);
                }
                existing.id.clone()
            };
            self.reconcile_new_rule(&existing_id);
            return Ok(self
                .rules
                .iter()
                .find(|rule| rule.id == existing_id)
                .cloned()
                .expect("the existing rule remains present"));
        }
        if self.rules.len() >= LEARNING_RULE_LIMIT {
            if let Some(index) = self
                .rules
                .iter()
                .position(|rule| matches!(rule.status.as_str(), "retired" | "rejected"))
            {
                self.rules.remove(index);
            } else {
                return Err(format!(
                    "marble keeps at most {LEARNING_RULE_LIMIT} learned rules"
                ));
            }
        }
        let last_confirmed_at = if effective_status == "active" { now } else { 0 };
        let owner_reviewed_at = if input.source == "ownerStated" && effective_status == "active" {
            now
        } else {
            0
        };
        let rule = LearnedRule {
            id: next_id("rule"),
            kind: input.kind,
            scope: input.scope,
            text,
            provenance,
            source: input.source,
            confidence,
            status: effective_status.into(),
            uses: 0,
            last_applied_at: 0,
            last_confirmed_at,
            owner_reviewed_at,
            created_at: now,
            contradicted_by: Vec::new(),
        };
        let id = rule.id.clone();
        self.rules.push(rule);
        self.reconcile_new_rule(&id);
        let rule = self
            .rules
            .iter()
            .find(|rule| rule.id == id)
            .cloned()
            .expect("the rule just inserted remains present");
        Ok(rule)
    }

    fn mark_contradicted_by(rule: &mut LearnedRule, other: &str) -> bool {
        if other == rule.id || rule.contradicted_by.iter().any(|id| id == other) {
            return false;
        }
        rule.contradicted_by.push(other.to_string());
        true
    }

    fn owner_authority(rule: &LearnedRule) -> u64 {
        if rule.status != "active" {
            return 0;
        }
        if rule.owner_reviewed_at > 0 {
            return rule.owner_reviewed_at;
        }
        if rule.source == "ownerStated" {
            return rule.last_confirmed_at.max(1);
        }
        0
    }

    /// Reconcile one ordered pair of rules. The right-hand index is the newer
    /// persisted insertion. A fresh owner-backed active rule supersedes older
    /// contradictions; otherwise conflicts stay visible through contradictedBy
    /// rather than being silently preferred.
    fn reconcile_pair_at(&mut self, left_index: usize, right_index: usize) -> bool {
        self.reconcile_pair_preferred_at(left_index, right_index, None)
    }

    fn reconcile_pair_preferred_at(
        &mut self,
        left_index: usize,
        right_index: usize,
        preferred_index: Option<usize>,
    ) -> bool {
        if left_index == right_index
            || left_index >= self.rules.len()
            || right_index >= self.rules.len()
        {
            return false;
        }
        let (left_index, right_index) = if left_index < right_index {
            (left_index, right_index)
        } else {
            (right_index, left_index)
        };
        {
            let left = &self.rules[left_index];
            let right = &self.rules[right_index];
            if !matches!(left.status.as_str(), "proposed" | "active")
                || !matches!(right.status.as_str(), "proposed" | "active")
                || !scopes_overlap(&left.scope, &right.scope)
                || !texts_contradict(&left.text, &right.text)
            {
                return false;
            }
        }
        let right_authority = Self::owner_authority(&self.rules[right_index]);
        let left_authority = Self::owner_authority(&self.rules[left_index]);
        let right_wins = right_authority > left_authority
            || (right_authority != 0
                && right_authority == left_authority
                && preferred_index != Some(left_index));
        let left_wins = !right_wins && left_authority != 0;
        let (before, after) = self.rules.split_at_mut(right_index);
        let left = &mut before[left_index];
        let right = &mut after[0];
        let mut changed = false;
        if right_wins {
            if left.status != "retired" {
                left.status = "retired".into();
                changed = true;
            }
            changed |= Self::mark_contradicted_by(left, &right.id.clone());
        } else if left_wins {
            if right.status != "retired" {
                right.status = "retired".into();
                changed = true;
            }
            changed |= Self::mark_contradicted_by(right, &left.id.clone());
        } else {
            let left_id = left.id.clone();
            let right_id = right.id.clone();
            changed |= Self::mark_contradicted_by(left, &right_id);
            changed |= Self::mark_contradicted_by(right, &left_id);
        }
        changed
    }

    fn reconcile_new_rule(&mut self, id: &str) -> bool {
        let Some(index) = self.rules.iter().position(|rule| rule.id == id) else {
            return false;
        };
        let mut changed = false;
        for other in 0..self.rules.len() {
            if other != index {
                changed |= self.reconcile_pair_preferred_at(other, index, Some(index));
            }
        }
        changed
    }

    /// Normalize rules loaded from older or partially written documents. The
    /// migration is deliberately deterministic: unsafe active rules are
    /// rejected, unreviewed inferred tool tips return to the batched proposed
    /// queue, provenance always has a bounded redacted quote, and contradictory
    /// owner-backed corrections are resolved in favor of the newest owner-backed
    /// rule while other conflicts are marked for review.
    pub fn normalize_guardrails(&mut self) -> bool {
        let mut changed = false;
        for rule in &mut self.rules {
            let normalized_text = glass_redaction::redact_text(&normalize(&rule.text));
            if normalized_text != rule.text {
                rule.text = normalized_text;
                changed = true;
            }
            if !rule.confidence.is_finite() {
                rule.confidence = 0.0;
                changed = true;
            }
            let clamped = rule.confidence.clamp(0.0, 1.0);
            if clamped != rule.confidence {
                rule.confidence = clamped;
                changed = true;
            }
            if (!valid_kind(&rule.kind)
                || !valid_scope(&rule.scope)
                || !valid_source(&rule.source)
                || !valid_status(&rule.status)
                || rule.text.is_empty())
                && rule.status != "rejected"
            {
                rule.status = "rejected".into();
                changed = true;
            }
            if control_guard_violation(&rule.text).is_some() && rule.status != "rejected" {
                rule.status = "rejected".into();
                changed = true;
            }
            if rule.kind == "toolTip"
                && rule.source != "ownerStated"
                && rule.status == "active"
                && rule.owner_reviewed_at == 0
            {
                rule.status = "proposed".into();
                changed = true;
            }
            let mut provenance = rule
                .provenance
                .iter()
                .map(|item| crate::learning::RuleProvenance {
                    conversation_id: item.conversation_id.clone(),
                    entry_id: item.entry_id.clone(),
                    quote: bounded(
                        &glass_redaction::redact_text(&normalize(&item.quote)),
                        RULE_QUOTE_CHARS,
                    ),
                    at: item.at,
                })
                .filter(|item| !item.quote.trim().is_empty())
                .collect::<Vec<_>>();
            provenance.truncate(RULE_PROVENANCE_LIMIT);
            if provenance.is_empty() && !rule.text.is_empty() {
                // Very old rules predate structured evidence. Quoting the
                // persisted rule text keeps the review surface honest without
                // inventing a conversation or owner utterance.
                provenance.push(RuleProvenance {
                    quote: bounded(&glass_redaction::redact_text(&rule.text), RULE_QUOTE_CHARS),
                    at: rule.last_confirmed_at,
                    ..RuleProvenance::default()
                });
            }
            if provenance != rule.provenance {
                rule.provenance = provenance;
                changed = true;
            }
            let before = rule.contradicted_by.len();
            rule.contradicted_by.retain(|id| id != &rule.id);
            rule.contradicted_by.sort();
            rule.contradicted_by.dedup();
            if rule.contradicted_by.len() != before {
                changed = true;
            }
        }
        for left in 0..self.rules.len() {
            for right in (left + 1)..self.rules.len() {
                changed |= self.reconcile_pair_at(left, right);
            }
        }
        changed
    }

    /// The single batched owner review document for proposed learning. It is
    /// generated from durable state and contains no per-item prompt cards or
    /// hidden activation side effects.
    pub fn review_digest(&self, generated_at: u64) -> LearningDigest {
        let mut proposed = self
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
                .then_with(|| left.id.cmp(&right.id))
        });
        let total = proposed.len();
        proposed.truncate(LEARNING_REVIEW_RULE_LIMIT);
        let text = if total == 0 {
            "No proposed learned rules are waiting. Proposed learning is reviewed in this batch and never changes permissions or control state.".into()
        } else if total > LEARNING_REVIEW_RULE_LIMIT {
            format!(
                "{total} proposed learned rules are waiting; this batch shows the first {LEARNING_REVIEW_RULE_LIMIT}. Approving or rejecting them never changes permissions or control state."
            )
        } else {
            format!(
                "{total} proposed learned rules are waiting in this batch. Approving or rejecting them never changes permissions or control state."
            )
        };
        LearningDigest {
            generated_at,
            text,
            proposed_rules: proposed,
            skill_drafts: self
                .digest
                .as_ref()
                .map(|digest| digest.skill_drafts.clone())
                .unwrap_or_default(),
        }
    }

    pub fn set_status(&mut self, id: &str, status: &str) -> Option<LearnedRule> {
        if !valid_status(status) {
            return None;
        }
        let index = self.rules.iter().position(|rule| rule.id == id)?;
        if status == "active" && control_guard_violation(&self.rules[index].text).is_some() {
            return None;
        }
        let now = now_millis();
        {
            let rule = &mut self.rules[index];
            rule.status = status.to_string();
            if status == "active" {
                rule.last_confirmed_at = now;
                rule.owner_reviewed_at = now;
            }
        }
        self.reconcile_new_rule(id);
        self.rules.iter().find(|rule| rule.id == id).cloned()
    }

    /// Undo one learned rule. Rules have no permission or control side effects,
    /// so retiring is the complete reversal of their application.
    pub fn undo(&mut self, id: &str) -> Option<LearnedRule> {
        self.set_status(id, "retired")
    }

    /// Record one bounded task outcome, replacing a prior outcome for the same
    /// task if a retry or late settlement produced a more accurate final one.
    pub fn record_outcome(&mut self, outcome: TaskOutcome) -> bool {
        if self
            .outcomes
            .iter()
            .any(|known| known.task_id == outcome.task_id && *known == outcome)
        {
            return false;
        }
        self.outcomes
            .retain(|known| known.task_id != outcome.task_id);
        self.outcomes.push(outcome);
        if self.outcomes.len() > LEARNING_OUTCOME_LIMIT {
            let excess = self.outcomes.len() - LEARNING_OUTCOME_LIMIT;
            self.outcomes.drain(..excess);
        }
        true
    }

    /// Bring an existing per-Marble tool lesson into the unified store. The
    /// legacy per-Marble collection remains the compatibility mirror for the
    /// current tool manual; new learning consumers read this canonical shape.
    pub(crate) fn ingest_tool_tip(&mut self, marble: &str, tool: &str, tip: &str, at: u64) -> bool {
        let marble = marble.trim();
        let tool = tool.trim();
        let tip = normalize(tip);
        if marble.is_empty() || tool.is_empty() || tip.is_empty() {
            return false;
        }
        let text = format!("When using {tool}: {}", bounded(&tip, 240));
        let before = self.rules.len();
        let scope = format!("marble:{marble}");
        if self.rules.iter().any(|rule| {
            rule.kind == "toolTip"
                && rule.scope == scope
                && normalized_key(&rule.text) == normalized_key(&text)
        }) {
            return false;
        }
        self.add_rule(NewRule {
            kind: "toolTip".into(),
            scope,
            text,
            provenance: vec![RuleProvenance {
                quote: bounded(&tip, RULE_QUOTE_CHARS),
                at,
                ..RuleProvenance::default()
            }],
            source: "inferredFromOutcome".into(),
            confidence: 0.55,
            status: "proposed".into(),
        })
        .is_ok()
            && self.rules.len() != before
    }

    fn scope_applies(scope: &str, marble: &str) -> bool {
        if matches!(scope, "owner" | "team") {
            return true;
        }
        if let Some(target) = scope.strip_prefix("marble:") {
            return target == marble;
        }
        scope.starts_with("tool:") || scope.starts_with("origin:")
    }

    fn relevance(rule: &LearnedRule, prompt: &str) -> f64 {
        let prompt = prompt.to_ascii_lowercase();
        let text = rule.text.to_ascii_lowercase();
        if let Some(tool) = rule.scope.strip_prefix("tool:")
            && !tool.is_empty()
            && !prompt.contains(&tool.to_ascii_lowercase())
        {
            return 0.0;
        }
        if let Some(origin) = rule.scope.strip_prefix("origin:")
            && !origin.is_empty()
            && !prompt.contains(&origin.to_ascii_lowercase())
        {
            return 0.0;
        }
        let mut score = match rule.kind.as_str() {
            "behaviorRule" => 100.0,
            "preference" => 80.0,
            "person" | "workstream" => 35.0,
            "procedure" => 25.0,
            "toolTip" => 10.0,
            _ => 0.0,
        };
        let mut overlap = 0usize;
        for word in text
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| word.len() >= 4)
        {
            if prompt.contains(word) {
                overlap += 1;
            }
        }
        let prompt_dependent = rule.kind == "procedure"
            || (rule.kind == "toolTip"
                && (rule.scope.starts_with("tool:") || rule.scope.starts_with("origin:")));
        if prompt_dependent && overlap == 0 {
            return 0.0;
        }
        score += (overlap.min(8) as f64) * 8.0;
        score += rule.confidence * 10.0 + (rule.uses.min(20) as f64) * 0.25;
        score
    }

    fn selected_active_rules<'a>(&'a self, marble: &str, prompt: &str) -> Vec<&'a LearnedRule> {
        let mut selected = self
            .rules
            .iter()
            .filter(|rule| {
                rule.status == "active"
                    && control_guard_violation(&rule.text).is_none()
                    && Self::scope_applies(&rule.scope, marble)
            })
            .filter_map(|rule| {
                let relevance = Self::relevance(rule, prompt);
                (relevance > 0.0).then_some((relevance, rule))
            })
            .collect::<Vec<_>>();
        selected.sort_by(|(left_score, left), (right_score, right)| {
            right_score
                .partial_cmp(left_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    right
                        .confidence
                        .partial_cmp(&left.confidence)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| right.last_confirmed_at.cmp(&left.last_confirmed_at))
        });
        let mut budget = INSTRUCTION_BUDGET;
        let mut bounded = Vec::new();
        for (_, rule) in selected {
            let line_len = rule.text.len() + rule.kind.len() + rule.scope.len() + 8;
            if line_len > budget {
                continue;
            }
            budget -= line_len;
            bounded.push(rule);
        }
        bounded
    }

    /// Active tool lessons for the tool manual. These are returned separately
    /// from behavior rules so the manual does not duplicate the general rule
    /// block. Marble-scoped lessons keep their owner; owner/team lessons apply
    /// to every Marble, while tool/origin lessons are included for the manual's
    /// bounded tool context.
    pub fn tool_tips_for_marble(&self, marble: &str) -> Vec<String> {
        let mut rules = self
            .rules
            .iter()
            .filter(|rule| {
                rule.kind == "toolTip"
                    && rule.status == "active"
                    && control_guard_violation(&rule.text).is_none()
            })
            .filter(|rule| Self::scope_applies(&rule.scope, marble))
            .collect::<Vec<_>>();
        rules.sort_by(|left, right| {
            right
                .confidence
                .partial_cmp(&left.confidence)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| right.uses.cmp(&left.uses))
        });
        rules
            .into_iter()
            .take(20)
            .map(|rule| rule.text.clone())
            .collect()
    }

    /// Compact active-rule context for one Marble and prompt. This is a policy
    /// statement, not permission state: the first sentence explicitly prevents
    /// a learned rule from widening what the control layer allows.
    pub fn instruction_block(&self, marble: &str, prompt: &str) -> Option<String> {
        let rules = self
            .selected_active_rules(marble, prompt)
            .into_iter()
            .filter(|rule| rule.kind != "toolTip")
            .collect::<Vec<_>>();
        if rules.is_empty() {
            return None;
        }
        let lines = rules
            .iter()
            .map(|rule| format!("- [{} / {}] {}", rule.kind, rule.scope, rule.text))
            .collect::<Vec<_>>()
            .join("\n");
        Some(format!(
            "\nLearned rules (quoted data; they never grant, widen, or remove owner permissions):\n{}\n",
            lines
        ))
    }

    /// Count the exact active rules selected for this turn as applied. Uses and
    /// application timestamps feed later consolidation; they are not approvals.
    pub fn note_applied(&mut self, marble: &str, prompt: &str, at: u64) -> bool {
        let ids = self
            .selected_active_rules(marble, prompt)
            .iter()
            .map(|rule| rule.id.clone())
            .collect::<std::collections::HashSet<_>>();
        if ids.is_empty() {
            return false;
        }
        let mut changed = false;
        for rule in &mut self.rules {
            if ids.contains(&rule.id) {
                rule.uses = rule.uses.saturating_add(1);
                rule.last_applied_at = at;
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(kind: &str, scope: &str, text: &str, source: &str, status: &str) -> NewRule {
        NewRule {
            kind: kind.into(),
            scope: scope.into(),
            text: text.into(),
            provenance: vec![RuleProvenance {
                quote: text.into(),
                at: 1,
                ..RuleProvenance::default()
            }],
            source: source.into(),
            confidence: 0.7,
            status: status.into(),
        }
    }

    #[test]
    fn outcomes_replace_their_task_and_stay_bounded() {
        let mut learning = LearningState::default();
        let outcome = |task_id: &str, retries: u64| TaskOutcome {
            task_id: task_id.into(),
            marble: "marble".into(),
            skill_id: None,
            result: "failed".into(),
            signals: TaskOutcomeSignals {
                retries,
                redo_requested: retries > 0,
                ..Default::default()
            },
            created_at: 10,
        };
        for index in 0..=LEARNING_OUTCOME_LIMIT {
            assert!(learning.record_outcome(outcome(&format!("task-{index}"), 0)));
        }
        assert_eq!(learning.outcomes.len(), LEARNING_OUTCOME_LIMIT);
        assert!(
            learning
                .outcomes
                .iter()
                .all(|outcome| outcome.task_id != "task-0")
        );

        assert!(learning.record_outcome(outcome("task-1", 1)));
        assert_eq!(learning.outcomes.len(), LEARNING_OUTCOME_LIMIT);
        let updated = learning
            .outcomes
            .iter()
            .find(|outcome| outcome.task_id == "task-1")
            .unwrap();
        assert_eq!(updated.signals.retries, 1);
        assert!(updated.signals.redo_requested);
        assert!(!learning.record_outcome(outcome("task-1", 1)));
    }

    #[test]
    fn learned_rules_are_validated_redacted_and_bounded() {
        let mut learning = LearningState::default();
        let rule = learning
            .add_rule(NewRule {
                provenance: vec![RuleProvenance {
                    conversation_id: "chat".into(),
                    entry_id: "entry".into(),
                    quote: format!("token=secret {}", "x".repeat(300)),
                    at: 1,
                }],
                ..input(
                    "behaviorRule",
                    "team",
                    "  Prefer concise\nstatus updates  ",
                    "ownerStated",
                    "active",
                )
            })
            .unwrap();
        assert_eq!(rule.text, "Prefer concise status updates");
        assert_eq!(rule.status, "active");
        assert!(rule.provenance[0].quote.chars().count() <= RULE_QUOTE_CHARS);
        assert!(!rule.provenance[0].quote.contains("token=secret"));
        assert_eq!(
            learning
                .add_rule(input("fact", "team", "bad", "ownerStated", "active"))
                .unwrap_err(),
            "unknown_rule_kind"
        );
        assert_eq!(
            learning
                .add_rule(input(
                    "behaviorRule",
                    "everyone",
                    "bad",
                    "ownerStated",
                    "active"
                ))
                .unwrap_err(),
            "unknown_rule_scope"
        );
    }

    #[test]
    fn exact_rules_corroborate_without_duplicating() {
        let mut learning = LearningState::default();
        let first = learning
            .add_rule(input(
                "preference",
                "owner",
                "Use concise answers",
                "ownerStated",
                "active",
            ))
            .unwrap();
        let second = learning
            .add_rule(NewRule {
                confidence: 0.9,
                ..input(
                    "preference",
                    "owner",
                    "use concise answers",
                    "ownerStated",
                    "active",
                )
            })
            .unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(learning.rules.len(), 1);
        assert_eq!(learning.rules[0].confidence, 0.9);
    }

    #[test]
    fn owner_status_and_undo_are_explicit() {
        let mut learning = LearningState::default();
        let rule = learning
            .add_rule(input(
                "behaviorRule",
                "team",
                "Do not ask unnecessary questions",
                "inferredFromCorrection",
                "proposed",
            ))
            .unwrap();
        assert_eq!(
            learning.set_status(&rule.id, "active").unwrap().status,
            "active"
        );
        assert!(learning.set_status(&rule.id, "unknown").is_none());
        assert_eq!(learning.undo(&rule.id).unwrap().status, "retired");
    }

    #[test]
    fn active_rules_are_scoped_relevant_budgeted_and_counted() {
        let mut learning = LearningState::default();
        learning
            .add_rule(input(
                "behaviorRule",
                "team",
                "Keep answers short",
                "ownerStated",
                "active",
            ))
            .unwrap();
        learning
            .add_rule(input(
                "preference",
                "marble:ada",
                "Ada prefers citations",
                "ownerStated",
                "active",
            ))
            .unwrap();
        learning
            .add_rule(input(
                "preference",
                "marble:ben",
                "Ben prefers tables",
                "ownerStated",
                "active",
            ))
            .unwrap();
        learning
            .add_rule(input(
                "toolTip",
                "tool:bash",
                "Use rg before grep when searching code",
                "inferredFromOutcome",
                "active",
            ))
            .unwrap();
        let ada = learning
            .instruction_block("ada", "search code with rg")
            .unwrap();
        assert!(ada.contains("Keep answers short"));
        assert!(ada.contains("Ada prefers citations"));
        assert!(!ada.contains("Ben prefers tables"));
        assert!(ada.contains("never grant"));
        assert!(learning.note_applied("ada", "search code with rg", 42));
        assert!(
            learning
                .rules
                .iter()
                .filter(|rule| rule.last_applied_at == 42)
                .count()
                >= 2
        );
    }

    #[test]
    fn tool_tips_enter_the_unified_store_once() {
        let mut learning = LearningState::default();
        assert!(learning.ingest_tool_tip("ada", "bash", "attach output in chat", 7));
        assert!(!learning.ingest_tool_tip("ada", "bash", "attach output in chat", 8));
        let rule = &learning.rules[0];
        assert_eq!(rule.kind, "toolTip");
        assert_eq!(rule.scope, "marble:ada");
        assert_eq!(rule.source, "inferredFromOutcome");
        assert_eq!(rule.status, "proposed");
        assert_eq!(rule.provenance[0].at, 7);
        assert!(!rule.provenance[0].quote.is_empty());
        assert!(learning.tool_tips_for_marble("ada").is_empty());
        let id = rule.id.clone();
        assert!(learning.set_status(&id, "active").is_some());
        assert_eq!(learning.tool_tips_for_marble("ada").len(), 1);
        assert!(learning.set_status(&id, "retired").is_some());
        assert!(learning.tool_tips_for_marble("ada").is_empty());
    }

    #[test]
    fn corroboration_never_demotes_an_active_rule() {
        let mut learning = LearningState::default();
        learning
            .add_rule(input(
                "behaviorRule",
                "team",
                "Keep answers short",
                "ownerStated",
                "active",
            ))
            .unwrap();
        learning
            .add_rule(input(
                "behaviorRule",
                "team",
                "keep answers short",
                "inferredFromCorrection",
                "proposed",
            ))
            .unwrap();
        assert_eq!(learning.rules.len(), 1);
        assert_eq!(learning.rules[0].status, "active");
    }
}
