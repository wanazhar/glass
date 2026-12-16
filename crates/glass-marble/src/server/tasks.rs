//! Durable task-board and worker routes.
//!
//! `TaskRecord` is the execution ledger; this surface layers parentage,
//! worker ownership, progress, usage, and correction controls over it without
//! exposing engine-private session ids.

use super::{MarbleServer, decode_path_segment};
use crate::conversation::{PebbleControlRequest, SteerRequest};
use crate::state::ProductState;
use crate::{RequestHead, Response};
use serde_json::{Value, json};

fn task_title(prompt: &str) -> String {
    prompt.chars().take(80).collect()
}

fn find_worker_target(state: &ProductState, worker_id: &str) -> Option<(String, Vec<String>)> {
    let worker = state
        .worker_documents()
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

fn latest_active_task(
    state: &ProductState,
    task_ids: &[String],
    include_waiting: bool,
) -> Option<String> {
    state
        .tasks
        .iter()
        .rev()
        .find(|task| {
            task_ids.contains(&task.id)
                && (matches!(task.status.as_str(), "queued" | "running")
                    || (include_waiting && matches!(task.status.as_str(), "waiting" | "blocked")))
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
                Response::json(200, json!({"workers": state.worker_documents()}))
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
                        ("GET", 4, Some("board")) => return self.get_team_board(&id),
                        ("POST", 4, Some("cancel")) => return self.cancel_board_task(&id),
                        ("POST", 4, Some("retry")) => return self.retry_board_task(&id),
                        ("POST", 4, Some("steer")) => return self.steer_board_task(&id, body),
                        _ => {}
                    }
                    if segments.len() == 5
                        && segments.get(3).copied() == Some("board")
                        && segments.get(4).copied() == Some("items")
                        && head.method == "POST"
                    {
                        return self.create_team_board_item(&id, body);
                    }
                    if segments.len() == 7
                        && segments.get(3).copied() == Some("board")
                        && segments.get(4).copied() == Some("items")
                        && segments.get(6).copied() == Some("update")
                        && head.method == "POST"
                    {
                        let item_id = decode_path_segment(segments[5]);
                        return self.update_team_board_item(&id, &item_id, body);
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
                        } else if wanted == "succeeded" {
                            task.status == "completed"
                        } else if wanted == "failed" {
                            matches!(task.status.as_str(), "failed" | "interrupted")
                        } else {
                            task.status == wanted
                        }
                    })
            })
            .take(limit)
            .map(|task| state.task_document(task))
            .collect::<Vec<_>>();
        Response::json(200, json!({"tasks": tasks}))
    }

    fn get_board_task(&self, task_id: &str) -> Response {
        let state = self.lock_state();
        let Some(task) = state.tasks.iter().find(|task| task.id == task_id) else {
            return Response::error(404, "unknown_task");
        };
        Response::json(200, json!({"task": state.task_document(task)}))
    }

    fn team_board_document(state: &mut ProductState, task_id: &str) -> Option<Value> {
        if !state.tasks.iter().any(|task| task.id == task_id) {
            return None;
        }
        let now = crate::worker::now_millis();
        if !state
            .team_boards
            .iter()
            .any(|board| board.task_id == task_id)
        {
            state
                .team_boards
                .push(crate::team::TeamBoard::new(task_id, now));
            state.bump();
        }
        state
            .team_boards
            .iter()
            .find(|board| board.task_id == task_id)
            .map(|board| board.document())
    }

    fn valid_board_owner(state: &ProductState, owner: &str) -> bool {
        owner == "marble" || state.prism.get(owner).is_some()
    }

    fn get_team_board(&self, task_id: &str) -> Response {
        let (document, changed) = {
            let mut state = self.lock_state();
            let before = state.revision;
            let document = Self::team_board_document(&mut state, task_id);
            (document, state.revision != before)
        };
        let Some(document) = document else {
            return Response::error(404, "unknown_task");
        };
        if changed {
            self.save_state();
        }
        Response::json(200, json!({"board":document}))
    }

    fn create_team_board_item(&self, task_id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let owner = parsed
            .get("ownerMarbleId")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if owner.is_empty() {
            return Response::json(
                400,
                json!({"error":"invalid_board_item","message":"ownerMarbleId is required"}),
            );
        }
        let title = parsed
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let outcome = {
            let mut state = self.lock_state();
            if !state.tasks.iter().any(|task| task.id == task_id) {
                return Response::error(404, "unknown_task");
            }
            if !Self::valid_board_owner(&state, owner) {
                return Response::error(404, "unknown_marble");
            }
            let now = crate::worker::now_millis();
            if !state
                .team_boards
                .iter()
                .any(|board| board.task_id == task_id)
            {
                state
                    .team_boards
                    .push(crate::team::TeamBoard::new(task_id, now));
            }
            let Some(board) = state
                .team_boards
                .iter_mut()
                .find(|board| board.task_id == task_id)
            else {
                return Response::error(404, "unknown_task");
            };
            let mutation = match crate::team::add_item(board, owner, title, now) {
                Ok(_) => Ok(board.clone()),
                Err(error) => Err(error),
            };
            match mutation {
                Ok(board) => {
                    state.bump();
                    Ok(board)
                }
                Err(error) => Err(error),
            }
        };
        let board = match outcome {
            Ok(board) => board,
            Err(error) => {
                return Response::json(400, json!({"error":"invalid_board_item","message":error}));
            }
        };
        self.save_state();
        let document = board.document();
        self.publish_task_event(task_id, "task.updated");
        Response::json(200, json!({"board":document}))
    }

    fn update_team_board_item(&self, task_id: &str, item_id: &str, body: &str) -> Response {
        let parsed: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Response::error(400, "invalid_json"),
        };
        let handoff_note = match crate::team::clean_handoff_note(parsed.get("handoffNote")) {
            Ok(note) => note,
            Err(error) => {
                return Response::json(400, json!({"error":"invalid_board_item","message":error}));
            }
        };
        let outcome = {
            let mut state = self.lock_state();
            if !state.tasks.iter().any(|task| task.id == task_id) {
                return Response::error(404, "unknown_task");
            }
            let owner = parsed.get("ownerMarbleId").and_then(Value::as_str);
            if let Some(owner) = owner
                && !Self::valid_board_owner(&state, owner)
            {
                return Response::error(404, "unknown_marble");
            }
            let now = crate::worker::now_millis();
            if !state
                .team_boards
                .iter()
                .any(|board| board.task_id == task_id)
            {
                state
                    .team_boards
                    .push(crate::team::TeamBoard::new(task_id, now));
            }
            let Some(board) = state
                .team_boards
                .iter_mut()
                .find(|board| board.task_id == task_id)
            else {
                return Response::error(404, "unknown_board");
            };
            let mutation = crate::team::update_item(
                board,
                item_id,
                crate::team::TeamBoardItemUpdate {
                    owner,
                    title: parsed.get("title").and_then(Value::as_str),
                    status: parsed.get("status").and_then(Value::as_str),
                    blocked_on: parsed.get("blockedOn").and_then(Value::as_str),
                    handoff_note,
                },
                now,
            );
            let mutation = match mutation {
                Ok(_) => Ok(board.clone()),
                Err(error) => Err(error),
            };
            match mutation {
                Ok(board) => {
                    state.bump();
                    Ok(board)
                }
                Err(error) => Err(error),
            }
        };
        let board = match outcome {
            Ok(board) => board,
            Err(error) if error == "unknown board item" => {
                return Response::error(404, "unknown_board_item");
            }
            Err(error) => {
                return Response::json(400, json!({"error":"invalid_board_item","message":error}));
            }
        };
        self.save_state();
        let document = board.document();
        self.publish_task_event(task_id, "task.updated");
        Response::json(200, json!({"board":document}))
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
            .unwrap_or("turn")
            .chars()
            .take(40)
            .collect::<String>();
        if !matches!(
            kind.as_str(),
            "turn" | "routine" | "job" | "subagent" | "delegation" | "trigger"
        ) {
            return Response::json(400, json!({"error":"invalid_task_kind","kind":kind}));
        }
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
                502,
                json!({"error":"task_admission_incomplete","message":"the turn was accepted but its durable task row did not appear"}),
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
        self.publish_task_event(&task_id, "task.updated");
        self.publish_worker_event(&format!("worker-{marble_id}"));
        let state = self.lock_state();
        let Some(task) = state.tasks.iter().find(|task| task.id == task_id) else {
            return Response::error(502, "task_admission_incomplete");
        };
        Response::json(202, json!({"ok":true,"task":state.task_document(task)}))
    }

    /// Queue cooperative control for one running pebble. `task_id` is the
    /// product row (`pebble-{core task}`); the control itself targets the Core
    /// child task inside its still-running parent lane.
    fn control_pebble(&self, task_id: &str, action: &str, text: &str) -> Option<Response> {
        let target = {
            let state = self.lock_state();
            let details = state
                .task_details
                .iter()
                .find(|details| details.task_id == task_id)?;
            let parent_id = details.parent_id.clone();
            let child_id = details
                .progress
                .get("childTaskId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| task_id.strip_prefix("pebble-").map(str::to_owned))?;
            let parent = state
                .tasks
                .iter()
                .find(|task| task.id == parent_id && task.status == "running")?;
            let lane = state
                .conversations
                .iter()
                .find(|record| record.id == parent.conversation_id)
                .map_or(0, |record| record.lane);
            (
                parent.conversation_id.clone(),
                parent.id.clone(),
                (parent.owner == "prism").then(|| parent.marble_id.clone()),
                lane,
                child_id,
            )
        };
        let (conversation_id, parent_id, marble_id, lane, child_id) = target;
        let request = SteerRequest {
            conversation_id,
            task_id: parent_id.clone(),
            text: text.to_string(),
            pebble: Some(PebbleControlRequest {
                task_id: child_id,
                action: action.into(),
                text: text.into(),
            }),
            delivery: None,
        };
        let queued = if let Some(marble_id) = marble_id {
            self.prism
                .as_ref()
                .is_some_and(|pool| pool.steer(&marble_id, request))
        } else {
            self.steer.send(lane, request)
        };
        if !queued {
            return Some(Response::error(503, "turn_worker_unavailable"));
        }
        {
            let mut state = self.lock_state();
            state.record_task_control(task_id, action, text);
            state.bump();
        }
        self.save_state();
        self.publish_task_event(task_id, "task.updated");
        self.events.publish(
            "",
            &parent_id,
            "pebble_control_queued",
            json!({"taskId":task_id,"parentTaskId":parent_id,"action":action}),
        );
        self.task_after_control(task_id, 202).or_else(|| {
            Some(Response::json(
                202,
                json!({"accepted":true,"taskId":task_id}),
            ))
        })
    }

    fn cancel_board_task(&self, task_id: &str) -> Response {
        if task_id.starts_with("pebble-")
            && let Some(response) = self.control_pebble(task_id, "stop", "")
        {
            return response;
        }
        let waiting_cancel = {
            let mut state = self.lock_state();
            let cancellable = state
                .tasks
                .iter()
                .find(|task| task.id == task_id)
                .is_some_and(|task| matches!(task.status.as_str(), "waiting" | "blocked"));
            if !cancellable {
                None
            } else {
                state.set_task_status(task_id, "cancelled");
                state.record_task_control(task_id, "stop", "");
                let worker_id = state
                    .task_details
                    .iter()
                    .find(|details| details.task_id == task_id)
                    .map(|details| details.worker_id.clone())
                    .unwrap_or_default();
                if let Some(worker) = state
                    .workers
                    .iter_mut()
                    .find(|worker| worker.id == worker_id)
                {
                    worker.status = "stopped".into();
                    worker.updated_at = crate::worker::now_millis();
                }
                state.bump();
                drop(state);
                self.save_state();
                Some(worker_id)
            }
        };
        if let Some(worker_id) = waiting_cancel {
            self.publish_task_event(task_id, "task.settled");
            if !worker_id.is_empty() {
                self.publish_worker_event(&worker_id);
            }
            return self.task_after_control(task_id, 200).unwrap_or_else(|| {
                Response::json(200, json!({"cancelled":true,"taskId":task_id}))
            });
        }
        let response = self.cancel_task(task_id);
        if !(200..300).contains(&response.status) {
            return response;
        }
        match self.task_after_control(task_id, response.status) {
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
        self.task_after_control(&new_id, response.status)
            .unwrap_or(response)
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
        if task_id.starts_with("pebble-")
            && let Some(response) = self.control_pebble(task_id, "steer", text)
        {
            return response;
        }
        let response = self.steer_turn(&json!({"taskId":task_id,"text":text}).to_string());
        if !(200..300).contains(&response.status) {
            return response;
        }
        self.task_after_control(task_id, response.status)
            .unwrap_or(response)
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
                .and_then(|(_, tasks)| latest_active_task(&state, &tasks, false))
        };
        let Some(task_id) = target else {
            return Response::json(
                409,
                json!({"error":"no_running_turn","message":"this worker has no active task to correct"}),
            );
        };
        let response = if task_id.starts_with("pebble-") {
            self.control_pebble(&task_id, "steer", text)
                .unwrap_or_else(|| Response::error(503, "turn_worker_unavailable"))
        } else {
            self.steer_turn(&json!({"taskId":task_id,"text":text}).to_string())
        };
        if !(200..300).contains(&response.status) {
            return response;
        }
        self.worker_after_control(worker_id, response.status)
            .unwrap_or(response)
    }

    fn stop_board_worker(&self, worker_id: &str) -> Response {
        let target = {
            let state = self.lock_state();
            find_worker_target(&state, worker_id)
                .and_then(|(_, tasks)| latest_active_task(&state, &tasks, true))
        };
        let Some(task_id) = target else {
            return Response::json(
                409,
                json!({"error":"no_running_turn","message":"this worker has no active task to stop"}),
            );
        };
        let response = if task_id.starts_with("pebble-") {
            self.control_pebble(&task_id, "stop", "")
                .unwrap_or_else(|| Response::error(503, "turn_worker_unavailable"))
        } else {
            self.cancel_task(&task_id)
        };
        if !(200..300).contains(&response.status) {
            return response;
        }
        self.worker_after_control(worker_id, response.status)
            .unwrap_or(response)
    }

    fn task_after_control(&self, task_id: &str, status: u16) -> Option<Response> {
        let state = self.lock_state();
        state
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .map(|task| Response::json(status, json!({"task": state.task_document(task)})))
    }

    fn worker_after_control(&self, worker_id: &str, status: u16) -> Option<Response> {
        let state = self.lock_state();
        state
            .worker_documents()
            .into_iter()
            .find(|worker| worker["id"].as_str() == Some(worker_id))
            .map(|worker| Response::json(status, json!({"ok":true,"worker": worker})))
    }
}
