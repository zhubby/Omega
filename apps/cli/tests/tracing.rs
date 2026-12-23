use omega::{
    Call, CodingTools, Frame, Outcome, Phase, RestrictedWorkspace, RunHandle, RunStatus, Runtime,
    ScriptedModel, Ticket, redact_identifier,
};
use serde_json::{Value, json};

async fn wait_for_ticket(run: &RunHandle) -> Ticket {
    let mut updates = run.subscribe();
    loop {
        match run.phase().unwrap() {
            Phase::Waiting(ticket) => return ticket,
            Phase::Ready
                if matches!(
                    run.status().unwrap(),
                    RunStatus::Queued | RunStatus::Running
                ) =>
            {
                updates.changed().await.unwrap()
            }
            phase => panic!("expected approval, got {phase:?}"),
        }
    }
}

// Isolate the process-global subscriber from the other CLI tests.
#[tokio::test(flavor = "current_thread")]
async fn suspended_runs_keep_their_own_trace_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.jsonl");
    omega_protocol::init_trace_file(&path).unwrap();
    let request = |id: &str| {
        vec![
            Frame::Call(Call {
                name: "read_file".into(),
                id: id.into(),
                args: json!({"path": "private-note.txt"}),
            }),
            Frame::Done,
        ]
    };
    let model = ScriptedModel::new([
        request("call-one"),
        request("call-two"),
        vec![Frame::Text("private reply".into()), Frame::Done],
    ]);
    let runtime = CodingTools::new(RestrictedWorkspace::new(dir.path()).unwrap())
        .register(Runtime::builder(model))
        .policy(|_: &Call| true)
        .approval("host", 60)
        .build()
        .unwrap();
    let first = runtime
        .start("first-session", "private prompt", "one")
        .unwrap();
    let ticket = wait_for_ticket(&first).await;
    let second = runtime
        .start("second-session", "different prompt", "two")
        .unwrap();
    wait_for_ticket(&second).await;
    // Resume the earlier task while the later task is still suspended.
    first.resolve(&ticket.key, "host", false).unwrap();
    assert_eq!(
        first.wait().await.unwrap(),
        Outcome::Completed("private reply".into())
    );
    second.try_cancel().unwrap();
    assert_eq!(second.wait().await.unwrap(), Outcome::Cancelled);

    let trace = std::fs::read_to_string(path).unwrap();
    assert!(!trace.contains("private"));
    let entries: Vec<Value> = trace
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let completions: Vec<_> = entries
        .iter()
        .filter(|entry| entry["fields"]["message"] == "run_driver_finished")
        .collect();
    assert_eq!(completions.len(), 2);
    for (entry, run, session, status) in [
        (completions[0], first, "first-session", "completed"),
        (completions[1], second, "second-session", "cancelled"),
    ] {
        assert_eq!(entry["fields"]["status"], status);
        assert_eq!(
            entry["span"]["run_id"],
            redact_identifier(run.run_id().as_str())
        );
        assert_eq!(entry["span"]["session"], redact_identifier(session));
    }
    for message in ["approval_decided", "cancellation_requested"] {
        let entry = entries
            .iter()
            .find(|row| row["fields"]["message"] == message)
            .unwrap();
        assert!(
            entry.get("span").is_none(),
            "host inherited a suspended span: {entry}"
        );
    }
}
