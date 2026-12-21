use omega_core::{Call, Event, Reply};
use omega_runtime::{
    Capability, ContextBudget, ContextManager, ExecutionEnvironment, FileScope,
    RestrictedWorkspace, RunId, RuntimeEvent, SessionId,
};
use serde_json::json;

#[tokio::test]
async fn failed_inference_keeps_previews_out_of_history() {
    use omega_runtime::{Frame, Runtime, ScriptedModel};
    let runtime = Runtime::builder(ScriptedModel::new([vec![Frame::Text("partial".into())]]))
        .build()
        .unwrap();
    let run = runtime.start("s", "input", "command").unwrap();
    assert!(matches!(
        run.wait().await.unwrap(),
        omega_core::Outcome::Failed(_)
    ));
    let history = run.runtime_events(0).unwrap();
    assert!(matches!(
        history.as_slice(),
        [
            RuntimeEvent::RunStarted { .. },
            RuntimeEvent::ModelStarted,
            RuntimeEvent::RunFailed { .. }
        ]
    ));
    assert_eq!(
        run.preview_stream().read_after(0).unwrap(),
        [RuntimeEvent::ModelTextDelta {
            text: "partial".into()
        }]
    );
    assert!(
        run.event_stream()
            .publish(RuntimeEvent::RunCompleted)
            .is_err()
    );
    assert_eq!(run.event_stream().read_after(0).unwrap(), history);
}

#[test]
fn bounded_stream_preserves_absolute_cursors() {
    let stream = omega_runtime::EventStream::new(2);
    let updates = stream.subscribe();
    stream.publish(RuntimeEvent::ModelStarted).unwrap();
    stream.publish(RuntimeEvent::ModelCompleted).unwrap();
    assert_eq!(stream.publish(RuntimeEvent::RunCompleted).unwrap(), 3);
    assert_eq!(*updates.borrow(), 3);
    assert_eq!(
        stream.read_after(0),
        Err(omega_runtime::EventStreamError::Cursor)
    );
    assert_eq!(
        stream.read_after(1).unwrap(),
        [RuntimeEvent::ModelCompleted, RuntimeEvent::RunCompleted]
    );
    assert!(stream.read_after(3).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn rejected_links_have_no_external_side_effects() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let workspace = RestrictedWorkspace::new(root.path()).unwrap();
    symlink(outside.path(), root.path().join("link")).unwrap();
    symlink(outside.path().join("missing"), root.path().join("dangling")).unwrap();
    assert!(workspace.write("link/created/file", b"bad").is_err());
    assert!(!outside.path().join("created").exists());
    for path in ["link/file", "dangling"] {
        assert!(
            workspace
                .authorize(Capability::FileWrite(FileScope::Relative(path.into())))
                .is_err()
        );
        assert!(workspace.write(path, b"bad").is_err());
        assert!(workspace.read(path).is_err());
    }
    assert!(!outside.path().join("missing").exists());
    workspace.write("safe/nested/file", b"ok").unwrap();
    assert_eq!(workspace.read("safe/nested/file").unwrap(), b"ok");
}

#[test]
fn run_identifiers_are_typed_and_stable() {
    let session = SessionId::new("session-a").unwrap();
    let run = RunId::new("run-a").unwrap();
    assert_eq!(session.to_string(), "session-a");
    assert_eq!(run.to_string(), "run-a");
    assert_ne!(session.as_str(), run.as_str());
}

#[test]
fn context_budget_keeps_tool_call_and_result_together() {
    let history = vec![
        Event::Started("old".into()),
        Event::Assistant(Reply {
            text: "old answer".into(),
            calls: vec![Call {
                id: "old-call".into(),
                name: "lookup".into(),
                args: json!({"id": 1}),
            }],
        }),
        Event::ToolResult {
            id: "old-call".into(),
            output: Ok(json!("old result")),
        },
        Event::Started("new".into()),
        Event::Assistant(Reply {
            text: "new answer".into(),
            calls: vec![],
        }),
    ];
    let selected = ContextManager::new(ContextBudget::characters(30))
        .select(&history)
        .unwrap();
    let state = omega_core::State::replay(&selected).unwrap();
    assert_eq!(state.history().len(), selected.len());
    assert!(!selected.iter().any(|event| matches!(event, Event::ToolResult { id, .. } if id == "old-call"))
        || selected.iter().any(|event| matches!(event, Event::Assistant(reply) if reply.calls.iter().any(|call| call.id == "old-call"))));
}

#[test]
fn runtime_events_are_replayable_after_slow_subscriber() {
    let events = vec![
        RuntimeEvent::RunStarted {
            run_id: RunId::new("r").unwrap(),
        },
        RuntimeEvent::ModelTextDelta {
            text: "hello".into(),
        },
        RuntimeEvent::RunCompleted,
    ];
    let stream = omega_runtime::EventStream::new(8);
    for event in &events {
        stream.publish(event.clone()).unwrap();
    }
    assert_eq!(stream.read_after(0).unwrap(), events);
    assert!(stream.read_after(99).is_err());
}

#[test]
fn restricted_workspace_rejects_escape_and_unapproved_capability() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = RestrictedWorkspace::new(temp.path()).unwrap();
    workspace.write("note.txt", b"safe").unwrap();
    assert_eq!(workspace.read("note.txt").unwrap(), b"safe");
    assert!(workspace.read("../outside.txt").is_err());
    assert!(
        workspace
            .authorize(Capability::FileWrite(FileScope::Relative(
                "note.txt".into()
            )))
            .is_ok()
    );
    assert!(
        workspace
            .authorize(Capability::NetworkConnect("example.com".into()))
            .is_err()
    );
}
