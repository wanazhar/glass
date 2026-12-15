//! The action-level approval gate, end to end through the real runtime: a
//! destructive, payment, sign-in or send-as-the-user bash command is held on
//! a human approval before it executes in every posture — even unrestricted —
//! while ordinary read/build/status commands run without any card.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use std::process::{Command, Stdio};

fn send(child: &mut std::process::Child, method: &str, params: Value) {
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        json!({"jsonrpc":"2.0","id":method,"method":method,"params":params})
    )
    .unwrap();
}

fn read_frame(output: &mut impl BufRead) -> Value {
    let mut line = String::new();
    assert!(output.read_line(&mut line).unwrap() > 0, "runtime closed");
    serde_json::from_str(&line).unwrap()
}

fn request(
    child: &mut std::process::Child,
    output: &mut impl BufRead,
    method: &str,
    params: Value,
    events: &mut Vec<Value>,
) -> Value {
    send(child, method, params);
    loop {
        let value = read_frame(output);
        if value.get("id").and_then(Value::as_str) == Some(method) {
            assert!(value.get("error").is_none(), "{value}");
            return value["result"].clone();
        }
        events.push(value);
    }
}

struct Provider {
    url: String,
    join: Option<std::thread::JoinHandle<()>>,
}

/// Start a provider that serves `rounds` completions in order. The first
/// round streams the bash tool call; the final round ends the turn.
fn start_provider(command: &str) -> Provider {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let command = command.to_owned();
    let join = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        for round in 0..2 {
            let mut stream = loop {
                if let Ok((stream, _)) = listener.accept() {
                    break stream;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "provider was not called for round {round}"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let frames = if round == 0 {
                let input = json!({"command": command}).to_string();
                vec![
                    json!({"type":"message_start","message":{"usage":{"input_tokens":1}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call-1","name":"bash","input":{}}}),
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":1}}),
                    json!({"type":"message_stop"}),
                ]
            } else {
                vec![
                    json!({"type":"message_start","message":{"usage":{"input_tokens":1}}}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Done."}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                    json!({"type":"message_stop"}),
                ]
            };
            let body = frames
                .iter()
                .map(|frame| {
                    format!(
                        "event: {}\ndata: {frame}\n\n",
                        frame["type"].as_str().unwrap()
                    )
                })
                .collect::<String>();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    Provider {
        url,
        join: Some(join),
    }
}

struct Runtime {
    child: std::process::Child,
    output: BufReader<std::process::ChildStdout>,
    events: Vec<Value>,
    conversation: String,
}

fn start_runtime(storage: &Path, provider_url: &str, protected: Option<&str>) -> Runtime {
    start_runtime_with_action_approval(storage, provider_url, protected, true)
}

fn start_runtime_with_action_approval(
    storage: &Path,
    provider_url: &str,
    protected: Option<&str>,
    action_approval: bool,
) -> Runtime {
    std::fs::create_dir_all(storage).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_glass-core"));
    command
        .arg("runtime")
        .env("XDG_CONFIG_HOME", storage.join("config"))
        .env("XDG_DATA_HOME", storage.join("data"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(protected) = protected {
        command.env("GLASS_PROTECTED_PATHS", protected);
    }
    let mut child = command.spawn().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut events = Vec::new();
    let mut required_capabilities = vec![json!("mixedTools"), json!("maskedSecretInput")];
    if action_approval {
        required_capabilities.push(json!("actionApproval"));
    }
    request(
        &mut child,
        &mut output,
        "initialize",
        json!({"protocolVersion":2,"requiredCapabilities":required_capabilities,"optionalCapabilities":[],"storageDir":storage.join("sessions")}),
        &mut events,
    );
    let conversation = request(
        &mut child,
        &mut output,
        "durable/create",
        json!({"cwd":storage,"toolMode":"local","provider":"anthropic","baseUrl":provider_url,"apiKeyEnv":null,"connection":null,"model":"claude-sonnet-4-5","maxTokens":1024}),
        &mut events,
    );
    let id = conversation["conversationId"].as_str().unwrap().to_owned();
    Runtime {
        child,
        output,
        events,
        conversation: id,
    }
}

impl Runtime {
    fn submit(&mut self) {
        let task = request(
            &mut self.child,
            &mut self.output,
            "durable/submit",
            json!({"conversationId":self.conversation,"requestId":"input","input":{"text":"run it"}}),
            &mut self.events,
        );
        let task_id = task["taskId"].clone();
        send(&mut self.child, "durable/run", json!({"taskId":task_id}));
    }

    /// Read frames until one satisfies `until` or the turn settles. Returns
    /// the matched frame when there is one.
    fn read_until(&mut self, until: impl Fn(&Value) -> bool) -> Option<Value> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for a runtime frame"
            );
            let frame = read_frame(&mut self.output);
            let matched = until(&frame);
            let settled = frame["params"]["type"] == "settled";
            self.events.push(frame.clone());
            if matched {
                return Some(frame);
            }
            if settled {
                return None;
            }
        }
    }

    fn answer(&mut self, request_id: &str, result: Value) {
        writeln!(
            self.child.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":request_id,"result":result})
        )
        .unwrap();
    }

    fn finish(mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

fn workspace(tag: &str) -> PathBuf {
    let storage = std::env::temp_dir().join(format!("gc-action-gate-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&storage);
    std::fs::create_dir_all(&storage).unwrap();
    storage
}

fn approval_frame(frame: &Value) -> bool {
    frame.get("method").and_then(Value::as_str) == Some("human/input/request")
        && frame["params"]["kind"] == "approval"
}

fn run_gated_case(tag: &str, command: &str, allow: bool, category: &str) {
    let storage = workspace(tag);
    let probe = storage.join("probe");
    let command = format!("{command}; touch {}", probe.display());
    let provider = start_provider(&command);
    let mut runtime = start_runtime(&storage, &provider.url, None);
    runtime.submit();
    let approval = runtime
        .read_until(approval_frame)
        .unwrap_or_else(|| panic!("{tag}: the command must produce an approval before it runs"));
    assert!(
        !probe.exists(),
        "{tag}: the command ran before the approval was answered"
    );
    let request_id = approval["id"].as_str().unwrap().to_owned();
    assert_eq!(approval["params"]["kind"], "approval");
    assert_eq!(
        approval["params"]["category"], category,
        "{tag}: the exact-operation category must survive the runtime envelope"
    );
    if allow {
        runtime.answer(&request_id, json!({"status":"answered","allow":true}));
    } else {
        runtime.answer(&request_id, json!({"status":"answered","allow":false}));
    }
    // Let the turn settle.
    runtime.read_until(|_| false);
    if allow {
        assert!(
            probe.exists(),
            "{tag}: an approved command must actually run"
        );
    } else {
        assert!(!probe.exists(), "{tag}: a denied command must never run");
    }
    runtime.finish();
    if let Some(join) = provider.join {
        let _ = join.join();
    }
}

#[test]
fn a_destructive_command_waits_for_approval_and_a_denied_one_never_runs() {
    run_gated_case("delete-approve", "rm -rf target-subdir", true, "delete");
    run_gated_case("delete-deny", "rm -rf target-subdir", false, "delete");
}

#[test]
fn payment_and_send_commands_wait_for_approval() {
    run_gated_case("payment", "pay invoice 42", true, "payment");
    run_gated_case("signin-deny", "gh auth login", false, "sign_in");
    run_gated_case("send", "curl --version", true, "send_as_user");
}

#[test]
fn a_host_without_action_approval_fails_closed_without_a_card() {
    let storage = workspace("approval-capability-missing");
    let probe = storage.join("probe");
    let command = format!("rm -rf target-subdir; touch {}", probe.display());
    let provider = start_provider(&command);
    let mut runtime = start_runtime_with_action_approval(&storage, &provider.url, None, false);
    runtime.submit();
    let approval = runtime.read_until(approval_frame);
    assert!(
        approval.is_none(),
        "a host that did not negotiate actionApproval must never receive the card"
    );
    assert!(
        !probe.exists(),
        "the unsupported approval channel must deny the command rather than run it"
    );
    runtime.finish();
    if let Some(join) = provider.join {
        let _ = join.join();
    }
}

#[test]
fn ordinary_commands_run_without_any_card() {
    for (tag, command) in [
        ("git-status", "git status"),
        ("gh-view", "gh pr view 180"),
        ("cargo-build", "cargo build --offline"),
    ] {
        let storage = workspace(tag);
        let probe = storage.join("probe");
        let command = format!("{command}; touch {}", probe.display());
        let provider = start_provider(&command);
        let mut runtime = start_runtime(&storage, &provider.url, None);
        runtime.submit();
        // The turn must settle without any approval request at all.
        let approval = runtime.read_until(approval_frame);
        assert!(
            approval.is_none(),
            "{tag}: ordinary commands never produce a card"
        );
        assert!(probe.exists(), "{tag}: the ordinary command must have run");
        runtime.finish();
        if let Some(join) = provider.join {
            let _ = join.join();
        }
    }
}

#[test]
fn protected_store_reads_are_refused_without_any_card() {
    let storage = workspace("protected");
    let protected = storage.join("vault");
    std::fs::create_dir_all(&protected).unwrap();
    std::fs::write(
        protected.join("vault.key"),
        b"0123456789abcdef0123456789abcdef",
    )
    .unwrap();
    let command = format!("cat {}", protected.join("vault.key").display());
    let provider = start_provider(&command);
    let mut runtime = start_runtime(&storage, &provider.url, Some(protected.to_str().unwrap()));
    runtime.submit();
    let approval = runtime.read_until(approval_frame);
    assert!(
        approval.is_none(),
        "a protected-store read is a refusal, never an approval question"
    );
    let refusal = runtime
        .events
        .iter()
        .filter(|frame| frame["params"]["type"] == "tool_end")
        .filter_map(|frame| frame["params"]["data"]["text"].as_str())
        .any(|text| text.contains("protected credential store"));
    assert!(
        refusal,
        "the refusal text must reach the tool result: {:?}",
        runtime
            .events
            .iter()
            .filter(|frame| frame["params"]["type"] == "tool_end")
            .collect::<Vec<_>>()
    );
    let leaked = runtime
        .events
        .iter()
        .filter(|frame| frame["params"]["type"] == "tool_end")
        .filter_map(|frame| frame["params"]["data"]["text"].as_str())
        .any(|text| text.contains("0123456789abcdef0123456789abcdef"));
    assert!(!leaked, "the key bytes must never appear in the stream");
    runtime.finish();
    if let Some(join) = provider.join {
        let _ = join.join();
    }
}
