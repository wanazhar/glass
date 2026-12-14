//! The confinement toggle: off by default, honored through the settings route.

use glass_marble::{
    AccessPolicy, ApprovalInbox, CancelRegistry, EventBus, MarbleServer, MarbleServerParts,
    ProductState, StateStore, TurnSender,
};
use serde_json::json;
use std::net::TcpListener;
use std::sync::{Arc, Mutex, mpsc};

fn server(name: &str) -> MarbleServer {
    let root = std::env::temp_dir().join(format!(
        "glass-marble-settings-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    MarbleServer::new(MarbleServerParts {
        listener,
        state: Arc::new(Mutex::new(ProductState::default())),
        store: Some(Arc::new(StateStore::in_data_dir(&root))),
        approvals: ApprovalInbox::default(),
        events: EventBus::default(),
        turn_tx: TurnSender::detached(),
        steer_tx: mpsc::channel().0,
        policy: AccessPolicy::new(None),
        cancels: CancelRegistry::default(),
    })
}

#[test]
fn confinement_is_off_by_default_and_the_settings_route_flips_it() {
    let server = server("confinement");
    let body = |response: String| serde_json::from_str::<serde_json::Value>(&response).unwrap();

    // Default posture: the machine is shared, the toggle reads off.
    let (status, document) = server.handle("GET", "/api/settings", "");
    assert_eq!(status, 200);
    assert_eq!(
        body(document)["confinement"],
        json!(false),
        "confinement is opt-in, never the default"
    );

    // Enabling it through the settings route sticks, and the control document
    // carries the decision forward for every engine that starts after it.
    let (status, response) = server.handle(
        "POST",
        "/api/settings",
        &json!({"confinement": true}).to_string(),
    );
    assert_eq!(status, 200, "the toggle is accepted: {response}");
    assert_eq!(body(response)["settings"]["confinement"], json!(true));
    let (status, document) = server.handle("GET", "/api/settings", "");
    assert_eq!(status, 200);
    assert_eq!(body(document)["confinement"], json!(true));

    // And turning it back off is symmetric.
    let (status, response) = server.handle(
        "POST",
        "/api/settings",
        &json!({"confinement": false}).to_string(),
    );
    assert_eq!(status, 200, "the toggle is reversible: {response}");
    assert_eq!(body(response)["settings"]["confinement"], json!(false));
}
