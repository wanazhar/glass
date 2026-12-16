//! `{{secret:NAME}}` placeholders for the agent profile. Values come from
//! `GLASS_SECRET_<NAME>` environment variables or a host-supplied hidden
//! per-request payload, are substituted only into the text that `browser_type`
//! and `browser_fill_form` enter, and are replaced by their placeholder in
//! every agent tool result.

use serde_json::Value;
use std::sync::{Mutex, OnceLock};

const PREFIX: &str = "GLASS_SECRET_";
const OPEN: &str = "{{secret:";
const REQUEST_SECRETS_FIELD: &str = "_glassSecrets";
/// Shorter environment values are ignored: redacting them would rewrite
/// ordinary text. Host-resolved per-request secrets are exact brokered values
/// and may legitimately be short (for example a card verification code).
const MIN_LEN: usize = 4;

type Secrets = Vec<(String, String)>;

fn valid_env_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn valid_placeholder_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn from_vars(vars: impl Iterator<Item = (String, String)>) -> Secrets {
    let mut secrets: Secrets = vars
        .filter_map(|(key, value)| {
            let name = key.strip_prefix(PREFIX)?;
            (valid_env_name(name) && value.chars().count() >= MIN_LEN)
                .then(|| (name.to_owned(), value))
        })
        .collect();
    // Longest values first, so a secret that contains another is redacted whole.
    secrets.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    secrets
}

fn loaded() -> &'static Secrets {
    static SECRETS: OnceLock<Secrets> = OnceLock::new();
    SECRETS.get_or_init(|| from_os_vars(std::env::vars_os()))
}

fn dynamic_redactions() -> &'static Mutex<Secrets> {
    static SECRETS: OnceLock<Mutex<Secrets>> = OnceLock::new();
    SECRETS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Register exact values that must never print, regardless of any
/// placeholder: brokered login cookies and localStorage values pass through
/// this process transiently and are not tied to a `{{secret:NAME}}` name.
/// Values shorter than the ordinary minimum are still registered here: a
/// cookie value is sensitive at any length, and redaction is exact-match.
pub(crate) fn register_exact_redactions(values: Vec<String>) {
    let secrets: Secrets = values
        .into_iter()
        .filter(|value| !value.is_empty())
        .map(|value| ("login".to_owned(), value))
        .collect();
    if !secrets.is_empty() {
        remember_dynamic_redactions(&secrets);
    }
}

fn remember_dynamic_redactions(secrets: &Secrets) {
    let mut remembered = dynamic_redactions()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (name, value) in secrets {
        if !remembered
            .iter()
            .any(|(existing, existing_value)| existing == name && existing_value == value)
        {
            remembered.push((name.clone(), value.clone()));
        }
    }
    remembered.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
}

fn redaction_secrets() -> Secrets {
    let mut secrets = loaded().clone();
    let dynamic = dynamic_redactions()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (name, value) in dynamic.iter() {
        if !secrets
            .iter()
            .any(|(existing, existing_value)| existing == name && existing_value == value)
        {
            secrets.push((name.clone(), value.clone()));
        }
    }
    secrets.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    secrets
}

fn from_os_vars(vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>) -> Secrets {
    from_vars(
        vars.filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?))),
    )
}

fn sorted_names(secrets: &Secrets) -> Vec<&str> {
    let mut names: Vec<&str> = secrets.iter().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    names
}

/// The sentence that tells the model which secrets it may type, if any.
pub(crate) fn description() -> Option<String> {
    let names = sorted_names(loaded());
    (!names.is_empty()).then(|| {
        format!(
            "For a password, token or other secret, send {{{{secret:NAME}}}} instead of the value: the real value is entered and every result shows the placeholder. Secrets set: {}.",
            names.join(", ")
        )
    })
}

fn substitute(secrets: &Secrets, text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        let end = after
            .find("}}")
            .ok_or("a {{secret:NAME}} placeholder is missing its closing }}")?;
        let name = &after[..end];
        let value = secrets
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value)
            .ok_or_else(|| {
                let names = sorted_names(secrets);
                if names.is_empty() {
                    format!(
                        "no secret named {name}: no secrets are set. Ask the user to export {PREFIX}{name} before starting Glass, or ask them for the value."
                    )
                } else {
                    format!(
                        "no secret named {name}. Secrets set: {}.",
                        names.join(", ")
                    )
                }
            })?;
        out.push_str(value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn placeholder_names(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let name = &after[..end];
        if valid_placeholder_name(name) && !names.contains(&name) {
            names.push(name);
        }
        rest = &after[end + 2..];
    }
    names
}

fn only_placeholders(text: &str) -> bool {
    let mut rest = text;
    let mut count = 0usize;
    while let Some(after) = rest.strip_prefix(OPEN) {
        let Some(end) = after.find("}}") else {
            return false;
        };
        if !valid_placeholder_name(&after[..end]) {
            return false;
        }
        count += 1;
        rest = &after[end + 2..];
    }
    count > 0 && rest.is_empty()
}

fn batch_type_texts(arguments: &Value) -> Vec<&str> {
    arguments["steps"]
        .as_array()
        .map(|steps| {
            steps
                .iter()
                .filter(|step| step["action"] == "type")
                .filter_map(|step| step["text"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

fn validate_dynamic_placeholders(
    tool: &str,
    arguments: &Value,
    dynamic: &Secrets,
) -> Result<(), String> {
    if dynamic.is_empty() {
        return Ok(());
    }
    let mut values = Vec::new();
    if tool == "browser_type"
        && let Some(text) = arguments["text"].as_str()
    {
        values.push(text);
    }
    if tool == "browser_fill_form"
        && let Some(fields) = arguments["fields"].as_array()
    {
        values.extend(fields.iter().filter_map(|field| field["value"].as_str()));
    }
    if tool == "browser_batch" {
        values.extend(batch_type_texts(arguments));
    }
    if values.iter().any(|text| {
        placeholder_names(text)
            .iter()
            .any(|name| dynamic.iter().any(|(secret, _)| secret == name))
            && !only_placeholders(text)
    }) {
        return Err(
            "a vault placeholder must be the complete field value; never mix it with typed text"
                .into(),
        );
    }
    Ok(())
}

fn inject_with(secrets: &Secrets, tool: &str, arguments: &Value) -> Result<Value, String> {
    let mut arguments = arguments.clone();
    match tool {
        "browser_type" => {
            if let Some(text) = arguments["text"].as_str() {
                arguments["text"] = Value::String(substitute(secrets, text)?);
            }
        }
        "browser_fill_form" => {
            if let Some(fields) = arguments["fields"].as_array_mut() {
                for field in fields {
                    if let Some(value) = field["value"].as_str() {
                        field["value"] = Value::String(substitute(secrets, value)?);
                    }
                }
            }
        }
        "browser_batch" => {
            if let Some(steps) = arguments["steps"].as_array_mut() {
                for step in steps.iter_mut().filter(|step| step["action"] == "type") {
                    if let Some(text) = step["text"].as_str() {
                        step["text"] = Value::String(substitute(secrets, text)?);
                    }
                }
            }
            // Placeholders are only ever substituted into batch type text;
            // one hiding in a target, URL or wait condition is a mistake and
            // must not silently pass through as literal text.
            if arguments.to_string().contains(OPEN) {
                return Err(
                    "browser_batch accepts {{secret:NAME}} placeholders only as type step text."
                        .into(),
                );
            }
        }
        _ if arguments.to_string().contains(OPEN) => {
            return Err(format!(
                "{tool} does not accept {{{{secret:NAME}}}} placeholders; type secrets with browser_type or browser_fill_form."
            ));
        }
        _ => {}
    }
    Ok(arguments)
}

fn take_request_secrets(arguments: &Value) -> Result<(Value, Secrets), String> {
    let mut arguments = arguments.clone();
    let Some(object) = arguments.as_object_mut() else {
        return Ok((arguments, Vec::new()));
    };
    let Some(payload) = object.remove(REQUEST_SECRETS_FIELD) else {
        return Ok((arguments, Vec::new()));
    };
    let entries = payload
        .as_object()
        .ok_or_else(|| "the vault secret payload is malformed".to_owned())?;
    if entries.is_empty() || entries.len() > 16 {
        return Err("the vault secret payload is malformed".into());
    }
    let mut secrets = Vec::new();
    for (name, value) in entries {
        let value = value
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= 8192)
            .ok_or_else(|| "the vault secret payload is malformed".to_owned())?;
        if !valid_placeholder_name(name) {
            return Err("the vault secret payload is malformed".into());
        }
        secrets.push((name.clone(), value.to_owned()));
    }
    remember_dynamic_redactions(&secrets);
    Ok((arguments, secrets))
}

/// Replace placeholders in the text an agent tool will enter. A hidden
/// host-only `_glassSecrets` object carries brokered per-request values; it is
/// stripped before the public tool schema sees the call and never becomes a
/// reusable substitution secret outside this request.
pub(crate) fn inject(tool: &str, arguments: &Value) -> Result<Value, String> {
    let (arguments, dynamic) = take_request_secrets(arguments)?;
    if loaded().is_empty() && dynamic.is_empty() && !arguments.to_string().contains(OPEN) {
        return Ok(arguments);
    }
    validate_dynamic_placeholders(tool, &arguments, &dynamic)?;
    let mut secrets = loaded().clone();
    for (name, value) in dynamic {
        secrets.retain(|(existing, _)| existing != &name);
        secrets.push((name, value));
    }
    secrets.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    inject_with(&secrets, tool, &arguments)
}

fn redact_with(secrets: &Secrets, text: &str) -> String {
    let mut patterns = Vec::with_capacity(secrets.len() * 2);
    for (name, value) in secrets {
        let placeholder = format!("{OPEN}{name}}}}}");
        let escaped = serde_json::to_string(value).expect("string serialization");
        patterns.push((value.clone(), placeholder.clone()));
        patterns.push((escaped[1..escaped.len() - 1].to_owned(), placeholder));
    }
    patterns.sort_by_key(|pattern| std::cmp::Reverse(pattern.0.len()));
    let mut spans: Vec<(usize, usize, &str)> = Vec::new();
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        if spans.last().is_none_or(|span| cursor >= span.1)
            && let Some(after) = rest.strip_prefix(OPEN)
            && let Some(end) = after
                .as_bytes()
                .iter()
                .take(66)
                .position(|byte| *byte == b'}')
            && after.as_bytes().get(end + 1) == Some(&b'}')
            && secrets
                .iter()
                .any(|(name, _)| name.as_bytes() == &after.as_bytes()[..end])
        {
            cursor += OPEN.len() + end + 2;
            continue;
        }
        for (value, placeholder) in &patterns {
            if !value.is_empty() && rest.starts_with(value) {
                let end = cursor + value.len();
                if let Some(last) = spans.last_mut()
                    && cursor < last.1
                {
                    last.1 = last.1.max(end);
                } else {
                    spans.push((cursor, end, placeholder));
                }
            }
        }
        cursor += rest.chars().next().expect("nonempty text").len_utf8();
    }
    let mut out = String::with_capacity(text.len());
    let mut previous = 0;
    for (start, end, placeholder) in spans {
        out.push_str(&text[previous..start]);
        out.push_str(placeholder);
        previous = end;
    }
    out.push_str(&text[previous..]);
    out
}

/// Replace every secret value in a tool result with its placeholder.
pub(crate) fn redact(text: &str) -> String {
    redact_with(&redaction_secrets(), text)
}

pub(crate) fn redact_value(value: &mut Value) {
    redact_value_with(&redaction_secrets(), value);
}

fn redact_value_with(secrets: &Secrets, value: &mut Value) {
    match value {
        Value::String(text) => *text = redact_with(secrets, text),
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| redact_value_with(secrets, value)),
        Value::Object(object) => {
            let original = std::mem::take(object);
            for (key, mut value) in original {
                redact_value_with(secrets, &mut value);
                object.insert(redact_with(secrets, &key), value);
            }
        }
        _ => {}
    }
}

pub(crate) fn redact_mcp_result(value: &mut Value) {
    redact_mcp_result_with(&redaction_secrets(), value);
}

fn redact_mcp_result_with(secrets: &Secrets, value: &mut Value) {
    if let Some(content) = value.get_mut("content").and_then(Value::as_array_mut) {
        for item in content {
            if item["type"] == "text"
                && let Some(text) = item.get_mut("text")
            {
                redact_value_with(secrets, text);
            }
        }
    }
    if let Some(content) = value.get_mut("structuredContent") {
        redact_value_with(secrets, content);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_scans_placeholders_overlapped_by_an_earlier_secret() {
        let secrets = vec![
            ("PREFIX".into(), "x{{secret:P".into()),
            ("SUFFIX".into(), "ASSWORD}}tail".into()),
            ("PASSWORD".into(), "configured-value".into()),
        ];
        assert_eq!(
            redact_with(&secrets, "x{{secret:PASSWORD}}tail"),
            "{{secret:PREFIX}}{{secret:SUFFIX}}"
        );
        assert_eq!(
            redact_with(&secrets, "{{secret:PASSWORD}}"),
            "{{secret:PASSWORD}}"
        );
        assert_eq!(redact_with(&secrets, ""), "");
    }
    #[test]
    fn redaction_covers_untrusted_markers_and_overlapping_values() {
        let secrets = vec![
            ("FIRST".into(), "ABCD".into()),
            ("SECOND".into(), "CDEF".into()),
        ];
        assert_eq!(
            redact_with(&secrets, "{{secret:ABCD}}"),
            "{{secret:{{secret:FIRST}}}}"
        );
        assert_eq!(redact_with(&secrets, "ABCDEF"), "{{secret:FIRST}}");
        assert_eq!(redact_with(&secrets, "éABCDEF!"), "é{{secret:FIRST}}!");
        assert_eq!(
            redact_with(&secrets, "{{secret:FIRST}}"),
            "{{secret:FIRST}}"
        );
        let malformed = "{{secret:".repeat(100_000);
        assert_eq!(redact_with(&secrets, &malformed), malformed);
        assert_eq!(redact_with(&secrets, ""), "");
    }
    use serde_json::json;

    #[test]
    fn redaction_does_not_rewrite_inserted_or_existing_placeholders() {
        let secrets = vec![
            ("PASSWORD".into(), "secret".into()),
            ("TOKEN".into(), "PASSWORD".into()),
        ];
        let expected = "{{secret:PASSWORD}} {{secret:TOKEN}} {{secret:PASSWORD}}";
        assert_eq!(
            redact_with(&secrets, "secret PASSWORD {{secret:PASSWORD}}"),
            expected
        );
        assert_eq!(redact_with(&secrets, expected), expected);
        assert_eq!(redact_with(&secrets, ""), "");
    }

    #[test]
    fn mcp_redaction_preserves_content_tags_and_opaque_image_data() {
        let secrets = vec![
            ("TYPE".into(), "text".into()),
            ("IMAGE".into(), "iVBO".into()),
            ("VALUE".into(), "credential".into()),
        ];
        let mut value = json!({"content":[{"type":"text","text":"credential text"},{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}],"isError":false});
        redact_mcp_result_with(&secrets, &mut value);
        assert_eq!(value["content"][0]["type"], "text");
        assert_eq!(
            value["content"][0]["text"],
            "{{secret:VALUE}} {{secret:TYPE}}"
        );
        assert_eq!(value["content"][1]["data"], "iVBORw0KGgo=");
        assert_eq!(value["content"][1]["mimeType"], "image/png");
        let mut empty = json!({});
        redact_mcp_result_with(&secrets, &mut empty);
        assert_eq!(empty, json!({}));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_environment_entries_are_ignored_without_losing_valid_secrets() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let invalid = OsString::from_vec(vec![0xff]);
        let vars = vec![
            (invalid.clone(), "unrelated".into()),
            ("UNRELATED".into(), invalid.clone()),
            ("GLASS_SECRET_INVALID".into(), invalid),
            ("GLASS_SECRET_VALID".into(), "valid-value".into()),
        ];
        let secrets = from_os_vars(vars.into_iter());
        assert_eq!(
            secrets,
            vec![("VALID".to_owned(), "valid-value".to_owned())]
        );
        assert!(from_os_vars(std::iter::empty()).is_empty());
    }

    fn secrets() -> Secrets {
        from_vars(
            [
                ("GLASS_SECRET_SITE_PASSWORD", "hunter2-long"),
                ("GLASS_SECRET_PIN", "123"),
                ("GLASS_SECRET_lower", "ignored-value"),
                ("GLASS_SECRET_API_TOKEN", "tok_abc"),
                ("HOME", "/home/user"),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned())),
        )
    }

    #[test]
    fn only_well_named_long_enough_secrets_load() {
        assert_eq!(sorted_names(&secrets()), ["API_TOKEN", "SITE_PASSWORD"]);
    }

    #[test]
    fn placeholders_fill_typed_text_and_form_values_only() {
        let secrets = secrets();
        let typed = inject_with(
            &secrets,
            "browser_type",
            &json!({"target":"name=Password","text":"{{secret:SITE_PASSWORD}}"}),
        )
        .unwrap();
        assert_eq!(typed["text"], "hunter2-long");
        let form = inject_with(
            &secrets,
            "browser_fill_form",
            &json!({"fields":[{"target":"name=User","value":"ada"},{"target":"name=Token","value":"Bearer {{secret:API_TOKEN}}"}]}),
        )
        .unwrap();
        assert_eq!(form["fields"][0]["value"], "ada");
        assert_eq!(form["fields"][1]["value"], "Bearer tok_abc");
        let navigate = inject_with(
            &secrets,
            "browser_navigate",
            &json!({"url":"https://x.test/?k={{secret:API_TOKEN}}"}),
        )
        .unwrap_err();
        assert!(navigate.contains("browser_type"), "{navigate}");
    }

    #[test]
    fn hidden_host_secrets_are_request_scoped_and_must_fill_whole_values() {
        let injected = inject(
            "browser_type",
            &json!({
                "target":"name=Password",
                "text":"{{secret:github.password}}",
                "_glassSecrets":{"github.password":"brokered-dynamic-value-9f"}
            }),
        )
        .unwrap();
        assert_eq!(injected["text"], "brokered-dynamic-value-9f");
        assert!(injected.get("_glassSecrets").is_none());

        let mixed = inject(
            "browser_type",
            &json!({
                "target":"name=Password",
                "text":"Bearer {{secret:github.password}}",
                "_glassSecrets":{"github.password":"brokered-dynamic-value-9f"}
            }),
        )
        .unwrap_err();
        assert!(mixed.contains("complete field value"), "{mixed}");

        let malformed = inject(
            "browser_type",
            &json!({
                "target":"name=Password",
                "text":"{{secret:github.password}}",
                "_glassSecrets":{"github.password":""}
            }),
        )
        .unwrap_err();
        assert!(malformed.contains("malformed"), "{malformed}");
    }

    #[test]
    fn unknown_or_malformed_placeholders_name_the_fix() {
        let unknown = substitute(&secrets(), "{{secret:BANK}}").unwrap_err();
        assert!(unknown.contains("API_TOKEN, SITE_PASSWORD"), "{unknown}");
        let none = substitute(&Vec::new(), "{{secret:BANK}}").unwrap_err();
        assert!(none.contains("GLASS_SECRET_BANK"), "{none}");
        assert!(
            substitute(&secrets(), "{{secret:BANK")
                .unwrap_err()
                .contains("}}")
        );
    }

    #[test]
    fn results_show_placeholders_instead_of_values() {
        let text = "Signed in with hunter2-long; token tok_abc; pin 123";
        assert_eq!(
            redact_with(&secrets(), text),
            "Signed in with {{secret:SITE_PASSWORD}}; token {{secret:API_TOKEN}}; pin 123"
        );
    }

    #[test]
    fn batch_type_steps_are_injected_and_other_positions_rejected() {
        let secrets = vec![("SITE_PASSWORD".into(), "hunter2-long".into())];
        let injected = inject_with(
            &secrets,
            "browser_batch",
            &json!({"steps":[
                {"action":"type","target":"ref=a","text":"{{secret:SITE_PASSWORD}}"},
                {"action":"click","target":"ref=b"},
                {"action":"type","target":"ref=c","text":"ordinary"}
            ]}),
        )
        .unwrap();
        assert_eq!(injected["steps"][0]["text"], "hunter2-long");
        assert_eq!(injected["steps"][1]["target"], "ref=b");
        assert_eq!(injected["steps"][2]["text"], "ordinary");
        // a placeholder anywhere else in a batch is a mistake, not literal text
        for bad in [
            json!({"steps":[{"action":"click","target":"name={{secret:SITE_PASSWORD}}"}]}),
            json!({"steps":[{"action":"navigate","url":"https://x.test/{{secret:SITE_PASSWORD}}"}]}),
            json!({"steps":[{"action":"wait","text":"{{secret:SITE_PASSWORD}}"}]}),
        ] {
            let error = inject_with(&secrets, "browser_batch", &bad).unwrap_err();
            assert!(error.contains("type step text"), "{error}");
        }
        // the dynamic vault whole-value rule applies to nested batch text
        let mixed = inject(
            "browser_batch",
            &json!({"steps":[{"action":"type","target":"ref=a","text":"x{{secret:VAULT_PW}}"}],"_glassSecrets":{"VAULT_PW":"brokered-value"}}),
        )
        .unwrap_err();
        assert!(mixed.contains("complete field value"), "{mixed}");
        // and a whole-value dynamic placeholder in a batch type step substitutes
        let injected = inject(
            "browser_batch",
            &json!({"steps":[{"action":"type","target":"ref=a","text":"{{secret:VAULT_PW}}"}],"_glassSecrets":{"VAULT_PW":"brokered-value"}}),
        )
        .unwrap();
        assert_eq!(injected["steps"][0]["text"], "brokered-value");
        assert!(injected.get("_glassSecrets").is_none());
    }

    #[test]
    fn escaped_json_strings_are_redacted() {
        let secrets = vec![("QUOTED".into(), "pass\"word\\token\nend".into())];
        let text = json!({"text":secrets[0].1}).to_string();
        let redacted = redact_with(&secrets, &text);
        assert_eq!(
            serde_json::from_str::<Value>(&redacted).unwrap()["text"],
            "{{secret:QUOTED}}"
        );
    }
}
