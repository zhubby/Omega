use omega_runtime::{
    ContextReport, ContextSourceReport, Error, Phase, RunId, RunStatus, Session, SkillReport,
    SubtaskBudget, SubtaskReport, Ticket,
};
use serde_json::json;
use std::str::FromStr;

#[test]
fn run_status_uses_stable_wire_names() {
    let expected = [
        (RunStatus::Queued, "queued"),
        (RunStatus::Running, "running"),
        (RunStatus::WaitingApproval, "waiting_approval"),
        (RunStatus::WaitingReconcile, "waiting_reconcile"),
        (RunStatus::WaitingChildren, "waiting_children"),
        (RunStatus::Cancelling, "cancelling"),
        (RunStatus::Completed, "completed"),
        (RunStatus::Failed, "failed"),
        (RunStatus::Cancelled, "cancelled"),
    ];

    for (status, name) in expected {
        assert_eq!(status.as_str(), name);
        assert_eq!(RunStatus::from_str(name).unwrap(), status);
    }
}

#[test]
fn phase_uses_the_same_public_names_as_acp() {
    assert_eq!(Phase::Ready.as_str(), "ready");
    let ticket = Ticket {
        key: "approval".into(),
        call: omega_core::Call {
            id: "call".into(),
            name: "tool".into(),
            args: json!({}),
        },
        principal: "host".into(),
        expires: 1,
        binding: "tool-v1".into(),
        prepared: None,
        replay_safe: false,
    };
    assert_eq!(Phase::Waiting(ticket).as_str(), "waiting_approval");
}

#[test]
fn old_session_snapshots_accept_new_m16_fields_as_defaults() {
    let snapshot: Session = serde_json::from_value(json!({
        "revision": 3,
        "runs": [{
            "command": "order",
            "events": [],
            "phase": "Ready",
            "cancelled": false,
            "config": "v1"
        }]
    }))
    .unwrap();

    let record = &snapshot.runs[0];
    assert!(record.context_report().is_none());
    assert_eq!(
        serde_json::to_value(record).unwrap()["limits"],
        json!([0, 0])
    );
}

#[test]
fn public_errors_have_stable_messages() {
    assert_eq!(Error::Busy.to_string(), "session busy");
    assert_eq!(
        Error::Configuration.to_string(),
        "run configuration changed"
    );
}

#[test]
fn reports_keep_their_full_json_contracts() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/reports.json")).unwrap();
    let context = ContextReport {
        max_characters: 1024,
        original_events: 3,
        selected_events: 1,
        estimated_characters: 42,
        dropped_events: 2,
        retained_ranges: vec![(2, 3)],
        summary_included: true,
        retrieval_sources: vec![ContextSourceReport {
            source: "workspace".into(),
            matched: 2,
            included: 1,
            dropped: 1,
        }],
        skills: vec![SkillReport {
            name: "review".into(),
            description: "Review".into(),
            digest: "fixture-digest".into(),
            order: 0,
            allowed_tools: Some(["read".into()].into_iter().collect()),
        }],
    };
    assert_eq!(serde_json::to_value(&context).unwrap(), expected["context"]);
    assert_eq!(
        serde_json::from_value::<ContextReport>(expected["context"].clone()).unwrap(),
        context
    );
    let subtask = SubtaskReport {
        command: "review".into(),
        run_id: RunId::new("run_fixture").unwrap(),
        parent_run_id: None,
        depth: 0,
        status: "completed".into(),
        terminal: true,
        limits: SubtaskBudget { turns: 4, calls: 2 },
        used: SubtaskBudget { turns: 1, calls: 0 },
        remaining: SubtaskBudget { turns: 3, calls: 2 },
        outcome: Some(omega_core::Outcome::Completed("done".into())),
        children: vec![],
    };
    assert_eq!(serde_json::to_value(&subtask).unwrap(), expected["subtask"]);
    assert_eq!(
        serde_json::from_value::<SubtaskReport>(expected["subtask"].clone()).unwrap(),
        subtask
    );
}
