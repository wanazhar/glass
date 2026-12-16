//! Parsing for `{{secret:NAME}}` placeholders without ever exposing values.

pub(crate) const OPEN: &str = "{{secret:";
pub(crate) const CLOSE: &str = "}}";
pub(crate) const MAX_NAME_BYTES: usize = 64;

pub(crate) fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME_BYTES).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// Complete, well-formed placeholder names in one text. Malformed fragments
/// are left for the browser tool's own error rather than treated as secret
/// names here.
pub(crate) fn names_in_text(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else {
            break;
        };
        let name = &after[..end];
        if valid_name(name) && !names.iter().any(|existing| existing == name) {
            names.push(name.to_owned());
        }
        rest = &after[end + CLOSE.len()..];
    }
    names
}

/// Whether the whole text is one or more placeholders and nothing else. A
/// sensitive field may be filled from the vault, but never partly typed by the
/// model around that fill.
pub(crate) fn only_placeholders(text: &str) -> bool {
    let mut rest = text;
    let mut count = 0usize;
    while let Some(after) = rest.strip_prefix(OPEN) {
        let Some(end) = after.find(CLOSE) else {
            return false;
        };
        if !valid_name(&after[..end]) {
            return false;
        }
        count += 1;
        rest = &after[end + CLOSE.len()..];
    }
    count > 0 && rest.is_empty()
}

/// Browser vault placeholders must be the complete value of the field they
/// fill. Mixed text would let the model shape a secret-bearing value instead
/// of requesting one exact vault fill.
pub(crate) fn browser_placeholders_are_whole(arguments: &serde_json::Value) -> bool {
    let check = |text: &str| names_in_text(text).is_empty() || only_placeholders(text);
    if let Some(text) = arguments.get("text").and_then(serde_json::Value::as_str)
        && !check(text)
    {
        return false;
    }
    if let Some(fields) = arguments
        .get("fields")
        .and_then(serde_json::Value::as_array)
    {
        for field in fields {
            if let Some(value) = field.get("value").and_then(serde_json::Value::as_str)
                && !check(value)
            {
                return false;
            }
        }
    }
    if let Some(steps) = arguments.get("steps").and_then(serde_json::Value::as_array) {
        for step in steps {
            if step.get("action").and_then(serde_json::Value::as_str) == Some("type")
                && let Some(text) = step.get("text").and_then(serde_json::Value::as_str)
                && !check(text)
            {
                return false;
            }
        }
    }
    true
}

pub(crate) fn names_in_browser_arguments(arguments: &serde_json::Value) -> Vec<String> {
    let mut names = Vec::new();
    let mut push = |text: &str| {
        for name in names_in_text(text) {
            if !names.iter().any(|existing: &String| existing == &name) {
                names.push(name);
            }
        }
    };
    if let Some(text) = arguments.get("text").and_then(serde_json::Value::as_str) {
        push(text);
    }
    if let Some(fields) = arguments
        .get("fields")
        .and_then(serde_json::Value::as_array)
    {
        for field in fields {
            if let Some(value) = field.get("value").and_then(serde_json::Value::as_str) {
                push(value);
            }
        }
    }
    if let Some(steps) = arguments.get("steps").and_then(serde_json::Value::as_array) {
        for step in steps {
            if step.get("action").and_then(serde_json::Value::as_str) == Some("type")
                && let Some(text) = step.get("text").and_then(serde_json::Value::as_str)
            {
                push(text);
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_names_are_complete_bounded_and_deduplicated() {
        assert_eq!(
            names_in_text(
                "{{secret:github.password}} and {{secret:github.password}} {{secret:card-cvc}}"
            ),
            ["github.password".to_owned(), "card-cvc".to_owned()]
        );
        assert!(names_in_text("{{secret:unclosed").is_empty());
        assert!(names_in_text("{{secret:bad space}}").is_empty());
        assert!(only_placeholders("{{secret:github.password}}"));
        assert!(only_placeholders(
            "{{secret:github.user}}{{secret:github.password}}"
        ));
        assert!(!only_placeholders("x{{secret:github.password}}"));
        assert!(!only_placeholders("{{secret:github.password}} "));
    }

    #[test]
    fn browser_batch_type_steps_are_walked_for_vault_placeholders() {
        let batch = serde_json::json!({"steps":[
            {"action":"type","target":"ref=a","text":"{{secret:site.password}}"},
            {"action":"click","target":"ref=b"},
            {"action":"type","target":"ref=c","text":"prefix-{{secret:other}}"}
        ]});
        assert_eq!(
            names_in_browser_arguments(&batch),
            ["site.password".to_owned(), "other".to_owned()]
        );
        assert!(!browser_placeholders_are_whole(&batch));
        let clean = serde_json::json!({"steps":[
            {"action":"type","target":"ref=a","text":"{{secret:site.password}}"},
            {"action":"click","target":"ref=b"}
        ]});
        assert!(browser_placeholders_are_whole(&clean));
        assert!(
            names_in_browser_arguments(
                &serde_json::json!({"steps":[{"action":"click","target":"x"}]})
            )
            .is_empty()
        );
    }
}
