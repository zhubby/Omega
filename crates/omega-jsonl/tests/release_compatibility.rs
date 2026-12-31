mod support;

use omega::{Error, Phase, RecoveryState, RunStore, Runtime, ScriptedModel, Session};
use omega_jsonl::JsonlStore;
use serde_json::Value;
use std::sync::Arc;

#[tokio::test]
async fn fixed_snapshot_inputs_preserve_recovery_and_leave_jsonl_unchanged() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/release-snapshots.json")).unwrap();
    for case in cases {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        JsonlStore::open(path)
            .unwrap()
            .commit(
                "s",
                &Session {
                    revision: 1,
                    runs: Vec::new(),
                },
            )
            .unwrap();
        // Inject the exact persisted payload, including absent optional fields.
        support::edit(path, |entries| {
            entries[0]["version"] = case["version"].clone();
            entries.last_mut().unwrap()["data"]["runs"] = case["session"]["runs"].clone();
        });
        let file = support::session_file(path);
        let before = std::fs::read(&file).unwrap();
        let store = Arc::new(JsonlStore::open_existing(path).unwrap());
        let expected = case["expected"].as_str().unwrap();
        if matches!(expected, "damaged" | "unsupported") {
            let error = if expected == "damaged" {
                Error::Storage
            } else {
                Error::UnsupportedSnapshotVersion
            };
            let model = ScriptedModel::new([]);
            let runtime = Runtime::builder(model.clone())
                .store(store.clone())
                .version("v1")
                .build()
                .unwrap();
            assert!(matches!(runtime.start("s", "input", "cmd"), Err(found) if found == error));
            assert!(model.requests().is_empty());
        } else {
            let session = store.load("s").unwrap();
            let classification = match expected {
                "completed" => RecoveryState::Completed,
                "resume" => RecoveryState::Resume,
                "approval" => RecoveryState::WaitingApproval,
                "reconcile" => RecoveryState::NeedsReconciliation,
                other => panic!("unknown expectation: {other}"),
            };
            assert_eq!(
                session.recovery_state().unwrap(),
                classification,
                "{}",
                case["name"]
            );
            let record = &session.runs[0];
            assert!(record.context_report().is_none());
            if case["session"]["runs"][0].get("limits").is_none() {
                assert_eq!(
                    serde_json::to_value(record).unwrap()["limits"],
                    serde_json::json!([0, 0])
                );
            }
            if let Phase::Waiting(ticket) | Phase::Executing(ticket) | Phase::Reconcile(ticket) =
                &record.phase
            {
                assert_eq!(ticket.key, "ticket");
                assert!(!ticket.replay_safe);
                assert!(ticket.prepared.is_none());
            }
        }
        assert_eq!(std::fs::read(file).unwrap(), before, "{}", case["name"]);
    }
}
