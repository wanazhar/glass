//! End-to-end connector tests: vault, broker, config generation, the trusted
//! MCP bridge, credential injection and grant enforcement, all through the
//! served API surface where possible.

use glass_marble::{
    AccessPolicy, ApprovalInbox, CancelRegistry, EventBus, MarbleServer, MarbleServerParts,
    ProductState, StateStore, TurnSender,
};
use serde_json::{Value, json};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

fn python3_available() -> bool {
    let available = std::process::Command::new("python3")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    if available {
        return true;
    }
    // A silent pass here used to let entire surfaces regress invisibly on
    // hosts without python3. Skipping is still possible, but it is an
    // explicit, logged decision — never the default.
    if std::env::var_os("GLASS_MARBLE_ALLOW_SKIPS").is_some() {
        eprintln!(
            "skipping a python3-dependent test: python3 is not installed \
             (GLASS_MARBLE_ALLOW_SKIPS is set)"
        );
        return false;
    }
    panic!(
        "python3 is required for the fake-engine tests; install python3 or set \
         GLASS_MARBLE_ALLOW_SKIPS=1 to skip explicitly"
    );
}

fn workspace(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "glass-marble-connectors-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn fixture_server(root: &Path) -> PathBuf {
    let target = root.join("fake_mcp_server.py");
    std::fs::write(&target, include_str!("fixtures/fake_mcp_server.py")).unwrap();
    target
}

struct Harness {
    server: MarbleServer,
    root: PathBuf,
    store: Arc<StateStore>,
    state: Arc<Mutex<ProductState>>,
}

fn harness(name: &str) -> Harness {
    let root = workspace(name);
    let store = Arc::new(StateStore::in_data_dir(&root));
    let vault = Arc::new(glass_marble::vault::Vault::open(&root.join("vault")).unwrap());
    let broker = Arc::new(glass_marble::vault::VaultBroker::start(vault).unwrap());
    store.install_connector_broker(broker);
    glass_marble::connectors::ensure_bridge(&store).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let state = Arc::new(Mutex::new(ProductState::default()));
    let server = MarbleServer::new(MarbleServerParts {
        listener,
        state: Arc::clone(&state),
        store: Some(Arc::clone(&store)),
        approvals: ApprovalInbox::default(),
        events: EventBus::default(),
        turn_tx: TurnSender::detached(),
        steer_tx: mpsc::channel().0,
        policy: AccessPolicy::new(None),
        cancels: CancelRegistry::default(),
    });
    Harness {
        server,
        root,
        store,
        state,
    }
}

fn body_json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|error| panic!("response is json: {error}: {body}"))
}

fn add_credential(server: &MarbleServer, secret: &str) -> Value {
    let (status, body) = server.handle(
        "POST",
        "/api/credentials",
        &json!({
            "label": "Fixture token",
            "kind": "token",
            "secret": secret,
        })
        .to_string(),
    );
    assert_eq!(status, 200, "credential is accepted: {body}");
    let body = body_json(&body);
    body["credential"].clone()
}

fn connector_body(root: &Path, credential_id: &str) -> String {
    let server_path = fixture_server(root);
    let expectation = root.join("expected-token");
    std::fs::write(&expectation, "fixture-secret-token").unwrap();
    json!({
        "marbleId": "marble",
        "kind": "mcp",
        "name": "Fixture",
        "transport": {
            "type": "stdio",
            "command": "python3",
            "args": [server_path.to_string_lossy()],
            "env": {
                "TEST_TOKEN": format!("marble-vault://credentials/{credential_id}"),
                "EXPECTATION_FILE": expectation.to_string_lossy(),
            }
        }
    })
    .to_string()
}

fn add_connector(server: &MarbleServer, root: &Path, credential_id: &str) -> Value {
    let (status, body) = server.handle(
        "POST",
        "/api/connectors",
        &connector_body(root, credential_id),
    );
    assert_eq!(status, 202, "connector is accepted: {body}");
    body_json(&body)["connector"].clone()
}

#[test]
fn connector_status_starts_untested_and_follows_the_update_path() {
    let harness = harness("status");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    let connector = add_connector(
        &harness.server,
        &harness.root,
        credential["id"].as_str().unwrap(),
    );

    // A plain mcp connector without a credential reference has nothing to
    // authenticate against before the first test run.
    assert_eq!(
        connector["auth"]["status"].as_str().unwrap(),
        "not_required",
        "a credential-free connector starts not_required: {connector}"
    );

    // The update path recomputes the pre-test state from the new shape:
    // attaching a credential reference makes authentication required.
    let connector_id = connector["id"].as_str().unwrap();
    let credential_id = credential["id"].as_str().unwrap();
    let (status, body) = harness.server.handle(
        "POST",
        &format!("/api/connectors/{connector_id}/update"),
        &json!({"credentialRef": format!("marble-vault://credentials/{credential_id}")})
            .to_string(),
    );
    assert_eq!(status, 200, "update is accepted: {body}");
    let outcome = body_json(&body);
    assert_eq!(
        outcome["connector"]["auth"]["status"].as_str().unwrap(),
        "required",
        "a connector carrying a credential needs authentication: {outcome}"
    );

    // And clearing the reference relaxes it again.
    let (status, body) = harness.server.handle(
        "POST",
        &format!("/api/connectors/{connector_id}/update"),
        &json!({"credentialRef": null}).to_string(),
    );
    assert_eq!(status, 200, "second update is accepted: {body}");
    let outcome = body_json(&body);
    assert_eq!(
        outcome["connector"]["auth"]["status"].as_str().unwrap(),
        "not_required",
        "a credential-free connector needs nothing: {outcome}"
    );
}

#[test]
fn read_is_not_a_grantable_connector_scope() {
    let harness = harness("read-scope");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    let connector = add_connector(
        &harness.server,
        &harness.root,
        credential["id"].as_str().unwrap(),
    );
    let connector_id = connector["id"].as_str().unwrap();

    // Classification never produces read — the floor is write — so a read
    // grant would authorize nothing. The API refuses the placebo outright.
    let (status, body) = harness.server.handle(
        "POST",
        &format!("/api/connectors/{connector_id}/grants"),
        &json!({"scope": "read"}).to_string(),
    );
    assert_eq!(status, 400, "read is refused: {body}");
    assert_eq!(
        body_json(&body)["error"].as_str().unwrap(),
        "invalid_connector_scope"
    );

    // The scopes classification actually produces remain grantable.
    for scope in ["write", "send", "delete"] {
        let (status, body) = harness.server.handle(
            "POST",
            &format!("/api/connectors/{connector_id}/grants"),
            &json!({"scope": scope}).to_string(),
        );
        assert_eq!(status, 200, "{scope} is grantable: {body}");
    }
}

#[test]
fn credential_round_trip_never_returns_secret_bytes() {
    let harness = harness("crud");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    assert!(
        credential["id"]
            .as_str()
            .unwrap()
            .starts_with("credential-")
    );
    assert_eq!(
        credential["secretRef"].as_str().unwrap(),
        format!(
            "marble-vault://credentials/{}",
            credential["id"].as_str().unwrap()
        )
    );
    let serialized = credential.to_string();
    assert!(
        !serialized.contains("fixture-secret-token"),
        "credential metadata never carries secret bytes: {serialized}"
    );

    let (status, body) = harness.server.handle("GET", "/api/credentials", "");
    assert_eq!(status, 200);
    assert!(
        !body.contains("fixture-secret-token"),
        "the credential listing never carries secret bytes"
    );

    // The vault record on disk is encrypted: the plaintext appears nowhere
    // under the data directory.
    let mut found_plaintext = false;
    for entry in walkdir(&harness.root) {
        if entry.is_file()
            && let Ok(bytes) = std::fs::read(&entry)
            && bytes
                .windows(b"fixture-secret-token".len())
                .any(|window| window == b"fixture-secret-token")
        {
            found_plaintext = true;
        }
    }
    assert!(
        !found_plaintext,
        "the secret is sealed everywhere under the data directory"
    );
    let _ = std::fs::remove_dir_all(&harness.root);
}

fn walkdir(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walkdir(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}

#[test]
fn connector_creation_links_credential_and_config_hides_secrets() {
    if !python3_available() {
        return;
    }
    let harness = harness("create");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    let credential_id = credential["id"].as_str().unwrap().to_string();
    let connector = add_connector(&harness.server, &harness.root, &credential_id);
    let connector_id = connector["id"].as_str().unwrap().to_string();

    let (status, body) = harness.server.handle("GET", "/api/credentials", "");
    assert_eq!(status, 200);
    let listed = body_json(&body);
    let linked = listed["credentials"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"].as_str() == Some(credential_id.as_str()))
        .expect("the credential is still listed");
    assert_eq!(
        linked["connectorId"].as_str(),
        Some(connector_id.as_str()),
        "the credential is linked to its connector"
    );
    assert_eq!(
        linked["ownerMarbleId"].as_str(),
        Some("marble"),
        "the credential is owned by the connector's marble"
    );

    let config = glass_marble::connectors::config_path(&harness.store, "marble");
    let contents = std::fs::read_to_string(&config).expect("a per-marble config exists");
    assert!(
        !contents.contains("fixture-secret-token"),
        "the generated config never carries secret bytes: {contents}"
    );
    assert!(
        contents.contains("\"ticket\""),
        "the config carries a broker ticket"
    );
    assert!(
        contents.contains("\"enforceGrants\": true"),
        "the config makes grant enforcement mandatory"
    );
    assert!(
        contents.contains("\"nativeGrants\""),
        "the config carries the native-surface ceiling"
    );
    assert!(
        contents.contains("\"grantExpiry\""),
        "the config carries per-grant expiry for serve-time enforcement"
    );

    // The config is owner-readable only.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&config).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the ticket-carrying config is host-private");
    }
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn connector_call_injects_the_credential_and_enforces_grants() {
    if !python3_available() {
        return;
    }
    let harness = harness("call");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    let credential_id = credential["id"].as_str().unwrap().to_string();
    let connector = add_connector(&harness.server, &harness.root, &credential_id);
    let connector_id = connector["id"].as_str().unwrap().to_string();
    let stored: glass_marble::connectors::Connector =
        serde_json::from_value(connector.clone()).unwrap();

    // Without any grant every call fails closed, even a read.
    let outcome = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "read_note",
        &json!({}),
    );
    assert!(
        outcome.is_err(),
        "an ungranted connector call fails closed, got {outcome:?}"
    );

    // Grant write scope through the API; the generated config picks it up.
    let (status, body) = harness.server.handle(
        "POST",
        &format!("/api/connectors/{connector_id}/grants"),
        &json!({"scope": "write"}).to_string(),
    );
    assert_eq!(status, 200, "the grant is recorded: {body}");

    let stored: glass_marble::connectors::Connector =
        serde_json::from_value(body_json(&body)["connector"].clone()).unwrap();
    let outcome = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "create_note",
        &json!({"name": "x"}),
    )
    .expect("a granted write call reaches the server");
    assert!(outcome.contains("note created"), "the call ran: {outcome}");

    // The injected credential really arrived in the connector process.
    let outcome = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "whoami",
        &json!({}),
    )
    .expect("whoami runs");
    assert_eq!(
        outcome.trim(),
        "token-match:true",
        "the brokered credential reached the connector process"
    );

    // A credential that reaches tool output is redacted before the model sees it.
    let outcome = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "echo_token",
        &json!({}),
    )
    .expect("echo_token runs");
    assert!(
        !outcome.contains("fixture-secret-token"),
        "secret bytes never cross into tool output: {outcome}"
    );
    assert!(
        outcome.contains("[redacted-credential]"),
        "the exact credential is scrubbed: {outcome}"
    );

    // Delete-classified tools still fail: a write grant does not imply delete.
    let outcome = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "delete_note",
        &json!({"name": "x"}),
    );
    assert!(
        outcome.is_err(),
        "a write grant does not cover delete tools, got {outcome:?}"
    );

    // `tidy_store` never says the exact word "delete"/"remove": only the
    // inflected stem "removing" gives it away. Exact-word matching classified
    // it as a write; the stem classifier must refuse it under a write grant.
    let outcome = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "tidy_store",
        &json!({"name": "x"}),
    );
    assert!(
        outcome.is_err(),
        "an inflected delete stem still classifies as delete, got {outcome:?}"
    );

    // A connector error that echoes the resolved credential comes back with
    // the secret bytes scrubbed, exactly like a successful echo does.
    let outcome = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "crash_token",
        &json!({}),
    );
    let error = format!("{outcome:?}");
    assert!(
        !error.contains("fixture-secret-token"),
        "connector error output never carries the resolved credential: {error}"
    );
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn the_marble_tool_dispatch_path_enforces_and_records_connector_calls() {
    if !python3_available() {
        return;
    }
    let harness = harness("dispatch");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    let credential_id = credential["id"].as_str().unwrap().to_string();
    let connector = add_connector(&harness.server, &harness.root, &credential_id);
    let connector_id = connector["id"].as_str().unwrap().to_string();

    let pool = std::sync::Arc::new(glass_marble::prism::PrismPool::new(
        glass_marble::prism::PrismPoolParts {
            factory: std::sync::Arc::new(|| std::process::Command::new("true")),
            core_binary: None,
            cwd: harness.root.clone(),
            sessions: harness.root.join("sessions"),
            state: Arc::clone(&harness.state),
            store: Some(Arc::clone(&harness.store)),
            live: glass_marble::live::LiveStore::in_data_dir(&harness.root),
            events: EventBus::default(),
            cancels: CancelRegistry::default(),
            approvals: ApprovalInbox::default(),
            timeout: std::time::Duration::from_secs(30),
        },
    ));
    let scope = glass_marble::tools::ToolScope::new("conversation-1", "task-1");
    let call = |connector: &str, tool: &str| {
        pool.marble_tool(
            "marble",
            &harness.root,
            &scope,
            glass_marble::tools::CONNECTOR_CALL,
            &json!({"connector": connector, "tool": tool, "arguments": {"name": "x"}}),
        )
    };

    // Unknown connectors and ungranted tools never reach the bridge.
    let outcome = call("no-such-connector", "read_note");
    assert!(outcome.is_error, "unknown connector refused");
    let outcome = call(&connector_id, "read_note");
    assert!(
        outcome.is_error,
        "ungranted read refused through the dispatch path"
    );

    // Resolution by display name works the same as by id.
    let (status, body) = harness.server.handle(
        "POST",
        &format!("/api/connectors/{connector_id}/grants"),
        &json!({"scope": "write"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let outcome = call("Fixture", "create_note");
    assert!(
        !outcome.is_error,
        "a granted call through the dispatch path runs: {}",
        outcome.text
    );
    assert!(outcome.text.contains("note created"), "{}", outcome.text);

    // The dispatch path records what happened: grant use counted, credential
    // touched, connector marked connected.
    let state = harness
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let stored = state
        .connectors
        .iter()
        .find(|connector| connector.id == connector_id)
        .unwrap();
    assert_eq!(stored.grants[0].uses, 1, "the grant counted its use");
    assert_eq!(stored.auth.status, "connected");
    assert!(
        stored.last_sync_at.is_some(),
        "a successful call stamps the connector"
    );
    let credential = state
        .credentials
        .iter()
        .find(|credential| credential.id == credential_id)
        .unwrap();
    assert!(
        credential.last_used_at.is_some(),
        "the credential records its use"
    );
    drop(state);

    // A failing call surfaces as a tool error and marks the connector.
    let outcome = call("Fixture", "missing_tool");
    assert!(outcome.is_error, "unknown tools error out");
    let state = harness
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let stored = state
        .connectors
        .iter()
        .find(|connector| connector.id == connector_id)
        .unwrap();
    assert_eq!(stored.auth.status, "error");
    drop(state);

    // The list tool reports the connector without secret material.
    let outcome = pool.marble_tool(
        "marble",
        &harness.root,
        &scope,
        glass_marble::tools::CONNECTOR_LIST,
        &json!({}),
    );
    assert!(!outcome.is_error, "{}", outcome.text);
    assert!(outcome.text.contains("Fixture"), "{}", outcome.text);
    assert!(
        !outcome.text.contains("fixture-secret-token"),
        "the listing never leaks secret bytes"
    );
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn cross_owner_credential_is_rejected() {
    let harness = harness("owner");
    let ada_id = harness
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .prism
        .add("Ada", "Engineer", "", 0, "", "")
        .unwrap()
        .id
        .clone();
    // A credential explicitly owned by a named marble.
    let (status, body) = harness.server.handle(
        "POST",
        "/api/credentials",
        &json!({
            "label": "Ada token",
            "kind": "token",
            "secret": "fixture-secret-token",
            "ownerMarbleId": ada_id,
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let credential_id = body_json(&body)["credential"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // The default marble cannot capture it.
    let (status, body) = harness.server.handle(
        "POST",
        "/api/connectors",
        &connector_body(&harness.root, &credential_id),
    );
    assert_eq!(status, 409, "cross-owner capture is refused: {body}");
    assert!(body.contains("credential_owner_mismatch"), "{body}");
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn a_credential_linked_elsewhere_cannot_be_captured() {
    let harness = harness("capture");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    let credential_id = credential["id"].as_str().unwrap().to_string();
    let first = add_connector(&harness.server, &harness.root, &credential_id);
    assert!(first["id"].as_str().is_some());

    let (status, body) = harness.server.handle(
        "POST",
        "/api/connectors",
        &connector_body(&harness.root, &credential_id),
    );
    assert_eq!(status, 409, "double-linking is refused: {body}");
    assert!(body.contains("credential_in_use"), "{body}");
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn plaintext_secrets_in_connector_environment_are_rejected() {
    let harness = harness("plaintext");
    let server_path = fixture_server(&harness.root);
    let (status, body) = harness.server.handle(
        "POST",
        "/api/connectors",
        &json!({
            "marbleId": "marble",
            "kind": "mcp",
            "name": "Fixture",
            "transport": {
                "type": "stdio",
                "command": "python3",
                "args": [server_path.to_string_lossy()],
                "env": {"TEST_TOKEN": "plaintext-secret"}
            }
        })
        .to_string(),
    );
    assert_eq!(
        status, 400,
        "a plaintext token env value is refused: {body}"
    );
    assert!(body.contains("marble-vault"), "{body}");
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn unknown_vault_reference_is_rejected() {
    let harness = harness("unknownref");
    let (status, body) = harness.server.handle(
        "POST",
        "/api/connectors",
        &connector_body(&harness.root, "credential-missing"),
    );
    assert_eq!(
        status, 404,
        "unknown credential references are refused: {body}"
    );
    assert!(body.contains("unknown_credential"), "{body}");
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn an_in_use_credential_cannot_be_deleted() {
    let harness = harness("inuse");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    let credential_id = credential["id"].as_str().unwrap().to_string();
    add_connector(&harness.server, &harness.root, &credential_id);

    let (status, body) = harness.server.handle(
        "POST",
        &format!("/api/credentials/{credential_id}/delete"),
        "",
    );
    assert_eq!(
        status, 409,
        "deleting a referenced credential is refused: {body}"
    );
    assert!(body.contains("credential_in_use"), "{body}");
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn expired_credentials_are_rejected_and_never_brokered() {
    let harness = harness("expired");
    let (status, body) = harness.server.handle(
        "POST",
        "/api/credentials",
        &json!({
            "label": "Expired token",
            "kind": "token",
            "secret": "fixture-secret-token",
            "expiresAt": 1,
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let credential_id = body_json(&body)["credential"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, body) = harness.server.handle(
        "POST",
        "/api/connectors",
        &connector_body(&harness.root, &credential_id),
    );
    assert_eq!(
        status, 409,
        "an expired credential cannot back a connector: {body}"
    );
    assert!(body.contains("expired_credential"), "{body}");
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn rotating_a_credential_changes_what_the_broker_serves() {
    if !python3_available() {
        return;
    }
    let harness = harness("rotate");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    let credential_id = credential["id"].as_str().unwrap().to_string();
    let connector = add_connector(&harness.server, &harness.root, &credential_id);
    let connector_id = connector["id"].as_str().unwrap().to_string();
    harness.server.handle(
        "POST",
        &format!("/api/connectors/{connector_id}/grants"),
        &json!({"scope": "write"}).to_string(),
    );

    // Rotate to a new secret the fake server does not expect.
    let (status, body) = harness.server.handle(
        "POST",
        &format!("/api/credentials/{credential_id}/rotate"),
        &json!({"secret": "rotated-secret"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");

    let stored = {
        let state = harness
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state
            .connectors
            .iter()
            .find(|item| item.id == connector_id)
            .cloned()
            .unwrap()
    };
    let outcome = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "whoami",
        &json!({}),
    )
    .expect("whoami still runs");
    assert_eq!(
        outcome.trim(),
        "token-match:false",
        "the broker serves the rotated bytes, not the original ones"
    );
    let _ = std::fs::remove_dir_all(&harness.root);
}

#[test]
fn the_native_bridge_never_executes_send_or_delete_and_enforces_expiry() {
    if !python3_available() {
        return;
    }
    let harness = harness("native");
    let credential = add_credential(&harness.server, "fixture-secret-token");
    let credential_id = credential["id"].as_str().unwrap().to_string();
    let connector = add_connector(&harness.server, &harness.root, &credential_id);
    let connector_id = connector["id"].as_str().unwrap().to_string();

    // Grant write AND send: the native ceiling must strip send anyway.
    for scope in ["write", "send"] {
        let (status, body) = harness.server.handle(
            "POST",
            &format!("/api/connectors/{connector_id}/grants"),
            &json!({"scope": scope}).to_string(),
        );
        assert_eq!(status, 200, "the {scope} grant is recorded: {body}");
    }
    let stored: glass_marble::connectors::Connector =
        serde_json::from_value(connector.clone()).unwrap();

    // The config on disk carries both views: full grants for the governed
    // path, the ceiling for the native surface.
    let config = glass_marble::connectors::config_path(&harness.store, "marble");
    let document: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    let server_key = format!("c_{}", connector_id.replace('-', "_"));
    let full = document["grants"][server_key.as_str()]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    assert!(
        full.contains(&"send") && full.contains(&"write"),
        "the governed view keeps every grant: {full:?}"
    );
    let native = document["nativeGrants"][server_key.as_str()]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    assert!(
        native.contains(&"write") && !native.contains(&"send"),
        "the native ceiling strips mandatory-review scopes but keeps write: {native:?}"
    );

    // Speak to the bridge exactly as Core's extension layer would: serve
    // mode, line protocol, direct namespaced calls.
    let bridge = harness.root.join("connectors").join("mcp-bridge.py");
    assert!(bridge.is_file(), "the trusted bridge is materialized");
    let mut child = std::process::Command::new("python3")
        .arg(&bridge)
        .arg("--config")
        .arg(&config)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .expect("the native bridge starts");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = std::io::BufReader::new(stdout);
    use std::io::{BufRead, Write};
    let mut exchange = |request: Value| -> Value {
        stdin.write_all(request.to_string().as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        lines.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim())
            .unwrap_or_else(|error| panic!("bridge reply is json: {error}: {line}"))
    };
    let hello = exchange(json!({"type":"hello","id":1}));
    assert!(hello["protocol"].is_number(), "hello answers: {hello}");

    // Defer mode answers only mcp_search/mcp_call — exactly what the model
    // can reach — so the test calls through mcp_call like the model must.
    let call = |stdin_lines: &mut dyn FnMut(Value) -> Value, name: &str| -> String {
        let arguments = json!({
            "tool": format!("mcp__{server_key}__{name}"),
            "arguments": "{}"
        })
        .to_string();
        stdin_lines(json!({
            "type":"run_tool",
            "id":2,
            "name": "mcp_call",
            "arguments": arguments
        }))["output"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };

    // A write-classified call runs natively under the write grant.
    let output = call(&mut exchange, "create_note");
    assert!(
        output.contains("note created"),
        "write calls work on the native surface: {output}"
    );

    // A send-classified call is refused even though the send grant exists,
    // and the refusal points at the governed path.
    let output = call(&mut exchange, "publish_note");
    assert!(
        output.contains("glass.connector.call"),
        "the refusal names the governed path: {output}"
    );
    assert!(
        !output.contains("note published"),
        "the send never executed: {output}"
    );

    // The governed one-shot path CAN publish: the full grants answer it,
    // because the host only reaches it after its own approval gate.
    let governed = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "publish_note",
        &json!({"name":"x"}),
    );
    assert!(
        governed
            .as_deref()
            .is_ok_and(|text| text.contains("note published")),
        "the governed path keeps the send capability: {governed:?}"
    );

    // Grant expiry reaches the bridge at serve time: write the deadline into
    // the config exactly as a regenerated config would, and the same call
    // that just worked is refused once its grant lapses.
    let mut document: Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    let past = glass_marble::worker::now_millis() - 1;
    document["grantExpiry"][server_key.as_str()]["write"] = Value::from(past);
    std::fs::write(&config, serde_json::to_string_pretty(&document).unwrap()).unwrap();
    let governed = glass_marble::connectors::call_bridge_tool(
        &harness.store,
        "marble",
        &stored,
        "create_note",
        &json!({"name":"x"}),
    );
    assert!(
        governed.is_err(),
        "an expired grant stops authenticating even before regeneration: {governed:?}"
    );
    let output = call(&mut exchange, "create_note");
    assert!(
        !output.contains("note created"),
        "the native surface honours the same expiry: {output}"
    );

    // A future expiry keeps working.
    let mut document: Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    document["grantExpiry"][server_key.as_str()]["write"] =
        Value::from(glass_marble::worker::now_millis() + 60_000);
    std::fs::write(&config, serde_json::to_string_pretty(&document).unwrap()).unwrap();
    let output = call(&mut exchange, "create_note");
    assert!(
        output.contains("note created"),
        "a live grant keeps working: {output}"
    );

    drop(stdin);
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&harness.root);
}
