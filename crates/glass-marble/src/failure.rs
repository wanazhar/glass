use serde::{Deserialize, Serialize};

pub const MESSAGE: &str = "Couldn't get a reply from the model. Try again.";

pub(crate) fn transient(error: &str) -> bool {
    let normalized = error.to_ascii_lowercase();
    matches!(
        FailureInfo::of(error).category.as_str(),
        "network" | "timeout"
    ) || ["http 429", "http 502", "http 503", "http 504"]
        .iter()
        .any(|status| normalized.contains(status))
}

pub(crate) fn provider_limited(error: &str) -> bool {
    error.to_ascii_lowercase().contains("http 429")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureInfo {
    pub category: String,
    pub retryable: bool,
    pub diagnostics: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl FailureInfo {
    pub fn of(error: &str) -> Self {
        let normalized = error.to_lowercase();
        let kind = runtime_kind(&normalized);
        let category = if missing_connection(&normalized) || kind == Some("authentication") {
            "not_connected"
        } else if kind == Some("provider") {
            if normalized.contains("timed out") || normalized.contains("timeout") {
                "timeout"
            } else if ["network", "connection", "transport", "broken pipe", "eof"]
                .iter()
                .any(|word| normalized.contains(word))
            {
                "network"
            } else {
                "provider_rejected"
            }
        } else if kind.is_some() || internal_engine_error(&normalized) {
            "engine_protocol"
        } else if normalized.contains("provider_rejected")
            || normalized.contains("[generation failed]")
            || normalized.contains("provider's requirements")
            || normalized.contains("rejected")
        {
            "provider_rejected"
        } else if normalized.contains("timed out") || normalized.contains("timeout") {
            "timeout"
        } else if ["network", "connection", "transport", "broken pipe", "eof"]
            .iter()
            .any(|word| normalized.contains(word))
        {
            "network"
        } else {
            "unknown"
        };
        let reason =
            matches!(category, "not_connected" | "engine_protocol").then(|| plain_reason(error));
        let mut diagnostics = format!(
            "Engine turn failed; category={category}. Provider response and request data omitted."
        );
        if let Some(reason) = &reason {
            diagnostics.push_str(" Reason: ");
            diagnostics.push_str(reason);
        }
        Self {
            category: category.into(),
            retryable: true,
            diagnostics,
            reason,
        }
    }
}

fn runtime_kind(error: &str) -> Option<&str> {
    let start = error.find("runtime error")?;
    let rest = &error[start..];
    let start = rest.find(" kind=")? + " kind=".len();
    let tail = &rest[start..];
    let end = tail.find(':').unwrap_or(tail.len());
    match &tail[..end] {
        kind @ ("protocol" | "unsupported_method" | "invalid_input" | "busy" | "limit"
        | "authentication" | "provider" | "operation") => Some(kind),
        _ => None,
    }
}

fn internal_engine_error(error: &str) -> bool {
    error.contains("update glass-core")
        || error.contains("glass-core runtime")
        || error.contains("unexpected runtime response id")
        || error.contains("durable/create returned")
        || error.contains("durable/fork returned")
        || error.contains("durable/submit returned")
        || error.contains("durable/inspect returned")
        || error.contains("invalid core configuration")
}

fn missing_connection(error: &str) -> bool {
    error.contains("not connected:")
        || ((error.contains("api_key") || error.contains("api key")) && error.contains("missing"))
        || error.contains("saved connection was removed")
        || error.contains("saved credentials were removed")
        || error.contains("open /login")
        || (error.contains("credential") && error.contains("missing"))
}

fn compact_reason(error: &str, limit: usize) -> String {
    let error = error
        .strip_prefix("glass-marble protocol error: ")
        .or_else(|| error.strip_prefix("glass-marble runtime error: "))
        .unwrap_or(error);
    let redacted = glass_redaction::redact_text(error);
    let mut reason = String::new();
    let mut whitespace = true;
    for character in redacted.chars() {
        if character.is_control() || character.is_whitespace() {
            if !whitespace {
                reason.push(' ');
                whitespace = true;
            }
        } else {
            reason.push(character);
            whitespace = false;
        }
        if reason.len() >= limit {
            break;
        }
    }
    while reason.len() > limit && !reason.is_char_boundary(reason.len()) {
        reason.pop();
    }
    reason.trim_end().to_owned()
}

fn plain_reason(error: &str) -> String {
    let reason = compact_reason(error, 480);
    let reason = reason.trim_end_matches('.');
    if reason.is_empty() {
        "The provider connection is not ready. Sign in again and retry.".into()
    } else {
        format!("{reason}.")
    }
}

pub(crate) fn log_detail(error: &str) -> String {
    let reason = compact_reason(error, 1200);
    if reason.is_empty() {
        "unavailable".into()
    } else {
        reason
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_categorize_without_retaining_provider_or_request_secrets() {
        for (raw, category) in [
            ("[Generation failed] secret-token", "provider_rejected"),
            ("connection failed token=secret-token", "network"),
            ("request timed out secret-token", "timeout"),
            ("", "unknown"),
            ("unexpected secret-token", "unknown"),
            (
                "Not connected: ANTHROPIC_API_KEY is missing. Open /login to choose a provider and sign in.",
                "not_connected",
            ),
        ] {
            let failure = FailureInfo::of(raw);
            assert_eq!(failure.category, category);
            assert!(failure.retryable);
            assert!(
                !serde_json::to_string(&failure)
                    .unwrap()
                    .contains("secret-token")
            );
        }
    }

    #[test]
    fn missing_credentials_have_a_plain_safe_reason() {
        let failure = FailureInfo::of(
            "Not connected: ANTHROPIC_API_KEY is missing. Open /login to choose a provider and sign in.",
        );
        assert_eq!(failure.category, "not_connected");
        let reason = failure.reason.expect("not-connected reason");
        assert!(reason.contains("ANTHROPIC_API_KEY is missing"));
        assert!(failure.diagnostics.contains(&reason));
    }

    #[test]
    fn lowercase_http_rate_limit_is_transient_and_identified_as_a_provider_limit() {
        let error = "http 429: rate limit exceeded";
        assert!(transient(error));
        assert!(provider_limited(error));
    }
}
