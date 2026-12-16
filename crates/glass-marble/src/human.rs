//! Questions Core asks the person mid-turn through `human/input/request`.
//!
//! Core asks either a question (`ask_user_question`) or for a masked secret.
//! The request waits here until the person answers in the app; the
//! conversation that owns it then replies to Core. Dedicated secrets are held
//! in memory only, never persisted or published; credential-shaped question
//! answers are redacted before they can leave this module at all.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub enum Answer {
    Secret(String),
    DeclinedSecret(String),
    /// One `{"answers": [...]}` per question, in order.
    Answers(Value),
    /// The owner allowed the exact reviewed operation once.
    Approved,
    Cancelled,
}

struct Pending {
    request_id: Value,
    conversation_id: String,
    owner_key: u64,
    turn_id: String,
    prompt: Value,
    answer: Option<Answer>,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Default::default);

fn pending_map() -> std::sync::MutexGuard<'static, HashMap<String, Pending>> {
    PENDING.lock().unwrap_or_else(|error| error.into_inner())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

static SECURE_TRANSPORT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub const REPEATED_SECRET_DECLINE_NOTE: &str = "The person declined to share this. Don't ask for it again in this task; continue without it, or say exactly what is blocked.";

/// Record that this host serves HTTPS, so secret answers can reach it safely.
pub fn set_secure_transport(on: bool) {
    SECURE_TRANSPORT.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether Core may ask the person for a secret through this host.
pub fn secure_transport() -> bool {
    SECURE_TRANSPORT.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn ticket(session: &str, request: &str) -> String {
    format!("{session}/{request}")
}

fn id_text(id: &Value) -> String {
    id.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| id.to_string())
}

fn question_is_secret(question: &Value) -> bool {
    question["secret"].as_bool() == Some(true)
        || question["masked"].as_bool() == Some(true)
        || glass_redaction::credential_prompt_present(
            question["question"].as_str().unwrap_or_default(),
            question["header"].as_str().unwrap_or_default(),
        )
}

fn normalized_questions(questions: &Value) -> Value {
    let mut normalized = questions.clone();
    if let Some(questions) = normalized.as_array_mut() {
        for question in questions {
            if question_is_secret(question) {
                question["secret"] = json!(true);
            }
        }
    }
    normalized
}

/// Whether answering this ticket can carry credential material inside the
/// answer arrays. Secret-question values get the same transport protection as
/// the dedicated secret field.
pub fn ticket_has_secret_answers(ticket: &str) -> bool {
    pending_map().get(ticket).is_some_and(|pending| {
        pending.prompt["questions"]
            .as_array()
            .is_some_and(|questions| questions.iter().any(question_is_secret))
    })
}

/// Hold Core's request and return the prompt the app shows.
pub fn open(request_id: Value, params: &Value, conversation_id: &str) -> Value {
    open_inner(request_id, params, conversation_id, 0, None)
}

/// Hold Core's request for one exact host conversation object. Conversation
/// ids are product routing keys, not object identities: tests and embedded
/// hosts can run independent engines whose runtimes reuse the same durable id.
/// Without this key, whichever engine pumps first can consume another owner's
/// answer and leave the question's real owner waiting forever.
pub(crate) fn open_with_surface_for_owner(
    request_id: Value,
    params: &Value,
    owner_conversation_id: &str,
    owner_key: u64,
    surface: &crate::state::ActionSurface,
) -> Value {
    open_inner(
        request_id,
        params,
        owner_conversation_id,
        owner_key,
        Some(surface),
    )
}

fn open_inner(
    request_id: Value,
    params: &Value,
    owner_conversation_id: &str,
    owner_key: u64,
    surface: Option<&crate::state::ActionSurface>,
) -> Value {
    let text = |key: &str| params[key].as_str().unwrap_or_default().to_owned();
    let turn_id = params.get("turnId").map(id_text).unwrap_or_default();
    let ticket = ticket(&text("sessionId"), &id_text(&request_id));
    let mut prompt = json!({
        "ticket": ticket,
        "conversationId": owner_conversation_id,
        "kind": text("kind"),
        "purpose": text("purpose"),
        "destination": text("destination"),
        "tool": text("tool"),
        "operation": text("operation"),
        "expiresAtMs": params["expiresAtMs"].as_u64().unwrap_or_default(),
        "maxBytes": params["maxBytes"].as_u64().unwrap_or(4096),
    });
    if params["kind"] == "question" {
        prompt["questions"] = normalized_questions(&params["questions"]);
    }
    if params["kind"] == "approval" {
        // The owner decides from the exact operation and its review text,
        // never a summary: both travel in the prompt verbatim.
        prompt["reason"] = json!(text("reason"));
        prompt["category"] = json!(text("category"));
        prompt["review"] = json!(text("review"));
    }
    if let Some(thread_id) = params.get("threadId").and_then(Value::as_str) {
        prompt["threadId"] = json!(thread_id);
    }
    if let Some(surface) = surface {
        surface.annotate(&mut prompt);
    }
    pending_map().insert(
        ticket,
        Pending {
            request_id,
            conversation_id: owner_conversation_id.to_owned(),
            owner_key,
            turn_id,
            prompt: prompt.clone(),
            answer: None,
        },
    );
    prompt
}

/// Open prompts the person has not answered yet, oldest first.
pub fn pending() -> Vec<Value> {
    let now = now_ms();
    let map = pending_map();
    let mut open: Vec<Value> = map
        .values()
        .filter(|pending| {
            let expires = pending.prompt["expiresAtMs"].as_u64().unwrap_or_default();
            pending.answer.is_none() && (expires == 0 || expires > now)
        })
        .map(|pending| pending.prompt.clone())
        .collect();
    open.sort_by_key(|prompt| prompt["expiresAtMs"].as_u64().unwrap_or_default());
    open
}

/// Record the person's answer. `None` declines the request.
pub fn answer(ticket: &str, secret: Option<String>) -> Result<(), &'static str> {
    let mut map = pending_map();
    let Some(pending) = map.get_mut(ticket) else {
        return Err("unknown_request");
    };
    if pending.answer.is_some() {
        return Err("already_answered");
    }
    if secret.is_some() && pending.prompt["kind"] == "question" {
        return Err("answers_required");
    }
    pending.answer = Some(match secret {
        Some(secret) => {
            let max = pending.prompt["maxBytes"].as_u64().unwrap_or(4096) as usize;
            if secret.trim().is_empty()
                || secret.len() > max
                || secret.chars().any(char::is_control)
            {
                return Err("invalid_secret");
            }
            Answer::Secret(secret)
        }
        None if pending.prompt["kind"] == "secret" => {
            Answer::DeclinedSecret(pending.turn_id.clone())
        }
        None => Answer::Cancelled,
    });
    Ok(())
}

/// Exact operations the owner approved with remember, newest last. Bounded:
/// memory of "yes, this exact command" must never grow into a blanket. Money,
/// deletion and sending as the owner are never rememberable. Sign-in memory is
/// handled only by the browser's origin-and-vault-bound grants, so a shell
/// sign-in command cannot bypass review through this exact-operation store.
static REMEMBERED_APPROVALS: LazyLock<Mutex<Vec<(String, String)>>> =
    LazyLock::new(Default::default);

const REMEMBERED_APPROVAL_LIMIT: usize = 256;

/// Categories whose approvals may be remembered at all. This is a whitelist,
/// not merely the inverse of mandatory review: a missing or unfamiliar
/// category is malformed input and must never become standing consent.
fn rememberable_category(category: &str) -> bool {
    matches!(category, "irreversible")
}

fn approval_key(operation: &str, category: &str) -> (String, String) {
    (operation.to_owned(), category.to_owned())
}

/// Whether this exact operation in this category was approved with remember
/// before. Exact match only: a remembered `git push` on one branch never
/// pre-authorizes a different command.
pub fn approval_remembered(operation: &str, category: &str) -> bool {
    if !rememberable_category(category) {
        return false;
    }
    let key = approval_key(operation, category);
    REMEMBERED_APPROVALS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(&key)
}

/// Record the person's decision on one exact-operation approval. Approval
/// answers carry no credential material, so they are plain booleans. When the
/// person asked to remember, the exact operation auto-answers next time when
/// its category is allowed to be remembered at all.
pub fn answer_approval(ticket: &str, allow: bool, remember: bool) -> Result<(), &'static str> {
    let mut map = pending_map();
    let Some(pending) = map.get_mut(ticket) else {
        return Err("unknown_request");
    };
    if pending.answer.is_some() {
        return Err("already_answered");
    }
    if pending.prompt["kind"] != "approval" {
        return Err("not_an_approval");
    }
    if allow && remember {
        let operation = pending.prompt["operation"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| pending.prompt["operation"].to_string());
        let category = pending.prompt["category"].as_str().unwrap_or_default();
        if !operation.is_empty() && rememberable_category(category) {
            let key = approval_key(&operation, category);
            let mut remembered = REMEMBERED_APPROVALS
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if !remembered.contains(&key) {
                remembered.push(key);
                if remembered.len() > REMEMBERED_APPROVAL_LIMIT {
                    let excess = remembered.len() - REMEMBERED_APPROVAL_LIMIT;
                    remembered.drain(..excess);
                }
            }
        }
    }
    pending.answer = Some(if allow {
        Answer::Approved
    } else {
        Answer::Cancelled
    });
    Ok(())
}

/// Record the person's answers to a question request: one list of chosen or
/// typed answers per question, in order.
pub fn answer_questions(ticket: &str, answers: Vec<Vec<String>>) -> Result<(), &'static str> {
    let mut map = pending_map();
    let Some(pending) = map.get_mut(ticket) else {
        return Err("unknown_request");
    };
    if pending.answer.is_some() {
        return Err("already_answered");
    }
    let Some(questions) = pending.prompt["questions"].as_array() else {
        return Err("not_a_question");
    };
    if questions.len() != answers.len() {
        return Err("answer_every_question");
    }
    for (question, chosen) in questions.iter().zip(&answers) {
        let single = question["multiSelect"].as_bool() != Some(true);
        if chosen.is_empty()
            || chosen.len() > 5
            || (single && chosen.len() != 1)
            || chosen.iter().any(|a| a.trim().is_empty() || a.len() > 4096)
        {
            return Err("invalid_answer");
        }
    }
    let answers: Vec<Value> = questions
        .iter()
        .zip(answers)
        .map(|(question, chosen)| {
            let chosen: Vec<String> = if question_is_secret(question) {
                // A credential-shaped ask_user_question answer is only an
                // acknowledgement. The value never enters the host-core
                // response, product state, transcripts, or diagnostics; a
                // usable credential must go through the dedicated secretRef
                // flow instead.
                chosen
                    .into_iter()
                    .map(|_| glass_redaction::SECRET_ANSWER_PLACEHOLDER.to_owned())
                    .collect()
            } else {
                chosen
            };
            json!({"answers": chosen})
        })
        .collect();
    pending.answer = Some(Answer::Answers(Value::Array(answers)));
    Ok(())
}

/// Answered requests that belong to `conversation_id`, removed from the queue.
pub fn take_answered(conversation_id: &str) -> Vec<(String, Value, Answer)> {
    take_answered_for_owner(conversation_id, 0)
}

/// Answered requests owned by one exact conversation object, removed from the
/// queue. The conversation id remains part of the key because owner `0` is
/// shared by direct registry users in tests and diagnostics.
pub(crate) fn take_answered_for_owner(
    conversation_id: &str,
    owner_key: u64,
) -> Vec<(String, Value, Answer)> {
    let mut map = pending_map();
    let ready: Vec<String> = map
        .iter()
        .filter(|(_, pending)| {
            pending.conversation_id == conversation_id
                && pending.owner_key == owner_key
                && pending.answer.is_some()
        })
        .map(|(ticket, _)| ticket.clone())
        .collect();
    ready
        .into_iter()
        .filter_map(|ticket| {
            let pending = map.remove(&ticket)?;
            Some((ticket, pending.request_id, pending.answer?))
        })
        .collect()
}

/// Drop every request owned by one conversation object, returning their
/// tickets. Shutdown uses this because no pump remains to deliver even an
/// answer that races with the stop.
pub(crate) fn close_for_owner(conversation_id: &str, owner_key: u64) -> Vec<String> {
    let mut map = pending_map();
    let tickets: Vec<String> = map
        .iter()
        .filter(|(_, pending)| {
            pending.conversation_id == conversation_id && pending.owner_key == owner_key
        })
        .map(|(ticket, _)| ticket.clone())
        .collect();
    tickets
        .into_iter()
        .filter_map(|ticket| map.remove(&ticket).map(|_| ticket))
        .collect()
}

/// Drop a request Core withdrew. Returns whether it was still open.
pub fn close(ticket: &str) -> bool {
    close_with_prompt(ticket).is_some()
}

/// Drop a request Core withdrew and return the prompt that was shown for it.
pub(crate) fn close_with_prompt(ticket: &str) -> Option<Value> {
    pending_map().remove(ticket).map(|pending| pending.prompt)
}

/// Core's reply frame for an answered request.
pub fn reply(request_id: Value, answer: Answer) -> (Value, &'static str) {
    match answer {
        Answer::Secret(secret) => (
            json!({"jsonrpc":"2.0","id":request_id,"result":{"status":"answered","secret":secret}}),
            "answered",
        ),
        Answer::DeclinedSecret(_) => (
            json!({"jsonrpc":"2.0","id":request_id,"result":{"status":"cancelled"}}),
            "cancelled",
        ),
        Answer::Answers(answers) => (
            json!({"jsonrpc":"2.0","id":request_id,"result":{"status":"answered","answers":answers}}),
            "answered",
        ),
        Answer::Approved => (
            json!({"jsonrpc":"2.0","id":request_id,"result":{"status":"answered","allow":true}}),
            "answered",
        ),
        Answer::Cancelled => (
            json!({"jsonrpc":"2.0","id":request_id,"result":{"status":"cancelled"}}),
            "cancelled",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(session: &str) -> Value {
        json!({
            "sessionId": session, "turnId": "t", "kind": "secret",
            "purpose": "Sign in to the weather API", "destination": "https://api.example.com",
            "tool": "web_secret_request", "operation": "GET /forecast",
            "expiresAtMs": now_ms() + 60_000, "maxBytes": 64
        })
    }

    #[test]
    fn a_secret_request_waits_for_the_person_and_reaches_only_its_conversation() {
        let prompt = open(json!("human-1"), &params("s-wait"), "chat-a");
        let ticket = prompt["ticket"].as_str().unwrap().to_owned();
        assert!(prompt.get("secret").is_none());
        assert!(prompt.get("threadId").is_none());
        assert!(pending().iter().any(|open| open["ticket"] == ticket));
        assert!(take_answered("chat-a").is_empty());
        assert_eq!(answer(&ticket, Some(" ".into())), Err("invalid_secret"));
        assert_eq!(answer(&ticket, Some("x".repeat(65))), Err("invalid_secret"));
        answer(&ticket, Some("hunter2".into())).unwrap();
        assert!(!pending().iter().any(|open| open["ticket"] == ticket));
        assert!(take_answered("chat-b").is_empty());
        let answered = take_answered("chat-a");
        assert_eq!(answered.len(), 1);
        let (_, id, answer) = answered.into_iter().next().unwrap();
        let (frame, status) = reply(id, answer);
        assert_eq!(status, "answered");
        assert_eq!(frame["id"], "human-1");
        assert_eq!(frame["result"]["secret"], "hunter2");
    }

    #[test]
    fn a_question_is_answered_with_one_choice_per_question() {
        let params = json!({
            "sessionId": "s-question", "turnId": "t", "kind": "question",
            "threadId": "thread-question",
            "tool": "ask_user_question", "expiresAtMs": now_ms() + 60_000,
            "threadId": "thread-question",
            "questions": [
                {"question": "Which account?", "options": [{"label": "Work"}, {"label": "Personal"}]},
                {"question": "Which days?", "multiSelect": true}
            ]
        });
        let prompt = open(json!("human-q"), &params, "chat-q");
        assert_eq!(prompt["threadId"], "thread-question");
        assert_eq!(prompt["questions"][0]["question"], "Which account?");
        assert_eq!(prompt["threadId"], "thread-question");
        let ticket = prompt["ticket"].as_str().unwrap().to_owned();
        assert_eq!(answer(&ticket, Some("x".into())), Err("answers_required"));
        assert_eq!(
            answer_questions(&ticket, vec![vec!["Work".into()]]),
            Err("answer_every_question")
        );
        assert_eq!(
            answer_questions(
                &ticket,
                vec![vec!["Work".into(), "Personal".into()], vec!["Mon".into()]]
            ),
            Err("invalid_answer")
        );
        answer_questions(
            &ticket,
            vec![vec!["Work".into()], vec!["Mon".into(), "Tue".into()]],
        )
        .unwrap();
        let (_, id, answer) = take_answered("chat-q").into_iter().next().unwrap();
        let (frame, status) = reply(id, answer);
        assert_eq!(status, "answered");
        assert_eq!(frame["result"]["answers"][1]["answers"][1], "Tue");
    }

    #[test]
    fn a_secret_question_is_marked_and_never_returns_the_plaintext_answer() {
        let params = json!({
            "sessionId": "s-secret-question", "turnId": "t", "kind": "question",
            "tool": "ask_user_question", "expiresAtMs": now_ms() + 60_000,
            "questions": [
                {"question": "What is the API key?", "options": [{"label": "sk-live-plaintext"}]},
                {"question": "Which environment?", "options": [{"label": "Staging"}]},
                {"question": "Should I reset the password?", "header": "Password", "options": [{"label": "Yes"}, {"label": "No"}]}
            ]
        });
        let prompt = open(json!("human-secret-q"), &params, "chat-secret-q");
        assert_eq!(prompt["questions"][0]["secret"], true);
        assert!(prompt["questions"][1].get("secret").is_none());
        assert!(prompt["questions"][2].get("secret").is_none());
        let ticket = prompt["ticket"].as_str().unwrap().to_owned();
        assert!(ticket_has_secret_answers(&ticket));
        answer_questions(
            &ticket,
            vec![
                vec!["sk-live-plaintext".into()],
                vec!["Staging".into()],
                vec!["Yes".into()],
            ],
        )
        .unwrap();
        let (_, id, answer) = take_answered("chat-secret-q").into_iter().next().unwrap();
        let (frame, status) = reply(id, answer);
        assert_eq!(status, "answered");
        let encoded = frame.to_string();
        assert!(!encoded.contains("sk-live-plaintext"), "{encoded}");
        assert_eq!(
            frame["result"]["answers"][0]["answers"][0],
            glass_redaction::SECRET_ANSWER_PLACEHOLDER
        );
        assert_eq!(frame["result"]["answers"][1]["answers"][0], "Staging");
        assert_eq!(frame["result"]["answers"][2]["answers"][0], "Yes");
    }

    #[test]
    fn one_engine_cannot_take_an_answer_for_a_shared_conversation_id() {
        let params = json!({
            "sessionId": "s-owner-key", "turnId": "t-owner-key", "kind": "question",
            "tool": "ask_user_question", "expiresAtMs": now_ms() + 60_000,
            "questions": [{"question": "Continue?", "options": [{"label": "Yes"}]}]
        });
        let surface = crate::state::ActionSurface::direct("chat-owner-key");
        let prompt = open_with_surface_for_owner(
            json!("human-owner-key"),
            &params,
            "chat-owner-key",
            42,
            &surface,
        );
        let ticket = prompt["ticket"].as_str().unwrap().to_owned();
        answer_questions(&ticket, vec![vec!["Yes".into()]]).unwrap();
        assert!(take_answered_for_owner("chat-owner-key", 43).is_empty());
        assert!(take_answered_for_owner("chat-owner-key", 0).is_empty());
        assert_eq!(take_answered_for_owner("chat-owner-key", 42).len(), 1);
    }

    #[test]
    fn declining_or_withdrawing_a_request_cancels_it() {
        let ticket = open(json!("human-2"), &params("s-decline"), "chat-c")["ticket"]
            .as_str()
            .unwrap()
            .to_owned();
        answer(&ticket, None).unwrap();
        let (_, id, answer) = take_answered("chat-c").into_iter().next().unwrap();
        assert_eq!(reply(id, answer).0["result"]["status"], "cancelled");
        let withdrawn = open(json!("human-3"), &params("s-withdraw"), "chat-c")["ticket"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(close(&withdrawn));
        assert_eq!(super::answer(&withdrawn, None), Err("unknown_request"));
    }
}
