mod support;

use omega::{Error, RecoveryState, RunStore, Session};
use omega_jsonl::JsonlStore;
use serde_json::json;
use std::fs;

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
    let path = directory.path().join("sessions");
    let store = JsonlStore::open(&path).unwrap();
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

    let file = support::session_file(&path);
    let entries = support::entries(&file);
    let header = &entries[0];
    assert_eq!(header["type"], "session");
    assert_eq!(header["version"], omega_jsonl::SNAPSHOT_VERSION);
    assert_eq!(header["name"], "s");
    let id = header["id"].as_str().unwrap();
    uuid::Uuid::parse_str(id).unwrap();
    let timestamp = header["timestamp"].as_str().unwrap();
    timestamp.parse::<jiff::Timestamp>().unwrap();
    assert!(
        file.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with(&format!("_{id}.jsonl"))
    );
    assert_eq!(
        std::path::Path::new(header["cwd"].as_str().unwrap()),
        std::env::current_dir().unwrap()
    );
    assert_eq!(entries.last().unwrap()["customType"], "omega.run");
    assert_eq!(entries.last().unwrap()["data"]["revision"], 1);
}

#[test]
fn future_snapshot_versions_are_rejected_explicitly() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions");
    let store = JsonlStore::open(&path).unwrap();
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

    support::edit(&path, |entries| entries[0]["version"] = json!(999));

    let store = JsonlStore::open_existing(path).unwrap();
    assert!(matches!(
        store.load("s"),
        Err(Error::UnsupportedSnapshotVersion)
    ));
}

#[test]
fn read_only_open_supports_backup_verification_without_a_writer_lock() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("readonly");
    let writer = JsonlStore::open(&path).unwrap();
    let session = snapshot(
        1,
        json!([
            {"Started":"input"},
            {"Ended":{"Completed":"done"}}
        ]),
    );
    writer.commit("s", &session).unwrap();
    let file = support::session_file(&path);
    let bytes = fs::read(&file).unwrap();
    let read_only = JsonlStore::open_read_only(&path).unwrap();
    let second_read_only = JsonlStore::open_read_only(&path).unwrap();
    assert_eq!(second_read_only.verify().unwrap(), 1);
    assert_eq!(read_only.verify().unwrap(), 1);
    assert_eq!(read_only.session_keys().unwrap(), ["s"]);
    assert_eq!(read_only.load("s").unwrap().runs.len(), 1);

    let mut next = session.clone();
    next.revision = 2;
    assert_eq!(read_only.commit("s", &next), Err(Error::Storage));
    assert_eq!(fs::read(file).unwrap(), bytes);
    writer.commit("s", &next).unwrap();
    assert_eq!(second_read_only.load("s").unwrap().revision, 2);
}

#[test]
fn read_only_open_rejects_missing_directory_without_creating_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing");
    assert!(JsonlStore::open_read_only(&path).is_err());
    assert!(!path.exists());
}

#[test]
fn read_only_verify_rejects_corrupt_archived_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("corrupt");
    let store = JsonlStore::open(&path).unwrap();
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
    support::edit(&path, |entries| {
        let first = entries
            .iter_mut()
            .find(|e| e["customType"] == "omega.run")
            .unwrap();
        first["data"]["runs"][0] = json!(1);
    });
    let read_only = JsonlStore::open_read_only(&path).unwrap();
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
fn full_snapshot_and_incremental_updates_are_append_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = JsonlStore::open(dir.path()).unwrap();
    let mut session = snapshot(
        1,
        json!([{"Started":"input"},{"Ended":{"Completed":"done"}}]),
    );
    let mut second = session.runs[0].clone();
    second.command = "second".into();
    session.runs.push(second);
    store.commit("s", &session).unwrap();
    let file = support::session_file(dir.path());
    let original = fs::read(&file).unwrap();
    drop(store);

    let store = JsonlStore::open_existing(dir.path()).unwrap();
    assert_eq!(store.page("s", 1, 1).unwrap().runs[0].command, "second");
    assert_eq!(
        store.command("s", Some("cmd")).unwrap().runs[0].command,
        "cmd"
    );
    assert_eq!(store.summary("s").unwrap().unwrap().event_count, 4);
    let page = store.event_page("s", 1, 2).unwrap().unwrap();
    assert_eq!(
        page.events,
        [
            session.runs[0].events[1].clone(),
            session.runs[1].events[0].clone()
        ]
    );
    assert_eq!(page.next_cursor, 3);
    assert!(page.has_more);
    assert_eq!(store.commit_latest("s", &session), Err(Error::Conflict));
    assert_eq!(fs::read(&file).unwrap(), original);

    let mut third = session.runs[0].clone();
    third.command = "third".into();
    session.runs.push(third);
    session.revision += 1;
    store.commit_latest("s", &session).unwrap();
    let appended = fs::read(&file).unwrap();
    assert!(appended.starts_with(&original));
    session.runs[2].config = "updated".into();
    session.revision += 1;
    store.commit_latest("s", &session).unwrap();
    assert!(fs::read(&file).unwrap().starts_with(&appended));
    let entries = support::entries(&file);
    let checkpoint = &entries.last().unwrap()["data"];
    assert_eq!(checkpoint["offset"], 2);
    assert_eq!(checkpoint["runs"].as_array().unwrap().len(), 1);
    assert_eq!(checkpoint["runs"][0]["command"], "third");
    drop(store);
    assert_eq!(
        serde_json::to_value(
            JsonlStore::open_existing(dir.path())
                .unwrap()
                .load("s")
                .unwrap()
        )
        .unwrap(),
        serde_json::to_value(&session).unwrap()
    );
}

#[test]
fn paged_reads_return_only_requested_archived_records() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("paged");
    let store = JsonlStore::open(&path).unwrap();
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

    // Checkpoints share one history. A malformed record must fail closed,
    // including when a caller requests a page after the damaged record.
    drop(store);
    support::edit(&path, |entries| {
        let data = &mut entries.last_mut().unwrap()["data"];
        data["runs"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("config");
    });
    let store = JsonlStore::open_existing(&path).unwrap();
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
    assert!(matches!(store.summary("paged"), Err(Error::Storage)));
}

#[test]
fn interrupted_append_recovers_the_last_checkpoint_and_allows_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let mut session = snapshot(
        1,
        json!([{"Started":"input"},{"Ended":{"Completed":"done"}}]),
    );
    let store = JsonlStore::open(path).unwrap();
    store.commit("s", &session).unwrap();
    let file = support::session_file(path);
    let before = fs::read(&file).unwrap();
    let mut second = session.runs[0].clone();
    second.command = "second".into();
    session.runs.push(second);
    session.revision += 1;
    store.commit_latest("s", &session).unwrap();
    drop(store);
    let bytes = fs::read(&file).unwrap();
    let checkpoint = bytes[..bytes.len() - 1]
        .iter()
        .rposition(|&b| b == b'\n')
        .unwrap()
        + 1;
    assert!(
        checkpoint > before.len(),
        "expected a projected message before the checkpoint"
    );
    let interrupted = &bytes[..checkpoint + (bytes.len() - checkpoint) / 2];
    fs::write(&file, interrupted).unwrap();
    let reader = JsonlStore::open_read_only(path).unwrap();
    let restored = reader.load("s").unwrap();
    assert_eq!(restored.revision, 1);
    assert_eq!(restored.runs.len(), 1);
    assert_eq!(fs::read(&file).unwrap(), interrupted);
    drop(reader);

    let store = JsonlStore::open_existing(path).unwrap();
    store.commit_latest("s", &session).unwrap();
    assert!(fs::read(&file).unwrap().starts_with(&before));
    let entries = support::entries(&file);
    assert_eq!(
        entries
            .iter()
            .filter(|e| e["type"] == "message" && e["message"]["role"] == "user")
            .count(),
        2
    );
    drop(store);
    let reopened = JsonlStore::open_existing(path).unwrap().load("s").unwrap();
    assert_eq!(
        serde_json::to_value(reopened).unwrap(),
        serde_json::to_value(session).unwrap()
    );
}

#[test]
fn a_complete_malformed_line_is_not_discarded_as_a_torn_append() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let session = snapshot(
        1,
        json!([{"Started":"input"},{"Ended":{"Completed":"done"}}]),
    );
    JsonlStore::open(dir.path())
        .unwrap()
        .commit("s", &session)
        .unwrap();
    let path = support::session_file(dir.path());
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"{broken}\n").unwrap();
    let contents = fs::read(&path).unwrap();
    let store = JsonlStore::open_existing(dir.path()).unwrap();
    assert!(matches!(store.load("s"), Err(Error::Storage)));
    assert_eq!(fs::read(path).unwrap(), contents);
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
    let path = dir.path().join("concurrent");
    let store = Arc::new(JsonlStore::open(&path).unwrap());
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
    let store = JsonlStore::open_existing(&path).unwrap();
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
    let dir = tempfile::tempdir().unwrap();
    let store = JsonlStore::open(dir.path()).unwrap();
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
    let dir = tempfile::tempdir().unwrap();
    let store = JsonlStore::open(dir.path()).unwrap();
    let mut session = snapshot(1, json!([{"Started":"input"},{"Ended":"Cancelled"}]));
    let mut other = session.runs[0].clone();
    other.command = "other".into();
    session.runs.push(other);
    store.commit("s", &session).unwrap();
    drop(store);
    let file = support::session_file(dir.path());
    let original = fs::read(&file).unwrap();
    for duplicate in [true, false] {
        support::edit(dir.path(), |entries| {
            let runs = &mut entries.last_mut().unwrap()["data"]["runs"];
            if duplicate {
                runs[1]["command"] = json!("cmd");
            } else {
                runs[0]["events"].as_array_mut().unwrap().pop();
            }
        });
        let store = JsonlStore::open_read_only(dir.path()).unwrap();
        assert!(matches!(store.page("s", 0, 2), Err(Error::Storage)));
        assert!(matches!(store.event_page("s", 0, 1), Err(Error::Storage)));
        assert!(matches!(
            store.command("s", Some("cmd")),
            Err(Error::Storage)
        ));
        drop(store);
        fs::write(&file, &original).unwrap();
    }
}

#[test]
fn pi_message_projection_is_linked_and_omits_repeated_checkpoint_events() {
    use std::collections::HashSet;
    let dir = tempfile::tempdir().unwrap();
    let store = JsonlStore::open(dir.path()).unwrap();
    let mut session = snapshot(1, json!([{"Started":"问题\n第二行"}]));
    store.commit_latest("review", &session).unwrap();
    let file = support::session_file(dir.path());
    let initial = fs::read(&file).unwrap();
    for event in [
        json!({"Assistant": {"text":"check", "calls":[{"id":"call1","name":"read_file","args":{"path":"note.txt"}}]}}),
        json!({"ToolResult":{"id":"call1","output":{"Ok":"text"}}}),
        json!({"Assistant":{"text":"done","calls":[]}}),
        json!({"Ended":{"Completed":"done"}}),
    ] {
        session.revision += 1;
        session.runs[0]
            .events
            .push(serde_json::from_value(event).unwrap());
        store.commit_latest("review", &session).unwrap();
    }
    assert!(fs::read(&file).unwrap().starts_with(&initial));
    let entries = support::entries(&file);
    let mut ids = HashSet::new();
    let mut previous = None;
    let mut messages = Vec::new();
    for entry in &entries[1..] {
        let id = entry["id"].as_str().unwrap();
        assert!(!id.is_empty() && ids.insert(id));
        assert_eq!(entry.get("parentId"), Some(&json!(previous)));
        entry["timestamp"]
            .as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .unwrap();
        previous = Some(id);
        if entry["type"] == "message" {
            let message = &entry["message"];
            assert!(message["timestamp"].is_u64());
            messages.push(message);
        }
    }
    let roles: Vec<_> = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "toolResult", "assistant"]);
    assert_eq!(messages[0]["content"], "问题\n第二行");
    let call = messages[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|block| block["type"] == "toolCall")
        .unwrap();
    assert_eq!(call["id"], "call1");
    assert_eq!(call["arguments"]["path"], "note.txt");
    assert_eq!(messages[2]["toolCallId"], "call1");
    assert_eq!(messages[2]["toolName"], "read_file");
    assert_eq!(messages[2]["isError"], false);
    assert_eq!(messages[3]["content"][0]["text"], "done");
    assert_eq!(store.verify().unwrap(), 1);

    let original = fs::read(&file).unwrap();
    store.fork("review", "cmd", "branch").unwrap();
    assert_eq!(fs::read(&file).unwrap(), original);
    let branch = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| *path != file && path.extension().is_some_and(|ext| ext == "jsonl"))
        .unwrap();
    let child = support::entries(&branch);
    assert_eq!(child[0]["parentSession"], file.to_str().unwrap());
    assert_ne!(child[0]["id"], entries[0]["id"]);
    assert_eq!(store.verify().unwrap(), 2);
}

#[test]
fn session_directory_is_safe_when_paths_contain_separators() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sessions");
    let store = JsonlStore::open(&root).unwrap();
    let session = snapshot(
        1,
        json!([{"Started":"input"}, {"Ended":{"Completed":"done"}}]),
    );
    store.commit("unsafe/name:with spaces", &session).unwrap();
    let files: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1);
    let file = files[0].file_name().unwrap().to_str().unwrap();
    assert!(file.ends_with(".jsonl"));
    assert!(!file.contains('/'));
    assert!(!file.contains(':'));
    assert!(
        store
            .session_keys()
            .unwrap()
            .contains(&"unsafe/name:with spaces".to_owned())
    );
}
