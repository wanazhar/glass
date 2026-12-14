//! Regression coverage for the skill-file sweep racing concurrent saves.

use glass_marble::{
    AccessPolicy, ApprovalInbox, CancelRegistry, EventBus, MarbleServer, MarbleServerParts,
    ProductState, StateStore, TurnSender,
};
use serde_json::json;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

fn workspace(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("glass-marble-sweep-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn server(root: &std::path::Path) -> (MarbleServer, Arc<StateStore>, Arc<Mutex<ProductState>>) {
    let store = Arc::new(StateStore::in_data_dir(root));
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
    (server, store, state)
}

#[test]
fn concurrent_saves_survive_the_knowledge_edit_sweep() {
    let root = workspace("race");
    let (server, store, state) = server(&root);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // One thread saves fresh skills — record first, then the file bytes, the
    // same order the governed save path writes them.
    let saver = {
        let state = Arc::clone(&state);
        let store = Arc::clone(&store);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut sequence = 0u32;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                sequence += 1;
                let id = format!("skill-race-{sequence}");
                let mut skill = glass_marble::memory::Skill {
                    id: id.clone(),
                    owner: "marble".into(),
                    name: format!("race-{sequence}"),
                    when_to_use: "race".into(),
                    steps: vec!["run".into()],
                    created_at: 1,
                    conversation_id: String::new(),
                    thread_id: None,
                    source_entry_id: None,
                    shared_with: Vec::new(),
                    learned_from: None,
                    files: Vec::new(),
                    cli: Vec::new(),
                    built_in: false,
                };
                // The governed save lands the record before the bytes, so a
                // file never exists without a live record pointing at it —
                // mirror that order here, or the sweep rightfully reaps what
                // is, at that moment, genuinely an orphan.
                state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .memory
                    .skills
                    .push(skill.clone());
                glass_marble::skills::put_file(&store, &mut skill, "run.sh", b"#!/bin/sh\n", true)
                    .unwrap();
            }
            sequence
        })
    };

    // The sweep only runs when an edit actually lands, so the loop edits one
    // anchored skill that exists from the start. Enough iterations that a
    // sweep outside the lock would reclaim newborn files with overwhelming
    // probability.
    {
        let mut skill = glass_marble::memory::Skill {
            id: "skill-anchor".into(),
            owner: "marble".into(),
            name: "anchor".into(),
            when_to_use: "race".into(),
            steps: vec!["run".into()],
            created_at: 1,
            conversation_id: String::new(),
            thread_id: None,
            source_entry_id: None,
            shared_with: Vec::new(),
            learned_from: None,
            files: Vec::new(),
            cli: Vec::new(),
            built_in: false,
        };
        glass_marble::skills::put_file(&store, &mut skill, "run.sh", b"#!/bin/sh\n", true).unwrap();
        state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .memory
            .skills
            .push(skill);
    }
    for round in 0..60 {
        let (status, body) = server.handle(
            "POST",
            "/api/knowledge/skill-anchor/edit-skill",
            &json!({"steps": [format!("run {round}")], "whenToUse": "race", "name": "anchor"})
                .to_string(),
        );
        assert_eq!(
            status, 200,
            "the anchor edit lands and the sweep runs: {body}"
        );
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    saver.join().unwrap();

    let live: Vec<String> = state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .memory
        .skills
        .iter()
        .map(|skill| skill.id.clone())
        .collect();
    assert!(!live.is_empty(), "the saver produced skills");
    let skills_dir = root.join("skills");
    for id in &live {
        assert!(
            skills_dir.join(id).join("run.sh").is_file(),
            "a live skill never loses the files its record points at: {id}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
