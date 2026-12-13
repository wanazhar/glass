//! Shared logging redaction for the Core host stack.
//!
//! Redaction happens before a diagnostic record is serialized, not by trusting
//! each callsite to remember what is sensitive. The patterns are deliberately
//! conservative: a false positive loses one debugging detail, a false negative
//! writes a credential to disk.

use serde_json::Value;
use std::sync::OnceLock;

const REDACTED: &str = "[redacted]";

/// Placeholder used when a human supplied a credential-shaped answer that
/// must be acknowledged without copying the value into model context or state.
pub const SECRET_ANSWER_PLACEHOLDER: &str = "[secret provided]";

/// Whether free-text prompt wording is asking for credential material. This
/// deliberately over-matches unusual uses of "key": losing one plaintext
/// answer is harmless compared with persisting a credential.
pub fn asks_for_credential(text: &str) -> bool {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN
        .get_or_init(|| {
            regex::Regex::new(
                r"(?i)(?:^|[^A-Za-z0-9])(password|passphrase|passwd|secret|token|pin|key|apikey|credential|otp|2fa)(?:$|[^A-Za-z0-9])|(?:verification|authentication|auth|one[-_ ]?time)[-_ ]?code",
            )
            .expect("credential-question pattern compiles")
        })
        .is_match(text)
}

fn sensitive_key(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    normalized.contains("apikey")
        || normalized.contains("token")
        || normalized.contains("secret")
        || normalized.contains("password")
        || normalized.contains("passwd")
        || normalized.contains("credential")
        || normalized.contains("authorization")
        || normalized.contains("authheader")
        || normalized.contains("cookie")
        || normalized.contains("pairingcode")
        || normalized.contains("ownercode")
        || normalized.contains("privatekey")
        || normalized == "code"
        || normalized == "sig"
        || normalized == "signature"
}

fn replacements() -> &'static [(regex::Regex, &'static str)] {
    static PATTERNS: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            // HTTP authorization and common provider tokens.
            (r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{8,}", "$1[redacted]"),
            (r"sk-[A-Za-z0-9_-]{12,}", REDACTED),
            (r"ghp_[A-Za-z0-9_]{12,}", REDACTED),
            (r"github_pat_[A-Za-z0-9_]{12,}", REDACTED),
            (r"xox[baprs]-[A-Za-z0-9-]{10,}", REDACTED),
            (r"glpat-[A-Za-z0-9_-]{20,}", REDACTED),
            (r"hf_[A-Za-z0-9]{20,}", REDACTED),
            (r"AIza[0-9A-Za-z_-]{35}", REDACTED),
            (r"AKIA[0-9A-Z]{16}", REDACTED),
            (r"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}", REDACTED),
            // Labelled secrets in JSON-ish, shell-ish, and header-ish text.
            (
                r#"(?i)((?:api[-_ ]?key|access[-_ ]?token|auth[-_ ]?token|refresh[-_ ]?token|secret|password|passwd|credential|pairing[-_ ]?code|owner[-_ ]?code|authorization|cookie)["']?\s*[:=]\s*["']?)[^\s,"'}]{4,}"#,
                "$1[redacted]",
            ),
            // Pairing and owner codes are often dictated in prose ("pairing
            // code 123456") rather than written as key/value fields.
            (
                r#"(?i)((?:pairing|owner)[-_ ]?code["']?\s+(?:is\s+)?["']?)[A-Za-z0-9-]{4,}"#,
                "$1[redacted]",
            ),
            // Presigned URLs and callback-style codes.
            (
                r"(?i)((?:x-amz-signature|x-amz-credential|x-amz-security-token|x-goog-signature|x-goog-credential|x-goog-token|signature|sig|token|access_token|code|password|passwd|secret|key)=)[^&\s]{4,}",
                "$1[redacted]",
            ),
            // Embedded key material and personal data that recurs in
            // transcripts, notifications and API payloads.
            (
                r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
                "[redacted-private-key]",
            ),
            (r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}", "[redacted-email]"),
            (r"\+[1-9]\d[\d .()-]{6,}\d", "[redacted-phone]"),
            (r"\b\(?\d{3}\)?[ .-]\d{3}[ .-]\d{4}\b", "[redacted-phone]"),
            (r"\b(?:\d{4}[ -]){3}\d{4}\b", "[redacted-card]"),
        ]
        .into_iter()
        .filter_map(|(pattern, replacement)| {
            regex::Regex::new(pattern).ok().map(|regex| (regex, replacement))
        })
        .collect()
    })
}

fn sensitive_environment_values() -> &'static [String] {
    static VALUES: OnceLock<Vec<String>> = OnceLock::new();
    VALUES.get_or_init(|| {
        std::env::vars_os()
            .filter_map(|(key, value)| {
                let value = value.to_string_lossy().into_owned();
                (sensitive_key(&key.to_string_lossy()) && value.len() >= 4).then_some(value)
            })
            .collect()
    })
}

/// Redact credentials, owner/pairing codes, presigned URL secrets, auth
/// headers, and common personal identifiers from free text.
pub fn redact_text(text: &str) -> String {
    let mut redacted = text.to_owned();
    for (pattern, replacement) in replacements() {
        redacted = pattern.replace_all(&redacted, *replacement).into_owned();
    }
    for secret in sensitive_environment_values() {
        if !secret.is_empty() && redacted.contains(secret) {
            redacted = redacted.replace(secret, REDACTED);
        }
    }
    redacted
}

/// Deep-redact a JSON value. Keys that are intrinsically sensitive have their
/// whole value removed; ordinary strings are scanned for embedded credentials.
pub fn redact_value(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| {
                    if sensitive_key(key) {
                        (key.clone(), Value::String(REDACTED.into()))
                    } else {
                        (key.clone(), redact_value(value))
                    }
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(redact_value).collect()),
        Value::String(text) => Value::String(redact_text(text)),
        other => other.clone(),
    }
}

/// Redact caller-supplied environment entries for tool diagnostics. Sensitive
/// variable values are removed wholesale; PATH is preserved because launch and
/// shell bugs are usually PATH bugs.
pub fn redacted_environment_entries(entries: &[(String, String)]) -> Value {
    Value::Object(
        entries
            .iter()
            .map(|(key, value)| {
                let value = if sensitive_key(key) {
                    REDACTED.into()
                } else {
                    redact_text(value)
                };
                (key.clone(), Value::String(value))
            })
            .collect(),
    )
}

/// Redact this process's environment for tools that do not spawn a more
/// specific child environment.
pub fn redacted_environment() -> Value {
    let entries = std::env::vars_os()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect::<Vec<_>>();
    redacted_environment_entries(&entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_question_wording_is_detected_conservatively() {
        for text in [
            "What is the password?",
            "Paste the API key",
            "Enter your PIN",
            "Provide the access token",
            "Type the one-time code",
            "Paste API_KEY here",
        ] {
            assert!(asks_for_credential(text), "{text}");
        }
        assert!(!asks_for_credential("Which region should deploy use?"));
        assert!(!asks_for_credential("Do you want keyboard shortcuts?"));
    }

    #[test]
    fn labelled_and_structured_secrets_are_removed() {
        let value = redact_value(&serde_json::json!({
            "password": "hunter2",
            "nested": {"text": "Authorization: Bearer abcdef1234567890"},
            "url": "https://objects.example/file?X-Amz-Signature=abcdef123456&ok=1",
            "email": "person@example.com",
        }));
        let encoded = value.to_string();
        assert!(!encoded.contains("hunter2"));
        assert!(!encoded.contains("abcdef1234567890"));
        assert!(!encoded.contains("X-Amz-Signature=abcdef123456"));
        assert!(!encoded.contains("person@example.com"));
    }
}
