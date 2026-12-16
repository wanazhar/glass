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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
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
            .collect::<Vec<_>>();
        provenance.truncate(RULE_PROVENANCE_LIMIT);
        let key = normalized_key(&text);
        if let Some(existing) = self.rules.iter_mut().find(|rule| {
            rule.kind == input.kind
                && rule.scope == input.scope
                && normalized_key(&rule.text) == key
        }) {
            let owner_restatement = input.source == "ownerStated" && input.status == "active";
            if owner_restatement || (existing.status == "proposed" && input.status == "active") {
                existing.status = "active".into();
            }
            existing.confidence = existing.confidence.max(confidence);
            if existing.status == "active" || input.status == "active" {
                existing.last_confirmed_at = now;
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
            return Ok(existing.clone());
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
        let last_confirmed_at = if input.status == "active" { now } else { 0 };
        let rule = LearnedRule {
            id: next_id("rule"),
            kind: input.kind,
            scope: input.scope,
            text,
            provenance,
            source: input.source,
            confidence,
            status: input.status,
            uses: 0,
            last_applied_at: 0,
            last_confirmed_at,
            contradicted_by: Vec::new(),
        };
        self.rules.push(rule.clone());
        Ok(rule)
    }

    pub fn set_status(&mut self, id: &str, status: &str) -> Option<LearnedRule> {
        if !valid_status(status) {
            return None;
        }
        let rule = self.rules.iter_mut().find(|rule| rule.id == id)?;
        rule.status = status.to_string();
        if status == "active" {
            rule.last_confirmed_at = now_millis();
        }
        Some(rule.clone())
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
            status: "active".into(),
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
            .filter(|rule| rule.status == "active" && Self::scope_applies(&rule.scope, marble))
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
            .filter(|rule| rule.kind == "toolTip" && rule.status == "active")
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
            provenance: Vec::new(),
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
        assert_eq!(rule.provenance[0].at, 7);
        assert!(!rule.provenance[0].quote.is_empty());
        assert_eq!(learning.tool_tips_for_marble("ada").len(), 1);
        let id = rule.id.clone();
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
