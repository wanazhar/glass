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
    call_impl(binary, cwd, storage, method, params, CALL_TIMEOUT, false)
}

/// Run `method` against a fresh Core runtime with an explicit total bound.
/// Media generation is the user of this form because providers can take much
/// longer than a status/list request while still needing a hard outer limit.
pub fn call_with_timeout(
    binary: &Path,
    cwd: &Path,
    storage: &Path,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    call_impl(binary, cwd, storage, method, params, timeout, true)
}

fn call_impl(
    binary: &Path,
    cwd: &Path,
    storage: &Path,
    method: &str,
    params: Value,
    timeout: Duration,
    total: bool,
) -> Result<Value, String> {
    std::fs::create_dir_all(storage).map_err(|error| error.to_string())?;
    let mut client = RuntimeClient::spawn(binary, cwd).map_err(|error| error.to_string())?;
    let deadline = Instant::now() + timeout.max(Duration::from_secs(1));
    let init = client
        .initialize_mixed(storage)
        .map_err(|error| error.to_string())?;
    if total {
        wait_until(&client, &init, deadline)?;
    } else {
        wait(&client, &init, timeout)?;
    }
    let id = client
        .request(method, params)
        .map_err(|error| error.to_string())?;
    if total {
        wait_until(&client, &id, deadline)
    } else {
        wait(&client, &id, timeout)
    }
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
    wait(&client, &init, CALL_TIMEOUT)?;
    let open = client
        .request(
            "session/new",
            serde_json::json!({"cwd": cwd, "toolMode": "local"}),
        )
        .map_err(|error| error.to_string())?;
    let session = wait(&client, &open, CALL_TIMEOUT)?;
    params["sessionId"] = session["sessionId"].clone();
    let id = client
        .request(method, params)
        .map_err(|error| error.to_string())?;
    wait(&client, &id, CALL_TIMEOUT)
}

fn wait(client: &RuntimeClient, id: &str, timeout: Duration) -> Result<Value, String> {
    wait_until(client, id, Instant::now() + timeout)
}

fn wait_until(client: &RuntimeClient, id: &str, deadline: Instant) -> Result<Value, String> {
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
