//! Run-grouped Activity projection (A13).
//!
//! Activity is organized around agent runs (one row per turn/task) instead of
//! raw tool events. Host `control.ledger` entries and Core-native tool
//! transcript rows fold into their owning run so the user sees what each agent
//! did, how many tools it ran, and whether anything was denied or cancelled.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::state::{PendingApproval, ProductState, TaskUsage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityFilter {
    All,
    Approvals,
    DeniedCancelled,
}

impl ActivityFilter {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("approvals") => Self::Approvals,
            Some("denied")
            | Some("cancelled")
            | Some("denied_cancelled")
            | Some("denied-cancelled") => Self::DeniedCancelled,
            _ => Self::All,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityToolCall {
    pub id: String,
    pub tool: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// `allowed`, `approved`, `denied`, or `completed`.
    pub decision: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRun {
    pub id: String,
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub agent_id: String,
    pub agent_name: String,
    pub prompt: String,
    /// `running`, `completed`, `denied`, `cancelled`, `failed`, or `interrupted`.
    pub status: String,
    pub started_at: u64,
    pub tool_count: usize,
    pub denied_count: usize,
    pub approved_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ActivityToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TaskUsage>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityCounts {
    pub all: usize,
    pub approvals: usize,
    pub denied_cancelled: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivitySnapshot {
    pub pending_approvals: Vec<PendingApproval>,
    pub runs: Vec<ActivityRun>,
    pub counts: ActivityCounts,
}

fn resolve_agent(state: &ProductState, marble_id: &str, conversation_id: &str) -> (String, String) {
    if !marble_id.is_empty() && marble_id != "marble" {
        if let Some(agent) = state.prism.get(marble_id) {
            return (agent.id.clone(), agent.name.clone());
        }
        return (marble_id.to_string(), marble_id.to_string());
    }
    if let Some(agent) = state.conversation_agent(conversation_id) {
        return (agent.id.clone(), agent.name.clone());
    }
    let default = state.prism.default_marble();
    ("marble".into(), default.name)
}

fn summarize_prompt(text: &str) -> String {
    let trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() <= 120 {
        return trimmed;
    }
    let prefix: String = trimmed.chars().take(119).collect();
    format!("{prefix}…")
}

/// Build the run-grouped Activity snapshot from durable product state.
pub fn build_snapshot(state: &ProductState, filter: ActivityFilter) -> ActivitySnapshot {
    let mut runs_by_id: HashMap<String, ActivityRun> = HashMap::new();

    for task in &state.tasks {
        let (agent_id, agent_name) = resolve_agent(state, &task.marble_id, &task.conversation_id);
        let thread_id = state.task_threads.get(&task.id).cloned();
        let prompt = if task.prompt.trim().is_empty() {
            state
                .transcript
                .iter()
                .find(|entry| entry.task_id == task.id && entry.kind == "user")
                .map(|entry| summarize_prompt(&entry.text))
                .unwrap_or_else(|| "Agent turn".into())
        } else {
            summarize_prompt(&task.prompt)
        };
        runs_by_id.insert(
            task.id.clone(),
            ActivityRun {
                id: task.id.clone(),
                conversation_id: task.conversation_id.clone(),
                thread_id,
                agent_id,
                agent_name,
                prompt,
                status: task.status.clone(),
                started_at: task.at,
                tool_count: 0,
                denied_count: 0,
                approved_count: 0,
                tools: Vec::new(),
                usage: state.task_usage.get(&task.id).cloned(),
            },
        );
    }

    // Fold host-governed control ledger decisions into their owning run.
    for (idx, entry) in state.control.ledger.iter().enumerate() {
        let run_id = if !entry.task_id.is_empty() {
            entry.task_id.clone()
        } else {
            format!("ledger-{}-{idx}", entry.at)
        };
        let run = runs_by_id.entry(run_id.clone()).or_insert_with(|| {
            let (agent_id, agent_name) = resolve_agent(state, "", &entry.conversation_id);
            ActivityRun {
                id: run_id,
                conversation_id: entry.conversation_id.clone(),
                thread_id: None,
                agent_id,
                agent_name,
                prompt: format!("{} {}", entry.tool, entry.path).trim().to_string(),
                status: if entry.decision == "denied" {
                    "denied".into()
                } else {
                    "completed".into()
                },
                started_at: entry.at,
                tool_count: 0,
                denied_count: 0,
                approved_count: 0,
                tools: Vec::new(),
                usage: None,
            }
        });
        run.tools.push(ActivityToolCall {
            id: format!("ctrl-{idx}-{}", entry.at),
            tool: entry.tool.clone(),
            path: entry.path.clone(),
            decision: entry.decision.clone(),
            reason: entry.reason.clone(),
            at: entry.at,
        });
        run.tool_count += 1;
        if entry.decision == "denied" {
            run.denied_count += 1;
        } else if entry.decision == "approved" {
            run.approved_count += 1;
        }
    }

    // Fold Core-native tool transcript entries into their owning run when not
    // already represented by a host control entry.
    for (idx, entry) in state.transcript.iter().enumerate() {
        if entry.kind != "tool" || entry.task_id.is_empty() {
            continue;
        }
        let Some(run) = runs_by_id.get_mut(&entry.task_id) else {
            continue;
        };
        let tool_name = entry
            .tool_details
            .as_ref()
            .and_then(|d| {
                let name = d.command.trim();
                (!name.is_empty()).then_some(name.to_string())
            })
            .unwrap_or_else(|| {
                entry
                    .text
                    .lines()
                    .next()
                    .unwrap_or("tool")
                    .trim()
                    .to_string()
            });
        if run
            .tools
            .iter()
            .any(|existing| existing.tool == tool_name && existing.at.abs_diff(entry.at) <= 2_000)
        {
            continue;
        }
        run.tools.push(ActivityToolCall {
            id: format!("tool-{idx}-{}", entry.at),
            tool: tool_name,
            path: String::new(),
            decision: "completed".into(),
            reason: String::new(),
            at: entry.at,
        });
        run.tool_count += 1;
    }

    let mut all_runs: Vec<ActivityRun> = runs_by_id
        .into_values()
        .map(|mut run| {
            run.tools.sort_by_key(|t| t.at);
            if run.denied_count > 0 && run.status == "completed" {
                run.status = "denied".into();
            }
            run
        })
        .collect();
    all_runs.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| b.id.cmp(&a.id))
    });

    let is_approval_run = |run: &ActivityRun| run.approved_count > 0 || run.denied_count > 0;
    let is_denied_cancelled = |run: &ActivityRun| {
        run.denied_count > 0
            || matches!(
                run.status.as_str(),
                "denied" | "cancelled" | "failed" | "interrupted"
            )
    };

    let counts = ActivityCounts {
        all: all_runs.len(),
        approvals: state.approvals.len()
            + all_runs.iter().filter(|run| is_approval_run(run)).count(),
        denied_cancelled: all_runs
            .iter()
            .filter(|run| is_denied_cancelled(run))
            .count(),
    };

    let runs = match filter {
        ActivityFilter::All => all_runs,
        ActivityFilter::Approvals => all_runs.into_iter().filter(is_approval_run).collect(),
        ActivityFilter::DeniedCancelled => {
            all_runs.into_iter().filter(is_denied_cancelled).collect()
        }
    };

    ActivitySnapshot {
        pending_approvals: state.approvals.clone(),
        runs,
        counts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ControlEntry;
    use crate::state::{TaskRecord, TranscriptEntry};

    #[test]
    fn folds_multiple_tools_into_one_run_and_filters_accurately() {
        let mut state = ProductState::default();
        state.tasks.push(TaskRecord {
            id: "task-1".into(),
            conversation_id: "conv-1".into(),
            marble_id: "researcher".into(),
            status: "completed".into(),
            owner: "prism".into(),
            prompt: "Research P=NP status".into(),
            at: 2_000,
            routine_id: String::new(),
        });
        state.tasks.push(TaskRecord {
            id: "task-2".into(),
            conversation_id: "conv-1".into(),
            marble_id: "marble".into(),
            status: "cancelled".into(),
            owner: "agent".into(),
            prompt: "Cancelled run".into(),
            at: 3_000,
            routine_id: String::new(),
        });
        state.control.ledger.push(ControlEntry {
            at: 2_100,
            conversation_id: "conv-1".into(),
            task_id: "task-1".into(),
            tool: "glass.web.search".into(),
            path: String::new(),
            decision: "approved".into(),
            reason: "approved once".into(),
        });
        state.transcript.push(TranscriptEntry {
            conversation_id: "conv-1".into(),
            kind: "tool".into(),
            text: "read_file".into(),
            task_id: "task-1".into(),
            at: 2_200,
            ..Default::default()
        });

        let all = build_snapshot(&state, ActivityFilter::All);
        assert_eq!(all.runs.len(), 2);
        assert_eq!(all.runs[0].id, "task-2");
        assert_eq!(all.runs[1].id, "task-1");
        assert_eq!(all.runs[1].tool_count, 2);
        assert_eq!(all.runs[1].approved_count, 1);
        assert_eq!(all.counts.all, 2);
        assert_eq!(all.counts.approvals, 1);
        assert_eq!(all.counts.denied_cancelled, 1);

        let approvals = build_snapshot(&state, ActivityFilter::Approvals);
        assert_eq!(approvals.runs.len(), 1);
        assert_eq!(approvals.runs[0].id, "task-1");

        let denied = build_snapshot(&state, ActivityFilter::DeniedCancelled);
        assert_eq!(denied.runs.len(), 1);
        assert_eq!(denied.runs[0].id, "task-2");
    }
}
