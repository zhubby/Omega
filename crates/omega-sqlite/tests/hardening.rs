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
fn read_only_open_supports_backup_verification_without_a_writer_lock() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("readonly.db");
    let writer = SqliteStore::open(&path).unwrap();
    let session = snapshot(
        1,
        json!([
            {"Started":"input"},
            {"Ended":{"Completed":"done"}}
        ]),
    );
    writer.commit("s", &session).unwrap();
    // Close the writer before opening inspection connections to keep this
    // backup-style check independent of active application work. Read-only
    // inspection itself acquires no writer lock and multiple readers can
    // inspect the same database.
    drop(writer);
    let read_only = SqliteStore::open_read_only(&path).unwrap();
    let second_read_only = SqliteStore::open_read_only(&path).unwrap();
    assert_eq!(second_read_only.verify().unwrap(), 1);
    assert_eq!(read_only.verify().unwrap(), 1);
    assert_eq!(read_only.session_keys().unwrap(), ["s"]);
    assert_eq!(read_only.load("s").unwrap().runs.len(), 1);

    let mut next = session.clone();
    next.revision = 2;
    assert_eq!(read_only.commit("s", &next), Err(Error::Storage));
}

#[test]
fn read_only_open_rejects_missing_database_without_creating_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing.db");
    assert!(SqliteStore::open_read_only(&path).is_err());
    assert!(!path.exists());
}

#[test]
fn read_only_verify_rejects_corrupt_archived_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("corrupt.db");
    let store = SqliteStore::open(&path).unwrap();
    let mut session = snapshot(
        1,
        json!([{"Started":"input"}, {"Ended":{"Completed":"done"}}]),
    );
    store.commit("first", &session).unwrap();
    session.revision = 2;
    let mut second = session.runs[0].clone();
    second.command = "second".into();
    session.runs.push(second);
    store.commit("first", &session).unwrap();
    drop(store);
    drop(SqliteStore::open_read_only(&path).unwrap());
    Connection::open(&path)
        .unwrap()
        .execute("UPDATE session_runs SET body='1' WHERE ordinal=0", [])
        .unwrap();
    let read_only = SqliteStore::open_read_only(&path).unwrap();
    assert_eq!(read_only.verify(), Err(Error::Storage));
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
        assert_eq!(store.page("s", 1, 1).unwrap().runs[0].command, "second");
        assert_eq!(
            store.command("s", Some("cmd")).unwrap().runs[0].command,
            "cmd"
        );
        assert_eq!(store.summary("s").unwrap().unwrap().event_count, 4);
        let page = store.event_page("s", 1, 2).unwrap().unwrap();
        assert_eq!(
            page.events,
            [old.runs[0].events[1].clone(), old.runs[1].events[0].clone()]
        );
        assert_eq!(page.next_cursor, 3);
        assert!(page.has_more);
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
fn paged_reads_return_only_requested_archived_records() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("paged.db");
    let store = SqliteStore::open(&path).unwrap();
    let record = |command: &str| -> omega::Record {
        serde_json::from_value(json!({
            "command": command,
            "events": [{"Started":"input"}, {"Ended":{"Completed":command}}],
            "phase": "Ready",
            "cancelled": false,
            "config": "v1"
        }))
        .unwrap()
    };
    let mut session = Session::default();
    for index in 0..4 {
        session.revision += 1;
        session.runs.push(record(&format!("cmd-{index}")));
        store.commit("paged", &session).unwrap();
    }

    let page = store.page("paged", 1, 2).unwrap();
    assert_eq!(page.revision, 4);
    assert_eq!(page.offset, 1);
    assert_eq!(page.total, 4);
    assert!(page.has_more);
    assert_eq!(
        page.runs
            .iter()
            .map(|run| run.command.as_str())
            .collect::<Vec<_>>(),
        ["cmd-1", "cmd-2"]
    );

    let last = store.page("paged", 3, 2).unwrap();
    assert!(!last.has_more);
    assert_eq!(last.runs.len(), 1);
    assert_eq!(last.runs[0].command, "cmd-3");
    assert_eq!(store.page("paged", 4, 1).unwrap().runs.len(), 0);
    assert!(matches!(store.page("paged", 0, 0), Err(Error::Cursor)));
    assert!(
        store
            .page("paged", usize::MAX, usize::MAX)
            .unwrap()
            .runs
            .is_empty()
    );
    let across = store.page("paged", 2, usize::MAX).unwrap();
    assert_eq!(across.runs.len(), 2);
    assert_eq!(across.runs[1].command, "cmd-3");
    assert!(!across.has_more);
    assert!(
        store
            .command("paged", Some("missing"))
            .unwrap()
            .runs
            .is_empty()
    );
    assert_eq!(store.command("paged", Some("cmd-1")).unwrap().offset, 1);
    assert_eq!(store.command("paged", None).unwrap().offset, 3);
    assert_eq!(store.command("missing", None).unwrap().revision, 0);
    assert!(store.summary("missing").unwrap().is_none());
    assert!(store.event_page("missing", 0, 1).unwrap().is_none());

    // A malformed archive outside this window cannot force a full decode.
    drop(store);
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE session_runs SET body=json_remove(body,'$.config') WHERE ordinal=1",
            [],
        )
        .unwrap();
    let store = SqliteStore::open_existing(&path).unwrap();
    assert!(matches!(store.load("paged"), Err(Error::Storage)));
    assert!(matches!(store.page("paged", 1, 1), Err(Error::Storage)));
    assert!(matches!(
        store.event_page("paged", 2, 1),
        Err(Error::Storage)
    ));
    assert!(matches!(
        store.command("paged", Some("cmd-1")),
        Err(Error::Storage)
    ));
    assert_eq!(store.page("paged", 2, 1).unwrap().runs[0].command, "cmd-2");
    assert_eq!(
        store.command("paged", Some("cmd-0")).unwrap().runs[0].command,
        "cmd-0"
    );
    assert_eq!(
        store
            .event_page("paged", 5, 2)
            .unwrap()
            .unwrap()
            .events
            .len(),
        2
    );
    assert_eq!(store.summary("paged").unwrap().unwrap().event_count, 8);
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

#[test]
fn event_pages_match_flat_history_at_every_cursor() {
    let store = SqliteStore::open(":memory:").unwrap();
    let mut session = Session {
        revision: 1,
        runs: vec![],
    };
    store.commit("s", &session).unwrap();
    assert_eq!(store.summary("s").unwrap().unwrap().event_count, 0);
    assert!(
        store
            .event_page("s", 0, 3)
            .unwrap()
            .unwrap()
            .events
            .is_empty()
    );
    assert!(matches!(store.event_page("s", 1, 3), Err(Error::Cursor)));
    for length in [6, 2, 4, 3] {
        let mut run = snapshot(1, json!([{"Started":"q"}])).runs.remove(0);
        run.command = format!("run-{length}");
        for _ in 2..length {
            run.events
                .push(omega::Event::Assistant(omega::Reply::default()));
        }
        run.events
            .push(omega::Event::Ended(omega::Outcome::Completed(
                run.command.clone(),
            )));
        session.runs.push(run);
    }
    session.revision += 1;
    store.commit("s", &session).unwrap();
    let all: Vec<_> = session
        .runs
        .iter()
        .flat_map(|record| record.events.iter().cloned())
        .collect();
    let summary = store.summary("s").unwrap().unwrap();
    assert_eq!(summary.event_count, all.len());
    assert_eq!(summary.latest.unwrap().command, "run-3");
    assert_eq!(summary.revision, session.revision);
    for cursor in 0..=all.len() {
        for limit in [1, 2, 4, 8, usize::MAX] {
            let page = store.event_page("s", cursor, limit).unwrap().unwrap();
            let end = cursor.saturating_add(limit).min(all.len());
            assert_eq!(page.revision, session.revision);
            assert_eq!(
                page.events,
                all[cursor..end],
                "cursor={cursor}, limit={limit}"
            );
            assert_eq!(page.next_cursor, end);
            assert_eq!(page.has_more, end < all.len());
        }
    }
    assert!(matches!(store.event_page("s", 0, 0), Err(Error::Cursor)));
    assert!(matches!(
        store.event_page("s", usize::MAX, 1),
        Err(Error::Cursor)
    ));
}

#[test]
fn pages_reject_unfinished_archives_and_ambiguous_commands() {
    let store = SqliteStore::open(":memory:").unwrap();
    let mut session = snapshot(1, json!([{"Started":"input"},{"Ended":"Cancelled"}]));
    session.runs.push(session.runs[0].clone());
    store.commit("s", &session).unwrap();
    assert!(matches!(
        store.command("s", Some("cmd")),
        Err(Error::Storage)
    ));
    assert!(matches!(store.page("s", 0, 2), Err(Error::Storage)));
    session.revision += 1;
    session.runs[1].command = "other".into();
    session.runs[0].events.pop();
    store.commit("s", &session).unwrap();
    assert!(matches!(store.page("s", 0, 1), Err(Error::Storage)));
    assert!(matches!(store.event_page("s", 0, 1), Err(Error::Storage)));
    assert_eq!(store.command("s", None).unwrap().runs[0].command, "other");
}
