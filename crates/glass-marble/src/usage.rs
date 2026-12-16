//! Contract token accounting shared by task rows, usage routes, tools, and
//! admission limits.

use crate::state::{ProductState, TaskUsage};
use serde_json::{Value, json};

pub(crate) fn canonical_marble_id(id: &str) -> &str {
    if id.is_empty() { "marble" } else { id }
}

/// Runtime usage normalized once for durable task accounting. Core reports
/// uncached input and cache buckets separately; the contract folds every
/// prompt bucket into `inputTokens` while retaining cache-read visibility.
pub(crate) struct RuntimeUsageParts {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
    pub cost_micros: u64,
    pub cost_complete: bool,
}

pub(crate) fn runtime_usage_parts(usage: &Value) -> RuntimeUsageParts {
    let number = |key: &str| usage[key].as_u64().unwrap_or(0);
    RuntimeUsageParts {
        input: number("input")
            .saturating_add(number("cacheRead"))
            .saturating_add(number("cacheWrite")),
        output: number("output"),
        cache_read: number("cacheRead"),
        cache_write: number("cacheWrite"),
        reasoning: number("reasoning"),
        cost_micros: number("costMicros"),
        cost_complete: usage["costComplete"].as_bool().unwrap_or(false),
    }
}

/// Contract usage amount. `inputTokens` is total prompt input, including both
/// cache buckets; `cachedInputTokens` is only the cache-read bucket. Unknown
/// cost remains zero rather than being presented as free.
pub(crate) fn usage_amount(usage: &TaskUsage) -> Value {
    json!({
        "inputTokens": usage.input_tokens,
        "outputTokens": usage.output_tokens,
        "cachedInputTokens": usage.cache_read_tokens,
        "reasoningTokens": usage.reasoning_tokens,
        "totalTokens": usage.total_tokens(),
        "costMicros": usage.visible_cost_micros(),
    })
}

fn add_usage_totals(total: &mut TaskUsage, usage: &TaskUsage) {
    let records = usage.effective_usage_records();
    if records == 0 {
        return;
    }
    total.input_tokens = total.input_tokens.saturating_add(usage.input_tokens);
    total.output_tokens = total.output_tokens.saturating_add(usage.output_tokens);
    total.cache_read_tokens = total
        .cache_read_tokens
        .saturating_add(usage.cache_read_tokens);
    total.cache_write_tokens = total
        .cache_write_tokens
        .saturating_add(usage.cache_write_tokens);
    total.reasoning_tokens = total
        .reasoning_tokens
        .saturating_add(usage.reasoning_tokens);
    total.cost_micros = total.cost_micros.saturating_add(usage.cost_micros);
    total.cost_complete = if total.usage_records == 0 {
        usage.cost_complete
    } else {
        total.cost_complete && usage.cost_complete
    };
    total.usage_records = total.usage_records.saturating_add(records);
    total.updated_at = total.updated_at.max(usage.updated_at);
}

pub(crate) fn marble_card<'a>(
    state: &'a ProductState,
    marble_id: &str,
) -> Option<&'a crate::prism::AgentCard> {
    if canonical_marble_id(marble_id) == "marble" {
        state.prism.default_card.as_ref()
    } else {
        state
            .prism
            .get(canonical_marble_id(marble_id))
            .and_then(|marble| marble.card.as_ref())
    }
}

pub(crate) fn limits_json(state: &ProductState, marble_id: &str) -> Value {
    let card = marble_card(state, marble_id);
    json!({
        "maxTokensPerTurn": card.map(|card| card.max_tokens_per_turn).unwrap_or(0),
        "maxTokensPerDay": card.map(|card| card.max_tokens_per_day).unwrap_or(0),
    })
}

fn usage_for_marble(state: &ProductState, marble_id: &str) -> TaskUsage {
    let marble_id = canonical_marble_id(marble_id);
    let mut total = TaskUsage::default();
    for task in &state.tasks {
        if canonical_marble_id(&task.marble_id) != marble_id {
            continue;
        }
        if let Some(usage) = state.task_usage.get(&task.id) {
            add_usage_totals(&mut total, usage);
        }
    }
    total
}

fn host_usage(state: &ProductState) -> TaskUsage {
    let mut total = TaskUsage::default();
    for task in &state.tasks {
        if let Some(usage) = state.task_usage.get(&task.id) {
            add_usage_totals(&mut total, usage);
        }
    }
    total
}

fn task_rows<'a>(
    state: &'a ProductState,
    marble_id: Option<&'a str>,
) -> impl Iterator<Item = Value> + 'a {
    state.tasks.iter().filter_map(move |task| {
        if let Some(marble_id) = marble_id
            && canonical_marble_id(&task.marble_id) != canonical_marble_id(marble_id)
        {
            return None;
        }
        let usage = state.task_usage.get(&task.id)?;
        usage
            .has_usage()
            .then(|| json!({"taskId": task.id, "usage": usage_amount(usage)}))
    })
}

/// Honest provider quota shape. Core exposes provider/model/credential
/// readiness but no generic quota endpoint, so local token usage is never
/// presented as provider quota.
pub(crate) fn quota_json(auth_status: Option<&Value>) -> Value {
    json!({
        "provider": auth_status
            .and_then(|status| status["provider"].as_str())
            .unwrap_or(""),
        "limitTokens": 0,
        "usedTokens": 0,
        "remainingTokens": 0,
        "resetAt": 0,
        "status": "unknown",
    })
}

pub(crate) fn usage_envelope(
    state: &ProductState,
    auth_status: Option<&Value>,
    marble_id: Option<&str>,
    generated_at: u64,
) -> Value {
    let marble_ids: Vec<String> = if let Some(marble_id) = marble_id {
        vec![canonical_marble_id(marble_id).to_string()]
    } else {
        let mut ids = vec!["marble".to_string()];
        ids.extend(state.prism.marbles.iter().map(|marble| marble.id.clone()));
        ids
    };
    let marbles: Vec<Value> = marble_ids
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "usage": usage_amount(&usage_for_marble(state, id)),
                "limits": limits_json(state, id),
            })
        })
        .collect();
    json!({
        "generatedAt": generated_at,
        "host": usage_amount(&host_usage(state)),
        "quota": quota_json(auth_status),
        "marbles": marbles,
        "tasks": task_rows(state, marble_id).collect::<Vec<_>>(),
    })
}

pub(crate) fn scoped_marble_usage(
    state: &ProductState,
    marble_id: &str,
    auth_status: Option<&Value>,
) -> Value {
    let marble_id = canonical_marble_id(marble_id);
    json!({
        "id": marble_id,
        "usage": usage_amount(&usage_for_marble(state, marble_id)),
        "quota": quota_json(auth_status),
        "limits": limits_json(state, marble_id),
        "tasks": task_rows(state, Some(marble_id)).collect::<Vec<_>>(),
    })
}

fn same_utc_day(left_ms: u64, right_ms: u64) -> bool {
    let left = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(left_ms as i64);
    let right = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(right_ms as i64);
    match (left, right) {
        (Some(left), Some(right)) => left.date_naive() == right.date_naive(),
        _ => left_ms / 86_400_000 == right_ms / 86_400_000,
    }
}

pub(crate) fn tokens_today(state: &ProductState, marble_id: &str, now_ms: u64) -> u64 {
    let marble_id = canonical_marble_id(marble_id);
    let mut total = 0u64;
    for task in &state.tasks {
        if canonical_marble_id(&task.marble_id) != marble_id {
            continue;
        }
        if let Some(usage) = state.task_usage.get(&task.id)
            && same_utc_day(usage.updated_at, now_ms)
        {
            total = total.saturating_add(usage.total_tokens());
        }
    }
    total
}

/// Shared preflight for per-day exhaustion. Zero means unlimited. Days are UTC
/// days because usage is host-side accounting rather than device-local display.
pub(crate) fn daily_limit_error(
    state: &ProductState,
    marble_id: &str,
    now_ms: u64,
) -> Option<String> {
    let limit = marble_card(state, marble_id)
        .map(|card| card.max_tokens_per_day)
        .unwrap_or(0);
    if limit == 0 {
        return None;
    }
    let used = tokens_today(state, marble_id, now_ms);
    (used >= limit).then(|| {
        format!(
            "{} has used {used} of its {limit} token daily budget; new work is refused until the next UTC day",
            canonical_marble_id(marble_id)
        )
    })
}

/// Contract token total carried by one raw runtime usage event.
pub(crate) fn raw_event_total_tokens(usage: &Value) -> u64 {
    usage["input"]
        .as_u64()
        .unwrap_or(0)
        .saturating_add(usage["cacheRead"].as_u64().unwrap_or(0))
        .saturating_add(usage["cacheWrite"].as_u64().unwrap_or(0))
        .saturating_add(usage["output"].as_u64().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::TaskRecord;

    fn usage(
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        cost: u64,
        complete: bool,
        at: u64,
    ) -> TaskUsage {
        let mut usage = TaskUsage::default();
        usage.add_usage(
            input,
            output,
            cache_read,
            cache_write,
            7,
            cost,
            complete,
            at,
        );
        usage
    }

    #[test]
    fn usage_amount_reports_contract_prompt_totals_and_hides_partial_cost() {
        let mut total = usage(110, 20, 10, 90, 500, true, 1_700_000_000_000);
        assert_eq!(total.total_tokens(), 130);
        assert_eq!(
            usage_amount(&total),
            json!({
                "inputTokens": 110,
                "outputTokens": 20,
                "cachedInputTokens": 10,
                "reasoningTokens": 7,
                "totalTokens": 130,
                "costMicros": 500,
            })
        );

        let incomplete = usage(10, 5, 0, 0, 0, false, 1_700_000_000_001);
        total.add_usage(
            incomplete.input_tokens,
            incomplete.output_tokens,
            incomplete.cache_read_tokens,
            incomplete.cache_write_tokens,
            incomplete.reasoning_tokens,
            incomplete.cost_micros,
            incomplete.cost_complete,
            incomplete.updated_at,
        );
        assert_eq!(usage_amount(&total)["costMicros"], 0);
    }

    #[test]
    fn envelope_aggregates_empty_marble_ids_as_the_default_marble() {
        let mut state = ProductState::default();
        let now = 1_700_000_000_000;
        state.tasks.push(TaskRecord {
            id: "default-task".into(),
            marble_id: String::new(),
            ..TaskRecord::default()
        });
        state.task_usage.insert(
            "default-task".into(),
            usage(110, 20, 10, 90, 500, true, now),
        );
        let marble = state
            .prism
            .add("Researcher", "Research", "circle", 100, "", "")
            .unwrap();
        let marble_id = marble.id.clone();
        state.tasks.push(TaskRecord {
            id: "research-task".into(),
            marble_id: marble_id.clone(),
            ..TaskRecord::default()
        });
        state
            .task_usage
            .insert("research-task".into(), usage(11, 2, 1, 9, 50, true, now));

        let envelope = usage_envelope(
            &state,
            Some(&json!({"provider":"anthropic","model":"claude"})),
            None,
            now,
        );
        assert_eq!(envelope["host"]["inputTokens"], 121);
        assert_eq!(envelope["host"]["cachedInputTokens"], 11);
        assert_eq!(envelope["host"]["totalTokens"], 143);
        assert_eq!(envelope["quota"]["provider"], "anthropic");
        assert_eq!(envelope["quota"]["status"], "unknown");
        let default = envelope["marbles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "marble")
            .unwrap();
        assert_eq!(default["usage"]["inputTokens"], 110);
        assert_eq!(default["usage"]["outputTokens"], 20);
        assert_eq!(envelope["tasks"].as_array().unwrap().len(), 2);

        let scoped = usage_envelope(&state, None, Some("marble"), now);
        assert_eq!(scoped["marbles"].as_array().unwrap().len(), 1);
        assert_eq!(scoped["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(scoped["tasks"][0]["taskId"], "default-task");
    }

    #[test]
    fn daily_limit_counts_contract_tokens_by_utc_day_and_zero_is_unlimited() {
        let mut state = ProductState::default();
        let now = 1_700_006_400_000;
        state.prism.default_card = Some(crate::prism::AgentCard {
            max_tokens_per_turn: 100,
            max_tokens_per_day: 130,
            ..crate::prism::AgentCard::default()
        });
        state.tasks.push(TaskRecord {
            id: "default-task".into(),
            marble_id: String::new(),
            ..TaskRecord::default()
        });
        state
            .task_usage
            .insert("default-task".into(), usage(110, 20, 10, 90, 0, false, now));
        assert_eq!(tokens_today(&state, "", now), 130);
        let error = daily_limit_error(&state, "marble", now).unwrap();
        assert!(error.contains("130 of its 130"), "{error}");
        assert!(error.contains("next UTC day"), "{error}");
        assert!(daily_limit_error(&state, "marble", now + 86_400_000).is_none());

        state
            .prism
            .default_card
            .as_mut()
            .unwrap()
            .max_tokens_per_day = 0;
        assert!(daily_limit_error(&state, "", now).is_none());
    }

    #[test]
    fn raw_event_total_counts_uncached_cache_buckets_and_output() {
        let raw = json!({
            "input": 1,
            "cacheRead": 2,
            "cacheWrite": 4,
            "output": 8,
            "reasoning": 7,
        });
        assert_eq!(raw_event_total_tokens(&raw), 15);
    }
    #[test]
    fn runtime_usage_parts_fold_cache_write_into_contract_input() {
        let parts = runtime_usage_parts(&json!({
            "input": 1,
            "cacheRead": 2,
            "cacheWrite": 4,
            "output": 8,
            "reasoning": 3,
            "costMicros": 9,
            "costComplete": true,
        }));
        assert_eq!(parts.input, 7);
        assert_eq!(parts.output, 8);
        assert_eq!(parts.cache_read, 2);
        assert_eq!(parts.cache_write, 4);
        assert_eq!(parts.reasoning, 3);
        assert_eq!(parts.cost_micros, 9);
        assert!(parts.cost_complete);

        let legacy: crate::state::TaskUsage = serde_json::from_value(json!({
            "inputTokens": 1,
            "outputTokens": 2,
            "cacheReadTokens": 1,
            "toolCalls": 3,
        }))
        .unwrap();
        assert_eq!(legacy.cache_write_tokens, 0);
        assert_eq!(legacy.reasoning_tokens, 0);
        assert_eq!(legacy.cost_micros, 0);
        assert_eq!(legacy.usage_records, 0);
        assert!(legacy.has_usage());
        assert_eq!(legacy.effective_usage_records(), 1);

        let mut state = ProductState::default();
        state.tasks.push(TaskRecord {
            id: "legacy-task".into(),
            ..TaskRecord::default()
        });
        state.task_usage.insert("legacy-task".into(), legacy);
        let envelope = usage_envelope(&state, None, None, 1);
        assert_eq!(envelope["host"]["inputTokens"], 1);
        assert_eq!(envelope["host"]["outputTokens"], 2);
        assert_eq!(envelope["tasks"].as_array().unwrap().len(), 1);
    }
}
