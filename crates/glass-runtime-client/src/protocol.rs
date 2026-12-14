//! Typed protocol values. Unknown event names remain usable through raw data.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ToolMode {
    #[default]
    Host,
    Local,
    /// Core native tools plus registered `glass.*` host integrations.
    /// Accepted only after protocol v2 initialization with `mixedTools`.
    Mixed,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOptions {
    pub cwd: PathBuf,
    #[serde(default)]
    pub tool_mode: ToolMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_input: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_budget: Option<u32>,
    /// Mixed sessions only: the Core tools this session may use; `None`
    /// keeps all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_tools: Option<Vec<String>>,
    /// Mixed sessions only: whether Core also offers the browser tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_tools: Option<bool>,
    /// Mixed sessions only: pebbles (Core subagents) running at once; zero
    /// turns them off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_limit: Option<u8>,
    /// Extra Core extension command vectors for this session. The host owns
    /// these commands; they are never read from the model-visible transcript.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    /// Spend the configured reasoning budget on planning and recovery rounds,
    /// and disable provider reasoning on routine tool-result rounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive_reasoning: Option<bool>,
}
impl SessionOptions {
    pub fn host(cwd: impl Into<PathBuf>, tools: Vec<ToolDefinition>) -> Self {
        Self {
            cwd: cwd.into(),
            tool_mode: ToolMode::Host,
            tools,
            instructions: None,
            model: None,
            connection: None,
            provider: None,
            base_url: None,
            image_input: None,
            max_tokens: None,
            reasoning_budget: None,
            native_tools: None,
            browser_tools: None,
            subagent_limit: None,
            extensions: Vec::new(),
            adaptive_reasoning: None,
        }
    }

    /// Core keeps its native coding tools and only registered `glass.*`
    /// integrations are routed back to the host for execution.
    pub fn mixed(cwd: impl Into<PathBuf>, tools: Vec<ToolDefinition>) -> Self {
        Self {
            tool_mode: ToolMode::Mixed,
            ..Self::host(cwd, tools)
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ContextBlock {
    Text { text: String },
    Resource { uri: String, text: String },
    Json { value: Value },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageInput {
    pub media_type: String,
    pub data: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TurnInput {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<ContextBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageInput>,
    /// Ask Core to compact the conversation's context before this turn.
    #[serde(
        default,
        rename = "compactFirst",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub compact_first: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Json {
        value: Value,
    },
    Image {
        #[serde(rename = "mediaType")]
        media_type: String,
        data: String,
    },
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<ContentBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(default)]
    pub is_error: bool,
}
#[derive(Debug, Clone, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(default)]
    pub data: Value,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEvent {
    pub session_id: String,
    pub turn_id: Value,
    #[serde(rename = "type")]
    pub kind: String,
    pub data: Value,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolRequest {
    pub session_id: String,
    pub turn_id: Value,
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
}
#[derive(Debug, Clone)]
pub enum Incoming {
    Event(RuntimeEvent),
    Tool {
        request_id: Value,
        call: ToolRequest,
    },
    Response {
        id: Value,
        result: Result<Value, RpcError>,
    },
    Unknown(Value),
}
impl Incoming {
    pub fn parse(value: Value) -> Result<Self, serde_json::Error> {
        match value["method"].as_str() {
            Some("runtime/event") => {
                serde_json::from_value(value["params"].clone()).map(Self::Event)
            }
            Some("tool/execute") => {
                let id = value
                    .get("id")
                    .filter(|id| match id {
                        Value::String(id) => !id.is_empty(),
                        Value::Number(_) => true,
                        _ => false,
                    })
                    .ok_or_else(|| {
                        <serde_json::Error as serde::de::Error>::custom(
                            "tool request requires a valid ID",
                        )
                    })?;
                serde_json::from_value(value["params"].clone()).map(|call| Self::Tool {
                    request_id: id.clone(),
                    call,
                })
            }
            Some(_) => Ok(Self::Unknown(value)),
            _ => {
                if value.get("id").is_none()
                    || value.get("result").is_some() == value.get("error").is_some()
                {
                    return Err(<serde_json::Error as serde::de::Error>::custom(
                        "invalid response envelope",
                    ));
                }
                let result = if let Some(error) = value.get("error") {
                    Err(serde_json::from_value(error.clone())?)
                } else {
                    Ok(value["result"].clone())
                };
                Ok(Self::Response {
                    id: value["id"].clone(),
                    result,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_execution_requires_correlatable_request_id() {
        let mut request = json!({
            "method": "tool/execute",
            "params": {"sessionId":"s","turnId":"t","callId":"c","name":"read","arguments":{}}
        });
        assert!(Incoming::parse(request.clone()).is_err());
        for id in [Value::Null, json!(true), json!("")] {
            request["id"] = id;
            assert!(Incoming::parse(request.clone()).is_err());
        }
        request["id"] = json!("host:1");
        assert!(matches!(
            Incoming::parse(request).unwrap(),
            Incoming::Tool { .. }
        ));
    }
}
