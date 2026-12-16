//! Durable council objects and validation.
//!
//! A council is one bounded multi-Marble judgment artifact. Members contribute
//! through structured tools, while the host owns phase order, budgets, the
//! inline card, cancellation, and owner overrule.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_MAX_TURNS: u32 = 12;
pub const DEFAULT_MAX_TOKENS: u64 = 200_000;
pub const DEFAULT_DEADLINE_MS: u64 = 15 * 60 * 1000;
pub const MAX_COUNCIL_MEMBERS: usize = 8;
pub const MAX_EVIDENCE_REFS: usize = 16;
const QUESTION_LIMIT: usize = 2_000;
const ARTIFACT_LIMIT: usize = 8_000;
const RATIONALE_LIMIT: usize = 2_000;
const REF_LIMIT: usize = 240;
const PHASES: &[&str] = &[
    "propose",
    "critique",
    "revise",
    "vote",
    "synthesize",
    "done",
    "cancelled",
];
const SEVERITIES: &[&str] = &["low", "medium", "high"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilBudget {
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u64,
    #[serde(default = "default_deadline_ms")]
    pub deadline_ms: u64,
}

const fn default_max_turns() -> u32 {
    DEFAULT_MAX_TURNS
}
const fn default_max_tokens() -> u64 {
    DEFAULT_MAX_TOKENS
}
const fn default_deadline_ms() -> u64 {
    DEFAULT_DEADLINE_MS
}

impl Default for CouncilBudget {
    fn default() -> Self {
        Self {
            max_turns: DEFAULT_MAX_TURNS,
            max_tokens: DEFAULT_MAX_TOKENS,
            deadline_ms: DEFAULT_DEADLINE_MS,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilSpent {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cost_micros: u64,
    /// Member engine turns already used. This is additive to the public token
    /// shape so the chair and clients can see the turn budget that bounds work.
    #[serde(default)]
    pub turns: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilProposal {
    pub marble: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub revised: bool,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilCritique {
    pub marble: String,
    pub target_proposal: usize,
    pub text: String,
    pub severity: String,
    #[serde(default)]
    pub created_at: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilVote {
    pub marble: String,
    pub option: usize,
    pub confidence: f64,
    pub rationale: String,
    #[serde(default)]
    pub created_at: u64,
}

impl Eq for CouncilVote {}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilDissent {
    pub marble: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CouncilDecision {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dissent: Vec<CouncilDissent>,
    #[serde(default)]
    pub overruled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Council {
    pub id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_id: String,
    pub question: String,
    pub chair: String,
    pub members: Vec<String>,
    pub phase: String,
    pub budget: CouncilBudget,
    pub spent: CouncilSpent,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposals: Vec<CouncilProposal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub critiques: Vec<CouncilCritique>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub votes: Vec<CouncilVote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<CouncilDecision>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub finished_at: u64,
}

impl Council {
    pub fn new(
        thread_id: &str,
        task_id: &str,
        question: &str,
        chair: &str,
        members: Vec<String>,
        budget: CouncilBudget,
        now: u64,
    ) -> Self {
        Self {
            id: format!("council-{}", crate::next_request_id()),
            thread_id: thread_id.into(),
            task_id: task_id.into(),
            question: clean_text(question, QUESTION_LIMIT),
            chair: chair.into(),
            members,
            phase: "propose".into(),
            budget,
            spent: CouncilSpent::default(),
            proposals: Vec::new(),
            critiques: Vec::new(),
            votes: Vec::new(),
            decision: None,
            created_at: now,
            updated_at: now,
            finished_at: 0,
        }
    }

    pub fn active(&self) -> bool {
        !matches!(self.phase.as_str(), "done" | "cancelled")
    }

    pub fn document(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}))
    }

    pub fn touch(&mut self, now: u64) {
        self.updated_at = now;
    }

    pub fn finish(&mut self, phase: &str, now: u64) {
        self.phase = phase.into();
        self.finished_at = now;
        self.touch(now);
    }

    pub fn add_usage(&mut self, usage: Option<&Value>) {
        let Some(usage) = usage else {
            return;
        };
        let parts = crate::usage::runtime_usage_parts(usage);
        self.spent.input_tokens = self.spent.input_tokens.saturating_add(parts.input);
        self.spent.output_tokens = self.spent.output_tokens.saturating_add(parts.output);
        self.spent.cached_input_tokens = self
            .spent
            .cached_input_tokens
            .saturating_add(parts.cache_read);
        self.spent.reasoning_tokens = self.spent.reasoning_tokens.saturating_add(parts.reasoning);
        self.spent.total_tokens = self
            .spent
            .total_tokens
            .saturating_add(parts.input.saturating_add(parts.output));
        if parts.cost_complete {
            self.spent.cost_micros = self.spent.cost_micros.saturating_add(parts.cost_micros);
        }
    }

    pub fn note_turn(&mut self, usage: Option<&Value>) {
        self.spent.turns = self.spent.turns.saturating_add(1);
        self.add_usage(usage);
    }

    pub fn token_budget_exceeded(&self) -> bool {
        self.spent.total_tokens > self.budget.max_tokens
    }

    pub fn turn_budget_exceeded(&self) -> bool {
        self.spent.turns >= self.budget.max_turns
    }

    /// Votes counted per proposal index, in proposal order.
    pub fn vote_tally(&self) -> Vec<usize> {
        let mut tally = vec![0; self.proposals.len()];
        for vote in &self.votes {
            if let Some(count) = tally.get_mut(vote.option) {
                *count += 1;
            }
        }
        tally
    }
}

pub fn valid_phase(phase: &str) -> bool {
    PHASES.contains(&phase)
}

pub fn clean_text(text: &str, limit: usize) -> String {
    glass_redaction::redact_text(text.trim())
        .chars()
        .take(limit)
        .collect()
}

fn clean_refs(value: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(refs) = value.as_array() else {
        return Err("evidenceRefs must be an array of strings".into());
    };
    refs.iter()
        .take(MAX_EVIDENCE_REFS)
        .map(|value| {
            value
                .as_str()
                .map(|text| clean_text(text, REF_LIMIT))
                .filter(|text| !text.is_empty())
                .ok_or_else(|| "evidenceRefs must be an array of strings".into())
        })
        .collect()
}

pub fn budget_from_value(value: Option<&Value>) -> Result<CouncilBudget, String> {
    let mut budget = CouncilBudget::default();
    let Some(value) = value else {
        return Ok(budget);
    };
    let Some(object) = value.as_object() else {
        return Err("budget must be an object".into());
    };
    if let Some(value) = object.get("maxTurns") {
        let Some(max_turns) = value.as_u64() else {
            return Err("budget.maxTurns must be a positive integer".into());
        };
        if !(1..=32).contains(&max_turns) {
            return Err("budget.maxTurns must be between 1 and 32".into());
        }
        budget.max_turns = max_turns as u32;
    }
    if let Some(value) = object.get("maxTokens") {
        let Some(max_tokens) = value.as_u64() else {
            return Err("budget.maxTokens must be a positive integer".into());
        };
        if !(1_000..=2_000_000).contains(&max_tokens) {
            return Err("budget.maxTokens must be between 1000 and 2000000".into());
        }
        budget.max_tokens = max_tokens;
    }
    if let Some(value) = object.get("deadlineMs") {
        let Some(deadline) = value.as_u64() else {
            return Err("budget.deadlineMs must be a positive integer".into());
        };
        if !(10_000..=3_600_000).contains(&deadline) {
            return Err("budget.deadlineMs must be between 10000 and 3600000".into());
        }
        budget.deadline_ms = deadline;
    }
    Ok(budget)
}

pub fn record_proposal(
    council: &mut Council,
    marble: &str,
    text: &str,
    evidence_refs: Option<&Value>,
    now: u64,
) -> Result<(), String> {
    if !council.members.iter().any(|member| member == marble) {
        return Err("only a council member may propose".into());
    }
    if !matches!(council.phase.as_str(), "propose" | "revise") {
        return Err(format!("council is in {} phase", council.phase));
    }
    let text = clean_text(text, ARTIFACT_LIMIT);
    if text.is_empty() {
        return Err("proposal text is required".into());
    }
    let refs = clean_refs(evidence_refs)?;
    if council.phase == "propose" {
        if council
            .proposals
            .iter()
            .any(|proposal| proposal.marble == marble)
        {
            return Err("this member has already proposed".into());
        }
        council.proposals.push(CouncilProposal {
            marble: marble.into(),
            text,
            evidence_refs: refs,
            revised: false,
            created_at: now,
            updated_at: now,
        });
    } else {
        let proposal = council
            .proposals
            .iter_mut()
            .find(|proposal| proposal.marble == marble)
            .ok_or_else(|| "only an original proposer may revise".to_string())?;
        if proposal.revised {
            return Err("this proposal has already been revised once".into());
        }
        proposal.text = text;
        proposal.evidence_refs = refs;
        proposal.revised = true;
        proposal.updated_at = now;
    }
    council.touch(now);
    Ok(())
}

pub fn record_critique(
    council: &mut Council,
    marble: &str,
    target_proposal: usize,
    text: &str,
    severity: &str,
    now: u64,
) -> Result<(), String> {
    if council.phase != "critique" {
        return Err(format!("council is in {} phase", council.phase));
    }
    if !council.members.iter().any(|member| member == marble) {
        return Err("only a council member may critique".into());
    }
    if target_proposal >= council.proposals.len() {
        return Err("unknown proposal".into());
    }
    if council
        .critiques
        .iter()
        .any(|critique| critique.target_proposal == target_proposal)
    {
        return Err("this proposal has already been critiqued".into());
    }
    if !SEVERITIES.contains(&severity) {
        return Err("severity must be low, medium, or high".into());
    }
    let text = clean_text(text, ARTIFACT_LIMIT);
    if text.is_empty() {
        return Err("critique text is required".into());
    }
    council.critiques.push(CouncilCritique {
        marble: marble.into(),
        target_proposal,
        text,
        severity: severity.into(),
        created_at: now,
    });
    council.touch(now);
    Ok(())
}

pub fn record_vote(
    council: &mut Council,
    marble: &str,
    option: usize,
    confidence: f64,
    rationale: &str,
    now: u64,
) -> Result<(), String> {
    if council.phase != "vote" {
        return Err(format!("council is in {} phase", council.phase));
    }
    if !council.members.iter().any(|member| member == marble) {
        return Err("only a council member may vote".into());
    }
    if option >= council.proposals.len() {
        return Err("unknown proposal".into());
    }
    if !(0.0..=1.0).contains(&confidence) {
        return Err("confidence must be between 0 and 1".into());
    }
    if council.votes.iter().any(|vote| vote.marble == marble) {
        return Err("this member has already voted".into());
    }
    council.votes.push(CouncilVote {
        marble: marble.into(),
        option,
        confidence,
        rationale: clean_text(rationale, RATIONALE_LIMIT),
        created_at: now,
    });
    council.touch(now);
    Ok(())
}

pub fn parse_dissent(value: Option<&Value>) -> Result<Vec<CouncilDissent>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err("dissent must be an array".into());
    };
    let mut dissent = Vec::new();
    for item in items.iter().take(MAX_COUNCIL_MEMBERS) {
        let marble = item["marble"].as_str().unwrap_or_default().trim();
        let text = item["text"]
            .as_str()
            .or_else(|| item.as_str())
            .unwrap_or_default();
        let text = clean_text(text, RATIONALE_LIMIT);
        if marble.is_empty() || text.is_empty() {
            return Err("each dissent needs marble and text".into());
        }
        dissent.push(CouncilDissent {
            marble: marble.into(),
            text,
        });
    }
    Ok(dissent)
}

pub fn record_decision(
    council: &mut Council,
    marble: &str,
    decision: &str,
    dissent: Vec<CouncilDissent>,
    now: u64,
) -> Result<(), String> {
    if council.phase != "synthesize" {
        return Err(format!("council is in {} phase", council.phase));
    }
    if marble != council.chair {
        return Err("only the council chair may decide".into());
    }
    let decision = clean_text(decision, ARTIFACT_LIMIT);
    if decision.is_empty() {
        return Err("decision text is required".into());
    }
    if dissent.iter().any(|entry| {
        entry.marble != council.chair
            && !council.members.iter().any(|member| member == &entry.marble)
    }) {
        return Err("dissent must name a council member".into());
    }
    council.decision = Some(CouncilDecision {
        text: decision,
        dissent,
        overruled: false,
    });
    council.finish("done", now);
    Ok(())
}

pub fn overrule(council: &mut Council, decision: &str, now: u64) -> Result<(), String> {
    if council.phase == "cancelled" {
        return Err("a cancelled council cannot be overruled".into());
    }
    let decision = clean_text(decision, ARTIFACT_LIMIT);
    if decision.is_empty() {
        return Err("decision text is required".into());
    }
    let dissent = council
        .decision
        .as_ref()
        .map(|decision| decision.dissent.clone())
        .unwrap_or_default();
    council.decision = Some(CouncilDecision {
        text: decision,
        dissent,
        overruled: true,
    });
    council.finish("done", now);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn council() -> Council {
        Council::new(
            "thread-1",
            "task-1",
            "choose an approach",
            "lead",
            vec!["lead".into(), "researcher".into(), "reviewer".into()],
            CouncilBudget::default(),
            10,
        )
    }

    #[test]
    fn proposals_revise_once_and_votes_are_single_member_choices() {
        let mut council = council();
        record_proposal(&mut council, "lead", "first", None, 11).unwrap();
        assert!(record_proposal(&mut council, "lead", "again", None, 12).is_err());
        council.phase = "critique".into();
        record_critique(&mut council, "reviewer", 0, "tighten scope", "medium", 13).unwrap();
        assert!(record_critique(&mut council, "reviewer", 0, "duplicate", "low", 13).is_err());
        council.phase = "revise".into();
        record_proposal(&mut council, "lead", "revised", None, 14).unwrap();
        assert!(council.proposals[0].revised);
        assert!(record_proposal(&mut council, "lead", "twice", None, 15).is_err());
        council.phase = "vote".into();
        record_vote(&mut council, "lead", 0, 0.8, "best fit", 16).unwrap();
        assert!(record_vote(&mut council, "lead", 0, 0.8, "again", 17).is_err());
        assert_eq!(council.vote_tally(), [1]);
    }

    #[test]
    fn chair_decision_finishes_and_owner_overrule_is_marked() {
        let mut council = council();
        council.phase = "synthesize".into();
        record_decision(&mut council, "lead", "ship the safe path", Vec::new(), 20).unwrap();
        assert_eq!(council.phase, "done");
        assert!(!council.decision.as_ref().unwrap().overruled);
        overrule(&mut council, "owner decision", 21).unwrap();
        assert!(council.decision.as_ref().unwrap().overruled);
        assert_eq!(council.finished_at, 21);
    }

    #[test]
    fn budgets_are_bounded_and_usage_accumulates() {
        let budget = budget_from_value(Some(&serde_json::json!({
            "maxTurns": 12,
            "maxTokens": 2000,
            "deadlineMs": 10000
        })))
        .unwrap();
        assert_eq!(budget.max_turns, 12);
        assert!(budget_from_value(Some(&serde_json::json!({"maxTurns":0}))).is_err());
        let mut council = council();
        council.note_turn(Some(&serde_json::json!({
            "input":10,
            "output":5,
            "cacheRead":3,
            "cacheWrite":2,
            "reasoning":4,
            "costMicros":17,
            "costComplete":true
        })));
        assert_eq!(council.spent.turns, 1);
        assert_eq!(council.spent.input_tokens, 15);
        assert_eq!(council.spent.output_tokens, 5);
        assert_eq!(council.spent.total_tokens, 20);
        assert_eq!(council.spent.cached_input_tokens, 3);
        assert_eq!(council.spent.reasoning_tokens, 4);
        assert_eq!(council.spent.cost_micros, 17);
        council.note_turn(Some(
            &serde_json::json!({"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"costMicros":100,"costComplete":false}),
        ));
        assert_eq!(council.spent.cost_micros, 17);
    }
}
