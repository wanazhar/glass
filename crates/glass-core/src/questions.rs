//! Native, synchronous user questions. Answers never grant execution rights.
use serde::Deserialize;
use serde_json::{Value, json};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    questions: Vec<Question>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    question: String,
    #[serde(default)]
    header: String,
    #[serde(default)]
    options: Vec<OptionItem>,
    #[serde(default, rename = "multiSelect")]
    multi_select: bool,
    #[serde(default)]
    secret: bool,
    #[serde(default)]
    masked: bool,
}

impl Question {
    fn is_secret(&self) -> bool {
        self.secret
            || self.masked
            || glass_redaction::asks_for_credential(&self.question)
            || glass_redaction::asks_for_credential(&self.header)
    }

    fn redacts_answer(&self, answer: &str) -> bool {
        self.is_secret() && !self.options.iter().any(|option| option.label == answer)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionItem {
    label: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    recommended: bool,
}
fn parse_normalized(value: &Value) -> Result<(Request, Value), String> {
    let request = parse(value)?;
    let mut normalized = value.clone();
    if let Some(questions) = normalized["questions"].as_array_mut() {
        for (question, normalized_question) in request.questions.iter().zip(questions.iter_mut()) {
            if question.is_secret() {
                normalized_question["secret"] = json!(true);
            }
        }
    }
    Ok((request, normalized))
}

fn parse(value: &Value) -> Result<Request, String> {
    let request: Request = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    if request.questions.is_empty() || request.questions.len() > 4 {
        return Err("Ask 1–4 questions".into());
    }
    for q in &request.questions {
        let unique = q
            .options
            .iter()
            .map(|option| option.label.as_str())
            .collect::<std::collections::HashSet<_>>();
        if unique.len() != q.options.len() {
            return Err("Choice labels must be unique".into());
        }
        if q.question.trim().is_empty()
            || q.question.len() > 2048
            || q.header.len() > 80
            || q.options.len() > 4
            || q.options.iter().any(|o| {
                o.label.trim().is_empty() || o.label.len() > 160 || o.description.len() > 1024
            })
        {
            return Err("Question text or options exceed bounds".into());
        }
    }
    Ok(request)
}
pub fn schema() -> (String, String, String) {
    ("ask_user_question".into(),"Pause the turn to ask 1–4 questions when a user decision materially affects the task. Choices and free text are supported. Call this tool alone; the host defers other calls until you process the answer. Never use this to grant tool permissions; use permission=require_escalated on the actual operation. Cancellation is not consent. For passwords, tokens, keys, PINs, or other credentials needed by a tool, use request_secret instead. If a question is marked secret or is detected as credential-related, its answer is masked and redacted rather than returned to you.".into(),json!({"type":"object","additionalProperties":false,"required":["questions"],"properties":{"questions":{"type":"array","minItems":1,"maxItems":4,"items":{"type":"object","additionalProperties":false,"required":["question"],"properties":{"question":{"type":"string","minLength":1,"maxLength":2048},"header":{"type":"string","maxLength":80},"multiSelect":{"type":"boolean"},"secret":{"type":"boolean"},"masked":{"type":"boolean"},"options":{"type":"array","maxItems":4,"items":{"type":"object","additionalProperties":false,"required":["label"],"properties":{"label":{"type":"string","minLength":1,"maxLength":160},"description":{"type":"string","maxLength":1024},"recommended":{"type":"boolean"}}}}}}}}}).to_string())
}
pub fn run(value: &Value, keys: Option<&crate::input::KeyReader>) -> Result<Value, String> {
    let request = parse(value)?;
    let Some(keys) = keys else {
        return Ok(
            json!({"status":"unavailable","reason":"No interactive human is connected. Ask in the final response; do not choose an answer for the user."}),
        );
    };
    let mut answers = Vec::new();
    for (index, q) in request.questions.iter().enumerate() {
        let title = if q.header.is_empty() {
            format!("Question {}/{}", index + 1, request.questions.len())
        } else {
            q.header.clone()
        };
        let mut selected = Vec::<String>::new();
        loop {
            let mut items = q
                .options
                .iter()
                .map(|o| {
                    format!(
                        "{}{}{}{}",
                        if selected.contains(&o.label) {
                            "✓ "
                        } else {
                            ""
                        },
                        o.label,
                        if o.recommended { " · recommended" } else { "" },
                        if o.description.is_empty() {
                            String::new()
                        } else {
                            format!(" · {}", o.description)
                        }
                    )
                })
                .collect::<Vec<_>>();
            items.push("Write an answer…".into());
            if q.multi_select {
                items.push("Submit selected answers".into());
            }
            let Some(choice) = crate::modal::choose_question(keys, &title, &q.question, &items)
            else {
                return Ok(json!({"status":"cancelled","answers":answers}));
            };
            if choice < q.options.len() {
                let label = q.options[choice].label.clone();
                if q.multi_select {
                    if selected.contains(&label) {
                        selected.retain(|s| s != &label);
                    } else {
                        selected.push(label);
                    }
                    continue;
                }
                selected.push(label);
                break;
            }
            if choice == q.options.len() {
                let validate = |text: &str| {
                    if text.trim().is_empty() || text.len() > 4096 {
                        Err("Enter 1–4096 bytes".into())
                    } else {
                        Ok(())
                    }
                };
                let Some(text) = (if q.is_secret() {
                    crate::modal::validated_secret_field(keys, &title, &q.question, "", validate)
                        .map(|_| glass_redaction::SECRET_ANSWER_PLACEHOLDER.to_owned())
                } else {
                    crate::modal::validated_field(keys, &title, &q.question, "", false, validate)
                }) else {
                    continue;
                };
                selected.push(text);
                break;
            }
            if !selected.is_empty() {
                break;
            }
        }
        if q.is_secret() {
            selected = selected
                .iter()
                .map(|answer| {
                    if q.redacts_answer(answer) {
                        glass_redaction::SECRET_ANSWER_PLACEHOLDER.to_owned()
                    } else {
                        answer.clone()
                    }
                })
                .collect();
        }
        answers.push(json!({"question":q.question,"answers":selected}));
    }
    let redacted = request.questions.iter().any(Question::is_secret);
    let mut result = json!({"status":"answered","answers":answers});
    if redacted {
        result["secretAnswersRedacted"] = json!(true);
        result["secretGuidance"] = json!(
            "Credential-shaped answers are masked and are not returned. Use request_secret when a credential must authorize a host tool operation."
        );
    }
    Ok(result)
}
/// Validate the question and the frontend answer before returning it to the model.
pub fn remote(
    value: &Value,
    ask: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let (request, normalized) = parse_normalized(value)?;
    let result = ask(&normalized)?;
    if result["status"] == "cancelled" {
        return Ok(json!({"status":"cancelled","answers":[]}));
    }
    let answers = result["answers"].as_array().ok_or("Missing answers")?;
    if result["status"] != "answered" || answers.len() != request.questions.len() {
        return Err("Incomplete question response".into());
    }
    let mut output = Vec::new();
    for (question, answer) in request.questions.iter().zip(answers) {
        let selected = answer["answers"].as_array().ok_or("Missing answer text")?;
        if selected.is_empty()
            || selected.len() > 5
            || (!question.multi_select && selected.len() != 1)
            || selected.iter().any(|s| {
                s.as_str()
                    .is_none_or(|s| s.trim().is_empty() || s.len() > 4096)
            })
        {
            return Err("Invalid answer text".into());
        }
        let presented: Vec<Value> = if question.is_secret() {
            selected
                .iter()
                .map(|answer| {
                    if answer
                        .as_str()
                        .is_some_and(|answer| !question.redacts_answer(answer))
                    {
                        answer.clone()
                    } else {
                        json!(glass_redaction::SECRET_ANSWER_PLACEHOLDER)
                    }
                })
                .collect()
        } else {
            selected.clone()
        };
        output.push(json!({"question":question.question,"answers":presented}));
    }
    let redacted = request.questions.iter().any(Question::is_secret);
    let mut result = json!({"status":"answered","answers":output});
    if redacted {
        result["secretAnswersRedacted"] = json!(true);
        result["secretGuidance"] = json!(
            "Credential-shaped answers are masked and are not returned. Use request_secret when a credential must authorize a host tool operation."
        );
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn questions_validate_before_presentation() {
        assert!(parse(&json!({"questions":[]})).is_err());
        assert!(
            parse(&json!({"questions":[{"question":"Choose","options":[{"label":"A"}]}]})).is_ok()
        );
        assert_eq!(
            run(&json!({"questions":[{"question":"Choose"}]}), None).unwrap()["status"],
            "unavailable"
        );
        assert!(parse(&json!({"questions":[{"question":"Choose","options":[{"label":"A","recommended":true}]}]})).is_ok());
        assert!(schema().2.contains(r#""recommended":{"type":"boolean"}"#));
    }
}
#[cfg(test)]
mod remote_tests {
    use super::*;
    #[test]
    fn custom_answers_and_cancellation_are_explicit() {
        let question = json!({"questions":[{"question":"Choose","options":[{"label":"A"}]}]});
        assert_eq!(
            remote(&question, |_| Ok(
                json!({"status":"answered","answers":[{"answers":["My own answer"]}]})
            ))
            .unwrap()["answers"][0]["answers"][0],
            "My own answer"
        );
        assert_eq!(
            remote(&question, |_| Ok(json!({"status":"cancelled"}))).unwrap()["status"],
            "cancelled"
        );
        assert!(remote(&question, |_| Ok(json!({"status":"answered","answers":[]}))).is_err());
        assert!(
            remote(&question, |_| Ok(
                json!({"status":"answered","answers":[{"answers":["A","B"]}]})
            ))
            .is_err()
        );
    }

    #[test]
    fn credential_questions_are_normalized_and_answers_are_redacted() {
        let question = json!({"questions":[{"question":"What is the API key?"}]});
        let output = remote(&question, |shown| {
            assert_eq!(shown["questions"][0]["secret"], true);
            Ok(json!({"status":"answered","answers":[{"answers":["sk-live-plaintext"]}]}))
        })
        .unwrap();
        assert_eq!(output["secretAnswersRedacted"], true);
        assert!(
            output["secretGuidance"]
                .as_str()
                .unwrap()
                .contains("request_secret")
        );
        assert_eq!(
            output["answers"][0]["answers"][0],
            glass_redaction::SECRET_ANSWER_PLACEHOLDER
        );
        assert!(!output.to_string().contains("sk-live-plaintext"));

        let marked = json!({"questions":[{"question":"Enter it","masked":true}]});
        let output = remote(&marked, |shown| {
            assert_eq!(shown["questions"][0]["secret"], true);
            Ok(json!({"status":"answered","answers":[{"answers":["hunter2"]}]}))
        })
        .unwrap();
        assert_eq!(
            output["answers"][0]["answers"][0],
            glass_redaction::SECRET_ANSWER_PLACEHOLDER
        );

        let decision = json!({"questions":[{"question":"Should I reset the password?","options":[{"label":"Yes"},{"label":"No"}]}]});
        let output = remote(&decision, |_| {
            Ok(json!({"status":"answered","answers":[{"answers":["Yes"]}]}))
        })
        .unwrap();
        assert_eq!(output["answers"][0]["answers"][0], "Yes");
    }
}
