//! Shared logging redaction for the Core host stack.
//!
//! Redaction happens before a diagnostic record is serialized, not by trusting
//! each callsite to remember what is sensitive. The patterns are deliberately
//! conservative: a false positive loses one debugging detail, a false negative
//! writes a credential to disk.

use serde_json::Value;
use std::sync::OnceLock;

mod journal;

pub use journal::{
    JournalScrubOutcome, clear_jsonl_journal_scrubbed, mark_jsonl_journal_scrubbed,
    redact_core_journal_line, redact_core_journal_row, rotate_jsonl_journal_file,
    scrub_core_journal_file, scrub_jsonl_journal_file, unreadable_journal_line,
};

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
            format!(
                r"(?i)\b(?:what|which)\b[^?.!\n]{{0,100}}(?:\b{term}\b[^?.!\n]{{0,100}}\b(?:use|enter|type|provide|paste|input|supply|share|send|give|submit)\b|\b(?:use|enter|type|provide|paste|input|supply|share|send|give|submit)\b[^?.!\n]{{0,100}}\b{term}\b)"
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
fn credential_decision_requests_value(clause: &str) -> bool {
    if !decision_question_opening(clause) {
        return false;
    }
    let term = CREDENTIAL_TERM;
    let choose_value = format!(
        r"(?i)^\s*(?:what|which)\b[^?.!\n]{{0,100}}\b{term}\b[^?.!\n]{{0,100}}\b(?:use|enter|type|provide|paste|input|supply|share|send|give|submit)\b|^\s*(?:what|which)\b[^?.!\n]{{0,100}}\b(?:use|enter|type|provide|paste|input|supply|share|send|give|submit)\b[^?.!\n]{{0,100}}\b{term}\b"
    );
    let owner_entry = format!(
        r"(?i)^\s*(?:do\s+you\s+(?:want|prefer)|would\s+you\s+(?:like|prefer))\b[^?.!\n]{{0,100}}\b(?:enter|type|provide|paste|input|supply)\b[^?.!\n]{{0,100}}\b{term}\b"
    );
    [choose_value, owner_entry].iter().any(|pattern| {
        regex::Regex::new(pattern)
            .expect("credential decision-value pattern compiles")
            .is_match(clause)
    })
}

pub fn asks_for_credential(text: &str) -> bool {
    credential_clause_pattern().split(text).any(|clause| {
        (!decision_question_opening(clause) || credential_decision_requests_value(clause))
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
                && !credential_decision_requests_value(question)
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

fn normalized_name(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether a tool can carry typed text, clipboard contents, a key sequence,
/// or a credential fill across either the Marble or Core naming scheme.
///
/// This classification is deliberately independent of the argument schema:
/// input batches nest their steps, and a conservative false positive only
/// removes detail from a private diagnostic row.
pub fn is_sensitive_input_tool(tool_name: &str) -> bool {
    let normalized = normalized_name(tool_name);
    const PREFIXED_TOOLS: &[&str] = &[
        "desktopinput",
        "desktopact",
        "desktopclipboard",
        "desktoplaunchapp",
        "browsertype",
        "browserfillform",
        "browserselectoption",
        "browserpresskey",
        "browserclipboard",
        "browserlogins",
        "browserworkflow",
        "browserevaluate",
        "browsercookies",
        "browsersetcookies",
        "browserclearcookies",
        "clistart",
        "clisend",
    ];
    PREFIXED_TOOLS
        .iter()
        .any(|suffix| normalized.ends_with(suffix))
        || matches!(
            normalized.as_str(),
            "type"
                | "fillform"
                | "select"
                | "presskey"
                | "clipboardread"
                | "clipboardwrite"
                | "key"
                | "keydown"
                | "keyup"
                | "shortcut"
                | "batch"
                | "workflow"
                | "evaluate"
                | "executetask"
                | "cookies"
                | "setcookies"
                | "clearcookies"
        )
}

/// Whether a tool result can describe the visible desktop/browser surface.
/// Those results are not safe diagnostic text even when the call was not an
/// input action: accessibility values, DOM text, localStorage, screenshots in
/// textual wrappers and error strings can all echo what was just typed.
pub fn is_private_surface_tool(tool_name: &str) -> bool {
    let normalized = normalized_name(tool_name);
    normalized.starts_with("glassbrowser")
        || normalized.starts_with("glassdesktop")
        || normalized.starts_with("browser")
        || normalized.starts_with("desktop")
        || normalized.ends_with("cliread")
        || matches!(
            normalized.as_str(),
            "navigate"
                | "click"
                | "clickexpectpopup"
                | "doubleclick"
                | "hover"
                | "drag"
                | "key"
                | "keydown"
                | "keyup"
                | "shortcut"
                | "clear"
                | "check"
                | "uncheck"
                | "select"
                | "upload"
                | "type"
                | "screenshot"
                | "snapshot"
                | "observe"
                | "observebootstrap"
                | "inspectpage"
                | "extractwebir"
                | "findtarget"
                | "actandverify"
                | "extractstructured"
                | "sessionsnapshot"
                | "clickat"
                | "getdom"
                | "gettext"
                | "observedelta"
                | "evaluate"
                | "executetask"
                | "batch"
                | "workflow"
                | "verify"
                | "scroll"
                | "wait"
                | "waitfor"
                | "find"
                | "extract"
                | "console"
                | "network"
                | "tabs"
                | "frames"
                | "history"
                | "diagnostics"
                | "acceptdialog"
                | "dismissdialog"
                | "dismissconsent"
                | "download"
                | "uploadfile"
                | "savepdf"
                | "cookies"
                | "setcookies"
                | "clearcookies"
                | "localstorage"
                | "sessionstorage"
                | "back"
                | "forward"
                | "reload"
                | "printtopdf"
                | "fillform"
                | "clipboardread"
                | "clipboardwrite"
        )
}

fn payload_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Structured metadata for a sensitive string whose bytes must not be logged.
pub fn redacted_text_metadata(kind: &str, text: &str) -> Value {
    serde_json::json!({
        "redacted": true,
        "kind": kind,
        "lengthBytes": text.len(),
        "lengthChars": text.chars().count(),
    })
}

fn redacted_input_payload(kind: &str, value: &Value) -> Value {
    if let Value::String(text) = value {
        return redacted_text_metadata(kind, text);
    }
    let mut metadata = serde_json::json!({
        "redacted": true,
        "kind": kind,
        "type": payload_type(value),
    });
    if let Value::Array(items) = value {
        metadata["length"] = serde_json::json!(items.len());
    }
    metadata
}

fn sensitive_input_key(key: &str) -> Option<&'static str> {
    match normalized_name(key).as_str() {
        "text" | "value" => Some("text"),
        "key" | "keys" | "shortcut" => Some("keySequence"),
        "command" => Some("command"),
        "prompt" => Some("prompt"),
        "expression" => Some("expression"),
        "inputs" => Some("inputValues"),
        _ => None,
    }
}

fn redact_input_payloads(value: &mut Value) {
    match value {
        Value::Object(object) => {
            for (key, child) in object.iter_mut() {
                if let Some(kind) = sensitive_input_key(key) {
                    if child.get("redacted") != Some(&Value::Bool(true)) {
                        *child = redacted_input_payload(kind, child);
                    }
                } else {
                    redact_input_payloads(child);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                redact_input_payloads(child);
            }
        }
        _ => {}
    }
}

/// Browser verification, waiting and search predicates copy visible page text
/// into the caller's arguments. They are observational rather than input
/// tools, but the predicate itself can be a page secret and must receive the
/// same privacy treatment before diagnostics persist it.
fn is_browser_predicate_tool(tool_name: &str) -> bool {
    let normalized = normalized_name(tool_name);
    normalized.ends_with("browserverify")
        || normalized.ends_with("browserwaitfor")
        || normalized.ends_with("browserfind")
        || matches!(normalized.as_str(), "verify" | "wait" | "waitfor" | "find")
}

fn sensitive_page_predicate_key(key: &str) -> bool {
    matches!(
        normalized_name(key).as_str(),
        "text" | "title" | "visible" | "hidden" | "textcontains" | "titlecontains" | "condition"
    )
}

fn redact_page_predicates(value: &mut Value) {
    match value {
        Value::Object(object) => {
            for (key, child) in object.iter_mut() {
                if sensitive_page_predicate_key(key) {
                    if child.get("redacted") != Some(&Value::Bool(true)) {
                        *child = redacted_input_payload("pagePredicate", child);
                    }
                } else {
                    redact_page_predicates(child);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                redact_page_predicates(child);
            }
        }
        _ => {}
    }
}

/// Redact one tool argument object with tool-aware input privacy. Targets,
/// coordinates, actions, counts and application names survive; text entered
/// into a desktop/browser field, clipboard payloads and key identities do not.
pub fn redact_tool_arguments(tool_name: &str, value: &Value) -> Value {
    let sensitive_input = is_sensitive_input_tool(tool_name);
    if sensitive_input && let Some(text) = value.as_str() {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(text)
            && matches!(parsed, Value::Object(_) | Value::Array(_))
        {
            redact_input_payloads(&mut parsed);
            return redact_value(&parsed);
        }
        return redacted_text_metadata("arguments", text);
    }
    let mut redacted = value.clone();
    if sensitive_input {
        redact_input_payloads(&mut redacted);
    } else if is_browser_predicate_tool(tool_name) {
        redact_page_predicates(&mut redacted);
    }
    redact_value(&redacted)
}

/// Redact a serialized tool argument object. Malformed input for a sensitive
/// input tool is reduced to size metadata because it cannot be inspected
/// safely field by field.
pub fn redact_tool_arguments_text(tool_name: &str, arguments: &str) -> String {
    let structured_privacy =
        is_sensitive_input_tool(tool_name) || is_browser_predicate_tool(tool_name);
    if !structured_privacy {
        return redact_text(arguments);
    }
    let value = serde_json::from_str::<Value>(arguments)
        .map(|value| redact_tool_arguments(tool_name, &value))
        .unwrap_or_else(|_| {
            serde_json::json!({
                "redacted": true,
                "kind": "arguments",
                "lengthBytes": arguments.len(),
                "lengthChars": arguments.chars().count(),
            })
        });
    serde_json::to_string(&value).unwrap_or_else(|_| "\"[redacted]\"".into())
}

fn surface_leaf_name(tool_name: &str) -> String {
    let normalized = normalized_name(tool_name);
    for prefix in ["glassbrowser", "glassdesktop", "browser", "desktop"] {
        if let Some(leaf) = normalized.strip_prefix(prefix) {
            return leaf.to_owned();
        }
    }
    normalized
}

/// Whether the tool's result can carry visible page or desktop content rather
/// than only lifecycle/navigation metadata. Error text from every other
/// non-input surface tool is debugging metadata and remains available after
/// generic secret redaction.
fn is_content_surface_tool(tool_name: &str) -> bool {
    matches!(
        surface_leaf_name(tool_name).as_str(),
        "snapshot"
            | "observe"
            | "observebootstrap"
            | "inspectpage"
            | "extractwebir"
            | "findtarget"
            | "actandverify"
            | "extractstructured"
            | "sessionsnapshot"
            | "getdom"
            | "gettext"
            | "observedelta"
            | "evaluate"
            | "executetask"
            | "batch"
            | "workflow"
            | "verify"
            | "screenshot"
            | "find"
            | "extract"
            | "console"
            | "network"
            | "history"
            | "frames"
            | "localstorage"
            | "sessionstorage"
    )
}

fn bounded_launch_error_text(result: &str) -> Option<String> {
    let mut sanitized = result.to_string();
    for marker in ["; launcher stderr: ", " Launcher stderr: "] {
        if let Some(index) = sanitized.find(marker) {
            let stderr_start = index + marker.len();
            let stderr_len = sanitized[stderr_start..].len();
            sanitized.truncate(stderr_start);
            sanitized.push_str(&format!("<redacted {stderr_len} bytes>"));
            break;
        }
    }
    let body = sanitized.strip_prefix("error: ").unwrap_or(&sanitized);
    const SAFE_PREFIXES: &[&str] = &[
        "command must be one non-empty command line",
        "Managed desktop app launch requires gtk-launch and timeout",
        "Creating managed application directory:",
        "Securing managed application directory:",
        "Writing managed command launcher:",
        "Securing managed command launcher:",
        "Installing managed command launcher:",
        "Creating managed application entry:",
        "Writing managed application entry:",
        "Securing managed application entry:",
        "Installing managed application entry:",
        "Opening private app-launch diagnostic:",
        "Securing private app-launch diagnostic:",
        "Starting managed browser process",
        "Starting installed desktop application:",
        "The installed desktop application launcher returned an error or exceeded its 8 second limit",
        "The launcher exited successfully but no window of the application appeared within 20 seconds",
        "The browser process was started but no window of the application appeared within 20 seconds",
    ];
    SAFE_PREFIXES
        .iter()
        .any(|prefix| body.starts_with(prefix))
        .then(|| bounded_error_text(&sanitized))
}

fn bounded_error_text(result: &str) -> String {
    let mut bounded = result.chars().take(300).collect::<String>();
    if result.chars().count() > 300 {
        bounded.push('…');
    }
    redact_text(&bounded)
}

/// Redact one tool result for a diagnostic record. Input-tool and
/// content-bearing desktop/browser surface results are metadata-only:
/// implementations, observations and error strings can all echo the text or
/// key sequence they were asked to inject. Errors from lifecycle-only surface
/// tools keep a short generically redacted message so launch and navigation
/// failures remain debuggable.
pub fn redact_tool_result(tool_name: &str, result: &str, is_error: bool) -> Value {
    let input_tool = is_sensitive_input_tool(tool_name);
    if input_tool || is_private_surface_tool(tool_name) {
        if let Ok(value @ Value::Object(_)) = serde_json::from_str::<Value>(result)
            && value.get("redacted") == Some(&Value::Bool(true))
        {
            return value;
        }
        if is_error {
            // Application-launch arguments are typed command lines, but launch
            // failures are also the lifecycle evidence needed to debug desktop
            // startup. Keep only errors whose fixed launcher prefix identifies
            // them as product-generated lifecycle diagnostics; arbitrary text,
            // including child stderr that may echo the command, stays metadata.
            if surface_leaf_name(tool_name) == "launchapp" {
                if let Some(error) = bounded_launch_error_text(result) {
                    return Value::String(error);
                }
            } else if !input_tool && !is_content_surface_tool(tool_name) {
                return Value::String(bounded_error_text(result));
            }
        }
        let kind = if input_tool {
            "inputToolResult"
        } else {
            "surfaceToolResult"
        };
        return redacted_text_metadata(kind, result);
    }
    Value::String(redact_text(result))
}

/// String form of [`redact_tool_result`] for logs whose schema stores result
/// bodies as text.
pub fn redact_tool_result_text(tool_name: &str, result: &str, is_error: bool) -> String {
    match redact_tool_result(tool_name, result, is_error) {
        Value::String(text) => text,
        value => value.to_string(),
    }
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
            // Credentials embedded in a URL userinfo segment.
            (
                r"(?i)\b([a-z][a-z0-9+.-]*://)[^/@\s:]+(?::[^/@\s]*)?@",
                "$1[redacted-auth]@",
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

fn credential_replacements() -> &'static [(regex::Regex, &'static str)] {
    static PATTERNS: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            (r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{8,}", "$1[redacted]"),
            (
                r"([a-zA-Z][a-zA-Z0-9+.-]*://[^\s/@:]+:)[^\s/@]+@",
                "$1[redacted]@",
            ),
            (r"(^|[^A-Za-z0-9])sk-[A-Za-z0-9_-]{12,}", "$1[redacted]"),
            (r"ghp_[A-Za-z0-9_]{12,}", REDACTED),
            (r"github_pat_[A-Za-z0-9_]{12,}", REDACTED),
            (r"xox[baprs]-[A-Za-z0-9-]{10,}", REDACTED),
            (r"glpat-[A-Za-z0-9_-]{20,}", REDACTED),
            (r"hf_[A-Za-z0-9]{20,}", REDACTED),
            (r"AIza[0-9A-Za-z_-]{35}", REDACTED),
            (r"AKIA[0-9A-Z]{16}", REDACTED),
            (r"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}", REDACTED),
            (
                r#"(?i)((?:api[-_ ]?key|access[-_ ]?token|auth[-_ ]?token|refresh[-_ ]?token|secret|password|passwd|credential|pairing[-_ ]?code|owner[-_ ]?code|authorization|cookie)["']?\s*[:=]\s*["']?)[^\s,"'}]{4,}"#,
                "$1[redacted]",
            ),
            (
                r#"(?i)((?:pairing|owner)[-_ ]?code["']?\s+(?:is\s+)?["']?)[A-Za-z0-9-]{4,}"#,
                "$1[redacted]",
            ),
            (
                r"(?i)((?:x-amz-signature|x-amz-credential|x-amz-security-token|x-goog-signature|x-goog-credential|x-goog-token|signature|sig|token|access_token|code|password|passwd|secret|key)=)[^&\s]{4,}",
                "$1[redacted]",
            ),
            (
                r"(?i)\b([a-z][a-z0-9+.-]*://)[^/@\s:]+(?::[^/@\s]*)?@",
                "$1[redacted-auth]@",
            ),
            (
                r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
                "[redacted-private-key]",
            ),
        ]
        .into_iter()
        .filter_map(|(pattern, replacement)| {
            regex::Regex::new(pattern).ok().map(|regex| (regex, replacement))
        })
        .collect()
    })
}

/// Redact credential-shaped material while preserving ordinary personal data
/// that a product object must keep exactly, such as an email draft's recipient
/// or body. Use `redact_text` for display/log/transcript surfaces; use this
/// only where the exact owner-approved content is itself the contract.
pub fn redact_credential_text(text: &str) -> String {
    let mut redacted = redact_exact(text);
    for (pattern, replacement) in credential_replacements() {
        redacted = pattern.replace_all(&redacted, *replacement).into_owned();
    }
    for secret in sensitive_environment_values() {
        if !secret.is_empty() && redacted.contains(secret) {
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

/// Represent caller-supplied environment entries for tool diagnostics without
/// copying any value. Innocuous variable names can hold credentials, so the
/// journal keeps only which names were present and how many distinct names
/// there were.
pub fn redacted_environment_entries(entries: &[(String, String)]) -> Value {
    let names = entries
        .iter()
        .map(|(key, _)| key.clone())
        .collect::<std::collections::BTreeSet<_>>();
    environment_names_metadata(names)
}

fn environment_names_metadata(names: std::collections::BTreeSet<String>) -> Value {
    serde_json::json!({
        "count": names.len(),
        "names": names,
    })
}

/// Normalize a persisted diagnostic environment field to the names-only
/// shape. Rows written before this rule may hold a key/value object; rows
/// written by current code already hold `count` and `names`.
pub fn redacted_environment_journal_value(value: &Value) -> Value {
    let Some(object) = value.as_object() else {
        return serde_json::json!({"redacted": true, "kind": "environment"});
    };
    let wrapper_keys_only = object
        .keys()
        .all(|key| key == "count" || key == "names" || key == "PATH");
    if wrapper_keys_only
        && let Some(names) = object.get("names").and_then(Value::as_array)
        && names.iter().all(Value::is_string)
    {
        return environment_names_metadata(
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        );
    }
    environment_names_metadata(object.keys().cloned().collect())
}

/// Represent this process's environment for tools that do not spawn a more
/// specific child environment, names only.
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

/// Legacy spelling of [`redacted_environment_entries`]. The diagnostic shape
/// is deliberately the stricter names-only form in both places: even a
/// redacted PATH value can disclose owner-local layout and need not be copied.
pub fn environment_names_entries(entries: &[(String, String)]) -> Value {
    redacted_environment_entries(entries)
}

/// This process's environment, names only, for tool diagnostics.
pub fn environment_names() -> Value {
    redacted_environment()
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
    fn credential_only_redaction_preserves_exact_addresses_and_bodies() {
        let text = "To: owner@example.com\ntoken is ghp_0123456789abcdefghijklmnop";
        let redacted = redact_credential_text(text);
        assert!(redacted.contains("owner@example.com"), "{redacted}");
        assert!(!redacted.contains("ghp_0123456789abcdefghijklmnop"));
        assert!(redact_text(text).contains("[redacted-email]"));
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
        assert!(encoded.contains("PATH"), "PATH's name still logs");
        assert!(
            !encoded.contains("/usr/bin"),
            "PATH entries are values and never log: {encoded}"
        );
        assert_eq!(value["count"], 3);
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
            "What password should I use?",
            "Do you want to enter your password?",
            "Which API key should I use?",
        ] {
            assert!(asks_for_credential(text), "{text}");
        }
        for text in [
            "Which region should deploy use?",
            "Do you want keyboard shortcuts?",
            "Should I reset the password?",
            "Should I provide the password?",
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
            "userinfo": "https://user:webhook-secret@example.com/hook",
            "email": "person@example.com",
        }));
        let encoded = value.to_string();
        assert!(!encoded.contains("hunter2"));
        assert!(!encoded.contains("abcdef1234567890"));
        assert!(!encoded.contains("X-Amz-Signature=abcdef123456"));
        assert!(!encoded.contains("webhook-secret"));
        assert!(encoded.contains("https://[redacted-auth]@example.com"));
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

    #[test]
    fn numeric_token_measurements_survive_while_token_values_are_redacted() {
        let redacted = redact_value(&serde_json::json!({
            "estimated_tokens": 1234,
            "estimated_token_delta": -12,
            "maxTokens": 4096,
            "usage": {
                "input_tokens": 100,
                "output_tokens": 23,
                "access_token": "access-secret"
            },
            "tokenCount": 1123,
            "token_limit": 8192
        }));
        assert_eq!(redacted["estimated_tokens"], 1234);
        assert_eq!(redacted["estimated_token_delta"], -12);
        assert_eq!(redacted["maxTokens"], 4096);
        assert_eq!(redacted["usage"]["input_tokens"], 100);
        assert_eq!(redacted["usage"]["output_tokens"], 23);
        assert_eq!(redacted["tokenCount"], 1123);
        assert_eq!(redacted["token_limit"], 8192);
        assert_eq!(redacted["usage"]["access_token"], "[redacted]");
        assert!(!redacted.to_string().contains("access-secret"));
    }

    #[test]
    fn desktop_input_arguments_keep_shape_without_text_or_key_identities() {
        let arguments = serde_json::json!({
            "sessionId": "session-1",
            "steps": [
                {"action": "text", "text": "typed-secret-東京🙂", "app": "Terminal"},
                {"action": "key-chord", "keys": ["Control", "Shift", "v"]},
                {"action": "pointer-click", "x": 0.25, "y": 0.5, "button": "left"}
            ]
        });
        let redacted = redact_tool_arguments("glass.desktop.input", &arguments);
        let encoded = redacted.to_string();
        assert!(!encoded.contains("typed-secret"));
        assert!(!encoded.contains("Control"));
        assert!(!encoded.contains("Shift"));
        assert_eq!(redacted["steps"][0]["action"], "text");
        assert_eq!(redacted["steps"][0]["app"], "Terminal");
        assert_eq!(
            redacted["steps"][0]["text"]["lengthChars"],
            serde_json::json!("typed-secret-東京🙂".chars().count())
        );
        assert_eq!(redacted["steps"][1]["keys"]["length"], serde_json::json!(3));
        assert_eq!(redacted["steps"][2]["x"], serde_json::json!(0.25));
    }

    #[test]
    fn browser_fill_and_clipboard_arguments_redact_only_entered_values() {
        let fill = redact_tool_arguments(
            "browser_fill_form",
            &serde_json::json!({"fields":[
                {"target":"name=Email","value":"person@example.com"},
                {"target":"name=Password","value":"fill-secret"}
            ]}),
        );
        assert_eq!(fill["fields"][0]["target"], "name=Email");
        assert!(fill["fields"][0]["value"]["redacted"].as_bool().unwrap());
        let encoded = fill.to_string();
        assert!(!encoded.contains("fill-secret"));
        assert!(!encoded.contains("person@example.com"));

        let clipboard = redact_tool_arguments(
            "glass.browser.clipboard",
            &serde_json::json!({"action":"write","text":"clipboard-secret"}),
        );
        assert_eq!(clipboard["action"], "write");
        assert!(clipboard["text"]["redacted"].as_bool().unwrap());
        assert!(!clipboard.to_string().contains("clipboard-secret"));

        let select = redact_tool_arguments(
            "browser_select_option",
            &serde_json::json!({"target":"name=Plan","value":"Private plan"}),
        );
        assert_eq!(select["target"], "name=Plan");
        assert!(select["value"]["redacted"].as_bool().unwrap());
        assert!(!select.to_string().contains("Private plan"));
    }

    #[test]
    fn browser_predicates_redact_page_text_without_erasing_shape() {
        let verify = redact_tool_arguments(
            "glass.browser.verify",
            &serde_json::json!({
                "url":"https://example.test/account",
                "title":"Private account title",
                "text":"page-only-secret",
                "visible":"text=page-only-secret",
                "timeoutMs":5000
            }),
        );
        let encoded = verify.to_string();
        assert!(!encoded.contains("page-only-secret"), "{encoded}");
        assert!(!encoded.contains("Private account title"), "{encoded}");
        assert_eq!(verify["url"], "https://example.test/account");
        assert_eq!(verify["timeoutMs"], 5000);
        assert_eq!(verify["text"]["kind"], "pagePredicate");
        assert_eq!(verify["visible"]["kind"], "pagePredicate");

        let internal = redact_tool_arguments(
            "verify",
            &serde_json::json!({"predicate":{"all":[
                {"textContains":"page-only-secret"},
                {"urlEquals":"https://example.test/account"}
            ]}}),
        );
        assert!(!internal.to_string().contains("page-only-secret"));
        assert_eq!(
            internal["predicate"]["all"][1]["urlEquals"],
            "https://example.test/account"
        );

        let wait = redact_tool_arguments(
            "wait",
            &serde_json::json!({"condition":"text=page-only-secret","timeoutMs":15000}),
        );
        assert!(!wait.to_string().contains("page-only-secret"));
        assert_eq!(wait["condition"]["kind"], "pagePredicate");
        assert_eq!(wait["timeoutMs"], 15000);

        let find = redact_tool_arguments_text(
            "browser_find",
            r#"{"text":"page-only-secret","maxResults":3}"#,
        );
        assert!(!find.contains("page-only-secret"), "{find}");
        assert!(find.contains("pagePredicate"), "{find}");
        assert!(find.contains("maxResults"), "{find}");

        let malformed = redact_tool_arguments_text("browser_find", r#"{"text":"page-only-secret""#);
        assert!(!malformed.contains("page-only-secret"), "{malformed}");
        assert!(malformed.contains("lengthBytes"), "{malformed}");
    }

    #[test]
    fn input_tool_results_and_malformed_arguments_never_echo_payloads() {
        let result = redact_tool_result(
            "desktop_input",
            r#"{"sent":false,"reason":"could not type typed-secret"}"#,
            true,
        );
        assert!(result["redacted"].as_bool().unwrap());
        assert!(!result.to_string().contains("typed-secret"));
        assert!(result["lengthBytes"].as_u64().unwrap() > 0);

        let malformed =
            redact_tool_arguments_text("glass.browser.type", r#"{"text":"typed-secret""#);
        assert!(!malformed.contains("typed-secret"));
        assert!(malformed.contains("lengthBytes"));

        let once = redact_tool_result_text("desktop_input", "could not type typed-secret", true);
        assert_eq!(redact_tool_result_text("desktop_input", &once, true), once);

        for (tool, kind) in [
            ("glass.browser.snapshot", "surfaceToolResult"),
            ("glass.browser.click", "surfaceToolResult"),
            ("glass.desktop.observe", "surfaceToolResult"),
            ("desktop_observe", "surfaceToolResult"),
        ] {
            let result = redact_tool_result(tool, "page text with typed-secret", false);
            assert_eq!(result["kind"], kind, "{tool}: {result}");
            assert!(!result.to_string().contains("typed-secret"));
        }

        let ordinary = redact_tool_result_text("bash", "printf hello", false);
        assert_eq!(ordinary, "printf hello");
    }

    #[test]
    fn input_tool_names_cover_marble_core_and_internal_spellings() {
        for tool in [
            "glass.desktop.input",
            "desktop_input",
            "glass.desktop.act",
            "desktop_clipboard",
            "glass.browser.type",
            "browser_fill_form",
            "browser_select_option",
            "glass.browser.press_key",
            "browser_clipboard",
            "glass.browser.logins",
            "type",
            "fillForm",
            "select",
            "key-down",
            "batch",
            "workflow",
            "evaluate",
            "cookies",
        ] {
            assert!(is_sensitive_input_tool(tool), "{tool}");
        }
        for tool in ["glass.browser.click", "desktop_observe", "bash"] {
            assert!(!is_sensitive_input_tool(tool), "{tool}");
        }
    }

    #[test]
    fn nested_batch_and_workflow_inputs_never_echo_values_or_evaluated_source() {
        let batch = redact_tool_arguments(
            "batch",
            &serde_json::json!({"steps":[
                {"action":"type","text":"batch-secret"},
                {"action":"evaluate","expression":"document.querySelector('#password').value"}
            ]}),
        );
        let encoded = batch.to_string();
        assert!(!encoded.contains("batch-secret"), "{encoded}");
        assert!(!encoded.contains("querySelector"), "{encoded}");
        assert!(batch["steps"][0]["text"]["redacted"].as_bool().unwrap());
        assert_eq!(batch["steps"][1]["expression"]["kind"], "expression");

        let workflow = redact_tool_arguments(
            "workflow",
            &serde_json::json!({
                "workflow":{"steps":[{"action":"type","text":"workflow-secret"}]},
                "inputs":{"email":"person@example.com","otp":"123456"}
            }),
        );
        let encoded = workflow.to_string();
        assert!(!encoded.contains("workflow-secret"), "{encoded}");
        assert!(!encoded.contains("person@example.com"), "{encoded}");
        assert!(workflow["inputs"]["redacted"].as_bool().unwrap());

        let evaluate = redact_tool_arguments(
            "glass.browser.evaluate",
            &serde_json::json!({"expression":"document.querySelector('#password').value"}),
        );
        assert!(!evaluate.to_string().contains("querySelector"));
        assert_eq!(evaluate["expression"]["kind"], "expression");
    }

    #[test]
    fn launch_app_commands_are_input_but_keep_application_metadata() {
        for tool in ["glass.desktop.launch_app", "desktop_launch_app"] {
            assert!(is_sensitive_input_tool(tool), "{tool}");
            let redacted = redact_tool_arguments(
                tool,
                &serde_json::json!({
                    "command":"rm -rf ~/private && curl https://example.test",
                    "app":"Terminal",
                    "timeoutMs":5000
                }),
            );
            let encoded = redacted.to_string();
            assert!(!encoded.contains("rm -rf"), "{encoded}");
            assert!(!encoded.contains("private"), "{encoded}");
            assert_eq!(redacted["app"], "Terminal");
            assert_eq!(redacted["timeoutMs"], 5000);
            assert_eq!(redacted["command"]["kind"], "command");
            assert!(redacted["command"]["redacted"].as_bool().unwrap());
        }

        let bash = redact_tool_arguments(
            "bash",
            &serde_json::json!({"command":"printf readable-shell-command"}),
        );
        assert_eq!(bash["command"], "printf readable-shell-command");
    }

    #[test]
    fn cli_input_and_read_results_never_echo_terminal_content() {
        for tool in [
            "glass.cli.start",
            "glass_cli_start",
            "glass.cli.send",
            "glass_cli_send",
        ] {
            assert!(is_sensitive_input_tool(tool), "{tool}");
        }
        let started = redact_tool_arguments(
            "glass.cli.start",
            &serde_json::json!({
                "cli":"codex",
                "workspace":"/workspace/safe",
                "prompt":"implement with this secret prompt",
                "profile":"codex/work"
            }),
        );
        let encoded = started.to_string();
        assert!(!encoded.contains("secret prompt"), "{encoded}");
        assert_eq!(started["prompt"]["kind"], "prompt");
        assert_eq!(started["workspace"], "/workspace/safe");

        let sent = redact_tool_arguments(
            "glass.cli.send",
            &serde_json::json!({"session":"cli-1","text":"typed follow-up secret"}),
        );
        assert!(!sent.to_string().contains("typed follow-up"));
        assert_eq!(sent["text"]["kind"], "text");

        assert!(is_private_surface_tool("glass.cli.read"));
        let output = redact_tool_result("glass.cli.read", "{\"text\":\"terminal secret\"}", false);
        assert!(!output.to_string().contains("terminal secret"));
    }

    #[test]
    fn lifecycle_error_text_survives_while_content_and_input_errors_stay_metadata() {
        let navigate = redact_tool_result(
            "browser_navigate",
            "error: chromium could not start: os error 11",
            true,
        );
        assert_eq!(
            navigate,
            Value::String("error: chromium could not start: os error 11".into())
        );

        let long = redact_tool_result("glass.desktop.status", &"x".repeat(301), true);
        assert_eq!(long.as_str().unwrap().chars().count(), 301);
        assert!(long.as_str().unwrap().ends_with('…'));

        for (tool, kind) in [
            ("browser_snapshot", "surfaceToolResult"),
            ("glass.browser.get_text", "surfaceToolResult"),
            ("browser_console", "surfaceToolResult"),
            ("glass.desktop.input", "inputToolResult"),
        ] {
            let result = redact_tool_result(tool, "error: typed-secret os error 11", true);
            assert_eq!(result["kind"], kind, "{tool}: {result}");
            assert!(
                !result.to_string().contains("typed-secret"),
                "{tool}: {result}"
            );
            assert!(
                !result.to_string().contains("os error 11"),
                "{tool}: {result}"
            );
        }

        let launch = redact_tool_result(
            "desktop_launch_app",
            "error: Starting installed desktop application: resource temporarily unavailable (os error 11)",
            true,
        );
        assert_eq!(
            launch,
            Value::String(
                "error: Starting installed desktop application: resource temporarily unavailable (os error 11)".into()
            )
        );
        let launch_success = redact_tool_result(
            "glass.desktop.launch_app",
            r#"{"command":"rm -rf ~/private","verified":true}"#,
            false,
        );
        assert_eq!(launch_success["kind"], "inputToolResult");
        assert!(!launch_success.to_string().contains("rm -rf"));
        let launcher_stderr = redact_tool_result(
            "desktop_launch_app",
            "error: The launcher exited successfully but no window of the application appeared within 20 seconds; the application very likely failed to start. Launcher stderr: sh: typed-launch-secret: not found",
            true,
        );
        assert_eq!(
            launcher_stderr,
            Value::String(
                "error: The launcher exited successfully but no window of the application appeared within 20 seconds; the application very likely failed to start. Launcher stderr: <redacted 34 bytes>".into()
            )
        );
        assert!(!launcher_stderr.to_string().contains("typed-launch-secret"));
        let arbitrary =
            redact_tool_result("desktop_launch_app", "error: typed-launch-secret", true);
        assert_eq!(arbitrary["kind"], "inputToolResult");
        assert!(!arbitrary.to_string().contains("typed-launch-secret"));

        let success = redact_tool_result("browser_navigate", "navigated", false);
        assert_eq!(success["kind"], "surfaceToolResult");
    }

    #[test]
    fn environment_diagnostics_keep_names_without_any_values() {
        let env = redacted_environment_entries(&[
            ("FOO".into(), "sk-live-secret-value".into()),
            ("PATH".into(), "/private/owner/bin".into()),
            ("HOME".into(), "/private/owner".into()),
        ]);
        let encoded = env.to_string();
        assert!(!encoded.contains("sk-live-secret-value"), "{encoded}");
        assert!(!encoded.contains("/private/owner"), "{encoded}");
        assert_eq!(env["count"], 3);
        let names = env["names"].as_array().unwrap();
        assert!(names.iter().any(|name| name.as_str() == Some("FOO")));
        assert!(names.iter().any(|name| name.as_str() == Some("PATH")));

        let legacy = redacted_environment_journal_value(&serde_json::json!({
            "FOO":"sk-live-secret-value",
            "HOME":"/private/owner"
        }));
        assert_eq!(
            legacy,
            serde_json::json!({"count":2,"names":["FOO","HOME"]})
        );

        let intermediate = redacted_environment_journal_value(&serde_json::json!({
            "names":["FOO","PATH"],
            "PATH":"/private/owner/bin"
        }));
        assert_eq!(
            intermediate,
            serde_json::json!({"count":2,"names":["FOO","PATH"]})
        );
        assert!(!intermediate.to_string().contains("/private/owner"));
    }

    #[test]
    fn rotated_journals_carry_their_scrub_marker_with_the_bytes() {
        let unique = format!(
            "glass-redaction-rotate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.tool-calls.jsonl");
        std::fs::write(
            &path,
            r#"{"kind":"tool_call","arguments":{}}
"#,
        )
        .unwrap();
        assert_eq!(
            scrub_core_journal_file(&path).unwrap(),
            JournalScrubOutcome::Scrubbed
        );

        rotate_jsonl_journal_file(&path, 1, 0, 2).unwrap();

        let rotated = dir.join("session.tool-calls.jsonl.1");
        assert!(!path.exists());
        assert_eq!(
            std::fs::read_to_string(&rotated).unwrap(),
            r#"{"arguments":{},"kind":"tool_call"}
"#
        );
        assert_eq!(
            scrub_core_journal_file(&rotated).unwrap(),
            JournalScrubOutcome::AlreadyClean
        );

        let dirty = dir.join("dirty.tool-calls.jsonl");
        std::fs::write(
            &dirty,
            r#"{"kind":"tool_call","tool":"desktop_input","arguments":{"text":"typed-secret"}}
"#,
        )
        .unwrap();
        rotate_jsonl_journal_file(&dirty, 1, 0, 2).unwrap();
        let dirty_rotated = dir.join("dirty.tool-calls.jsonl.1");
        assert_eq!(
            scrub_core_journal_file(&dirty_rotated).unwrap(),
            JournalScrubOutcome::Scrubbed
        );
        assert!(
            !std::fs::read_to_string(&dirty_rotated)
                .unwrap()
                .contains("typed-secret")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn journal_scrub_tolerates_invalid_utf8_and_preserves_owner_only_permissions() {
        let unique = format!(
            "glass-redaction-invalid-utf8-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.tool-calls.jsonl");
        let mut bytes = br#"{"kind":"tool_call","tool":"desktop_input","arguments":{"action":"text","text":"typed-secret"},"result":"could not type typed-secret"}"#.to_vec();
        bytes.push(b'\n');
        bytes.extend_from_slice(b"{not-json-\xff typed-secret}\n");
        bytes.extend_from_slice(br#"{"kind":"tool_call","tool":"browser_navigate","arguments":{"url":"https://example.test"},"result":"error: os error 11","exitCode":null}"#);
        bytes.push(b'\n');
        std::fs::write(&path, bytes).unwrap();

        assert_eq!(
            scrub_core_journal_file(&path).unwrap(),
            JournalScrubOutcome::Scrubbed
        );
        let scrubbed = std::fs::read_to_string(&path).unwrap();
        assert!(!scrubbed.contains("typed-secret"), "{scrubbed}");
        assert!(scrubbed.contains("unreadable_diagnostic"), "{scrubbed}");
        assert!(scrubbed.contains("os error 11"), "{scrubbed}");
        assert_eq!(
            scrub_core_journal_file(&path).unwrap(),
            JournalScrubOutcome::AlreadyClean
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
