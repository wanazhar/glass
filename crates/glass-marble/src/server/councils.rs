//! Council HTTP routes.
//!
//! The router is intentionally thin: Prism owns membership validation, phase
//! orchestration, persistence, cancellation flags, and the inline card.

use super::{MarbleServer, decode_path_segment};
use crate::{RequestHead, Response};
use serde_json::{Value, json};

impl MarbleServer {
    pub(super) fn councils_route(&self, head: &RequestHead, path: &str, body: &str) -> Response {
        if path == "/api/councils" {
            return match head.method.as_str() {
                "GET" => self.list_councils(head),
                "POST" => self.create_council(body),
                _ => Response::error(404, "unknown_route"),
            };
        }
        let segments = path
            .split('/')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        if segments.len() >= 3 && segments[1] == "councils" {
            let id = decode_path_segment(segments[2]);
            match (
                head.method.as_str(),
                segments.len(),
                segments.get(3).copied(),
            ) {
                ("GET", 3, None) => return self.get_council(&id),
                ("POST", 4, Some("cancel")) => return self.cancel_council(&id),
                ("POST", 4, Some("overrule")) => return self.overrule_council(&id, body),
                _ => {}
            }
        }
        Response::error(404, "unknown_route")
    }

    fn council_pool(&self) -> Result<std::sync::Arc<crate::prism::PrismPool>, Response> {
        self.prism.clone().ok_or_else(|| {
            Response::json(
                503,
                json!({"error":"councils_unavailable","message":"the Marble roster is unavailable on this host"}),
            )
        })
    }

    fn list_councils(&self, head: &RequestHead) -> Response {
        let thread = head.query_param("threadId").filter(|id| !id.is_empty());
        let state = self.lock_state();
        let councils = state
            .councils
            .iter()
            .filter(|council| {
                thread
                    .as_deref()
                    .is_none_or(|thread| council.thread_id == thread)
            })
            .map(|council| council.document())
            .collect::<Vec<_>>();
        Response::json(200, json!({"councils": councils}))
    }

    fn get_council(&self, id: &str) -> Response {
        let state = self.lock_state();
        let Some(council) = state.councils.iter().find(|council| council.id == id) else {
            return Response::error(404, "unknown_council");
        };
        Response::json(200, json!({"council": council.document()}))
    }

    fn create_council(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let question = parsed["question"].as_str().unwrap_or_default();
        let members = match parsed.get("members") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                if items.iter().any(|item| item.as_str().is_none()) {
                    return Response::json(
                        400,
                        json!({"error":"invalid_members","message":"members must be an array of Marble ids"}),
                    );
                }
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            }
            Some(_) => {
                return Response::json(
                    400,
                    json!({"error":"invalid_members","message":"members must be an array of Marble ids"}),
                );
            }
        };
        let budget = match crate::council::budget_from_value(parsed.get("budget")) {
            Ok(budget) => budget,
            Err(message) => {
                return Response::json(400, json!({"error":"invalid_budget","message":message}));
            }
        };
        let thread = parsed
            .get("threadId")
            .or_else(|| parsed.get("thread_id"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty());
        let task = parsed
            .get("taskId")
            .or_else(|| parsed.get("task_id"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty());
        let pool = match self.council_pool() {
            Ok(pool) => pool,
            Err(response) => return response,
        };
        match pool.convene_council(thread, task, question, members, budget) {
            Ok(council) => Response::json(202, json!({"ok":true,"council":council.document()})),
            Err(message) => {
                let (status, error) = if message == "unknown thread" {
                    (404, "unknown_thread")
                } else if message == "unknown task" {
                    (404, "unknown_task")
                } else if message.starts_with("unknown council member") {
                    (404, "unknown_marble")
                } else {
                    (400, "invalid_council")
                };
                Response::json(status, json!({"error":error,"message":message}))
            }
        }
    }

    fn cancel_council(&self, id: &str) -> Response {
        let pool = match self.council_pool() {
            Ok(pool) => pool,
            Err(response) => return response,
        };
        match pool.cancel_council(id) {
            Ok(council) => Response::json(200, json!({"ok":true,"council":council.document()})),
            Err(message) if message == "unknown council" => Response::error(404, "unknown_council"),
            Err(message) => {
                Response::json(400, json!({"error":"invalid_council","message":message}))
            }
        }
    }

    fn overrule_council(&self, id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let decision = parsed["decision"].as_str().unwrap_or_default();
        let pool = match self.council_pool() {
            Ok(pool) => pool,
            Err(response) => return response,
        };
        match pool.overrule_council(id, decision) {
            Ok(council) => Response::json(200, json!({"ok":true,"council":council.document()})),
            Err(message) if message == "unknown council" => Response::error(404, "unknown_council"),
            Err(message) => {
                Response::json(400, json!({"error":"invalid_council","message":message}))
            }
        }
    }
}
