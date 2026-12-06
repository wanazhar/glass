//! One-off Core requests that need no open conversation, such as the model
//! list and provider status. Each call runs a short-lived `glass-core runtime`.

use glass_runtime_client::RuntimeClient;
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Run `method` against a fresh Core runtime and return its result.
pub fn call(
    binary: &Path,
    cwd: &Path,
    storage: &Path,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    std::fs::create_dir_all(storage).map_err(|error| error.to_string())?;
    let mut client = RuntimeClient::spawn(binary, cwd).map_err(|error| error.to_string())?;
    let init = client
        .initialize_mixed(storage)
        .map_err(|error| error.to_string())?;
    wait(&client, &init)?;
    let id = client
        .request(method, params)
        .map_err(|error| error.to_string())?;
    wait(&client, &id)
}

/// Run `method` inside a fresh Core session in `cwd`, for requests such as
/// `session/validate` that read the configured provider through a session.
pub fn call_in_session(
    binary: &Path,
    cwd: &Path,
    storage: &Path,
    method: &str,
    mut params: Value,
) -> Result<Value, String> {
    std::fs::create_dir_all(storage).map_err(|error| error.to_string())?;
    let mut client = RuntimeClient::spawn(binary, cwd).map_err(|error| error.to_string())?;
    let init = client
        .initialize_mixed(storage)
        .map_err(|error| error.to_string())?;
    wait(&client, &init)?;
    let open = client
        .request(
            "session/new",
            serde_json::json!({"cwd": cwd, "toolMode": "local"}),
        )
        .map_err(|error| error.to_string())?;
    let session = wait(&client, &open)?;
    params["sessionId"] = session["sessionId"].clone();
    let id = client
        .request(method, params)
        .map_err(|error| error.to_string())?;
    wait(&client, &id)
}

fn wait(client: &RuntimeClient, id: &str) -> Result<Value, String> {
    let deadline = Instant::now() + CALL_TIMEOUT;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Some(frame) = client
            .recv_timeout(left)
            .map_err(|error| error.to_string())?
        else {
            break;
        };
        if frame["id"] != id {
            continue;
        }
        if let Some(error) = frame.get("error") {
            return Err(error["message"]
                .as_str()
                .unwrap_or("Core error")
                .to_string());
        }
        return Ok(frame["result"].clone());
    }
    Err(format!("Core did not answer {id} in time"))
}
