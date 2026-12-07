use super::super::config::NativeEngineLimits;
use super::super::origin::NativeOrigin;
use super::*;

#[test]
fn stale_video_script_command_does_not_abort_page_evaluation() {
    let mut document = NativeDocument::parse(
        "<body><section id='detached'></section></body>",
        &NativeEngineLimits::default(),
    )
    .expect("script fixture must parse");
    let detached = document.resolve_target("id=detached").unwrap().index();
    let body = document.resolve_target("css=body").unwrap().index();
    let video = u32::MAX - 1;
    let track = u32::MAX - 2;
    let runtime = NativeJavaScriptRuntime::new_with_context_id("stale-script-command-test")
        .expect("native JavaScript runtime must construct");
    let evaluation = NativeScriptEvaluation {
        value: serde_json::Value::Null,
        commands: vec![
            NativeScriptCommand::RemoveNode {
                node_index: detached,
            },
            NativeScriptCommand::CreateElement {
                node_index: video,
                tag_name: "video".into(),
                namespace_uri: None,
            },
            NativeScriptCommand::CreateElement {
                node_index: track,
                tag_name: "track".into(),
                namespace_uri: None,
            },
            NativeScriptCommand::AppendChild {
                parent_index: video,
                child_index: track,
            },
            NativeScriptCommand::AppendChild {
                parent_index: detached,
                child_index: video,
            },
            NativeScriptCommand::SetAttribute {
                node_index: video,
                name: "muted".into(),
                value: String::new(),
                namespace_uri: None,
            },
            NativeScriptCommand::AppendChild {
                parent_index: body,
                child_index: video,
            },
        ],
        top_level_await_pending: false,
        worker_script_error: None,
    };
    let mut pending_fetches = Vec::new();
    let mut websocket_commands = Vec::new();
    let mut event_source_commands = Vec::new();
    let mut scroll_commands = Vec::new();
    let mut navigation = None;

    apply_page_script_evaluation(
        &mut document,
        &runtime,
        NativePageScriptContext {
            document_url: "https://example.test/",
            origin: &NativeOrigin::Opaque,
            viewport: Viewport::default(),
        },
        evaluation,
        NativePageScriptCommandQueues {
            pending_fetches: &mut pending_fetches,
            websocket_commands: &mut websocket_commands,
            event_source_commands: &mut event_source_commands,
        },
        &mut scroll_commands,
        &mut navigation,
    )
    .expect("a stale DOM command must not abort page evaluation");

    let video = document.resolve_target("css=video").unwrap();
    let track = document.resolve_target("css=track").unwrap();
    assert_eq!(
        document
            .node(video)
            .and_then(|node| node.attribute("muted")),
        Some("")
    );
    assert!(document.node(track).is_some());
    assert!(navigation.is_none());
}
