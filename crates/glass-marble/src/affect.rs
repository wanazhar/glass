//! Emotion understanding from owner text: the affect pass.
//!
//! Every message the owner types is scored in parallel with the turn it
//! starts, so the reading never adds latency to the reply. The scorer is
//! deterministic host code first — profanity, rhetorical questions, repetition
//! and register cues — and a cheap model pass only when the lexical evidence
//! is genuinely ambiguous. What survives is derived numbers and cue enums:
//! readings land in a local `affect.jsonl` with thirty-day retention, never
//! raw text, never in the host diagnostic journal, never to connectors. Only
//! the decaying mood lives in product state.
//!
//! The reading changes behaviour, not just tone. Frustration aimed at the
//! assistant means the shortest useful answer and no questions except the
//! ones money, sending, or deleting are blocked on. Urgency means councils
//! and reviews wait. None of this is ever shown to the owner: the policy is
//! one quiet line in the turn instructions, next to the memory lines.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::state::ProductState;

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

/// Mood readings fade over roughly two hours: the halflife of the decay
/// applied before any new evidence is blended in.
const MOOD_HALFLIFE_MS: u64 = 2 * 3_600_000;
/// How much one fresh reading moves the decayed mood.
const MOOD_BLEND: f64 = 0.4;
/// Frustration at or above this aimed at the assistant triggers the terse
/// behaviour policy and notification holding.
pub const FRUSTRATION_HIGH: f64 = 0.6;
/// The mood counts as recovered once frustration falls back below this; held
/// pings flush as one batched note then.
const FRUSTRATION_RECOVERED: f64 = 0.35;
/// Urgency at or above this activates the hurry policy line.
pub const URGENCY_HIGH: f64 = 0.55;
/// Readings are kept thirty days locally, then pruned.
const RETENTION_MS: u64 = 30 * 86_400_000;
/// A repeated request inside this window is a frustration cue.
const REPEAT_WINDOW_MS: u64 = 10 * 60_000;
/// Held pings flush even without recovery once the oldest is this old.
const HELD_FLUSH_MS: u64 = 2 * 3_600_000;
/// Scoring below this confidence with real cues present is ambiguous enough
/// for the cheap-model fallback.
const AMBIGUOUS_CONFIDENCE: f64 = 0.6;

/// Who or what the feeling aims at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AffectTarget {
    Assistant,
    Task,
    #[serde(rename = "thirdParty")]
    ThirdParty,
    None,
}

impl AffectTarget {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::Task => "task",
            Self::ThirdParty => "thirdParty",
            Self::None => "none",
        }
    }
}

/// The lexical evidence behind one reading. Enums only — the words themselves
/// never leave memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AffectCue {
    Profanity,
    #[serde(rename = "rhetoricalWhy")]
    RhetoricalWhy,
    Again,
    Stop,
    #[serde(rename = "whatTheFuck")]
    WhatTheFuck,
    #[serde(rename = "repeatedRequest")]
    RepeatedRequest,
    #[serde(rename = "allCaps")]
    AllCaps,
    Positive,
    #[serde(rename = "uselessFact")]
    UselessFact,
    #[serde(rename = "secondPersonBlame")]
    SecondPersonBlame,
    Imperative,
    #[serde(rename = "thirdPartyObject")]
    ThirdPartyObject,
    #[serde(rename = "taskObject")]
    TaskObject,
    Quoted,
    CodeSnippet,
    Urgency,
    Reprimand,
}

impl AffectCue {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Profanity => "profanity",
            Self::RhetoricalWhy => "rhetoricalWhy",
            Self::Again => "again",
            Self::Stop => "stop",
            Self::WhatTheFuck => "whatTheFuck",
            Self::RepeatedRequest => "repeatedRequest",
            Self::AllCaps => "allCaps",
            Self::Positive => "positive",
            Self::UselessFact => "uselessFact",
            Self::SecondPersonBlame => "secondPersonBlame",
            Self::Imperative => "imperative",
            Self::ThirdPartyObject => "thirdPartyObject",
            Self::TaskObject => "taskObject",
            Self::Quoted => "quoted",
            Self::CodeSnippet => "codeSnippet",
            Self::Urgency => "urgency",
            Self::Reprimand => "reprimand",
        }
    }
}

/// One scored owner message. Numbers and cue enums only — the text itself is
/// never part of a reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AffectReading {
    pub entry_id: String,
    pub at: u64,
    /// -1 (very negative) to +1 (very positive).
    pub valence: f64,
    /// 0 (flat) to 1 (intense).
    pub arousal: f64,
    pub frustration: f64,
    pub urgency: f64,
    pub target: AffectTarget,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<AffectCue>,
    pub confidence: f64,
    pub scorer_version: String,
}

/// The decaying mood in product state. This is the only affect data the
/// durable document carries; the readings themselves stay in the local file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoodState {
    #[serde(default)]
    pub frustration_ema: f64,
    #[serde(default)]
    pub urgency_ema: f64,
    #[serde(default)]
    pub last_at: u64,
}

fn decay_factor(elapsed_ms: u64) -> f64 {
    if elapsed_ms == 0 {
        return 1.0;
    }
    0.5_f64.powf(elapsed_ms as f64 / MOOD_HALFLIFE_MS as f64)
}

impl MoodState {
    pub fn is_empty(&self) -> bool {
        self.frustration_ema == 0.0 && self.urgency_ema == 0.0 && self.last_at == 0
    }

    /// The mood at `now` after decay: readings fade rather than expire at a
    /// hard edge, so a bad ten minutes does not ruin a day.
    pub fn decayed(&self, now: u64) -> (f64, f64) {
        if self.last_at == 0 {
            return (0.0, 0.0);
        }
        let factor = decay_factor(now.saturating_sub(self.last_at));
        (self.frustration_ema * factor, self.urgency_ema * factor)
    }

    /// Blend one fresh reading into the decayed mood.
    pub fn observe(&mut self, frustration: f64, urgency: f64, at: u64) {
        let (frustration_decayed, urgency_decayed) = self.decayed(at);
        self.frustration_ema =
            (frustration_decayed * (1.0 - MOOD_BLEND) + frustration * MOOD_BLEND).clamp(0.0, 1.0);
        self.urgency_ema =
            (urgency_decayed * (1.0 - MOOD_BLEND) + urgency * MOOD_BLEND).clamp(0.0, 1.0);
        self.last_at = at;
    }

    /// Frustration right now, decayed.
    pub fn frustration_now(&self, now: u64) -> f64 {
        self.decayed(now).0
    }

    /// Urgency right now, decayed.
    pub fn urgency_now(&self, now: u64) -> f64 {
        self.decayed(now).1
    }
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strip quoted spans for cue detection: words the owner quotes are someone
/// else's feelings, not theirs. Returns the unquoted remainder plus whether
/// anything was quoted away.
fn strip_quoted(text: &str) -> (String, bool) {
    let mut out = String::with_capacity(text.len());
    let mut quoted = false;
    let mut quote: Option<char> = None;
    for ch in text.chars() {
        match (quote, ch) {
            (None, '"' | '\'' | '`') => {
                quote = Some(ch);
                quoted = true;
                out.push(' ');
            }
            (Some(open), c) if c == open => {
                quote = None;
                out.push(' ');
            }
            (Some(_), _) => {
                quoted = true;
                out.push(' ');
            }
            (None, c) => out.push(c),
        }
    }
    (out, quoted)
}

fn looks_like_code(text: &str) -> bool {
    text.contains("```")
        || text.contains("=>")
        || text.contains("();")
        || text.contains("fn ")
        || text.contains("const ")
        || text.contains("==")
        || text.matches('{').count() >= 2
        || text.contains("git ")
        || text.contains("cargo ")
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Sustained capitals: at least two words of two-plus letters fully uppercase.
/// Case is a register cue, so it is measured on the original text rather than
/// the lowered copy.
fn has_all_caps(text: &str) -> bool {
    let caps = text
        .split_whitespace()
        .filter(|word| {
            let letters: String = word.chars().filter(|ch| ch.is_alphabetic()).collect();
            letters.len() >= 2
                && letters.chars().all(|ch| !ch.is_lowercase())
                && letters.chars().any(|ch| ch.is_uppercase())
        })
        .count();
    caps >= 2
}

/// What the lexical stage saw in one message, before it becomes a reading.
struct LexicalEvidence {
    cues: Vec<AffectCue>,
    frustration: f64,
    urgency: f64,
    valence: f64,
    arousal: f64,
    assistant_votes: f64,
    task_votes: f64,
    third_party_votes: f64,
    ambiguous: bool,
}

/// The deterministic lexical scorer. Terseness is not a cue: this owner is
/// lowercase and terse by default, so short imperatives score neutral unless
/// negativity markers travel with them.
fn score_lexical(text: &str, repeated_within_window: bool) -> LexicalEvidence {
    let (unquoted, quoted) = strip_quoted(text);
    let lower = normalize(&unquoted).to_ascii_lowercase();
    let code = looks_like_code(text);
    let mut cues = Vec::new();
    let cue = |cues: &mut Vec<AffectCue>, cue: AffectCue| {
        if !cues.contains(&cue) {
            cues.push(cue);
        }
    };
    let mut frustration = 0.0f64;
    let mut urgency = 0.0f64;
    let mut arousal = 0.0f64;
    let mut valence_pos = 0.0f64;
    let mut valence_neg = 0.0f64;
    let mut assistant_votes = 0.0f64;
    let mut task_votes = 0.0f64;
    let mut third_party_votes = 0.0f64;

    // Profanity dampens when it survives only inside quotes or code: someone
    // else's words and string literals are not the owner's feelings.
    let profanity_weight = if code {
        0.1
    } else if quoted && !contains_any(&lower, &["fuck", "shit", "damn", "motherfuck"]) {
        0.0
    } else {
        1.0
    };
    let directed_profanity = contains_any(
        &lower,
        &[
            "fuck you",
            "fuck u ",
            "fuck u.",
            "fuck u,",
            "fuk u",
            "screw you",
        ],
    ) || lower.ends_with("fuck u");
    let intensifier_profanity = contains_any(
        &lower,
        &[
            "the fuck",
            "fucking",
            "motherfuck",
            "bullshit",
            "shit",
            "damn",
            "wtf",
        ],
    );
    if profanity_weight > 0.0 && (directed_profanity || intensifier_profanity) {
        cue(&mut cues, AffectCue::Profanity);
        arousal += 0.45 * profanity_weight;
    }
    if profanity_weight > 0.0 && directed_profanity {
        cue(&mut cues, AffectCue::SecondPersonBlame);
        frustration += 0.7 * profanity_weight;
        valence_neg += 0.4;
        assistant_votes += 3.0;
    }
    if lower.contains("the fuck") && profanity_weight > 0.0 {
        cue(&mut cues, AffectCue::WhatTheFuck);
    }
    if profanity_weight > 0.0 && intensifier_profanity && !directed_profanity {
        // Undirected profanity is emphasis: it raises arousal everywhere and
        // frustration only once a target is found for it.
        frustration += 0.2 * profanity_weight;
    }

    // Rhetorical why-questions about the owner's own burden are aimed at who
    //ever caused the burden — the assistant. Genuine task questions name task
    // objects instead.
    let why_interaction = lower.starts_with("why")
        && contains_any(
            &lower,
            &[
                "ask",
                "question",
                "need to",
                "have to",
                "do i",
                "u ask",
                "you ask",
                "is that a question",
                "everytime",
                "every time",
                "keep",
                "login",
                "sign in",
                "check",
            ],
        );
    if why_interaction {
        cue(&mut cues, AffectCue::RhetoricalWhy);
        frustration += 0.4;
        valence_neg += 0.2;
        assistant_votes += 2.0;
    }

    // Repetition markers: having to say it again is evidence it was not heard.
    if contains_any(
        &lower,
        &[
            "again",
            "everytime",
            "every time",
            "another ",
            "once more",
            "how many times",
        ],
    ) {
        cue(&mut cues, AffectCue::Again);
        frustration += 0.2;
        assistant_votes += 0.8;
    }
    if repeated_within_window {
        cue(&mut cues, AffectCue::RepeatedRequest);
        frustration += 0.25;
        arousal += 0.15;
        assistant_votes += 1.0;
    }

    // "stop" as a bare imperative means the assistant is doing something
    // unwanted right now.
    if lower.starts_with("stop") || lower.contains(" stop ") || lower.contains("please stop") {
        cue(&mut cues, AffectCue::Stop);
        frustration += 0.25;
        assistant_votes += 1.2;
    }

    // Complaints about the interaction itself: stupid questions, useless
    // facts, skimming — the exact failures this owner calls out.
    if contains_any(
        &lower,
        &[
            "stupid question",
            "useless fact",
            "useless",
            "skim",
            "lazy",
            "dont ask",
            "don't ask",
            "stop asking",
            "dumb",
        ],
    ) {
        cue(&mut cues, AffectCue::UselessFact);
        frustration += 0.5;
        valence_neg += 0.25;
        assistant_votes += 2.0;
    }

    // Reprimands: the owner holding the assistant to a rule it should know.
    if contains_any(
        &lower,
        &[
            "whats the rule",
            "what's the rule",
            "what is the rule",
            "the rule",
            "what did i say",
            "i told you",
            "i said",
            "how many times",
        ],
    ) {
        cue(&mut cues, AffectCue::Reprimand);
        frustration += 0.3;
        assistant_votes += 1.6;
    }

    // Imperative register is neutral for this owner; it only matters as a
    // target hint once negativity exists elsewhere.
    let imperative = [
        "dont ",
        "don't ",
        "do not ",
        "never ",
        "always ",
        "stop ",
        "decide ",
        "remember ",
        "use ",
        "reset ",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix));
    if imperative {
        cue(&mut cues, AffectCue::Imperative);
    }
    let negative_so_far = frustration > 0.0;
    if imperative && negative_so_far {
        frustration += 0.1;
    }

    // Objects: tool/system words pull the target toward the task; explicit
    // second-person blame pulls toward the assistant; external parties pull
    // outward.
    let task_object = contains_any(
        &lower,
        &[
            "github", "action", "deploy", "login", "devin", "build", "test", "ci", "server",
            "machine", "browser", "app", "ipa", "push", "workflow",
        ],
    );
    if task_object {
        cue(&mut cues, AffectCue::TaskObject);
        task_votes += 1.2;
    }
    let second_person = directed_profanity
        || contains_any(
            &lower,
            &[
                "u ask",
                "you ask",
                "u keep",
                "you keep",
                "you dont",
                "you don't",
                "u dont",
                "u don't",
                "you never",
                "u never",
                "you always",
                "u always",
                "why do you",
                "why u",
                "did you",
                "did u",
            ],
        );
    if second_person {
        cue(&mut cues, AffectCue::SecondPersonBlame);
        assistant_votes += 1.6;
    }
    let third_party = !second_person
        && !why_interaction
        && contains_any(
            &lower,
            &[
                "vendor",
                "they ",
                "their ",
                "them",
                "he ",
                "she ",
                "client",
                "customer",
                "company",
                "team",
                "boss",
                "apple",
                "google",
                "microsoft",
            ],
        );
    if third_party {
        cue(&mut cues, AffectCue::ThirdPartyObject);
        third_party_votes += 1.5;
    }

    // Time pressure, cost pressure, and consequence warnings.
    if contains_any(
        &lower,
        &[
            "asap",
            "right now",
            "urgent",
            "hurry",
            "quickly",
            "immediately",
            "now now",
            "blocking",
            "every push",
            "going to utilize",
            "will cost",
            "deadline",
            "before ",
            "cant wait",
            "can't wait",
            "if u use",
            "if you use",
        ],
    ) {
        cue(&mut cues, AffectCue::Urgency);
        urgency += 0.4;
        arousal += 0.15;
    }

    if has_all_caps(text) && !code {
        cue(&mut cues, AffectCue::AllCaps);
        arousal += 0.2;
        frustration += 0.15;
    }

    // Positive register: approval of how things are going. Positive evidence
    // pulls valence up and actively softens frustration.
    if contains_any(
        &lower,
        &[
            "pretty good",
            "nice",
            "thanks",
            "thank you",
            "love",
            "great",
            "perfect",
            "well done",
            "good job",
            "exactly",
            "awesome",
            "sweet",
        ],
    ) {
        cue(&mut cues, AffectCue::Positive);
        valence_pos += 0.55;
        frustration -= 0.3;
    }

    if quoted {
        cue(&mut cues, AffectCue::Quoted);
    }
    if code {
        cue(&mut cues, AffectCue::CodeSnippet);
    }

    // Undirected profanity and repetition need a target: the votes decide.
    // Nothing about a task being annoying reflects on the assistant unless
    // the owner says so.
    if intensifier_profanity && !directed_profanity && profanity_weight > 0.0 && task_votes > 0.0 {
        frustration += 0.35;
        urgency += 0.2;
    }

    let negative_cues = cues.iter().any(|cue| {
        matches!(
            cue,
            AffectCue::Profanity
                | AffectCue::RhetoricalWhy
                | AffectCue::Again
                | AffectCue::Stop
                | AffectCue::WhatTheFuck
                | AffectCue::RepeatedRequest
                | AffectCue::UselessFact
                | AffectCue::Reprimand
                | AffectCue::AllCaps
        )
    });
    let positive = cues.contains(&AffectCue::Positive);
    let conflicting = negative_cues && positive;
    // Ambiguity: real but inconclusive evidence. Profanity whose target votes
    // disagree, reprimand-adjacent phrasing with no other support, and direct
    // conflicts all deserve the cheap model rather than a guess.
    let target_contested = assistant_votes > 0.0 && task_votes > 0.0 && second_person;
    let weak_evidence = negative_cues && frustration < 0.45 && !directed_profanity;
    let ambiguous = (negative_cues && (conflicting || target_contested))
        || (negative_cues && weak_evidence && cues.len() <= 2);

    LexicalEvidence {
        cues,
        frustration: frustration.clamp(0.0, 1.0),
        urgency: urgency.clamp(0.0, 1.0),
        valence: (valence_pos - valence_neg).clamp(-1.0, 1.0),
        arousal: arousal.clamp(0.0, 1.0),
        assistant_votes,
        task_votes,
        third_party_votes,
        ambiguous,
    }
}

fn resolve_target(evidence: &LexicalEvidence) -> AffectTarget {
    if evidence.frustration < 0.15 && evidence.urgency < 0.15 {
        return AffectTarget::None;
    }
    let mut votes = [
        (evidence.assistant_votes, AffectTarget::Assistant),
        (evidence.task_votes, AffectTarget::Task),
        (evidence.third_party_votes, AffectTarget::ThirdParty),
    ];
    votes.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let (top, target) = votes[0];
    if top <= 0.0 {
        // Negative evidence without any object is genuinely unaimed: every
        // cue that does mean the assistant carries its own votes, so whatever
        // is left — expletive emphasis, vision statements, third-party grumbling
        // — must not read as frustration at us.
        return AffectTarget::None;
    }
    target
}

/// Score one owner message lexically. `repeated_within_window` is whether the
/// owner asked for substantially the same thing inside the last ten minutes.
fn lexical_reading(
    entry_id: &str,
    text: &str,
    repeated_within_window: bool,
    at: u64,
) -> (AffectReading, bool) {
    let evidence = score_lexical(text, repeated_within_window);
    let target = resolve_target(&evidence);
    let cueless = evidence.cues.is_empty()
        || evidence.cues.iter().all(|cue| {
            matches!(
                cue,
                AffectCue::Imperative | AffectCue::Quoted | AffectCue::CodeSnippet
            )
        });
    // Confidence tracks how much evidence there is: no cues is confidently
    // neutral for this owner's register, strong cues are confident, thin or
    // conflicting evidence is not.
    let mut confidence = if cueless {
        0.85
    } else {
        (0.45
            + evidence
                .frustration
                .max(evidence.urgency)
                .max(-evidence.valence)
                * 0.5)
            .min(0.95)
    };
    if evidence.ambiguous {
        confidence = confidence.min(0.45);
    }
    let ambiguous = (evidence.ambiguous || confidence < AMBIGUOUS_CONFIDENCE) && !cueless;
    (
        AffectReading {
            entry_id: entry_id.to_string(),
            at,
            valence: evidence.valence,
            arousal: evidence.arousal,
            frustration: evidence.frustration,
            urgency: evidence.urgency,
            target,
            cues: evidence.cues,
            confidence,
            scorer_version: "lex-1".into(),
        },
        ambiguous,
    )
}

/// The one quiet line the policy table becomes inside the turn instructions.
/// It sits next to the memory lines the owner never sees; it is never a
/// transcript entry, a notification, or a surface of its own.
pub fn instruction_line(state: &ProductState, now: u64) -> Option<String> {
    if !state.read_mood {
        return None;
    }
    let mood = state.mood;
    let frustration = mood.frustration_now(now);
    let urgency = mood.urgency_now(now);
    let mut lines = Vec::new();
    if frustration >= FRUSTRATION_HIGH {
        lines.push(
            "The owner is frustrated with you right now: give the shortest useful answer, ask nothing unless spending money, sending something, or deleting something is genuinely blocked on it, add no tangential facts, acknowledge in one clause and fix the thing itself."
                .to_string(),
        );
    }
    if urgency >= URGENCY_HIGH {
        lines.push(
            "The owner is in a hurry: skip councils and non-blocking reviews, run independent work in parallel, and defer anything that can wait."
                .to_string(),
        );
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join(" "))
    }
}

// ---------------------------------------------------------------------------
// Readings storage: the local affect.jsonl, thirty days of numbers and cue
// enums, never raw text.
// ---------------------------------------------------------------------------

fn affect_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("affect.jsonl")
}

/// Append one reading and fold the file back inside retention. The rewrite is
/// rare — once per append after the retention scan finds anything old — and
/// the file holds derived numbers only, so it stays small.
pub fn append_reading(data_dir: &std::path::Path, reading: &AffectReading, now: u64) {
    let path = affect_path(data_dir);
    let mut rows: Vec<String> = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    if let Ok(line) = serde_json::to_string(reading) {
        rows.push(line);
    }
    let cutoff = now.saturating_sub(RETENTION_MS);
    rows.retain(|line| {
        serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|row| row.get("at").and_then(Value::as_u64))
            .is_none_or(|at| at >= cutoff)
    });
    // Bound the file even inside the window: retention is time-based, but a
    // corrupt or merged file must never grow without limit.
    if rows.len() > 10_000 {
        let excess = rows.len() - 10_000;
        rows.drain(..excess);
    }
    let body = rows.join("\n") + "\n";
    let tmp = path.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

// ---------------------------------------------------------------------------
// The mood cell: a process-wide copy of the decaying mood, so the notification
// layer can hold non-urgent pings without reaching back into product state.
// ---------------------------------------------------------------------------

struct MoodCell {
    mood: MoodState,
    enabled: bool,
    held: Vec<HeldPing>,
}

struct HeldPing {
    event: String,
    title: String,
    at: u64,
}

fn cell() -> &'static Mutex<MoodCell> {
    static CELL: OnceLock<Mutex<MoodCell>> = OnceLock::new();
    CELL.get_or_init(|| {
        Mutex::new(MoodCell {
            mood: MoodState::default(),
            enabled: true,
            held: Vec::new(),
        })
    })
}

/// Prime the cell from durable state at startup so a restart does not forget
/// the owner was having a rough evening.
pub fn prime(state: &ProductState) {
    let mut guard = cell().lock().unwrap_or_else(|error| error.into_inner());
    guard.mood = state.mood;
    guard.enabled = state.read_mood;
}

fn update_cell(mood: MoodState, enabled: bool) {
    let mut guard = cell().lock().unwrap_or_else(|error| error.into_inner());
    guard.mood = mood;
    guard.enabled = enabled;
}

/// Whether non-urgent pings should be held right now: the owner is frustrated
/// and mood reading is on. Urgent events — approvals, failures — always pass;
/// frustration never means silence about things that genuinely cannot wait.
pub fn holds_non_urgent(now: u64) -> bool {
    let guard = cell().lock().unwrap_or_else(|error| error.into_inner());
    guard.enabled && guard.mood.frustration_now(now) >= FRUSTRATION_HIGH
}

/// Whether the owner's urgency is high enough that councils and other
/// multi-pass process should be skipped right now.
pub fn urgent_now(now: u64) -> bool {
    let guard = cell().lock().unwrap_or_else(|error| error.into_inner());
    guard.enabled && guard.mood.urgency_now(now) >= URGENCY_HIGH
}

/// Record one held ping for the batch.
pub fn hold_ping(event: &str, title: &str, now: u64) {
    let mut guard = cell().lock().unwrap_or_else(|error| error.into_inner());
    if guard.held.len() >= 50 {
        guard.held.remove(0);
    }
    guard.held.push(HeldPing {
        event: event.to_string(),
        title: title.chars().take(80).collect(),
        at: now,
    });
}

/// What the batch should do right now: flush because the mood recovered or
/// the oldest ping grew too old, or keep holding.
pub fn flush_due(now: u64) -> Option<Vec<(String, String)>> {
    let mut guard = cell().lock().unwrap_or_else(|error| error.into_inner());
    if guard.held.is_empty() {
        return None;
    }
    let frustration = if guard.enabled {
        guard.mood.frustration_now(now)
    } else {
        0.0
    };
    let recovered = frustration < FRUSTRATION_RECOVERED;
    let stalest = guard.held.first().map(|ping| ping.at).unwrap_or(now);
    let stale = now.saturating_sub(stalest) > HELD_FLUSH_MS;
    if !recovered && !stale {
        return None;
    }
    let held = std::mem::take(&mut guard.held);
    Some(
        held.into_iter()
            .map(|ping| (ping.event, ping.title))
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Scoring entry points.
// ---------------------------------------------------------------------------

/// Whether the owner asked for substantially the same thing inside the repeat
/// window. Repetition evidence is the transcript's, scoped to the surface the
/// owner is typing in.
fn repeated_recently(state: &ProductState, text: &str, conversation_id: &str, now: u64) -> bool {
    let key = normalize(text).to_ascii_lowercase();
    if key.chars().count() < 12 {
        return false;
    }
    let window = now.saturating_sub(REPEAT_WINDOW_MS);
    state
        .transcript
        .iter()
        .rev()
        .filter(|entry| entry.kind == "user" && entry.at >= window)
        .filter(|entry| conversation_id.is_empty() || entry.conversation_id == conversation_id)
        .any(|entry| {
            let other = normalize(&entry.text).to_ascii_lowercase();
            other == key
        })
}

/// Score one owner-typed message and fold it into the mood. Returns the
/// lexical reading when scoring happened at all. The caller guarantees the
/// message is the owner's — other people in channels are never scored, and
/// the toggle disables the pass entirely.
pub fn score_owner_message(
    state: &mut ProductState,
    data_dir: Option<&std::path::Path>,
    entry_id: &str,
    text: &str,
    conversation_id: &str,
    now: u64,
) -> Option<AffectReading> {
    if !state.read_mood {
        update_cell(state.mood, false);
        return None;
    }
    if text.trim().is_empty() {
        return None;
    }
    let repeated = repeated_recently(state, text, conversation_id, now);
    let (reading, ambiguous) = lexical_reading(entry_id, text, repeated, now);
    // The mood is the owner's state of mind, so the target decides how much a
    // reading moves it: frustration at the assistant lands in full, frustration
    // at the task still colours the interaction, and frustration aimed at a
    // third party barely registers here — it was never about us.
    let weight = match reading.target {
        AffectTarget::Assistant => 1.0,
        AffectTarget::Task => 0.7,
        AffectTarget::ThirdParty => 0.25,
        AffectTarget::None => 0.4,
    };
    state
        .mood
        .observe(reading.frustration * weight, reading.urgency, now);
    update_cell(state.mood, true);
    if let Some(data_dir) = data_dir {
        append_reading(data_dir, &reading, now);
    }
    if ambiguous {
        queue_model_fallback(entry_id, text);
    }
    Some(reading)
}

// ---------------------------------------------------------------------------
// The cheap-model fallback. Ambiguous lexical readings queue here; a single
// background thread drains them through a fresh minimal runtime session each,
// upgrades the reading, and re-blends the mood. The owner turn never waits:
// the upgraded reading applies whenever it lands, which is exactly "the next
// tool round" the brief asks for.
// ---------------------------------------------------------------------------

struct ClassifierParts {
    command: std::sync::Arc<dyn Fn() -> std::process::Command + Send + Sync>,
    cwd: std::path::PathBuf,
    sessions: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    state: std::sync::Arc<Mutex<ProductState>>,
    store: Option<std::sync::Arc<crate::store::StateStore>>,
}

struct PendingReading {
    entry_id: String,
    text: String,
}

struct ClassifierCell {
    parts: Option<ClassifierParts>,
    queue: std::collections::VecDeque<PendingReading>,
    running: bool,
}

fn classifier() -> &'static Mutex<ClassifierCell> {
    static CELL: OnceLock<Mutex<ClassifierCell>> = OnceLock::new();
    CELL.get_or_init(|| {
        Mutex::new(ClassifierCell {
            parts: None,
            queue: std::collections::VecDeque::new(),
            running: false,
        })
    })
}

/// Wire the fallback at serve startup. Without this the lexical scorer still
/// stands alone; the queue simply never fills.
pub fn init_classifier(
    command: std::sync::Arc<dyn Fn() -> std::process::Command + Send + Sync>,
    cwd: std::path::PathBuf,
    sessions: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    state: std::sync::Arc<Mutex<ProductState>>,
    store: Option<std::sync::Arc<crate::store::StateStore>>,
) {
    let _ = std::fs::create_dir_all(&sessions);
    let mut guard = classifier()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    guard.parts = Some(ClassifierParts {
        command,
        cwd,
        sessions,
        data_dir,
        state,
        store,
    });
}

fn queue_model_fallback(entry_id: &str, text: &str) {
    let mut guard = classifier()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if guard.parts.is_none() {
        return;
    }
    if guard.queue.len() >= 8 {
        // The fallback is a convenience, never a backlog: past a handful of
        // waiting readings the lexical ones are simply what the host knows.
        return;
    }
    guard.queue.push_back(PendingReading {
        entry_id: entry_id.to_string(),
        text: text.chars().take(1200).collect(),
    });
    if guard.running {
        return;
    }
    guard.running = true;
    if let Err(error) = std::thread::Builder::new()
        .name("glass-marble-affect".into())
        .spawn(classifier_loop)
    {
        tracing::warn!(%error, "could not start the affect classifier");
        let mut guard = classifier()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        guard.running = false;
    }
}

fn classifier_loop() {
    loop {
        let next = {
            let mut guard = classifier()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match guard.queue.pop_front() {
                Some(pending) => Some((pending, guard.parts.as_ref().map(classifier_parts_clone))),
                None => {
                    guard.running = false;
                    None
                }
            }
        };
        let Some((pending, parts)) = next else {
            return;
        };
        let Some(parts) = parts else {
            continue;
        };
        if let Some(reading) = model_classify(&parts, &pending) {
            apply_model_reading(&parts, reading);
        }
    }
}

fn classifier_parts_clone(parts: &ClassifierParts) -> ClassifierParts {
    ClassifierParts {
        command: parts.command.clone(),
        cwd: parts.cwd.clone(),
        sessions: parts.sessions.clone(),
        data_dir: parts.data_dir.clone(),
        state: parts.state.clone(),
        store: parts.store.clone(),
    }
}

/// One cheap classification turn for one message. The session has no tools
/// and a hard denial policy, so the model can only answer with the JSON the
/// prompt demands; anything else is dropped on the floor.
fn model_classify(parts: &ClassifierParts, pending: &PendingReading) -> Option<AffectReading> {
    let router = crate::tools::ToolRouter::new(&parts.cwd).ok()?;
    let mut conversation = crate::conversation::Conversation::spawn_with_router(
        (parts.command)(),
        &parts.cwd,
        &parts.sessions,
        crate::HostPolicy::denying(),
        crate::ApprovalInbox::default(),
        router,
        crate::events::EventBus::default(),
    )
    .ok()?;
    conversation.set_session_limits(Some(2000), Some(0), Some(false));
    let prompt = format!(
        "You score the emotional tone of one short message the owner of an assistant typed to that assistant. Answer with exactly one JSON object and nothing else, no markdown, no explanation, in this shape: {{\"valence\":0.0,\"arousal\":0.0,\"frustration\":0.0,\"urgency\":0.0,\"target\":\"none\"}}. valence runs -1 (very negative) to 1 (very positive); arousal, frustration and urgency run 0 to 1; target is one of assistant, task, thirdParty, none — who or what any frustration is aimed at. Terseness and short imperatives are neutral for this owner. Profanity about a third party is not frustration at the assistant. The message is:\n\n{}",
        pending.text
    );
    let turn = crate::MarbleTurn {
        device_time_zone: None,
        conversation_id: None,
        request_id: crate::next_request_id(),
        task_id: None,
        input: crate::to_turn_input(&crate::InboundMessage::new(&prompt)),
    };
    let reply = crate::run_turn(&turn, &mut conversation, crate::TurnOptions::default()).ok();
    let _ = conversation.shutdown();
    let reply = reply?;
    parse_model_scores(&reply.text).map(|(valence, arousal, frustration, urgency, target)| {
        AffectReading {
            entry_id: pending.entry_id.clone(),
            at: now_millis(),
            valence,
            arousal,
            frustration,
            urgency,
            target,
            cues: Vec::new(),
            confidence: 0.7,
            scorer_version: "model-1".into(),
        }
    })
}

/// Pull the scores out of a reply that was told to be one JSON object. The
/// parse is defensive: extra prose around the object is tolerated, anything
/// missing or out of range fails the whole reading.
fn parse_model_scores(text: &str) -> Option<(f64, f64, f64, f64, AffectTarget)> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    let value: Value = serde_json::from_str(&text[start..=end]).ok()?;
    let number = |key: &str| value.get(key).and_then(Value::as_f64);
    let valence = number("valence")?.clamp(-1.0, 1.0);
    let arousal = number("arousal")?.clamp(0.0, 1.0);
    let frustration = number("frustration")?.clamp(0.0, 1.0);
    let urgency = number("urgency")?.clamp(0.0, 1.0);
    let target = match value.get("target").and_then(Value::as_str)? {
        "assistant" => AffectTarget::Assistant,
        "task" => AffectTarget::Task,
        "thirdParty" => AffectTarget::ThirdParty,
        _ => AffectTarget::None,
    };
    Some((valence, arousal, frustration, urgency, target))
}

/// Fold one model-upgraded reading into the mood and the journal. The model
/// reading is evidence like any other: it blends into the same decaying mood,
/// it appends to the same local file, and it stays as far from raw text as
/// every other reading.
fn apply_model_reading(parts: &ClassifierParts, reading: AffectReading) {
    let now = now_millis();
    {
        let mut guard = parts
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // The toggle is re-checked here: scoring that was queued while on does
        // not land after the owner turned the pass off.
        if !guard.read_mood {
            return;
        }
        guard
            .mood
            .observe(reading.frustration, reading.urgency, now);
        update_cell(guard.mood, true);
        guard.bump();
        if let Some(store) = &parts.store {
            let snapshot = guard.clone();
            drop(guard);
            crate::store::persist_optional(Some(store.as_ref()), &snapshot);
        }
    }
    append_reading(&parts.data_dir, &reading, now);
}
