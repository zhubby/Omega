use omega::{Error, RecoveryState, RunStore, Session};
use omega_sqlite::SqliteStore;
use rusqlite::Connection;
use serde_json::json;

fn snapshot(revision: i64, events: serde_json::Value) -> Session {
    serde_json::from_value(json!({
        "revision": revision,
        "runs": [{
            "command": "cmd",
            "events": events,
            "phase": "Ready",
            "cancelled": false,
            "config": "v1"
        }]
    }))
    .unwrap()
}

#[test]
fn new_commits_use_the_current_snapshot_version() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions.db");
    let store = SqliteStore::open(&path).unwrap();
    store.commit("s", &Session::default()).unwrap_err();
    store
        .commit(
            "s",
            &Session {
                revision: 1,
                runs: Vec::new(),
            },
        )
        .unwrap();
    drop(store);

    let connection = Connection::open(path).unwrap();
    let version: u32 = connection
        .query_row("SELECT version FROM sessions WHERE id='s'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(version, omega_sqlite::SNAPSHOT_VERSION);
}

#[test]
fn future_snapshot_versions_are_rejected_explicitly() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions.db");
    let store = SqliteStore::open(&path).unwrap();
    store
        .commit(
            "s",
            &Session {
                revision: 1,
                runs: Vec::new(),
            },
        )
        .unwrap();
    drop(store);

    let connection = Connection::open(&path).unwrap();
    connection
        .execute("UPDATE sessions SET version=999 WHERE id='s'", [])
        .unwrap();
    drop(connection);

    let store = SqliteStore::open_existing(path).unwrap();
    assert!(matches!(
        store.load("s"),
        Err(Error::UnsupportedSnapshotVersion)
    ));
}

#[test]
fn recovery_classification_distinguishes_empty_resume_and_completed() {
    assert_eq!(
        Session::default().recovery_state().unwrap(),
        RecoveryState::Empty
    );
    assert_eq!(
        snapshot(1, json!([{"Started":"input"}]))
            .recovery_state()
            .unwrap(),
        RecoveryState::Resume
    );
    assert_eq!(
        snapshot(
            1,
            json!([
                {"Started":"input"},
                {"Ended":{"Completed":"done"}}
            ])
        )
        .recovery_state()
        .unwrap(),
        RecoveryState::Completed
    );
}

#[test]
fn recovery_classification_preserves_approval_and_reconciliation_states() {
    let ticket = json!({
        "key": "ticket",
        "call": {"id": "call", "name": "write", "args": {}},
        "principal": "owner",
        "expires": 9999999999_u64,
        "binding": "write-v1",
        "prepared": null,
        "replay_safe": false
    });
    let waiting: Session = serde_json::from_value(json!({
        "revision": 1,
        "runs": [{
            "command": "cmd",
            "events": [{"Started":"input"}, {"Assistant":{"text":"","calls":[{"id":"call","name":"write","args":{}}]}}],
            "phase": {"Waiting": ticket},
            "cancelled": false,
            "config": "v1"
        }]
    }))
    .unwrap();
    assert_eq!(
        waiting.recovery_state().unwrap(),
        RecoveryState::WaitingApproval
    );

    let reconciling: Session = serde_json::from_value(json!({
        "revision": 1,
        "runs": [{
            "command": "cmd",
            "events": [{"Started":"input"}, {"Assistant":{"text":"","calls":[{"id":"call","name":"write","args":{}}]}}],
            "phase": {"Reconcile": {
                "key": "ticket",
                "call": {"id":"call","name":"write","args":{}},
                "principal":"owner",
                "expires":9999999999_u64,
                "binding":"write-v1",
                "prepared":null,
                "replay_safe":false
            }},
            "cancelled": false,
            "config": "v1"
        }]
    }))
    .unwrap();
    assert_eq!(
        reconciling.recovery_state().unwrap(),
        RecoveryState::NeedsReconciliation
    );
}

#[test]
fn recovery_rejects_empty_run_history() {
    let session = snapshot(1, json!([]));
    assert_eq!(session.recovery_state(), Err(Error::Storage));
}
