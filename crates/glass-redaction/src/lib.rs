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

const CREDENTIAL_TERM: &str = r"(?:password|passphrase|passwd|passcode|secret|token|pin|key|api[-_ ]?key|credential|otp|2fa|(?:verification|authentication|auth|one[-_ ]?time)[-_ ]?code)";

fn credential_decision_pattern() -> &'static regex::Regex {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^\s*(?:should\s+(?:i|we|the|this|it)\b|what\s+(?:should|do)\s+(?:i|we)\b|do\s+you\s+(?:want|prefer)\b|would\s+you\s+(?:like|prefer)\b|which\b)",
        )
        .expect("credential-decision pattern compiles")
    })
}

fn decision_question_opening(text: &str) -> bool {
    credential_decision_pattern().is_match(text)
}

fn credential_clause_pattern() -> &'static regex::Regex {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        regex::Regex::new(r"(?i)[.?!\n;]+|\b(?:then|if so)\b")
            .expect("credential-clause pattern compiles")
    })
}

fn credential_label_pattern() -> &'static regex::Regex {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        let term = CREDENTIAL_TERM;
        regex::Regex::new(&format!(
            r"(?i)^\s*(?:(?:your|the|this|that|new|current)\s+){{0,2}}{term}\s*[?.!,:]*\s*$"
        ))
        .expect("credential-label pattern compiles")
    })
}

fn credential_request_patterns() -> &'static [regex::Regex] {
    static PATTERNS: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let term = CREDENTIAL_TERM;
        [
            format!(
                r"(?i)\b(?:enter|type|provide|paste|input|supply|share|send|give|submit|confirm)\b[^?.!\n]{{0,80}}\b{term}\b"
            ),
            format!(
                r"(?i)\bwhat(?:['’]s|s|\s+is)\s+(?:(?:your|the|this|that)\s+)?(?:[\w-]+\s+){{0,2}}\b{term}\b"
            ),
            format!(
                r"(?i)\b(?:i|we)\s+(?:need|require)\s+(?:(?:your|the)\s+)?\b{term}\b"
            ),
            r"(?i)\b(?:choose|set|create)\s+(?:(?:a|your|the|new)\s+){0,2}(?:password|passphrase|pin)\b".to_owned(),
            format!(r"(?i)\b{term}\s+(?:is\s+)?(?:required|needed)\b"),
            format!(r"(?i)^\s*(?:please\s+)?\b{term}\b[\s?.!,]*(?:please[\s?.!,]*)?$"),
        ]
        .into_iter()
        .map(|pattern| regex::Regex::new(&pattern).expect("credential-request pattern compiles"))
        .collect()
    })
}

/// Whether free-text prompt wording asks the person to enter credential
/// material. Credential nouns also appear in yes/no decisions ("should I reset
/// the password?"); those answers are ordinary choices and must not be hidden
/// from the agent, so detection looks for request wording rather than the
/// noun alone.
pub fn asks_for_credential(text: &str) -> bool {
    credential_clause_pattern().split(text).any(|clause| {
        !decision_question_opening(clause)
            && credential_request_patterns()
                .iter()
                .any(|pattern| pattern.is_match(clause))
    })
}

/// Whether a question/header pair asks for credential material. A bare
/// credential label in the header often names the subject of a decision rather
/// than requesting the value, so a decision-form question takes precedence
/// over that label. Explicit request wording in either field still counts.
pub fn credential_prompt_present(question: &str, header: &str) -> bool {
    asks_for_credential(question)
        || (asks_for_credential(header)
            && !(decision_question_opening(question)
                && credential_label_pattern().is_match(header)))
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
        || normalized.contains("accesskey")
        || normalized.contains("dsn")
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
            // Credentials embedded in a connection URL — postgres://user:pw@,
            // redis://:pw@, amqp://user:pw@ — the password never survives even
            // when the variable name that carried it looked innocent.
            (
                r"([a-zA-Z][a-zA-Z0-9+.-]*://[^\s/@:]+:)[^\s/@]+@",
                "$1[redacted]@",
            ),
            (
                r"(^|[^A-Za-z0-9])sk-[A-Za-z0-9_-]{12,}",
                "$1[redacted]",
            ),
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

/// Process-wide registry of exact secret strings: the owner token, vault key
/// material, decrypted credentials, broker tickets, pairing codes — values no
/// pattern can anticipate because they are random. Anything registered is
/// scrubbed out of every `redact_text` everywhere, so a credential printed by
/// an unconfined shell still cannot reach the transcript, the event stream,
/// the state document, a push notification, or a diagnostic log. Values stay
/// registered after rotation on purpose: an old secret in an old log line is
/// still a secret. Registration is append-only and idempotent.
fn exact_secrets() -> &'static std::sync::RwLock<Vec<String>> {
    static REGISTRY: OnceLock<std::sync::RwLock<Vec<String>>> = OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::RwLock::new(Vec::new()))
}

/// Register one exact secret value for process-wide redaction. Values shorter
/// than 4 characters are ignored: redacting a two-character string everywhere
/// would destroy ordinary text, and anything that short is not a credential
/// this registry can protect without collateral damage.
pub fn register_exact_secret(value: &str) {
    if value.len() < 4 {
        return;
    }
    let mut registry = exact_secrets()
        .write()
        .unwrap_or_else(|error| error.into_inner());
    if !registry.iter().any(|registered| registered == value) {
        registry.push(value.to_owned());
    }
}

/// Register every exact secret value in one batch.
pub fn register_exact_secrets<'a>(values: impl IntoIterator<Item = &'a str>) {
    for value in values {
        register_exact_secret(value);
    }
}

fn redact_exact(text: &str) -> String {
    let registry = exact_secrets()
        .read()
        .unwrap_or_else(|error| error.into_inner());
    let mut redacted = text.to_owned();
    for secret in registry.iter() {
        if redacted.contains(secret) {
            redacted = redacted.replace(secret, REDACTED);
        }
    }
    redacted
}

/// Redact credentials, owner/pairing codes, presigned URL secrets, auth
/// headers, and common personal identifiers from free text.
pub fn redact_text(text: &str) -> String {
    let mut redacted = redact_exact(text);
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
                    // Only strings are blanked by key name: a boolean or
                    // number under a key like "secret" is metadata about the
                    // shape of a credential — not a credential — and blanking
                    // it corrupts the structure consumers rely on.
                    if sensitive_key(key) && value.is_string() {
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

/// Redact every string in a document, leaving structure, keys and non-string
/// values exactly as they were. This is the surface-safe shape for documents
/// clients legitimately read — unlike `redact_value`, nothing is blanked by
/// key name, so state documents keep their device registrations and settings
/// while exact-registered secrets and credential shapes still cannot cross.
pub fn redact_strings(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (key.clone(), redact_strings(value)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(redact_strings).collect()),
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

/// Environment for diagnostics that must never carry a value: variable
/// NAMES only, plus PATH with its entries text-redacted because launch and
/// shell bugs are usually PATH bugs. Any other value — even one whose name
/// looks innocent, like DATABASE_URL or AWS_ACCESS_KEY_ID — is a credential
/// shaped exactly unlike its key, so none of them are written anywhere.
pub fn environment_names_entries(entries: &[(String, String)]) -> Value {
    let mut names: Vec<String> = entries.iter().map(|(key, _)| key.clone()).collect();
    names.sort();
    let names: Vec<Value> = names.into_iter().map(Value::String).collect();
    let path = entries
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| redact_text(value));
    match path {
        Some(path) => serde_json::json!({"names": names, "PATH": path}),
        None => serde_json::json!({"names": names}),
    }
}

/// This process's environment, names only, for tool diagnostics.
pub fn environment_names() -> Value {
    let entries = std::env::vars_os()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect::<Vec<_>>();
    environment_names_entries(&entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_registered_secrets_are_redacted_anywhere_in_text() {
        let unique = format!("exact-secret-{}", std::process::id());
        register_exact_secret(&unique);
        let text = format!("prefix {unique} suffix");
        let redacted = redact_text(&text);
        assert!(
            !redacted.contains(&unique),
            "the exact value never survives: {redacted}"
        );
        assert!(redacted.contains("[redacted]"));
        // Registration is idempotent and short values are ignored.
        register_exact_secret(&unique);
        register_exact_secret("ab");
        assert_eq!(redact_text("ab stays"), "ab stays");
    }

    #[test]
    fn environment_names_never_carries_values() {
        let entries = vec![
            (
                "AWS_ACCESS_KEY_ID".to_string(),
                "AKIAEXAMPLE1234567".to_string(),
            ),
            (
                "DATABASE_URL".to_string(),
                "postgres://user:pw@host/db".to_string(),
            ),
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ];
        let value = environment_names_entries(&entries);
        let encoded = value.to_string();
        assert!(!encoded.contains("AKIAEXAMPLE1234567"));
        assert!(!encoded.contains("postgres"));
        assert!(!encoded.contains("pw@host"));
        assert!(encoded.contains("AWS_ACCESS_KEY_ID"), "names still log");
        assert!(
            encoded.contains("/usr/bin"),
            "PATH entries survive redaction"
        );
    }

    #[test]
    fn credential_question_wording_is_detected_conservatively() {
        for text in [
            "What is the password?",
            "Paste the API key",
            "Enter your PIN",
            "Provide the access token",
            "Type the one-time code",
            "Paste API_KEY here",
            "Choose a new password",
            "What’s your passcode?",
            "API key, please",
            "Should I continue? Enter the password.",
            "Should I continue, and if so enter the new password?",
        ] {
            assert!(asks_for_credential(text), "{text}");
        }
        for text in [
            "Which region should deploy use?",
            "Do you want keyboard shortcuts?",
            "Should I reset the password?",
            "Should I provide the password?",
            "What password should I use?",
            "Do you want to enter your password?",
            "Which API key should I use?",
            "What should I do about the expired token?",
        ] {
            assert!(!asks_for_credential(text), "{text}");
        }
    }

    #[test]
    fn credential_headers_are_read_with_question_context() {
        assert!(!credential_prompt_present(
            "Should I reset the password?",
            "Password"
        ));
        assert!(credential_prompt_present(
            "Should I continue?",
            "Enter your password"
        ));
        assert!(credential_prompt_present(
            "Should I continue?",
            "Password, please"
        ));
        assert!(credential_prompt_present("Enter it", "Password"));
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

    #[test]
    fn provider_token_matching_does_not_corrupt_task_ids() {
        let task = "task-18f169c4893c6f1f-179";
        assert_eq!(redact_text(task), task);
        assert_eq!(
            redact_text("Authorization: sk-1234567890abcdef"),
            "Authorization: [redacted]"
        );
    }
}
