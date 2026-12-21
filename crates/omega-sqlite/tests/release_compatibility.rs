use omega::{Error, Phase, RecoveryState, RunStore, Runtime, ScriptedModel};
use omega_sqlite::SqliteStore;
use rusqlite::{Connection, params};
use serde_json::Value;
use std::sync::Arc;

#[tokio::test]
async fn fixed_snapshot_inputs_preserve_versions_recovery_and_database_rows() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/release-snapshots.json")).unwrap();
    for case in cases {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sessions.db");
        drop(SqliteStore::open(&path).unwrap());
        let body = serde_json::to_string(&case["session"]).unwrap();
        let version = case["version"].as_i64().unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "INSERT INTO sessions(id,revision,body,version) VALUES ('s',1,?1,?2)",
                params![body, version],
            )
            .unwrap();
        drop(connection);

        let store = Arc::new(SqliteStore::open_existing(&path).unwrap());
        let expected = case["expected"].as_str().unwrap();
        if expected == "unsupported" {
            assert!(matches!(
                store.load("s"),
                Err(Error::UnsupportedSnapshotVersion)
            ));
        } else {
            let session = store.load("s").unwrap();
            let classification = match expected {
                "completed" => Ok(RecoveryState::Completed),
                "resume" => Ok(RecoveryState::Resume),
                "approval" => Ok(RecoveryState::WaitingApproval),
                "reconcile" => Ok(RecoveryState::NeedsReconciliation),
                "damaged" => Err(Error::Storage),
                other => panic!("unknown expectation: {other}"),
            };
            assert_eq!(session.recovery_state(), classification, "{}", case["name"]);
            let record = &session.runs[0];
            assert!(record.context_report().is_none());
            if version == 1 {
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
        if matches!(expected, "damaged" | "unsupported") {
            let model = ScriptedModel::new([]);
            let runtime = Runtime::builder(model.clone())
                .store(store.clone())
                .version("v1")
                .build()
                .unwrap();
            let error = if expected == "damaged" {
                Error::Storage
            } else {
                Error::UnsupportedSnapshotVersion
            };
            assert!(matches!(runtime.start("s", "input", "cmd"), Err(found) if found == error));
            assert!(model.requests().is_empty());
            drop(runtime);
        }
        drop(store);
        let connection = Connection::open(&path).unwrap();
        let saved: (i64, String, i64) = connection
            .query_row(
                "SELECT revision,body,version FROM sessions WHERE id='s'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(saved, (1, body, version), "{}", case["name"]);
    }
}
