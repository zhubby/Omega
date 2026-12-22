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

#[test]
fn legacy_sessions_migrate_on_write_and_archive_only_once() {
    for version in [1, 2] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("legacy.db");
        drop(SqliteStore::open(&db).unwrap());
        let mut old = snapshot(
            1,
            json!([{"Started":"input"},{"Ended":{"Completed":"done"}}]),
        );
        let mut second = old.runs[0].clone();
        second.command = "second".into();
        old.runs.push(second);
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO sessions(id,revision,body,version) VALUES ('s',1,?1,?2)",
            rusqlite::params![serde_json::to_string(&old).unwrap(), version],
        )
        .unwrap();
        drop(conn);
        let store = SqliteStore::open_existing(&db).unwrap();
        let mut next = store.load("s").unwrap();
        drop(store);
        let conn = Connection::open(&db).unwrap();
        assert!(!conn.table_exists(None, "session_runs").unwrap());
        drop(conn);
        let store = SqliteStore::open_existing(&db).unwrap();
        next.revision += 1;
        store.commit_latest("s", &next).unwrap();
        assert_eq!(store.commit_latest("s", &next), Err(Error::Conflict));
        drop(store);
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("
            CREATE TRIGGER reject_rewrite BEFORE UPDATE ON session_runs BEGIN SELECT RAISE(ABORT,'rewrite'); END;
            CREATE TRIGGER reject_removal BEFORE DELETE ON session_runs BEGIN SELECT RAISE(ABORT,'removal'); END;
        ").unwrap();
        drop(conn);

        let store = SqliteStore::open_existing(&db).unwrap();
        let mut third = next.runs[0].clone();
        third.command = "third".into();
        next.runs.push(third);
        next.revision += 1;
        store.commit_latest("s", &next).unwrap();
        next.runs[2].config = "updated".into();
        next.revision += 1;
        store.commit_latest("s", &next).unwrap();
        assert_eq!(
            serde_json::to_value(store.load("s").unwrap()).unwrap(),
            serde_json::to_value(&next).unwrap()
        );
        drop(store);
        let conn = Connection::open(&db).unwrap();
        let counts: (i64,i64,i64) = conn.query_row(
            "SELECT version,json_extract(body,'$.archived'),json_array_length(body,'$.runs') FROM sessions",
            [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
        assert_eq!(counts, (3, 2, 1));
    }
}

#[test]
fn interrupted_append_rolls_back_and_missing_history_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("atomic.db");
    let mut first = snapshot(
        1,
        json!([{"Started":"input"},{"Ended":{"Completed":"done"}}]),
    );
    let mut second = first.runs[0].clone();
    second.command = "second".into();
    first.runs.push(second);
    SqliteStore::open(&path)
        .unwrap()
        .commit("s", &first)
        .unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("CREATE TRIGGER fail_head BEFORE UPDATE ON sessions BEGIN SELECT RAISE(ABORT,'power loss'); END;").unwrap();
    drop(conn);

    let mut next = first.clone();
    next.revision += 1;
    let mut third = first.runs[0].clone();
    third.command = "third".into();
    next.runs.push(third);
    let store = SqliteStore::open_existing(&path).unwrap();
    assert_eq!(store.commit_latest("s", &next), Err(Error::Storage));
    assert_eq!(
        serde_json::to_value(store.load("s").unwrap()).unwrap(),
        serde_json::to_value(&first).unwrap()
    );
    drop(store);
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("DROP TRIGGER fail_head; DELETE FROM session_runs WHERE ordinal=0;")
        .unwrap();
    drop(conn);
    let store = SqliteStore::open_existing(path).unwrap();
    assert!(matches!(store.load("s"), Err(Error::Storage)));
}

#[tokio::test]
async fn concurrent_sessions_keep_commands_and_context_separate() {
    use omega::{
        CancellationToken, Event, Frame, Model, ModelRequest, ModelStream, Outcome, Runtime,
    };
    use std::sync::Arc;
    struct Echo;
    impl Model for Echo {
        fn stream(&self, request: ModelRequest, _: CancellationToken) -> ModelStream {
            let Some(Event::Started(input)) = request.history.last() else {
                panic!("no input")
            };
            assert!(
                request
                    .history
                    .iter()
                    .all(|event| !matches!(event, Event::Started(text) if text != input))
            );
            Box::pin(futures::stream::iter([
                Ok(Frame::Text(input.clone())),
                Ok(Frame::Done),
            ]))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("concurrent.db");
    let store = Arc::new(SqliteStore::open(&path).unwrap());
    let runtime = Runtime::builder(Echo).store(store.clone()).build().unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..16 {
        let runtime = runtime.clone();
        tasks.spawn(async move {
            let name = format!("session-{index}");
            for command in 0..16 {
                let id = command.to_string();
                let run = runtime.start(&name, &name, &id).unwrap();
                let duplicate = runtime.start(&name, &name, &id).unwrap();
                assert_eq!(duplicate.run_id(), run.run_id());
                assert_eq!(run.wait().await.unwrap(), Outcome::Completed(name.clone()));
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    drop(runtime);
    drop(store);
    let store = SqliteStore::open_existing(&path).unwrap();
    let keys = store.session_keys().unwrap();
    assert_eq!(keys.len(), 16);
    for key in keys {
        let session = store.load(&key).unwrap();
        assert_eq!(session.runs.len(), 16);
        assert_eq!(session.recovery_state().unwrap(), RecoveryState::Completed);
    }
}

#[test]
fn recovery_rejects_duplicate_commands_and_archived_incomplete_runs() {
    let mut session = snapshot(
        1,
        json!([{"Started":"input"},{"Ended":{"Completed":"done"}}]),
    );
    session.runs.push(session.runs[0].clone());
    assert_eq!(session.recovery_state(), Err(Error::Storage));
    session.runs[1].command = "other".into();
    session.runs[0].events.pop();
    assert_eq!(session.recovery_state(), Err(Error::Storage));
}
