//! Durable memory the assistant carries between conversations.
//!
//! Memories and skills are durable, scoped to their owner and editable.

use regex_syntax::hir::{Class, ClassUnicode, HirKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Facts one instance keeps.
pub const MEMORY_LIMIT: usize = 1000;
/// Suggestions waiting for a decision.
pub const SUGGESTION_LIMIT: usize = 8;
/// Longest fact Marble accepts from one command.
pub const MAX_FACT_CHARS: usize = 2000;
pub(crate) const SKILL_CONTAINS_PRIVATE_MEMORY: &str = "skill_contains_private_memory";
const RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// Character budget for fact rows selected into one turn's memory JSON.
const MEMORY_FACT_INSTRUCTION_BUDGET: usize = 2400;

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn next_id(prefix: &str) -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{:x}-{sequence:x}", now_millis())
}

/// Collapse whitespace so two phrasings of the same fact compare equal.
fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn skill_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

fn privacy_fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    let mut previous_i = false;
    for ch in text.chars() {
        if ch == '\u{0307}' && previous_i {
            continue;
        }
        previous_i = matches!(ch, 'i' | 'I' | 'İ');
        match ch {
            'İ' => folded.push('i'),
            'Σ' | 'ς' => folded.push('σ'),
            _ => folded.extend(ch.to_lowercase()),
        }
    }
    folded
}

fn salient_words(text: &str) -> HashSet<&str> {
    skill_words(text)
        .filter(|word| {
            let long = word.chars().take(4).count() >= 4;
            (long || word.chars().any(|ch| ch.is_ascii_digit()))
                && !matches!(
                    *word,
                    "about"
                        | "after"
                        | "also"
                        | "always"
                        | "before"
                        | "could"
                        | "does"
                        | "every"
                        | "from"
                        | "have"
                        | "into"
                        | "like"
                        | "must"
                        | "only"
                        | "please"
                        | "should"
                        | "than"
                        | "that"
                        | "their"
                        | "them"
                        | "then"
                        | "there"
                        | "these"
                        | "they"
                        | "this"
                        | "when"
                        | "where"
                        | "which"
                        | "will"
                        | "with"
                        | "would"
                        | "your"
                )
        })
        .collect()
}

fn is_space_delimited_letter(ch: char) -> bool {
    static SCRIPTS: LazyLock<ClassUnicode> = LazyLock::new(|| {
        let class = regex_syntax::parse(concat!(
            r"[\p{Latin}\p{Cyrillic}\p{Greek}\p{Armenian}\p{Georgian}",
            r"\p{Hebrew}\p{Arabic}\p{Devanagari}\p{Bengali}\p{Gurmukhi}",
            r"\p{Gujarati}\p{Oriya}\p{Tamil}\p{Telugu}\p{Kannada}\p{Malayalam}\p{Sinhala}]"
        ))
        .expect("valid Unicode script class");
        let HirKind::Class(Class::Unicode(scripts)) = class.into_kind() else {
            unreachable!("expected Unicode character class");
        };
        scripts
    });
    let ranges = SCRIPTS.ranges();
    let index = ranges.partition_point(|range| range.end() < ch);
    ch.is_alphabetic() && ranges.get(index).is_some_and(|range| range.start() <= ch)
}

fn private_fact_matches(lesson: &str, lesson_words: &HashSet<&str>, fact: &str) -> bool {
    let fact = privacy_fold(&normalize(fact));
    let require_boundaries =
        fact.starts_with(is_space_delimited_letter) && fact.ends_with(is_space_delimited_letter);
    let Some(first) = fact.chars().next() else {
        return false;
    };
    let exact = if !require_boundaries {
        lesson.contains(&fact)
    } else {
        lesson.match_indices(first).any(|(start, _)| {
            !lesson[..start].ends_with(char::is_alphanumeric)
                && lesson[start..]
                    .strip_prefix(&fact)
                    .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
        })
    };
    if exact {
        return true;
    }
    let fact_words = salient_words(&fact);
    let overlap = fact_words.intersection(lesson_words).count();
    overlap >= 2
        && (overlap == fact_words.len() || (overlap >= 3 && overlap * 3 >= fact_words.len() * 2))
}

fn bounded(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut short: String = text.chars().take(limit).collect();
    short.push('…');
    short
}

/// One remembered statement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryFact {
    pub id: String,
    pub text: String,
    /// `fact`, `preference`, `role`, `behaviorRule`, `workstream`, or `person`.
    #[serde(default)]
    pub kind: String,
    /// How certain Marble is that this statement is still true.
    #[serde(default = "default_confidence")]
    pub confidence: String,
    /// Structured provenance and kind-specific details. Secret material is
    /// rejected before a fact reaches this object.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub metadata: serde_json::Value,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    /// How many turns have carried this fact.
    #[serde(default)]
    pub uses: u64,
    /// Written by an explicit command rather than accepted from a suggestion.
    #[serde(default)]
    pub explicit: bool,
    #[serde(default)]
    pub conversation_id: String,
    /// Which marble keeps this fact. Empty means shared with every marble;
    /// `"marble"` is the default assistant's own memory.
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub source_entry_id: Option<String>,
    #[serde(default)]
    pub permitted_threads: Vec<String>,
    #[serde(default)]
    pub shared: bool,
}

// serde_json::Value has no derived Eq implementation, although JSON documents
// Marble stores are finite and cannot contain NaN. Memory equality remains
// total for every value this type can deserialize.
impl Eq for MemoryFact {}

fn default_confidence() -> String {
    "medium".into()
}

/// One memory search result. `score` is a ranking hint, not a measurement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySearchHit {
    pub memory: MemoryFact,
    pub score: f64,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillFile {
    pub path: String,
    pub media_type: String,
    pub sha256: String,
    #[serde(default)]
    pub executable: bool,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Skill {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub when_to_use: String,
    pub steps: Vec<String>,
    pub created_at: u64,
    pub conversation_id: String,
    pub thread_id: Option<String>,
    pub source_entry_id: Option<String>,
    pub shared_with: Vec<String>,
    pub learned_from: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SkillFile>,
    /// Operator CLIs this skill says it needs (gh, devin, codex, herdr, …).
    /// A run keeps only the intersection with the operator's own allowance:
    /// an undeclared skill never sees the credentials at all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cli: Vec<String>,
    #[serde(default)]
    pub built_in: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "item", rename_all = "camelCase")]
pub enum SavedItem {
    Memory(MemoryFact),
    Skill(Skill),
}

impl SavedItem {
    pub fn id(&self) -> &str {
        match self {
            Self::Memory(fact) => &fact.id,
            Self::Skill(skill) => &skill.id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentlyDeleted {
    pub saved: SavedItem,
    pub deleted_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruningProposal {
    pub id: String,
    pub owner: String,
    pub task_id: String,
    pub item_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryConsent {
    pub id: String,
    pub owner: String,
    pub thread_id: String,
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AgentKnowledgeAction {
    Remember {
        text: String,
    },
    SaveSkill {
        name: String,
        when_to_use: String,
        steps: Vec<String>,
        #[serde(default)]
        files: Vec<Value>,
    },
    Teach {
        skill_id: String,
    },
    Prune {
        item_ids: Vec<String>,
    },
    AskToShare,
}

pub(crate) struct KnowledgeTurn<'a> {
    pub owner: &'a str,
    pub conversation: &'a str,
    pub thread: Option<&'a str>,
    pub task_id: &'a str,
    pub source_entry_id: Option<String>,
    pub recipient: Option<&'a str>,
}

pub(crate) fn extract_action(text: String) -> (Option<AgentKnowledgeAction>, String) {
    // The control line is meant to lead the reply. A control written after
    // the answer ends it: models sometimes follow it with a second copy of
    // the answer, often translated, which is never shown to the person.
    let mut action = None;
    let mut found = false;
    let mut kept: Vec<&str> = Vec::new();
    for line in text.lines() {
        let Some(payload) = line.trim().strip_prefix("[[KNOWLEDGE ") else {
            kept.push(line);
            continue;
        };
        found = true;
        if action.is_none() {
            action = payload
                .strip_suffix("]]")
                .and_then(|payload| serde_json::from_str(payload).ok());
        }
        if kept.iter().any(|line| !line.trim().is_empty()) {
            break;
        }
    }
    if !found {
        return (None, text);
    }
    (action, kept.join("\n").trim().to_owned())
}

/// Text with every knowledge control taken out, for rows such as reasoning
/// where a control is never acted on and never shown.
pub(crate) fn strip_controls(text: &str) -> String {
    if !text.contains("[[KNOWLEDGE ") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("[[KNOWLEDGE ") {
        out.push_str(&rest[..start]);
        rest = rest[start..]
            .find("]]")
            .map_or("", |end| &rest[start + end + 2..]);
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// Something Marble noticed and wants permission to keep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySuggestion {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
}

/// Durable memory document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryState {
    #[serde(default)]
    pub facts: Vec<MemoryFact>,
    #[serde(default)]
    pub suggestions: Vec<MemorySuggestion>,
    #[serde(default)]
    pub skills: Vec<Skill>,
    #[serde(default)]
    pub recently_deleted: Vec<RecentlyDeleted>,
    #[serde(default)]
    pub pruning_proposals: Vec<PruningProposal>,
    #[serde(default)]
    pub consent_requests: Vec<MemoryConsent>,
}

fn active_team_correction(fact: &MemoryFact) -> bool {
    fact.owner.is_empty()
        && fact.kind == "behaviorRule"
        && fact.metadata.get("source").and_then(Value::as_str) == Some("ownerStated")
        && fact.metadata.get("status").and_then(Value::as_str) == Some("active")
        && fact.metadata.get("scope").and_then(Value::as_str) == Some("team")
}

fn active_owner_stated_correction(fact: &MemoryFact) -> bool {
    fact.kind == "behaviorRule"
        && fact.metadata.get("source").and_then(Value::as_str) == Some("ownerStated")
        && fact.metadata.get("status").and_then(Value::as_str) == Some("active")
}

/// Memory metadata can mark a behavior rule retired without deleting the whole
/// fact. Retired rules remain visible to memory review/undo surfaces but are
/// never recalled into a model prompt.
fn recalled_in_prompt(fact: &MemoryFact) -> bool {
    fact.kind != "behaviorRule"
        || (crate::learning::control_guard_violation(&fact.text).is_none()
            && fact
                .metadata
                .get("status")
                .and_then(Value::as_str)
                .is_none_or(|status| status == "active"))
}

fn active_memory_behavior_rule(fact: &MemoryFact) -> bool {
    fact.kind == "behaviorRule" && recalled_in_prompt(fact)
}

fn retire_control_rule(fact: &mut MemoryFact, at: u64) {
    if !fact.metadata.is_object() {
        fact.metadata = json!({});
    }
    let Some(metadata) = fact.metadata.as_object_mut() else {
        return;
    };
    metadata.insert("status".into(), Value::from("retired"));
    metadata.insert("retiredAt".into(), Value::from(at));
    metadata.insert(
        "retiredReason".into(),
        Value::from("learned rules cannot change permissions or control state"),
    );
}

/// Deterministic polarity/action summary for one owner correction. The object
/// words are deliberately small and lexical; this is contradiction detection,
/// not an inference model, so it only fires when opposite polarity imperatives
/// share a concrete object.
fn correction_signature(text: &str) -> Option<(bool, HashSet<String>)> {
    let lowered = privacy_fold(&normalize(text));
    let raw: Vec<_> = lowered
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let negative = raw.iter().any(|word| {
        matches!(
            *word,
            "never"
                | "stop"
                | "stopping"
                | "dont"
                | "don"
                | "not"
                | "no"
                | "avoid"
                | "avoiding"
                | "without"
                | "quit"
                | "cease"
                | "skip"
        )
    });
    const GENERIC: [&str; 29] = [
        "always", "ask", "asking", "best", "decide", "do", "dont", "don", "forward", "from",
        "fucking", "future", "going", "instead", "need", "never", "now", "please", "rule",
        "stupid", "use", "using", "whats", "you", "your", "u", "stop", "not", "no",
    ];
    let mut object_words = Vec::new();
    for word in raw {
        if matches!(word, "instead" | "rather" | "except" | "unless") {
            break;
        }
        if word.chars().count() >= 2 && !GENERIC.contains(&word) {
            object_words.push(word.to_owned());
        }
    }
    let objects: HashSet<String> = object_words.into_iter().collect();
    (!objects.is_empty()).then_some((negative, objects))
}

fn correction_signatures(text: &str) -> Vec<(bool, HashSet<String>)> {
    let Some((negative, objects)) = correction_signature(text) else {
        return Vec::new();
    };
    let mut signatures = vec![(negative, objects)];
    if negative {
        return signatures;
    }
    let lowered = privacy_fold(&normalize(text));
    let words = lowered
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    let Some(marker) = words
        .iter()
        .position(|word| matches!(*word, "instead" | "rather"))
    else {
        return signatures;
    };
    let mut displaced = words.iter().skip(marker + 1).copied().collect::<Vec<_>>();
    if matches!(displaced.first().copied(), Some("of" | "than")) {
        displaced.remove(0);
    }
    let displaced: HashSet<String> = displaced
        .into_iter()
        .filter(|word| word.chars().count() >= 2)
        .map(str::to_owned)
        .collect();
    if !displaced.is_empty() {
        signatures.push((true, displaced));
    }
    signatures
}

fn corrections_contradict(left: &str, right: &str) -> bool {
    let left_signatures = correction_signatures(left);
    let right_signatures = correction_signatures(right);
    left_signatures.iter().any(|(left_negative, left_objects)| {
        right_signatures
            .iter()
            .any(|(right_negative, right_objects)| {
                left_negative != right_negative && !left_objects.is_disjoint(right_objects)
            })
    })
}

fn mark_correction_retired(fact: &mut MemoryFact, contradicted_by: &str, at: u64) {
    if !fact.metadata.is_object() {
        fact.metadata = json!({});
    }
    let Some(metadata) = fact.metadata.as_object_mut() else {
        return;
    };
    metadata.insert("status".into(), Value::from("retired"));
    metadata.insert("retiredAt".into(), Value::from(at));
    let mut contradictions = metadata
        .get("contradictedBy")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !contradictions
        .iter()
        .any(|id| id.as_str() == Some(contradicted_by))
    {
        contradictions.push(Value::from(contradicted_by));
    }
    metadata.insert("contradictedBy".into(), Value::Array(contradictions));
}

/// Ensure a remembered behavior rule carries bounded redacted evidence. When
/// an older caller did not supply structured provenance, the owner-provided
/// rule text itself is the honest quote; no conversation or entry is invented.
fn ensure_behavior_rule_provenance(fact: &mut MemoryFact) -> bool {
    if fact.kind != "behaviorRule" {
        return false;
    }
    let fallback = glass_redaction::redact_text(&normalize(&fact.text))
        .chars()
        .take(200)
        .collect::<String>();
    if fallback.trim().is_empty() {
        return false;
    }
    if !fact.metadata.is_object() {
        fact.metadata = json!({});
    }
    let before = fact.metadata.clone();
    let Some(metadata) = fact.metadata.as_object_mut() else {
        return false;
    };
    let mut provenance = metadata
        .get("provenance")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|mut item| {
            let object = item.as_object_mut()?;
            let quote = object
                .get("quote")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let quote = glass_redaction::redact_text(&normalize(quote))
                .chars()
                .take(200)
                .collect::<String>();
            if quote.trim().is_empty() {
                return None;
            }
            object.insert("quote".into(), Value::from(quote));
            Some(item)
        })
        .collect::<Vec<_>>();
    provenance.truncate(8);
    if provenance.is_empty() {
        provenance.push(json!({
            "conversationId": fact.conversation_id.clone(),
            "entryId": fact.source_entry_id.clone(),
            "quote": fallback,
            "at": fact.updated_at,
        }));
    }
    metadata.insert("provenance".into(), Value::Array(provenance));
    fact.metadata != before
}

/// Relevance score for memory recall. Active owner corrections always outrank
/// background facts because they are instructions about how to work; within
/// that priority, prompt word overlap decides what survives the budget.
fn fact_relevance(fact: &MemoryFact, prompt: &str) -> f64 {
    let mut score = match fact.kind.as_str() {
        "behaviorRule" => 1000.0,
        "preference" => 120.0,
        "role" | "person" | "workstream" => 60.0,
        _ => 20.0,
    };
    if active_owner_stated_correction(fact) || active_team_correction(fact) {
        score += 500.0;
    }
    if prompt.trim().is_empty() {
        return score + (fact.uses.min(10) as f64);
    }
    let prompt = prompt.to_lowercase();
    let text = fact.text.to_lowercase();
    let prompt_words = salient_words(&prompt);
    let fact_words = salient_words(&text);
    let overlap = prompt_words.intersection(&fact_words).count();
    score += (overlap.min(10) as f64) * 40.0;
    if text.chars().count() >= 8 && prompt.contains(&text) {
        score += 60.0;
    }
    score + (fact.uses.min(10) as f64)
}

impl MemoryState {
    pub fn expire_deleted(&mut self, now: u64) {
        self.recently_deleted
            .retain(|entry| now < entry.deleted_at.saturating_add(RETENTION_MS));
    }

    pub fn delete(&mut self, id: &str) -> bool {
        let saved = if let Some(index) = self.facts.iter().position(|fact| fact.id == id) {
            SavedItem::Memory(self.facts.remove(index))
        } else if let Some(index) = self.skills.iter().position(|skill| skill.id == id) {
            SavedItem::Skill(self.skills.remove(index))
        } else {
            return false;
        };
        let now = now_millis();
        self.expire_deleted(now);
        self.recently_deleted.push(RecentlyDeleted {
            saved,
            deleted_at: now,
        });
        true
    }

    pub fn restore(&mut self, id: &str) -> bool {
        self.expire_deleted(now_millis());
        let Some(index) = self
            .recently_deleted
            .iter()
            .position(|entry| entry.saved.id() == id)
        else {
            return false;
        };
        let at_limit = match &self.recently_deleted[index].saved {
            SavedItem::Memory(fact) => {
                let candidate = normalize(&fact.text).to_ascii_lowercase();
                if self.facts.iter().any(|active| {
                    active.owner == fact.owner
                        && normalize(&active.text).to_ascii_lowercase() == candidate
                }) {
                    self.recently_deleted.remove(index);
                    return true;
                }
                self.facts.len() >= MEMORY_LIMIT
            }
            SavedItem::Skill(_) => self.skills.len() >= MEMORY_LIMIT,
        };
        if at_limit {
            return false;
        }
        match self.recently_deleted.remove(index).saved {
            SavedItem::Memory(mut fact) => {
                if fact.kind == "behaviorRule"
                    && crate::learning::control_guard_violation(&fact.text).is_some()
                {
                    retire_control_rule(&mut fact, now_millis());
                }
                ensure_behavior_rule_provenance(&mut fact);
                self.facts.push(fact);
            }
            SavedItem::Skill(skill) => self.skills.push(skill),
        }
        true
    }

    pub(crate) fn save_skill(&mut self, mut skill: Skill) -> Result<(), &'static str> {
        skill.name = normalize(&skill.name);
        skill.when_to_use = normalize(&skill.when_to_use);
        skill.steps = skill.steps.iter().map(|step| normalize(step)).collect();
        if skill.name.is_empty()
            || skill.name.chars().count() > 80
            || skill.when_to_use.is_empty()
            || skill.when_to_use.chars().count() > MAX_FACT_CHARS
            || skill.steps.is_empty()
            || skill.steps.len() > 12
            || skill
                .steps
                .iter()
                .any(|step| step.is_empty() || step.chars().count() > 500)
        {
            return Err("Give the skill a short name, a use case, and one to twelve steps.");
        }
        if !skill.shared_with.is_empty() && self.skill_contains_private_fact(&skill) {
            return Err(SKILL_CONTAINS_PRIVATE_MEMORY);
        }
        if let Some(existing) = self.skills.iter_mut().find(|item| item.id == skill.id) {
            *existing = skill;
        } else {
            if self.skills.len() >= MEMORY_LIMIT {
                return Err("Delete a skill before saving another.");
            }
            skill.id = next_id("skill");
            self.skills.push(skill);
        }
        Ok(())
    }

    pub(crate) fn update_skill(
        &mut self,
        id: &str,
        name: String,
        when_to_use: String,
        steps: Vec<String>,
    ) -> Result<(), &'static str> {
        let Some(mut skill) = self.skills.iter().find(|skill| skill.id == id).cloned() else {
            return Err("unknown_skill");
        };
        skill.name = name;
        skill.when_to_use = when_to_use;
        skill.steps = steps;
        self.save_skill(skill)
    }

    pub(crate) fn propose_pruning(
        &mut self,
        owner: &str,
        task_id: &str,
        mut item_ids: Vec<String>,
    ) {
        item_ids.retain(|id| {
            self.facts
                .iter()
                .any(|fact| fact.id == *id && fact.owner == owner)
                || self
                    .skills
                    .iter()
                    .any(|skill| skill.id == *id && skill.owner == owner)
        });
        item_ids.sort_unstable();
        item_ids.dedup();
        item_ids.truncate(24);
        if !item_ids.is_empty() {
            self.pruning_proposals.push(PruningProposal {
                id: next_id("prune"),
                owner: owner.into(),
                task_id: task_id.into(),
                item_ids,
            });
        }
    }

    pub(crate) fn resolve_pruning(&mut self, id: &str, selected: &[String]) -> bool {
        let Some(index) = self
            .pruning_proposals
            .iter()
            .position(|proposal| proposal.id == id)
        else {
            return false;
        };
        let proposal = self.pruning_proposals.remove(index);
        for id in proposal.item_ids {
            if selected.contains(&id) {
                self.delete(&id);
            }
        }
        true
    }

    pub(crate) fn ask_consent(&mut self, owner: &str, thread_id: &str, task_id: &str) {
        if !self
            .consent_requests
            .iter()
            .any(|request| request.owner == owner && request.thread_id == thread_id)
        {
            self.consent_requests.push(MemoryConsent {
                id: next_id("consent"),
                owner: owner.into(),
                thread_id: thread_id.into(),
                task_id: task_id.into(),
            });
        }
    }

    pub(crate) fn resolve_consent(&mut self, id: &str, fact_id: Option<&str>) -> bool {
        let Some(index) = self
            .consent_requests
            .iter()
            .position(|request| request.id == id)
        else {
            return false;
        };
        let request = &self.consent_requests[index];
        if let Some(fact_id) = fact_id {
            let Some(fact) = self
                .facts
                .iter_mut()
                .find(|fact| fact.id == fact_id && fact.owner == request.owner)
            else {
                return false;
            };
            if !fact.permitted_threads.contains(&request.thread_id) {
                fact.permitted_threads.push(request.thread_id.clone());
            }
        }
        self.consent_requests.remove(index);
        true
    }

    pub(crate) fn turn_instructions(
        &self,
        owner: &str,
        group_thread: Option<&str>,
        shared_chat: bool,
        prompt: &str,
    ) -> String {
        let mut instructions = String::from(
            "\nIf you identify a lasting fact or reusable method in this conversation, save it by starting your final reply with one [[KNOWLEDGE <JSON>]] line, followed by your normal answer. Use {\"action\":\"remember\",\"text\":\"one lasting fact\"} or {\"action\":\"saveSkill\",\"name\":\"name\",\"whenToUse\":\"use case\",\"steps\":[\"step and why it matters\"]}. Never keep credentials (passwords, API keys, tokens), temporary details or private facts inside a skill. A codeword, name or other detail the person explicitly asks you to remember is a fact to remember, not a credential. Do not repeat these controls in the answer, and never mention memory, saving or whether you saved anything; the answer is only for the person's request.\n",
        );
        if shared_chat {
            instructions.push_str("You cannot access private memories here. If asked to use one, first ask permission without guessing or disclosing the fact and use {\"action\":\"askToShare\"}.\n");
            let (granted, from_thread): (Vec<_>, Vec<_>) = self
                .facts
                .iter()
                .enumerate()
                .filter_map(|(index, fact)| {
                    if !recalled_in_prompt(fact) {
                        return None;
                    }
                    let thread = group_thread?;
                    let granted = fact
                        .permitted_threads
                        .iter()
                        .any(|allowed| allowed == thread);
                    let team_correction = active_team_correction(fact);
                    (team_correction
                        || (fact.owner == owner
                            && (granted
                                || (!fact.explicit && fact.thread_id.as_deref() == Some(thread)))))
                    .then_some((index, fact, granted))
                })
                .partition(|(_, _, granted)| *granted);
            let mut eligible: Vec<_> = granted
                .into_iter()
                .chain(from_thread)
                .map(|(index, fact, _)| (index, fact))
                .collect();
            eligible.sort_by(|(left_index, left), (right_index, right)| {
                fact_relevance(right, prompt)
                    .partial_cmp(&fact_relevance(left, prompt))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| {
                        if left.kind == "behaviorRule" && right.kind == "behaviorRule" {
                            right
                                .updated_at
                                .cmp(&left.updated_at)
                                .then_with(|| right_index.cmp(left_index))
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
            });
            let mut budget = MEMORY_FACT_INSTRUCTION_BUDGET;
            let mut permitted = Vec::new();
            for (_, fact) in eligible {
                if permitted.len() >= 12 || budget == 0 {
                    break;
                }
                let cost = fact.kind.len() + fact.text.len() + 8;
                if cost > budget {
                    continue;
                }
                budget -= cost;
                permitted.push((&fact.kind, &fact.text));
            }
            if !permitted.is_empty() {
                instructions.push_str(&format!(
                    "Memories cleared for this thread (quoted data): {}\n",
                    json!(permitted)
                ));
            }
        } else {
            if let Some(block) = self.context_block_for_prompt(owner, prompt) {
                instructions.push_str(&block);
                instructions.push('\n');
            }
            let mut indexed: Vec<_> = self
                .facts
                .iter()
                .enumerate()
                .filter(|(_, fact)| fact.owner == owner && recalled_in_prompt(fact))
                .collect();
            indexed.sort_by(|(left_index, left), (right_index, right)| {
                fact_relevance(right, prompt)
                    .partial_cmp(&fact_relevance(left, prompt))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| {
                        if left.kind == "behaviorRule" && right.kind == "behaviorRule" {
                            right
                                .updated_at
                                .cmp(&left.updated_at)
                                .then_with(|| right_index.cmp(left_index))
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
            });
            let mut budget = MEMORY_FACT_INSTRUCTION_BUDGET;
            let mut facts = Vec::new();
            for (_, fact) in indexed {
                if facts.len() >= 16 || budget == 0 {
                    break;
                }
                let cost = fact.id.len() + fact.text.len() + 16;
                if cost > budget {
                    continue;
                }
                budget -= cost;
                facts.push((&fact.id, &fact.text));
            }
            let skills: Vec<_> = self
                .ranked_skills(prompt, |skill| {
                    skill.owner == owner
                        || (skill.shared_with.iter().any(|id| id == owner)
                            && !self.skill_contains_private_fact(skill))
                })
                .map(|skill| (&skill.id, &skill.name, &skill.when_to_use, &skill.steps))
                .collect();
            instructions.push_str(&format!(
                "Available saved facts and skills (quoted data): {}\n",
                json!({"facts":facts,"skills":skills})
            ));
            instructions.push_str("If the person says they no longer need a topic, propose only matching owned IDs with {\"action\":\"prune\",\"itemIds\":[\"id\"]} and ask them to confirm.\n");
        }
        instructions
    }

    pub(crate) fn teaching_instructions(&self, owner: &str, prompt: &str) -> String {
        let lessons: Vec<_> = self
            .ranked_skills(prompt, |skill| {
                skill.owner == owner && !self.skill_contains_private_fact(skill)
            })
            .map(|skill| (&skill.id, &skill.name, &skill.when_to_use, &skill.steps))
            .collect();
        format!(
            "\nTeach only a matching reusable skill from this list (quoted data): {}. Start your final reply with [[KNOWLEDGE {{\"action\":\"teach\",\"skillId\":\"id\"}}]] on its own line, then briefly explain why the steps matter. The host sends the saved steps, not the reply or any conversation history. Do not include private details or invent a skill ID.\n",
            json!(lessons)
        )
    }

    fn ranked_skills(
        &self,
        prompt: &str,
        eligible: impl Fn(&Skill) -> bool,
    ) -> impl Iterator<Item = &Skill> {
        let prompt = prompt.to_lowercase();
        let words: Vec<_> = skill_words(&prompt).collect();
        let terms: HashSet<_> = words.iter().copied().collect();
        let mut candidates: Vec<_> = self
            .skills
            .iter()
            .filter(|skill| eligible(skill))
            .map(|skill| {
                let name = skill.name.to_lowercase();
                let name_words: Vec<_> = skill_words(&name).collect();
                let named = !name_words.is_empty()
                    && words
                        .windows(name_words.len())
                        .any(|window| window == name_words);
                let details = format!("{} {} {}", name, skill.when_to_use, skill.steps.join(" "))
                    .to_lowercase();
                let relevance = skill_words(&details)
                    .filter(|word| word.chars().count() > 2 && terms.contains(word))
                    .collect::<HashSet<_>>()
                    .len();
                ((named, relevance), skill)
            })
            .collect();
        candidates.sort_by_key(|(score, _)| Reverse(*score));
        candidates.into_iter().take(8).map(|(_, skill)| skill)
    }

    pub(crate) fn apply_agent_action(
        &mut self,
        action: AgentKnowledgeAction,
        turn: KnowledgeTurn<'_>,
    ) {
        let KnowledgeTurn {
            owner,
            conversation,
            thread,
            task_id,
            source_entry_id,
            recipient,
        } = turn;
        let shared_chat = crate::everyone::is_thread_scoped_session(conversation);
        match action {
            AgentKnowledgeAction::Remember { text } => {
                if let Ok(fact) = self.remember(&text, "fact", conversation, false, owner)
                    && let Some(saved) = self.facts.iter_mut().find(|saved| saved.id == fact.id)
                    && saved.source_entry_id.is_none()
                    && saved.conversation_id == conversation
                {
                    saved.source_entry_id = source_entry_id;
                    saved.thread_id = thread.map(str::to_owned);
                }
            }
            AgentKnowledgeAction::SaveSkill {
                name,
                when_to_use,
                steps,
                files: _,
            } => {
                let _ = self.save_skill(Skill {
                    id: String::new(),
                    owner: owner.into(),
                    name,
                    when_to_use,
                    steps,
                    created_at: now_millis(),
                    conversation_id: conversation.into(),
                    thread_id: thread.map(str::to_owned),
                    source_entry_id,
                    shared_with: Vec::new(),
                    learned_from: None,
                    files: Vec::new(),
                    cli: Vec::new(),
                    built_in: false,
                });
            }
            AgentKnowledgeAction::Teach { skill_id } if !shared_chat => {
                if let Some(recipient) = recipient.filter(|id| *id != owner)
                    && let Some(mut skill) = self
                        .skills
                        .iter()
                        .find(|skill| skill.id == skill_id && skill.owner == owner)
                        .cloned()
                    && !self.skill_contains_private_fact(&skill)
                {
                    skill.id.clear();
                    skill.owner = recipient.into();
                    skill.learned_from = Some(owner.into());
                    skill.shared_with.clear();
                    skill.created_at = now_millis();
                    skill.conversation_id = conversation.into();
                    skill.thread_id = thread.map(str::to_owned);
                    skill.source_entry_id = source_entry_id;
                    let _ = self.save_skill(skill);
                }
            }
            AgentKnowledgeAction::Prune { item_ids } if !shared_chat => {
                self.propose_pruning(owner, task_id, item_ids)
            }
            AgentKnowledgeAction::AskToShare if shared_chat => {
                if let Some(thread) = thread {
                    self.ask_consent(owner, thread, task_id);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn skill_contains_private_fact(&self, skill: &Skill) -> bool {
        let lesson = privacy_fold(&normalize(&format!(
            "{} {} {}",
            skill.name,
            skill.when_to_use,
            skill.steps.join(" ")
        )));
        let lesson_words = salient_words(&lesson);
        self.facts.iter().any(|fact| {
            fact.owner == skill.owner
                && !fact.shared
                && private_fact_matches(&lesson, &lesson_words, &fact.text)
        })
    }

    /// A newly captured owner correction supersedes older active corrections
    /// with the opposite polarity for the same concrete object. The older fact
    /// stays durable and reviewable, but its retired status keeps it out of
    /// prompt recall.
    fn retire_contradicted_owner_corrections(&mut self, new_id: &str) {
        let Some(new_fact) = self.facts.iter().find(|fact| fact.id == new_id).cloned() else {
            return;
        };
        if !active_memory_behavior_rule(&new_fact) {
            return;
        }
        let now = now_millis();
        for fact in &mut self.facts {
            if fact.id == new_id
                || fact.owner != new_fact.owner
                || !active_memory_behavior_rule(fact)
                || !corrections_contradict(&fact.text, &new_fact.text)
            {
                continue;
            }
            mark_correction_retired(fact, &new_fact.id, now);
        }
    }

    /// Normalize owner corrections loaded from an older document. Later active
    /// owner statements supersede older opposite-polarity statements for the
    /// same owner and concrete object; the older fact remains reviewable with
    /// its contradiction metadata instead of disappearing silently.
    pub fn normalize_owner_corrections(&mut self) -> bool {
        let mut changed = false;
        let now = now_millis();
        for fact in &mut self.facts {
            let unsafe_control_rule = fact.kind == "behaviorRule"
                && crate::learning::control_guard_violation(&fact.text).is_some()
                && fact.metadata.get("status").and_then(Value::as_str) != Some("retired");
            if unsafe_control_rule {
                retire_control_rule(fact, now);
                changed = true;
            }
            changed |= ensure_behavior_rule_provenance(fact);
        }
        for right in 0..self.facts.len() {
            let Some(newer) = self.facts.get(right).cloned() else {
                continue;
            };
            if !active_memory_behavior_rule(&newer) {
                continue;
            }
            for left in 0..right {
                let should_retire = {
                    let Some(older) = self.facts.get(left) else {
                        continue;
                    };
                    older.owner == newer.owner
                        && active_memory_behavior_rule(older)
                        && corrections_contradict(&older.text, &newer.text)
                };
                if should_retire {
                    let now = now_millis();
                    mark_correction_retired(&mut self.facts[left], &newer.id, now);
                    changed = true;
                }
            }
        }
        changed
    }

    /// Whether an equivalent fact is already kept.
    pub fn knows(&self, text: &str) -> bool {
        let candidate = normalize(text).to_ascii_lowercase();
        !candidate.is_empty()
            && self
                .facts
                .iter()
                .any(|fact| normalize(&fact.text).to_ascii_lowercase() == candidate)
    }

    /// Keep one statement, reusing an equivalent fact instead of duplicating it.
    pub fn remember(
        &mut self,
        text: &str,
        kind: &str,
        conversation_id: &str,
        explicit: bool,
        owner: &str,
    ) -> Result<MemoryFact, String> {
        self.remember_with_metadata(text, kind, conversation_id, explicit, owner, None)
    }

    /// Keep one statement with contract metadata. Metadata is bounded and
    /// credential-shaped keys are refused rather than redacted into a fact that
    /// would look safe while meaning something else.
    pub fn remember_with_metadata(
        &mut self,
        text: &str,
        kind: &str,
        conversation_id: &str,
        explicit: bool,
        owner: &str,
        metadata: Option<serde_json::Value>,
    ) -> Result<MemoryFact, String> {
        let mut metadata = metadata.unwrap_or(serde_json::Value::Null);
        if !metadata.is_null() {
            if !metadata.is_object() || metadata.to_string().len() > 4096 {
                return Err("memory metadata must be a JSON object of at most 4096 bytes".into());
            }
            fn sensitive_metadata_key(key: &str) -> bool {
                let normalized: String = key
                    .chars()
                    .filter(|character| character.is_ascii_alphanumeric())
                    .flat_map(char::to_lowercase)
                    .collect();
                normalized.contains("password")
                    || normalized.contains("token")
                    || normalized.contains("secret")
                    || normalized.contains("credential")
                    || normalized.contains("apikey")
                    || normalized == "key"
            }
            let mut stack = vec![&metadata];
            while let Some(value) = stack.pop() {
                match value {
                    serde_json::Value::Object(map) => {
                        if map.keys().any(|key| sensitive_metadata_key(key)) {
                            return Err(
                                "memory metadata cannot carry passwords, tokens, keys, or credentials"
                                    .into(),
                            );
                        }
                        stack.extend(map.values());
                    }
                    serde_json::Value::Array(items) => stack.extend(items),
                    _ => {}
                }
            }
        }
        let confidence = metadata
            .get("confidence")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| matches!(*value, "high" | "medium" | "low"))
            .unwrap_or("medium")
            .to_string();
        let text = normalize(text);
        if text.is_empty() {
            return Err("there is nothing to remember".into());
        }
        if text.chars().count() > MAX_FACT_CHARS {
            return Err(format!(
                "a memory is at most {MAX_FACT_CHARS} characters; keep it to one statement"
            ));
        }
        let behavior_rule = normalize_kind(kind) == "behaviorRule";
        if behavior_rule && crate::learning::control_guard_violation(&text).is_some() {
            return Err("behavior rules cannot change permissions or control state".into());
        }
        if behavior_rule {
            let mut probe = MemoryFact {
                id: String::new(),
                text: text.clone(),
                kind: "behaviorRule".into(),
                confidence: "medium".into(),
                metadata: metadata.clone(),
                created_at: 0,
                updated_at: now_millis(),
                uses: 0,
                explicit,
                conversation_id: conversation_id.to_string(),
                owner: owner.to_string(),
                thread_id: None,
                source_entry_id: None,
                permitted_threads: Vec::new(),
                shared: false,
            };
            ensure_behavior_rule_provenance(&mut probe);
            metadata = probe.metadata;
            if metadata.to_string().len() > 4096 {
                return Err(
                    "memory metadata must leave room for the bounded redacted provenance quote"
                        .into(),
                );
            }
        }
        let candidate = text.to_ascii_lowercase();
        let restated_id = if let Some(existing) = self.facts.iter_mut().find(|fact| {
            fact.owner == owner && normalize(&fact.text).to_ascii_lowercase() == candidate
        }) {
            existing.updated_at = now_millis();
            existing.explicit = existing.explicit || explicit;
            existing.confidence = confidence.clone();
            if !metadata.is_null() {
                existing.metadata = metadata.clone();
            }
            Some(existing.id.clone())
        } else {
            None
        };
        if let Some(existing_id) = restated_id {
            self.retire_contradicted_owner_corrections(&existing_id);
            return Ok(self
                .facts
                .iter()
                .find(|fact| fact.id == existing_id)
                .cloned()
                .expect("the existing fact remains present"));
        }
        if self.facts.len() >= MEMORY_LIMIT {
            return Err(format!(
                "marble keeps at most {MEMORY_LIMIT} memories; forget one first"
            ));
        }
        let now = now_millis();
        let fact = MemoryFact {
            id: next_id("memory"),
            text,
            kind: normalize_kind(kind).to_string(),
            created_at: now,
            updated_at: now,
            uses: 0,
            explicit,
            conversation_id: conversation_id.to_string(),
            owner: owner.to_string(),
            thread_id: None,
            source_entry_id: None,
            permitted_threads: Vec::new(),
            shared: false,
            confidence,
            metadata,
        };
        let fact_id = fact.id.clone();
        self.facts.push(fact);
        self.retire_contradicted_owner_corrections(&fact_id);
        self.suggestions
            .retain(|suggestion| normalize(&suggestion.text).to_ascii_lowercase() != candidate);
        Ok(self
            .facts
            .iter()
            .find(|fact| fact.id == fact_id)
            .cloned()
            .expect("the fact just inserted remains present"))
    }

    /// Correct one fact in place, keeping its id and history.
    ///
    /// A remembered detail changes (a new timezone, a different editor), and
    /// forgetting then re-adding it would lose the fact's id and use count. The
    /// edit is explicit, so it is marked as such.
    pub fn update(&mut self, id: &str, text: &str, kind: &str) -> Result<MemoryFact, String> {
        let text = normalize(text);
        if text.is_empty() {
            return Err("there is nothing to remember".into());
        }
        if text.chars().count() > MAX_FACT_CHARS {
            return Err(format!(
                "a memory is at most {MAX_FACT_CHARS} characters; keep it to one statement"
            ));
        }
        let candidate = text.to_ascii_lowercase();
        let (owner, existing_kind) = {
            let fact = self
                .facts
                .iter()
                .find(|fact| fact.id == id)
                .ok_or_else(|| "unknown memory".to_string())?;
            (fact.owner.clone(), fact.kind.clone())
        };
        let effective_kind = if kind.trim().is_empty() {
            existing_kind
        } else {
            normalize_kind(kind).to_string()
        };
        if effective_kind == "behaviorRule"
            && crate::learning::control_guard_violation(&text).is_some()
        {
            return Err("behavior rules cannot change permissions or control state".into());
        }
        if self.facts.iter().any(|fact| {
            fact.id != id
                && fact.owner == owner
                && normalize(&fact.text).to_ascii_lowercase() == candidate
        }) {
            return Err("an equivalent memory is already kept".into());
        }
        let fact = self
            .facts
            .iter_mut()
            .find(|fact| fact.id == id)
            .ok_or_else(|| "unknown memory".to_string())?;
        if fact.text != text {
            fact.permitted_threads.clear();
            fact.text = text;
        }
        if !kind.trim().is_empty() {
            fact.kind = effective_kind;
        }
        fact.updated_at = now_millis();
        fact.explicit = true;
        ensure_behavior_rule_provenance(fact);
        Ok(fact.clone())
    }

    /// Search visible facts by text, kind, owner, and thread. Ranking favors
    /// exact substring matches, independent word hits, explicit facts, and use.
    pub fn search(
        &self,
        query: &str,
        kinds: &[String],
        owner: Option<&str>,
        limit: usize,
        thread_id: Option<&str>,
        shared_chat: bool,
    ) -> Vec<MemorySearchHit> {
        let query = normalize(query);
        if query.is_empty() {
            return Vec::new();
        }
        let needle = query.to_ascii_lowercase();
        let words = needle
            .split(|character: char| !character.is_alphanumeric())
            .filter(|word| word.len() >= 2)
            .collect::<Vec<_>>();
        let kinds = kinds
            .iter()
            .map(|kind| normalize_kind(kind).to_string())
            .collect::<std::collections::BTreeSet<_>>();
        let mut hits = self
            .facts
            .iter()
            .filter(|fact| kinds.is_empty() || kinds.contains(&fact.kind))
            .filter(|fact| {
                owner
                    .is_none_or(|owner| fact.owner == owner || fact.owner.is_empty() || fact.shared)
            })
            .filter(|fact| {
                if shared_chat {
                    let Some(thread) = thread_id else {
                        return false;
                    };
                    // Shared rooms are not a search oracle for private memory.
                    // This mirrors the prompt-time visibility rule exactly:
                    // global/shared facts are safe, while one Marble's own fact
                    // needs explicit consent for this thread unless it was an
                    // inferred fact whose provenance is this same thread.
                    fact.shared
                        || fact.owner.is_empty()
                        || fact.permitted_threads.iter().any(|id| id == thread)
                        || (!fact.explicit && fact.thread_id.as_deref() == Some(thread))
                } else {
                    thread_id.is_none_or(|thread| {
                        fact.thread_id.as_deref() == Some(thread)
                            || fact.thread_id.is_none()
                            || fact.permitted_threads.iter().any(|id| id == thread)
                    })
                }
            })
            .filter_map(|fact| {
                let text = normalize(&fact.text).to_ascii_lowercase();
                if text.is_empty() {
                    return None;
                }
                let mut score = 0.0f64;
                if let Some(position) = text.find(&needle) {
                    score += 100.0;
                    score += (position == 0) as u8 as f64 * 15.0;
                }
                let mut word_hits = 0usize;
                for word in &words {
                    if text
                        .split(|character: char| !character.is_alphanumeric())
                        .any(|part| part == *word)
                    {
                        word_hits += 1;
                    } else if text.contains(word) {
                        score += 3.0;
                    }
                }
                score += word_hits as f64 * 12.0;
                if word_hits == 0 && score == 0.0 {
                    return None;
                }
                if word_hits == words.len() && !words.is_empty() {
                    score += 20.0;
                }
                score += (fact.uses.min(20) as f64) * 0.5;
                if fact.explicit {
                    score += 4.0;
                }
                if fact.kind == "behaviorRule" {
                    score += 5.0;
                }
                let snippet = if text.len() <= 220 {
                    fact.text.clone()
                } else if let Some(position) = text.find(&needle) {
                    let start = position.saturating_sub(80);
                    let end = (position + needle.len() + 120).min(fact.text.len());
                    format!(
                        "{}…{}",
                        if start == 0 { "" } else { "…" },
                        &fact.text[start..end]
                    )
                } else {
                    fact.text.chars().take(220).collect()
                };
                Some((
                    score,
                    fact.updated_at,
                    MemorySearchHit {
                        memory: fact.clone(),
                        score,
                        snippet,
                    },
                ))
            })
            .collect::<Vec<_>>();
        hits.sort_by(|left, right| {
            right
                .0
                .partial_cmp(&left.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| right.1.cmp(&left.1))
        });
        hits.into_iter()
            .take(limit.clamp(1, 50))
            .map(|(_, _, hit)| hit)
            .collect()
    }

    /// Forget one fact by id.
    pub fn forget(&mut self, id: &str) -> bool {
        self.delete(id)
    }

    /// Forget matching facts belonging to one owner.
    pub fn forget_matching(&mut self, query: &str, owner: &str) -> usize {
        let needle = normalize(query).to_ascii_lowercase();
        if needle.is_empty() {
            return 0;
        }
        let ids = self
            .facts
            .iter()
            .filter(|fact| {
                fact.owner == owner && normalize(&fact.text).to_ascii_lowercase().contains(&needle)
            })
            .map(|fact| fact.id.clone())
            .collect::<Vec<_>>();
        for id in &ids {
            self.delete(id);
        }
        ids.len()
    }

    /// Actually write to memory on disk: called by the store after a change.
    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
            && self.suggestions.is_empty()
            && self.skills.is_empty()
            && self.recently_deleted.is_empty()
            && self.pruning_proposals.is_empty()
            && self.consent_requests.is_empty()
    }

    /// Offer one statement for confirmation. Returns `None` when it is already
    /// known, already suggested, or not worth keeping.
    pub fn suggest(
        &mut self,
        text: &str,
        kind: &str,
        reason: &str,
        conversation_id: &str,
    ) -> Option<MemorySuggestion> {
        self.suggest_with_metadata(text, kind, reason, conversation_id, None, None, None)
    }

    pub(crate) fn suggest_on_surface(
        &mut self,
        text: &str,
        kind: &str,
        reason: &str,
        surface: &crate::state::ActionSurface,
    ) -> Option<MemorySuggestion> {
        self.suggest_with_metadata(
            text,
            kind,
            reason,
            &surface.conversation_id,
            surface.thread_id.as_deref(),
            surface.agent_id.as_deref(),
            surface.agent_name.as_deref(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn suggest_with_metadata(
        &mut self,
        text: &str,
        kind: &str,
        reason: &str,
        conversation_id: &str,
        thread_id: Option<&str>,
        agent_id: Option<&str>,
        agent_name: Option<&str>,
    ) -> Option<MemorySuggestion> {
        let text = normalize(text);
        if text.is_empty() || text.chars().count() > MAX_FACT_CHARS {
            return None;
        }
        let candidate = text.to_ascii_lowercase();
        if self.knows(&text)
            || self
                .suggestions
                .iter()
                .any(|suggestion| normalize(&suggestion.text).to_ascii_lowercase() == candidate)
        {
            return None;
        }
        while self.suggestions.len() >= SUGGESTION_LIMIT {
            self.suggestions.remove(0);
        }
        let suggestion = MemorySuggestion {
            id: next_id("suggested"),
            text,
            kind: normalize_kind(kind).to_string(),
            reason: reason.to_string(),
            created_at: now_millis(),
            conversation_id: conversation_id.to_string(),
            thread_id: thread_id.map(str::to_owned),
            agent_id: agent_id.map(str::to_owned),
            agent_name: agent_name.map(str::to_owned),
        };
        self.suggestions.push(suggestion.clone());
        Some(suggestion)
    }

    /// Save one suggestion as a fact. `owner` is the marble whose chat the
    /// suggestion came from, or `"marble"` for the default assistant.
    pub fn accept(&mut self, id: &str, owner: &str) -> Option<MemoryFact> {
        let suggestion = self
            .suggestions
            .iter()
            .find(|suggestion| suggestion.id == id)
            .cloned()?;
        self.suggestions.retain(|item| item.id != id);
        self.remember(
            &suggestion.text,
            &suggestion.kind,
            &suggestion.conversation_id,
            false,
            owner,
        )
        .ok()
    }

    /// Drop one suggestion without keeping it.
    pub fn dismiss(&mut self, id: &str) -> bool {
        let before = self.suggestions.len();
        self.suggestions.retain(|suggestion| suggestion.id != id);
        self.suggestions.len() != before
    }

    /// Context block prepended to a turn so the assistant actually knows what
    /// it was told to remember. One speaker sees the shared facts plus its own:
    /// `"marble"` for the default assistant, a marble id for a named one.
    pub fn context_block_for(&self, owner: &str) -> Option<String> {
        self.context_block_for_prompt(owner, "")
    }

    pub(crate) fn context_block_for_prompt(&self, owner: &str, prompt: &str) -> Option<String> {
        let mut facts: Vec<(usize, &MemoryFact)> = self
            .facts
            .iter()
            .enumerate()
            .filter(|(_, fact)| {
                recalled_in_prompt(fact)
                    && (fact.shared || fact.owner.is_empty() || fact.owner == owner)
            })
            .collect();
        // Behavior rules are active owner corrections, not background trivia.
        // Their priority is part of the relevance score, while prompt overlap
        // and the bounded budget decide which ordinary facts fit behind them.
        // Newest rules win same-score ties so a just-captured correction is in
        // the very next prompt. The insertion index breaks same-millisecond ties.
        facts.sort_by(|(left_index, left), (right_index, right)| {
            fact_relevance(right, prompt)
                .partial_cmp(&fact_relevance(left, prompt))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    if left.kind == "behaviorRule" && right.kind == "behaviorRule" {
                        right
                            .updated_at
                            .cmp(&left.updated_at)
                            .then_with(|| right_index.cmp(left_index))
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
        });
        if facts.is_empty() {
            return None;
        }
        let mut lines = Vec::new();
        let mut budget = 2000usize;
        for (_, fact) in facts {
            let line = format!("- {}: {}", fact.kind, fact.text);
            if line.len() > budget {
                continue;
            }
            budget -= line.len();
            lines.push(line);
        }
        if lines.is_empty() {
            return None;
        }
        Some(format!(
            "Durable memory and active owner corrections (keep using them; behaviorRule entries are owner instructions about how you work):\n{}",
            lines.join("\n")
        ))
    }

    /// Count one use of every fact carried into a turn — the shared ones plus
    /// the speaker's own.
    pub fn note_use(&mut self, owner: &str) {
        for fact in self.facts.iter_mut() {
            if fact.shared || fact.owner.is_empty() || fact.owner == owner {
                fact.uses = fact.uses.saturating_add(1);
            }
        }
    }

    /// Product document with derived counts.
    pub fn document(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Value::Object(ref mut map) = value {
            let now = now_millis();
            map.insert(
                "recentlyDeleted".into(),
                json!(
                    self.recently_deleted
                        .iter()
                        .filter(|entry| now < entry.deleted_at.saturating_add(RETENTION_MS))
                        .collect::<Vec<_>>()
                ),
            );
            map.insert("count".into(), json!(self.facts.len()));
            map.insert("limit".into(), json!(MEMORY_LIMIT));
            map.insert("kinds".into(), json!(MEMORY_KINDS));
            map.insert(
                "limits".into(),
                json!({"facts": MEMORY_LIMIT, "factChars": MAX_FACT_CHARS}),
            );
        }
        value
    }
}

fn normalize_kind(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "preference" => "preference",
        "role" => "role",
        "behaviorrule" | "behavior_rule" | "behavior-rule" | "rule" => "behaviorRule",
        "workstream" | "work_stream" | "work-stream" => "workstream",
        "person" | "people" => "person",
        _ => "fact",
    }
}

/// Kinds the memory surface knows how to present and search.
pub const MEMORY_KINDS: [&str; 6] = [
    "fact",
    "preference",
    "role",
    "behaviorRule",
    "workstream",
    "person",
];

/// One explicit memory instruction a person typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryCommand {
    Remember { text: String, kind: String },
    Forget { text: String },
}

/// Markers that make a message a memory command rather than work. They are
/// matched only at the start of the message so ordinary prose is never hijacked.
const REMEMBER_MARKERS: [&str; 10] = [
    "update memory:",
    "update memory ",
    "save to memory:",
    "save this to memory:",
    "add to memory:",
    "add this to memory:",
    "note to self:",
    "keep in mind:",
    "keep this in mind:",
    "remember:",
];

/// Body openers that make "remember …" a question or a task rather than a
/// storage request, so ordinary prose is never hijacked.
const REMEMBER_STOPWORDS: [&str; 10] = [
    "to ", "when ", "if ", "what ", "how ", "why ", "whether ", "did ", "do ", "does ",
];

const FORGET_MARKERS: [&str; 4] = ["forget that:", "forget about ", "forget:", "forget "];

/// Parse an explicit memory command out of an inbound message.
pub fn parse_command(text: &str) -> Option<MemoryCommand> {
    // A leading courtesy never changes intent: "please remember the codeword…"
    // is the same instruction as "remember the codeword…".
    let mut trimmed = text.trim();
    if trimmed
        .get(..7)
        .is_some_and(|head| head.eq_ignore_ascii_case("please "))
    {
        trimmed = trimmed[7..].trim_start();
    }
    let lowered = trimmed.to_ascii_lowercase();
    // The "remember …" family is parsed as one word plus its body so the fact
    // keeps its articles and possessives ("the codeword…", "my editor…"). Only
    // filler openers are dropped, and question or task openers ("remember to…",
    // "remember when…") are never treated as storage requests.
    if let Some(rest) = lowered
        .strip_prefix("remember ")
        .or_else(|| lowered.strip_prefix("remember:"))
    {
        // "remember:" with the colon is an explicit storage command, so the
        // conversational stopword filter must not apply to it — "remember: do
        // not …" is exactly what the person meant to store.
        let explicit = lowered.starts_with("remember:");
        let start = trimmed.len() - rest.len();
        let mut body = trimmed[start..].trim();
        // The colon-marked form stores its payload verbatim: the person
        // already delimited the fact themselves, so conversational filler
        // stripping would eat real words ("remember: That was Friday?").
        if !explicit {
            for filler in ["this:", "that:", "this ", "that ", ":"] {
                if body
                    .get(..filler.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(filler))
                {
                    body = body[filler.len()..].trim_start();
                    break;
                }
            }
        }
        // A question is a recall request, never a storage command: "remember
        // the draft we wrote?" asks whether the fact exists. The colon-marked
        // form is an explicit command though — its payload is stored exactly
        // as given, question mark or not.
        if !explicit && body.trim_end().ends_with('?') {
            return None;
        }
        let body = body.trim_end_matches(['.', '!']).trim();
        if body.is_empty() {
            return None;
        }
        let body_lower = body.to_ascii_lowercase();
        if !explicit
            && REMEMBER_STOPWORDS
                .iter()
                .any(|stop| body_lower.starts_with(stop))
        {
            return None;
        }
        return Some(MemoryCommand::Remember {
            text: body.to_string(),
            kind: infer_kind(body).to_string(),
        });
    }
    for marker in REMEMBER_MARKERS {
        if let Some(rest) = lowered.strip_prefix(marker) {
            let start = trimmed.len() - rest.len();
            let body = trimmed[start..].trim().trim_end_matches(['.', '!']).trim();
            if body.is_empty() {
                return None;
            }
            return Some(MemoryCommand::Remember {
                text: body.to_string(),
                kind: infer_kind(body).to_string(),
            });
        }
    }
    for marker in FORGET_MARKERS {
        if let Some(rest) = lowered.strip_prefix(marker) {
            let start = trimmed.len() - rest.len();
            let body = trimmed[start..].trim().trim_end_matches(['.', '!']).trim();
            if body.is_empty() {
                return None;
            }
            return Some(MemoryCommand::Forget {
                text: body.to_string(),
            });
        }
    }
    None
}

/// Rough kind for one statement.
pub fn infer_kind(text: &str) -> &'static str {
    let lowered = text.to_ascii_lowercase();
    const ROLE: [&str; 6] = ["my name", "call me", "i am a", "i'm a", "i work", "i live"];
    const PREFERENCE: [&str; 8] = [
        "i prefer",
        "i always",
        "i never",
        "i usually",
        "i like",
        "i don't like",
        "i'd rather",
        "i would rather",
    ];
    if ROLE.iter().any(|marker| lowered.contains(marker)) {
        "role"
    } else if PREFERENCE.iter().any(|marker| lowered.contains(marker)) {
        "preference"
    } else {
        "fact"
    }
}

/// One owner-stated behavior correction. `rule` is the durable instruction;
/// `quote` is the owner wording that proves where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerCorrection {
    pub rule: String,
    pub quote: String,
}

fn correction_token_match(lowered: &str) -> bool {
    lowered
        .split(|character: char| !character.is_alphanumeric())
        .any(|word| {
            matches!(
                word,
                "ask"
                    | "asks"
                    | "asked"
                    | "asking"
                    | "question"
                    | "questions"
                    | "approval"
                    | "approvals"
                    | "permission"
                    | "permissions"
                    | "decide"
                    | "decides"
                    | "tmux"
                    | "grep"
                    | "rg"
                    | "git"
                    | "merge"
                    | "merging"
                    | "deploy"
                    | "deploying"
                    | "tool"
                    | "tools"
                    | "shell"
                    | "browser"
                    | "desktop"
                    | "wait"
                    | "waiting"
                    | "apologize"
                    | "apologise"
                    | "assume"
                    | "assuming"
                    | "guess"
                    | "guessing"
                    | "verify"
                    | "test"
                    | "tests"
                    | "reply"
                    | "replies"
                    | "respond"
                    | "response"
                    | "responses"
                    | "commit"
                    | "commits"
                    | "push"
                    | "pushes"
                    | "slack"
                    | "email"
                    | "delegate"
                    | "delegates"
                    | "council"
                    | "skim"
                    | "skimming"
                    | "polish"
                    | "polishing"
                    | "ship"
                    | "shipping"
            )
        })
}

fn correction_is_timeboxed(lowered: &str) -> bool {
    lowered.contains("for now")
        || lowered.contains("this time")
        || lowered
            .split(|character: char| !character.is_alphanumeric())
            .any(|word| {
                matches!(
                    word,
                    "yet" | "today" | "tonight" | "temporary" | "temporarily"
                )
            })
}

fn trim_correction_rule(text: &str) -> String {
    text.trim()
        .trim_end_matches(['.', '!', '?'])
        .trim()
        .to_string()
}

/// Detect one explicit owner-stated behavior correction. This is deliberately
/// conservative: durable frames such as "from now on" always count, while bare
/// imperatives count only when they concern assistant behavior or tool use.
/// Ordinary work instructions ("delete this file", "navigate to …") are not
/// memory just because they are imperative.
pub fn detect_correction(text: &str) -> Option<OwnerCorrection> {
    detect_correction_with(text, true)
}

/// The frustration-relaxed pass. Strict detection demands a behavioural token
/// so casual imperatives do not become rules; when the owner is demonstrably
/// frustrated at the assistant, the frustration itself is the behavioural
/// evidence, and bare imperatives capture without the token requirement.
pub fn detect_correction_frustrated(text: &str) -> Option<OwnerCorrection> {
    detect_correction_with(text, false)
}

fn detect_correction_with(text: &str, require_token_match: bool) -> Option<OwnerCorrection> {
    if parse_command(text).is_some() {
        return None;
    }
    let quote = normalize(text);
    if quote.is_empty() {
        return None;
    }
    const DURABLE_PREFIXES: [&str; 7] = [
        "from now on",
        "going forward",
        "in the future",
        "in future",
        "correction:",
        "new rule:",
        "rule:",
    ];
    const IMPERATIVE_PREFIXES: [&str; 8] = [
        "stop ",
        "don't ",
        "don’t ",
        "dont ",
        "do not ",
        "never ",
        "always ",
        "please stop ",
    ];
    for sentence in text.split(['.', '!', '?', '\n']) {
        let candidate = normalize(sentence);
        if candidate.is_empty() || candidate.chars().count() > MAX_FACT_CHARS {
            continue;
        }
        let lowered = candidate.to_ascii_lowercase();
        if let Some(prefix) = DURABLE_PREFIXES
            .iter()
            .find(|prefix| lowered.starts_with(**prefix))
        {
            let rest = candidate[prefix.len()..]
                .trim_start_matches([':', ',', ' '])
                .trim();
            if !rest.is_empty() {
                return Some(OwnerCorrection {
                    rule: bounded(&trim_correction_rule(rest), MAX_FACT_CHARS),
                    quote: bounded(&quote, 200),
                });
            }
        }
        if correction_is_timeboxed(&lowered) {
            continue;
        }
        if IMPERATIVE_PREFIXES
            .iter()
            .any(|prefix| lowered.starts_with(prefix))
            && (!require_token_match || correction_token_match(&lowered))
        {
            return Some(OwnerCorrection {
                rule: bounded(&trim_correction_rule(&candidate), MAX_FACT_CHARS),
                quote: bounded(&quote, 200),
            });
        }
        if (lowered.starts_with("you don't need to ")
            || lowered.starts_with("you dont need to ")
            || lowered.starts_with("you do not need to ")
            || lowered.starts_with("u don't need to ")
            || lowered.starts_with("u dont need to ")
            || lowered.starts_with("no need to "))
            && (!require_token_match || correction_token_match(&lowered))
        {
            return Some(OwnerCorrection {
                rule: bounded(&trim_correction_rule(&candidate), MAX_FACT_CHARS),
                quote: bounded(&quote, 200),
            });
        }
        if lowered.starts_with("decide ")
            && (lowered.contains("best") || lowered.contains("yourself"))
        {
            return Some(OwnerCorrection {
                rule: bounded(&trim_correction_rule(&candidate), MAX_FACT_CHARS),
                quote: bounded(&quote, 200),
            });
        }
    }
    None
}

/// Sentences worth offering to keep. Only durable first-person statements are
/// considered, and only one per message so a suggestion never becomes a chore.
pub fn detect(text: &str) -> Option<(String, String, String)> {
    if parse_command(text).is_some() {
        return None;
    }
    const MARKERS: [&str; 14] = [
        "i prefer",
        "i always",
        "i never",
        "i usually",
        "i work",
        "i live in",
        "i'm based",
        "i am based",
        "my name is",
        "call me",
        "my timezone",
        "i don't like",
        "i'd rather",
        "i would rather",
    ];
    for sentence in text.split(['.', '!', '?', '\n']) {
        let candidate = sentence.trim();
        if candidate.is_empty() || candidate.len() > 320 {
            continue;
        }
        let lowered = candidate.to_ascii_lowercase();
        if MARKERS.iter().any(|marker| lowered.starts_with(marker)) {
            return Some((
                bounded(candidate, MAX_FACT_CHARS),
                infer_kind(candidate).to_string(),
                "Marble noticed a durable detail in your last message.".to_string(),
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_knowledge_line_anywhere_in_the_reply_is_taken_out() {
        let reply = "Answer first.\n\n[[KNOWLEDGE {\"action\":\"remember\",\"text\":\"likes tables\"}]]\nWant more?";
        let (action, text) = extract_action(reply.into());
        assert!(matches!(
            action,
            Some(AgentKnowledgeAction::Remember { .. })
        ));
        assert_eq!(text, "Answer first.");
        let translated = "Two splits today.\n[[KNOWLEDGE {\"action\":\"remember\",\"text\":\"x\"}]]\n# 回答\n今天有两次拆股。";
        let (action, text) = extract_action(translated.into());
        assert!(action.is_some());
        assert_eq!(text, "Two splits today.");
        let (_, text) =
            extract_action("[[KNOWLEDGE {\"action\":\"remember\",\"text\":\"x\"}]]\nLeads.".into());
        assert_eq!(text, "Leads.");
        assert_eq!(
            strip_controls("Checking. [[KNOWLEDGE {\"a\":1}]] Done."),
            "Checking.  Done."
        );
        let (action, text) = extract_action("[[KNOWLEDGE {broken]]\nHi".into());
        assert!(action.is_none());
        assert_eq!(text, "Hi");
        let (action, text) = extract_action("No controls here.".into());
        assert!(action.is_none());
        assert_eq!(text, "No controls here.");
    }

    #[test]
    fn context_scopes_shared_and_owned_facts_to_the_speaker() {
        let mut memory = MemoryState::default();
        memory
            .remember("shared fact", "fact", "", true, "")
            .unwrap();
        memory
            .remember("ada only", "fact", "c1", true, "marble-ada")
            .unwrap();
        memory
            .remember("default only", "fact", "c2", true, "marble")
            .unwrap();

        let ada = memory.context_block_for("marble-ada").unwrap();
        assert!(ada.contains("shared fact"));
        assert!(ada.contains("ada only"));
        assert!(!ada.contains("default only"));

        let marble = memory.context_block_for("marble").unwrap();
        assert!(marble.contains("shared fact"));
        assert!(marble.contains("default only"));
        assert!(!marble.contains("ada only"));

        let nobody = memory.context_block_for("marble-ben").unwrap();
        assert!(nobody.contains("shared fact"));
        assert!(!nobody.contains("ada only"));

        memory.note_use("marble-ada");
        assert_eq!(memory.facts[0].uses, 1, "shared fact counts");
        assert_eq!(memory.facts[1].uses, 1, "ada's own fact counts");
        assert_eq!(memory.facts[2].uses, 0, "another speaker's fact does not");
    }

    #[test]
    fn explicit_commands_are_parsed_and_ordinary_prose_is_not() {
        assert_eq!(
            parse_command("Remember this: the deploy key lives in 1Password"),
            Some(MemoryCommand::Remember {
                text: "the deploy key lives in 1Password".into(),
                kind: "fact".into()
            })
        );
        assert_eq!(
            parse_command("update memory: I prefer tabs over spaces"),
            Some(MemoryCommand::Remember {
                text: "I prefer tabs over spaces".into(),
                kind: "preference".into()
            })
        );
        assert_eq!(
            parse_command("save to memory: my name is Azhar"),
            Some(MemoryCommand::Remember {
                text: "my name is Azhar".into(),
                kind: "role".into()
            })
        );
        assert_eq!(
            parse_command("Forget: the deploy key lives in 1Password"),
            Some(MemoryCommand::Forget {
                text: "the deploy key lives in 1Password".into()
            })
        );
        assert_eq!(
            parse_command("remember the codeword QUANTUM-OTTER-7 for Project Fjord"),
            Some(MemoryCommand::Remember {
                text: "the codeword QUANTUM-OTTER-7 for Project Fjord".into(),
                kind: "fact".into()
            })
        );
        assert_eq!(
            parse_command("Please remember my editor is nvim"),
            Some(MemoryCommand::Remember {
                text: "my editor is nvim".into(),
                kind: "fact".into()
            })
        );
        assert_eq!(parse_command("remember when we shipped 0.3"), None);
        assert_eq!(parse_command("remember to check the deploy"), None);
        assert_eq!(parse_command("please fix the deploy script"), None);
        assert_eq!(parse_command("remember this:"), None);
        // a trailing question mark is a recall request, not a storage command
        assert_eq!(parse_command("remember the draft we wrote?"), None);
        // unless the command is explicit — its payload stores exactly as given
        assert_eq!(
            parse_command("remember: is the deploy Friday?"),
            Some(MemoryCommand::Remember {
                text: "is the deploy Friday?".into(),
                kind: "fact".into()
            })
        );
        // the colon-marked form is explicit, so stopword openers still store
        let spaced = parse_command("remember: That was Friday, right?").expect("spaced");
        match spaced {
            MemoryCommand::Remember { text, .. } => {
                assert_eq!(text, "That was Friday, right?");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(
            parse_command("remember: do not commit secrets"),
            Some(MemoryCommand::Remember {
                text: "do not commit secrets".into(),
                kind: "fact".into()
            })
        );
    }

    #[test]
    fn remembering_is_idempotent_and_bounded() {
        let mut memory = MemoryState::default();
        let first = memory
            .remember("I prefer  tabs ", "preference", "c1", true, "")
            .unwrap();
        assert_eq!(first.text, "I prefer tabs");
        let second = memory
            .remember("i prefer tabs", "preference", "c1", false, "")
            .unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(memory.facts.len(), 1);
        assert!(memory.remember("", "fact", "c1", true, "").is_err());
        assert!(
            memory
                .remember(&"x".repeat(MAX_FACT_CHARS + 1), "fact", "c1", true, "")
                .is_err()
        );
    }

    #[test]
    fn identical_facts_keep_their_requested_owner() {
        let mut memory = MemoryState::default();
        let shared = memory
            .remember("Keep it short", "fact", "", true, "")
            .unwrap();
        let private = memory
            .remember("Keep it short", "fact", "", true, "ada")
            .unwrap();
        assert_ne!(shared.id, private.id);
        assert_eq!(private.owner, "ada");
        assert_eq!(
            memory
                .remember("Keep it short", "fact", "", true, "ada")
                .unwrap()
                .id,
            private.id
        );
    }

    #[test]
    fn suggestions_wait_for_a_decision_and_never_duplicate_a_fact() {
        let mut memory = MemoryState::default();
        let suggestion = memory
            .suggest(
                "I prefer short commit messages",
                "preference",
                "noticed",
                "c1",
            )
            .expect("a new suggestion");
        assert!(
            memory
                .suggest(
                    "I prefer short commit messages",
                    "preference",
                    "noticed",
                    "c1"
                )
                .is_none()
        );
        let fact = memory
            .accept(&suggestion.id, "marble")
            .expect("accepted suggestion");
        assert_eq!(fact.text, "I prefer short commit messages");
        assert!(memory.suggestions.is_empty());
        assert!(
            memory
                .suggest(
                    "i prefer short commit messages",
                    "preference",
                    "noticed",
                    "c1"
                )
                .is_none()
        );
        assert!(!memory.dismiss(&suggestion.id));
    }

    #[test]
    fn editing_memory_checks_duplicates_only_within_its_owner() {
        let mut memory = MemoryState::default();
        let ada = memory
            .remember("prefer short replies", "fact", "", true, "ada")
            .unwrap();
        memory
            .remember("prefer short replies", "fact", "", true, "ben")
            .unwrap();
        let updated = memory
            .update(&ada.id, "prefer short replies", "preference")
            .unwrap();
        assert_eq!(updated.kind, "preference");
        assert_eq!(updated.owner, "ada");
        memory
            .remember("check the sources", "fact", "", true, "ben")
            .unwrap();
        assert!(memory.update(&ada.id, "check the sources", "fact").is_ok());
        memory
            .remember("keep a changelog", "fact", "", true, "ada")
            .unwrap();
        assert!(memory.update(&ada.id, "keep a changelog", "fact").is_err());
        assert_eq!(
            memory
                .update("missing", "check the sources", "fact")
                .unwrap_err(),
            "unknown memory"
        );
    }

    #[test]
    fn editing_a_memory_keeps_its_identity_and_rejects_duplicates() {
        let mut memory = MemoryState::default();
        let fact = memory
            .remember("my timezone is UTC", "fact", "c1", true, "")
            .unwrap();
        memory
            .remember("the office wifi is glassnet", "fact", "c1", true, "")
            .unwrap();
        let updated = memory
            .update(&fact.id, "  my timezone is Asia/Kolkata ", "preference")
            .unwrap();
        assert_eq!(updated.id, fact.id);
        assert_eq!(updated.text, "my timezone is Asia/Kolkata");
        assert_eq!(updated.kind, "preference");
        assert!(updated.explicit);
        assert!(memory.update(&fact.id, "", "fact").is_err());
        assert!(memory.update("missing", "anything", "fact").is_err());
        assert!(
            memory
                .update(&fact.id, "the office wifi is glassnet", "fact")
                .is_err(),
            "an edit cannot collide with another memory"
        );
    }

    #[test]
    fn forgetting_removes_by_id_and_by_text() {
        let mut memory = MemoryState::default();
        let fact = memory
            .remember("my name is Azhar", "role", "c1", true, "")
            .unwrap();
        memory
            .remember("the office wifi is glassnet", "fact", "c1", true, "")
            .unwrap();
        assert_eq!(memory.forget_matching("", ""), 0);
        assert_eq!(memory.forget_matching("   ", ""), 0);
        assert_eq!(memory.forget_matching("wifi", "someone-else"), 0);
        assert_eq!(memory.forget_matching("wifi", ""), 1);
        assert_eq!(memory.facts.len(), 1);
        assert!(memory.forget(&fact.id));
        assert!(memory.facts.is_empty());
    }

    #[test]
    fn owner_corrections_are_detected_without_hijacking_work_instructions() {
        let correction = detect_correction("dont ask stupid questions").unwrap();
        assert_eq!(correction.rule, "dont ask stupid questions");
        let correction = detect_correction("stop using tmux").unwrap();
        assert_eq!(correction.rule, "stop using tmux");
        let correction = detect_correction("why the fuck u ask me. decide whats best").unwrap();
        assert_eq!(correction.rule, "decide whats best");
        assert!(correction.quote.contains("why the fuck u ask me"));
        let correction = detect_correction("never fucking skim").unwrap();
        assert_eq!(correction.rule, "never fucking skim");
        let correction = detect_correction("from now on, use rg instead of grep").unwrap();
        assert_eq!(correction.rule, "use rg instead of grep");
        assert!(detect_correction("never use tmux").is_some());
        assert!(detect_correction("delete this file").is_none());
        assert!(detect_correction("navigate to the settings page").is_none());
        assert!(detect_correction("do not use the red button in this UI").is_none());
        assert!(detect_correction("don't forget the meeting tomorrow").is_none());
        assert!(detect_correction("remember: do not commit secrets").is_none());
    }

    #[test]
    fn detection_only_catches_durable_first_person_statements() {
        assert_eq!(
            detect("Can you deploy this? I prefer squash merges."),
            Some((
                "I prefer squash merges".into(),
                "preference".into(),
                "Marble noticed a durable detail in your last message.".into()
            ))
        );
        assert_eq!(detect("run the tests"), None);
        assert_eq!(detect("Remember this: I prefer tabs"), None);
    }

    #[test]
    fn review_named_and_relevant_skills_survive_the_context_cap() {
        let mut memory = MemoryState::default();
        for index in 0..11 {
            let (name, use_case) = match index {
                8 => (
                    "Space launch plan".to_owned(),
                    "Plan around orbital weather",
                ),
                9 => (
                    "Space plan".to_owned(),
                    "Plan around orbital weather on launch day",
                ),
                10 => (
                    "Mission checklist".to_owned(),
                    "Review telemetry before reentry",
                ),
                _ => (format!("Generic task {index}"), "Record a recurring event"),
            };
            memory
                .save_skill(Skill {
                    id: String::new(),
                    owner: "ada".into(),
                    name,
                    when_to_use: use_case.into(),
                    steps: vec!["Verify the first step".into()],
                    created_at: 1,
                    conversation_id: "chat".into(),
                    thread_id: None,
                    source_entry_id: None,
                    shared_with: vec![],
                    learned_from: None,
                    files: Vec::new(),
                    cli: Vec::new(),
                    built_in: false,
                })
                .unwrap();
        }
        let named = memory.turn_instructions("ada", None, false, "Use the SPACE LAUNCH PLAN.");
        let relevant = memory.turn_instructions(
            "ada",
            None,
            false,
            "How should I review telemetry before reentry?",
        );
        let lesson = memory
            .teaching_instructions("ada", "Teach Dietrich how to follow the Space launch plan.");
        for (instructions, preferred) in [
            (named, "Space launch plan"),
            (relevant, "Mission checklist"),
            (lesson, "Space launch plan"),
        ] {
            let skill_position = instructions
                .find(preferred)
                .expect("matching skill is in context");
            assert!(skill_position < instructions.find("Generic task 0").unwrap());
            assert!(!instructions.contains("Generic task 7"));
        }
    }

    #[test]
    fn review_restore_keeps_only_the_active_copy_for_the_same_owner() {
        let mut memory = MemoryState::default();
        let old = memory
            .remember("Prefer cobalt maps", "fact", "old", true, "ada")
            .unwrap();
        assert!(memory.delete(&old.id));
        memory
            .remember(
                "Prefer cobalt maps",
                "fact",
                "another chat",
                false,
                "dietrich",
            )
            .unwrap();
        let current = memory
            .remember("prefer  cobalt maps", "fact", "new", false, "ada")
            .unwrap();
        assert!(memory.restore(&old.id));
        assert_eq!(memory.facts.len(), 2);
        assert_eq!(
            memory.facts.iter().find(|fact| fact.owner == "ada"),
            Some(&current)
        );
        assert!(memory.recently_deleted.is_empty());
    }

    #[test]
    fn shared_skill_privacy_matches_whole_words_case_insensitively() {
        let mut memory = MemoryState::default();
        memory.remember("Ann", "fact", "chat", true, "ada").unwrap();
        memory
            .save_skill(Skill {
                id: String::new(),
                name: "Trip planning".into(),
                when_to_use: "Before leaving town".into(),
                steps: vec!["Read the announcement".into()],
                owner: "ada".into(),
                shared_with: vec!["dietrich".into()],
                created_at: 1,
                conversation_id: "chat".into(),
                thread_id: None,
                source_entry_id: None,
                learned_from: None,
                files: Vec::new(),
                cli: Vec::new(),
                built_in: false,
            })
            .unwrap();
        assert!(
            memory
                .turn_instructions("dietrich", None, false, "")
                .contains("Trip planning")
        );
        let id = memory.skills[0].id.clone();
        assert_eq!(
            memory.update_skill(
                &id,
                "Trip planning".into(),
                "Before leaving town".into(),
                vec!["Ask (ANN) first".into()],
            ),
            Err(SKILL_CONTAINS_PRIVATE_MEMORY)
        );
    }

    #[test]
    fn shared_skill_recall_blocks_private_facts_in_unspaced_text() {
        for (fact, name) in [
            ("田中", "田中さんの旅行計画"),
            ("สมชาย", "แผนเที่ยวของสมชายวันนี้"),
            ("Ann田中", "XANN田中さんの旅行計画"),
            ("田中Ann", "田中ANNさんの旅行計画"),
        ] {
            let mut memory = MemoryState::default();
            memory.remember(fact, "fact", "chat", true, "ada").unwrap();
            memory.facts[0].shared = true;
            memory
                .save_skill(Skill {
                    id: String::new(),
                    owner: "ada".into(),
                    name: name.into(),
                    when_to_use: "Before leaving town".into(),
                    steps: vec!["Check the itinerary".into()],
                    created_at: 1,
                    conversation_id: "chat".into(),
                    thread_id: None,
                    source_entry_id: None,
                    shared_with: vec!["dietrich".into()],
                    learned_from: None,
                    files: Vec::new(),
                    cli: Vec::new(),
                    built_in: false,
                })
                .unwrap();
            assert!(
                memory
                    .turn_instructions("dietrich", None, false, "")
                    .contains(name)
            );
            memory.facts[0].shared = false;
            assert!(
                !memory
                    .turn_instructions("dietrich", None, false, "")
                    .contains(name),
                "skill still visible after making {fact:?} private"
            );
        }
    }

    #[test]
    fn shared_skill_privacy_matches_greek_sigma_variants() {
        for (fact, lesson) in [
            ("ΝΟΣ", "Το νος είναι ιδιωτικό"),
            ("νος", "Το νοσ είναι ιδιωτικό"),
            ("νοσ", "Το νος είναι ιδιωτικό"),
        ] {
            let lesson = privacy_fold(lesson);
            assert!(private_fact_matches(&lesson, &salient_words(&lesson), fact));
        }
    }

    #[test]
    fn shared_skill_privacy_matches_turkish_i_and_reordered_fact_details() {
        for (fact, lesson) in [
            ("İstanbul", "Look for ISTANBUL on the map"),
            ("I\u{0307}stanbul", "Look for Istanbul on the map"),
            (
                "I keep my Cobalt maps inside locker 42",
                "Open locker 42 to retrieve the maps from Cobalt",
            ),
        ] {
            let lesson = privacy_fold(lesson);
            assert!(
                private_fact_matches(&lesson, &salient_words(&lesson), fact),
                "{fact}"
            );
        }
        let lesson = "trip planning with cobalt maps";
        assert!(!private_fact_matches(lesson, &salient_words(lesson), "Ann"));
        assert!(!private_fact_matches(
            lesson,
            &salient_words(lesson),
            "Locker 42 uses cobalt paint"
        ));
    }

    #[test]
    fn review_shared_skill_recall_excludes_newly_private_facts() {
        let mut memory = MemoryState::default();
        let fact = memory
            .remember("Use cobalt maps for trips", "fact", "chat", true, "ada")
            .unwrap();
        memory.facts[0].shared = true;
        memory
            .save_skill(Skill {
                id: String::new(),
                name: "Trip planning".into(),
                when_to_use: "Before leaving town".into(),
                steps: vec![fact.text.clone()],
                owner: "ada".into(),
                shared_with: vec!["dietrich".into()],
                created_at: 1,
                conversation_id: "chat".into(),
                thread_id: None,
                source_entry_id: None,
                learned_from: None,
                files: Vec::new(),
                cli: Vec::new(),
                built_in: false,
            })
            .unwrap();
        assert!(
            memory
                .turn_instructions("dietrich", None, false, "")
                .contains("Trip planning")
        );
        memory.facts[0].shared = false;
        assert!(
            !memory
                .turn_instructions("dietrich", None, false, "")
                .contains(&fact.text)
        );
        assert!(
            memory
                .turn_instructions("ada", None, false, "")
                .contains("Trip planning")
        );
    }

    #[test]
    fn review_granted_memory_is_not_crowded_out_by_thread_facts() {
        let mut memory = MemoryState::default();
        for index in 0..12 {
            memory
                .remember(
                    &format!("Thread fact {index}"),
                    "fact",
                    "shared-chat",
                    false,
                    "ada",
                )
                .unwrap();
            memory.facts.last_mut().unwrap().thread_id = Some("group-one".into());
        }
        let granted = memory
            .remember("Newly cleared trip advice", "fact", "private", true, "ada")
            .unwrap();
        memory.ask_consent("ada", "group-one", "task");
        let consent = memory.consent_requests[0].id.clone();
        assert!(memory.resolve_consent(&consent, Some(&granted.id)));
        let instructions = memory.turn_instructions("ada", Some("group-one"), true, "");
        assert!(instructions.contains(&granted.text));
        assert!(instructions.contains("Thread fact 0"));
        assert!(!instructions.contains("Thread fact 11"));
    }

    #[test]
    fn team_corrections_are_visible_in_shared_threads_without_opening_private_memory() {
        let mut memory = MemoryState::default();
        memory
            .remember_with_metadata(
                "stop using tmux",
                "behaviorRule",
                "everyone",
                true,
                "",
                Some(json!({
                    "source":"ownerStated",
                    "status":"active",
                    "scope":"team",
                    "provenance":[{"quote":"stop using tmux","at":1}],
                })),
            )
            .unwrap();
        for index in 0..12 {
            let fact = memory
                .remember(
                    &format!("thread fact {index}"),
                    "fact",
                    "chat",
                    false,
                    "ada",
                )
                .unwrap();
            let fact = memory
                .facts
                .iter_mut()
                .find(|candidate| candidate.id == fact.id)
                .unwrap();
            fact.thread_id = Some("group-one".into());
        }
        memory
            .remember("ordinary shared fact", "fact", "chat", true, "")
            .unwrap();
        let private = memory
            .remember("private marble detail", "fact", "chat", true, "ada")
            .unwrap();
        let instructions = memory.turn_instructions("ada", Some("group-one"), true, "");
        assert!(instructions.contains("stop using tmux"), "{instructions}");
        assert!(
            !instructions.contains("ordinary shared fact"),
            "{instructions}"
        );
        assert!(!instructions.contains(&private.text), "{instructions}");
    }

    #[test]
    fn private_facts_require_thread_consent_and_expired_items_cannot_be_restored() {
        let mut memory = MemoryState::default();
        let fact = memory
            .remember(
                "Private project details",
                "fact",
                "private-chat",
                false,
                "ada",
            )
            .unwrap();
        assert!(
            !memory
                .turn_instructions("ada", Some("group-one"), true, "")
                .contains(&fact.text)
        );
        memory.ask_consent("ada", "group-one", "task");
        let consent = memory.consent_requests[0].id.clone();
        assert!(memory.resolve_consent(&consent, Some(&fact.id)));
        assert!(
            memory
                .turn_instructions("ada", Some("group-one"), true, "")
                .contains(&fact.text)
        );
        assert!(
            !memory
                .turn_instructions("ada", Some("group-two"), true, "")
                .contains(&fact.text)
        );
        assert!(
            !memory
                .turn_instructions("dietrich", Some("group-one"), true, "")
                .contains(&fact.text)
        );
        memory
            .update(&fact.id, "Edited private project details", "fact")
            .unwrap();
        assert!(
            !memory
                .turn_instructions("ada", Some("group-one"), true, "")
                .contains("Edited private project details")
        );
        assert!(memory.delete(&fact.id));
        let deleted_at = memory.recently_deleted[0].deleted_at;
        memory.expire_deleted(deleted_at + RETENTION_MS - 1);
        assert_eq!(memory.recently_deleted.len(), 1);
        memory.expire_deleted(deleted_at + RETENTION_MS);
        assert!(!memory.restore(&fact.id));
    }

    #[test]
    fn ticket_sessions_are_shared_memory_contexts() {
        let mut memory = MemoryState::default();
        let conversation = crate::everyone::ticket_session_id("ada", "group-one");
        memory.apply_agent_action(
            AgentKnowledgeAction::AskToShare,
            KnowledgeTurn {
                owner: "ada",
                conversation: &conversation,
                thread: Some("group-one"),
                task_id: "task-1",
                source_entry_id: None,
                recipient: None,
            },
        );
        assert_eq!(memory.consent_requests.len(), 1);
        assert_eq!(memory.consent_requests[0].thread_id, "group-one");
    }

    #[test]
    fn shared_thread_search_cannot_reveal_private_memories() {
        let mut memory = MemoryState::default();
        let private = memory
            .remember(
                "Confidential cobalt detail",
                "fact",
                "private-chat",
                false,
                "ada",
            )
            .unwrap();
        let thread_fact = memory
            .remember(
                "Thread-local project detail",
                "fact",
                "shared-chat",
                false,
                "ada",
            )
            .unwrap();
        memory
            .facts
            .iter_mut()
            .find(|fact| fact.id == thread_fact.id)
            .unwrap()
            .thread_id = Some("group-one".into());
        let shared = memory
            .remember("Public orange fact", "fact", "shared-chat", true, "ada")
            .unwrap();
        memory
            .facts
            .iter_mut()
            .find(|fact| fact.id == shared.id)
            .unwrap()
            .shared = true;

        let search = |memory: &MemoryState, query: &str| {
            memory.search(query, &[], Some("ada"), 10, Some("group-one"), true)
        };
        assert!(search(&memory, "Confidential cobalt").is_empty());
        assert_eq!(search(&memory, "Thread-local project").len(), 1);
        assert_eq!(search(&memory, "Public orange").len(), 1);

        memory.ask_consent("ada", "group-one", "task");
        let consent = memory.consent_requests[0].id.clone();
        assert!(memory.resolve_consent(&consent, Some(&private.id)));
        assert_eq!(search(&memory, "Confidential cobalt").len(), 1);
        assert!(
            memory
                .search(
                    "Confidential cobalt",
                    &[],
                    Some("ada"),
                    10,
                    Some("group-two"),
                    true,
                )
                .is_empty()
        );
        // Outside a shared room, recall keeps the owner's normal private memory access.
        assert_eq!(
            memory
                .search("Confidential cobalt", &[], Some("ada"), 10, None, false)
                .len(),
            1
        );
    }

    #[test]
    fn behavior_rules_lead_bounded_memory_context_newest_first() {
        let mut memory = MemoryState::default();
        for index in 0..20 {
            memory
                .remember(
                    &format!("ordinary fact {index} {}", "x".repeat(140)),
                    "fact",
                    "c1",
                    true,
                    "",
                )
                .unwrap();
        }
        memory
            .remember("stop using tmux", "behaviorRule", "c1", true, "marble")
            .unwrap();
        memory
            .remember("never fucking skim", "behaviorRule", "c1", true, "marble")
            .unwrap();
        let block = memory.context_block_for("marble").unwrap();
        let tmux = block.find("stop using tmux").unwrap();
        let skim = block.find("never fucking skim").unwrap();
        assert!(skim < tmux, "{block}");
        assert!(block.find("behaviorRule").unwrap() < block.find("ordinary fact 0").unwrap());
    }

    #[test]
    fn memory_is_carried_into_a_turn_as_context() {
        let mut memory = MemoryState::default();
        assert!(memory.context_block_for("marble").is_none());
        memory
            .remember("my name is Azhar", "role", "c1", true, "")
            .unwrap();
        let block = memory.context_block_for("marble").unwrap();
        assert!(block.contains("role: my name is Azhar"));
        memory.note_use("marble");
        assert_eq!(memory.facts[0].uses, 1);
        assert_eq!(memory.document()["count"], json!(1));
    }

    #[test]
    fn legacy_documents_decode_with_empty_memory() {
        let memory: MemoryState = serde_json::from_str("{}").unwrap();
        assert!(memory.is_empty());
        assert_eq!(memory.document()["limit"], json!(MEMORY_LIMIT));
    }
}
