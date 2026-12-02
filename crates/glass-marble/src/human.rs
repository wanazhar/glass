//! Questions Core asks the person mid-turn through `human/input/request`.
//!
//! Core only asks for masked secrets today. The request waits here until the
//! person answers in the app; the conversation that owns it then replies to
//! Core. Secrets are held in memory only, never persisted or published.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub enum Answer {
    Secret(String),
    Cancelled,
}

struct Pending {
    request_id: Value,
    conversation_id: String,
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

pub fn ticket(session: &str, request: &str) -> String {
    format!("{session}/{request}")
}

fn id_text(id: &Value) -> String {
    id.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| id.to_string())
}

/// Hold Core's request and return the prompt the app shows.
pub fn open(request_id: Value, params: &Value, conversation_id: &str) -> Value {
    let text = |key: &str| params[key].as_str().unwrap_or_default().to_owned();
    let ticket = ticket(&text("sessionId"), &id_text(&request_id));
    let prompt = json!({
        "ticket": ticket,
        "conversationId": conversation_id,
        "kind": text("kind"),
        "purpose": text("purpose"),
        "destination": text("destination"),
        "tool": text("tool"),
        "operation": text("operation"),
        "expiresAtMs": params["expiresAtMs"].as_u64().unwrap_or_default(),
        "maxBytes": params["maxBytes"].as_u64().unwrap_or(4096),
    });
    pending_map().insert(
        ticket,
        Pending {
            request_id,
            conversation_id: conversation_id.to_owned(),
            prompt: prompt.clone(),
            answer: None,
        },
    );
    prompt
}

/// Open prompts the person has not answered yet, oldest first.
pub fn pending() -> Vec<Value> {
    let now = now_ms();
    let mut map = pending_map();
    map.retain(|_, pending| {
        let expires = pending.prompt["expiresAtMs"].as_u64().unwrap_or_default();
        expires == 0 || expires > now
    });
    let mut open: Vec<Value> = map
        .values()
        .filter(|pending| pending.answer.is_none())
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
        None => Answer::Cancelled,
    });
    Ok(())
}

/// Answered requests that belong to `conversation_id`, removed from the queue.
pub fn take_answered(conversation_id: &str) -> Vec<(String, Value, Answer)> {
    let mut map = pending_map();
    let ready: Vec<String> = map
        .iter()
        .filter(|(_, pending)| {
            pending.conversation_id == conversation_id && pending.answer.is_some()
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

/// Drop a request Core withdrew. Returns whether it was still open.
pub fn close(ticket: &str) -> bool {
    pending_map().remove(ticket).is_some()
}

/// Core's reply frame for an answered request.
pub fn reply(request_id: Value, answer: Answer) -> (Value, &'static str) {
    match answer {
        Answer::Secret(secret) => (
            json!({"jsonrpc":"2.0","id":request_id,"result":{"status":"answered","secret":secret}}),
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
