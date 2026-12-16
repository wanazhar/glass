//! Durable task-board and worker routes.
//!
//! `TaskRecord` is the execution ledger; this surface layers parentage,
//! worker ownership, progress, usage, and correction controls over it without
//! exposing engine-private session ids.

use super::{MarbleServer, decode_path_segment};
use crate::state::{ProductState, TaskRecord, WorkerRecord};
use crate::worker::now_millis;
use crate::{RequestHead, Response};
use serde_json::{Value, json};

fn task_title(prompt: &str) -> String {
    prompt.chars().take(80).collect()
}

pub(crate) fn task_document(state: &ProductState, task: &TaskRecord) -> Value {
    let mut document = serde_json::to_value(task).unwrap_or_else(|_| json!({}));
    let Some(object) = document.as_object_mut() else {
        return document;
    };
    let details = state
        .task_details
        .iter()
        .find(|details| details.task_id == task.id);
    object.insert(
        "kind".into(),
        json!(
            details
                .map(|d| d.kind.as_str())
                .filter(|kind| !kind.is_empty())
                .unwrap_or(if task.routine_id.is_empty() {
                    if task.marble_id.is_empty() {
                        "turn"
                    } else {
                        "marble"
                    }
                } else {
                    "routine"
                })
        ),
    );
    object.insert(
        "title".into(),
        json!(
            details
                .map(|d| d.title.as_str())
                .filter(|title| !title.is_empty())
                .unwrap_or(task.prompt.as_str())
                .chars()
                .take(80)
                .collect::<String>()
        ),
    );
    object.insert(
        "createdAt".into(),
        json!(details.map_or(task.at, |d| d.created_at)),
    );
    object.insert(
        "updatedAt".into(),
        json!(details.map_or(task.at, |d| if d.updated_at == 0 {
            task.at
        } else {
            d.updated_at
        })),
    );
    object.insert(
        "startedAt".into(),
        json!(details.map_or(0, |d| d.started_at)),
    );
    object.insert(
        "finishedAt".into(),
        json!(details.map_or(0, |d| d.finished_at)),
    );
    if let Some(details) = details {
        if !details.parent_id.is_empty() {
            object.insert("parentId".into(), json!(details.parent_id));
        }
        if !details.owner_marble_id.is_empty() {
            object.insert("ownerMarbleId".into(), json!(details.owner_marble_id));
        }
        if !details.worker_id.is_empty() {
            object.insert("workerId".into(), json!(details.worker_id));
        }
        if !details.progress.is_null() {
            object.insert("progress".into(), details.progress.clone());
        }
        if !details.items.is_empty() {
            object.insert("items".into(), json!(details.items));
        }
        object.insert("error".into(), json!(details.error));
    } else {
        object.insert("error".into(), json!(""));
    }
    if let Some(usage) = state.task_usage.get(&task.id) {
        object.insert(
            "usage".into(),
            json!({
                "inputTokens": usage.input_tokens,
                "outputTokens": usage.output_tokens,
                "cachedInputTokens": usage.cache_read_tokens,
                "reasoningTokens": 0,
                "totalTokens": usage.input_tokens + usage.output_tokens,
                "costMicros": 0,
            }),
        );
    }
    document
}

fn worker_document(
    state: &ProductState,
    marble_id: &str,
    kind: &str,
    created_at: u64,
    external: Option<&WorkerRecord>,
) -> Value {
    let tasks = state
        .tasks
        .iter()
        .filter(|task| {
            (if marble_id == "marble" {
                task.marble_id.is_empty() && task.owner == "agent"
            } else {
                task.marble_id == marble_id
            }) && matches!(task.status.as_str(), "queued" | "running")
        })
        .map(|task| (task.id.clone(), task.status.clone(), task.at))
        .collect::<Vec<_>>();
    let running = tasks.iter().any(|(_, status, _)| status == "running");
    let queued = tasks.iter().any(|(_, status, _)| status == "queued");
    let marble_state = if marble_id == "marble" {
        ""
    } else {
        state
            .prism
            .get(marble_id)
            .map(|marble| marble.state.as_str())
            .unwrap_or("")
    };
    let derived_status = if running {
        "running"
    } else if queued {
        "waiting"
    } else if marble_state == "blocked" {
        "blocked"
    } else {
        external.map_or("idle", |worker| worker.status.as_str())
    };
    let updated = tasks
        .iter()
        .map(|(_, _, at)| *at)
        .max()
        .unwrap_or(created_at);
    json!({
        "id": external.map_or_else(|| format!("worker-{marble_id}"), |worker| worker.id.clone()),
        "marbleId": marble_id,
        "kind": external.map_or(kind, |worker| worker.kind.as_str()),
        "status": external.map_or(derived_status, |worker| {
            if running || queued { derived_status } else { worker.status.as_str() }
        }),
        "taskIds": tasks.iter().map(|(id, _, _)| id).collect::<Vec<_>>(),
        "createdAt": external.map_or(created_at, |worker| worker.created_at),
        "updatedAt": if updated == 0 { now_millis() } else { updated },
        "lastError": external.map_or("", |worker| worker.last_error.as_str()),
    })
}

fn worker_documents(state: &ProductState) -> Vec<Value> {
    let mut workers = vec![worker_document(state, "marble", "marble", 0, None)];
    for marble in &state.prism.marbles {
        workers.push(worker_document(
            state,
            &marble.id,
            "marble",
            marble.last_at,
            state
                .workers
                .iter()
                .find(|worker| worker.marble_id == marble.id),
        ));
    }
    for worker in &state.workers {
        if worker.marble_id != "marble"
            && state.prism.get(&worker.marble_id).is_none()
            && workers
                .iter()
                .all(|existing| existing["id"].as_str() != Some(worker.id.as_str()))
        {
            workers.push(serde_json::to_value(worker).unwrap_or_else(|_| json!({})));
        }
    }
    workers
}

fn find_worker_target(state: &ProductState, worker_id: &str) -> Option<(String, Vec<String>)> {
    let worker = worker_documents(state)
        .into_iter()
        .find(|worker| worker["id"].as_str() == Some(worker_id))?;
    Some((
        worker["marbleId"].as_str().unwrap_or_default().to_string(),
        worker["taskIds"]
            .as_array()
            .map(|tasks| {
                tasks
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    ))
}

fn latest_active_task(state: &ProductState, task_ids: &[String]) -> Option<String> {
    state
        .tasks
        .iter()
        .rev()
        .find(|task| {
            task_ids.contains(&task.id) && matches!(task.status.as_str(), "queued" | "running")
        })
        .map(|task| task.id.clone())
}

impl MarbleServer {
    pub(super) fn tasks_route(&self, head: &RequestHead, path: &str, body: &str) -> Response {
        match (head.method.as_str(), path) {
            ("GET", "/api/tasks") => self.list_tasks(head),
            ("POST", "/api/tasks") => self.create_board_task(body),
            ("GET", "/api/workers") => {
                let state = self.lock_state();
                Response::json(200, json!({"workers": worker_documents(&state)}))
            }
            _ => {
                let segments = path
                    .split('/')
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>();
                if segments.len() >= 3 && segments[1] == "tasks" {
                    let id = decode_path_segment(segments[2]);
                    match (
                        head.method.as_str(),
                        segments.len(),
                        segments.get(3).copied(),
                    ) {
                        ("GET", 3, None) => return self.get_board_task(&id),
                        ("POST", 4, Some("cancel")) => return self.cancel_board_task(&id),
                        ("POST", 4, Some("retry")) => return self.retry_board_task(&id),
                        ("POST", 4, Some("steer")) => return self.steer_board_task(&id, body),
                        _ => {}
                    }
                }
                if segments.len() == 4 && segments[1] == "workers" {
                    let id = decode_path_segment(segments[2]);
                    match (head.method.as_str(), segments[3]) {
                        ("POST", "steer") => return self.steer_board_worker(&id, body),
                        ("POST", "stop") => return self.stop_board_worker(&id),
                        _ => {}
                    }
                }
                Response::error(404, "unknown_route")
            }
        }
    }

    fn list_tasks(&self, head: &RequestHead) -> Response {
        let conversation = head
            .query_param("conversationId")
            .filter(|id| !id.is_empty());
        let status = head
            .query_param("status")
            .filter(|status| !status.is_empty());
        let marble = head.query_param("marbleId").filter(|id| !id.is_empty());
        let limit = head
            .query_param("limit")
            .and_then(|limit| limit.parse::<usize>().ok())
            .unwrap_or(100)
            .clamp(1, 500);
        let state = self.lock_state();
        let tasks = state
            .tasks
            .iter()
            .rev()
            .filter(|task| {
                conversation
                    .as_deref()
                    .is_none_or(|id| task.conversation_id == id)
                    && marble.as_deref().is_none_or(|id| task.marble_id == id)
                    && status.as_deref().is_none_or(|wanted| {
                        if wanted == "active" {
                            matches!(task.status.as_str(), "queued" | "running")
                        } else {
                            task.status == wanted
                        }
                    })
            })
            .take(limit)
            .map(|task| task_document(&state, task))
            .collect::<Vec<_>>();
        Response::json(200, json!({"tasks": tasks}))
    }

    fn get_board_task(&self, task_id: &str) -> Response {
        let state = self.lock_state();
        let Some(task) = state.tasks.iter().find(|task| task.id == task_id) else {
            return Response::error(404, "unknown_task");
        };
        Response::json(200, json!({"task": task_document(&state, task)}))
    }

    fn create_board_task(&self, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let prompt = parsed
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if prompt.is_empty() {
            return Response::error(400, "empty_message");
        }
        if prompt.len() > 64 * 1024 {
            return Response::error(413, "message_too_large");
        }
        let title = parsed
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| task_title(prompt))
            .chars()
            .take(120)
            .collect::<String>();
        let marble_id = parsed
            .get("marbleId")
            .and_then(Value::as_str)
            .unwrap_or("marble")
            .trim()
            .to_string();
        if marble_id != "marble" && self.lock_state().prism.get(&marble_id).is_none() {
            return Response::error(404, "unknown_marble");
        }
        let kind = parsed
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("task")
            .chars()
            .take(40)
            .collect::<String>();
        let conversation_id = parsed
            .get("conversationId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let request = json!({
            "text": prompt,
            "marbleId": marble_id,
            "conversationId": conversation_id,
        });
        let response = self.client_send("/api/turns", &request.to_string(), None);
        if !(200..300).contains(&response.status) {
            return response;
        }
        let mut task_id = serde_json::from_str::<Value>(&response.body)
            .ok()
            .and_then(|value| value["taskId"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if task_id.is_empty() {
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                let state = self.lock_state();
                task_id = state
                    .tasks
                    .iter()
                    .rev()
                    .find(|task| {
                        task.prompt == prompt
                            && matches!(task.status.as_str(), "queued" | "running")
                            && (marble_id == "marble"
                                && (task.marble_id.is_empty() || task.marble_id == "marble")
                                || task.marble_id == marble_id)
                            && (conversation_id.is_empty()
                                || task.conversation_id == conversation_id)
                    })
                    .map(|task| task.id.clone())
                    .unwrap_or_default();
                if !task_id.is_empty() {
                    break;
                }
            }
        }
        if task_id.is_empty() {
            return Response::json(
                202,
                json!({"ok":true,"accepted":true,"message":"task admitted; poll /api/tasks for its durable row"}),
            );
        }
        {
            let mut state = self.lock_state();
            state.sync_task_details(&task_id);
            if let Some(details) = state
                .task_details
                .iter_mut()
                .find(|details| details.task_id == task_id)
            {
                details.title = title;
                details.kind = kind;
                details.owner_marble_id = if marble_id == "marble" {
                    "marble".into()
                } else {
                    marble_id.clone()
                };
                details.worker_id = format!("worker-{marble_id}");
            }
            state.bump();
        }
        self.save_state();
        self.get_board_task(&task_id)
    }

    fn cancel_board_task(&self, task_id: &str) -> Response {
        let response = self.cancel_task(task_id);
        if !(200..300).contains(&response.status) {
            return response;
        }
        match self.task_after_control(task_id) {
            Some(task) => task,
            None => response,
        }
    }

    fn retry_board_task(&self, task_id: &str) -> Response {
        let response = self.retry_turn(&json!({"taskId":task_id}).to_string(), None);
        if !(200..300).contains(&response.status) {
            return response;
        }
        let new_id = serde_json::from_str::<Value>(&response.body)
            .ok()
            .and_then(|value| value["taskId"].as_str().map(str::to_owned))
            .unwrap_or_else(|| task_id.to_string());
        self.task_after_control(&new_id).unwrap_or(response)
    }

    fn steer_board_task(&self, task_id: &str, body: &str) -> Response {
        let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let text = parsed
            .get("message")
            .or_else(|| parsed.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if text.is_empty() {
            return Response::error(400, "empty_message");
        }
        let response = self.steer_turn(&json!({"taskId":task_id,"text":text}).to_string());
        if !(200..300).contains(&response.status) {
            return response;
        }
        self.task_after_control(task_id).unwrap_or(response)
    }

    fn steer_board_worker(&self, worker_id: &str, body: &str) -> Response {
        let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let text = parsed
            .get("message")
            .or_else(|| parsed.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if text.is_empty() {
            return Response::error(400, "empty_message");
        }
        let target = {
            let state = self.lock_state();
            find_worker_target(&state, worker_id)
                .and_then(|(_, tasks)| latest_active_task(&state, &tasks))
        };
        let Some(task_id) = target else {
            return Response::json(
                409,
                json!({"error":"no_running_turn","message":"this worker has no active task to correct"}),
            );
        };
        let response = self.steer_turn(&json!({"taskId":task_id,"text":text}).to_string());
        if !(200..300).contains(&response.status) {
            return response;
        }
        self.worker_after_control(worker_id).unwrap_or(response)
    }

    fn stop_board_worker(&self, worker_id: &str) -> Response {
        let target = {
            let state = self.lock_state();
            find_worker_target(&state, worker_id)
                .and_then(|(_, tasks)| latest_active_task(&state, &tasks))
        };
        let Some(task_id) = target else {
            return Response::json(
                409,
                json!({"error":"no_running_turn","message":"this worker has no active task to stop"}),
            );
        };
        let response = self.cancel_task(&task_id);
        if !(200..300).contains(&response.status) {
            return response;
        }
        self.worker_after_control(worker_id).unwrap_or(response)
    }

    fn task_after_control(&self, task_id: &str) -> Option<Response> {
        let state = self.lock_state();
        state
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .map(|task| Response::json(200, json!({"task": task_document(&state, task)})))
    }

    fn worker_after_control(&self, worker_id: &str) -> Option<Response> {
        let state = self.lock_state();
        worker_documents(&state)
            .into_iter()
            .find(|worker| worker["id"].as_str() == Some(worker_id))
            .map(|worker| Response::json(200, json!({"worker": worker})))
    }
}
