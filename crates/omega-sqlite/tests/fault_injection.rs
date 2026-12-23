//! Deterministic storage fault injection and pressure tests.
//!
//! The tests in this file exercise failure boundaries that are difficult to
//! cover with a normal successful run.  The 10,000-command test is ignored by
//! the default workspace gate because it is intended for a release or
//! performance pass.

use omega::{
    AuthorizedAction, Call, CancellationToken, Error, Event, Executor, Frame, Model, ModelRequest,
    ModelStream, Outcome, Phase, RecoveryState, RunHandle, RunStore, Runtime, RuntimeEvent,
    ScriptedModel, Session, ToolSpec, async_trait,
};
use omega_sqlite::SqliteStore;
use rusqlite::{Connection, ErrorCode};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Command,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

const WATCHDOG: Duration = Duration::from_secs(5);

struct Answer;

impl Model for Answer {
    fn stream(&self, _: ModelRequest, _: CancellationToken) -> ModelStream {
        Box::pin(futures::stream::iter([
            Ok(Frame::Text("ok".into())),
            Ok(Frame::Done),
        ]))
    }
}

fn seed_archive(path: &Path) {
    let store = SqliteStore::open(path).unwrap();
    let mut session = Session::default();
    for command in ["first", "second"] {
        session.revision += 1;
        session.runs.push(
            serde_json::from_value(json!({
                "command": command,
                "events": [{"Started": "query"}, {"Ended": {"Completed": "ok"}}],
                "phase": "Ready",
                "cancelled": false,
                "config": "v1"
            }))
            .unwrap(),
        );
        store.commit_latest("session", &session).unwrap();
    }
}

fn assert_archive_fault(sql: &str) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("archive.db");
    seed_archive(&path);
    assert_eq!(
        Connection::open(&path).unwrap().execute(sql, []).unwrap(),
        1
    );

    let store = SqliteStore::open_existing(path).unwrap();
    assert!(matches!(store.load("session"), Err(Error::Storage)));
    // A page crossing into the head must fail as a unit.
    for limit in [1, 2] {
        assert!(matches!(
            store.page("session", 0, limit),
            Err(Error::Storage)
        ));
    }
}

#[test]
fn archive_json_corruption_is_rejected_without_falling_back_to_the_head() {
    // JSON-valid but not a Record, so the table's CHECK constraint still passes.
    assert_archive_fault("UPDATE session_runs SET body='1' WHERE ordinal=0");
}

#[test]
fn archive_with_a_gap_is_rejected() {
    assert_archive_fault("UPDATE session_runs SET ordinal=9 WHERE ordinal=0");
}

#[test]
fn exclusive_database_lock_blocks_another_process_until_release() {
    const PROBE: &str = "OMEGA_LOCK_PROBE_DB";
    const BUSY: i32 = 71;
    if let Some(path) = std::env::var_os(PROBE) {
        match SqliteStore::open_existing(path) {
            Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                std::process::exit(BUSY);
            }
            Err(error) => panic!("unexpected SQLite error: {error}"),
            Ok(store) => assert_eq!(store.load("session").unwrap().runs.len(), 2),
        }
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("locked.db");
    seed_archive(&path);
    let probe = || {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "exclusive_database_lock_blocks_another_process_until_release",
            ])
            .env(PROBE, &path)
            .status()
            .unwrap()
            .code()
    };
    let owner = SqliteStore::open_existing(&path).unwrap();
    assert_eq!(probe(), Some(BUSY));
    drop(owner);
    assert_eq!(probe(), Some(0));
}

#[derive(Clone, Default)]
struct WriteLog(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl Executor for WriteLog {
    async fn execute(
        &self,
        action: AuthorizedAction,
        _: CancellationToken,
    ) -> Result<Value, String> {
        self.0.lock().unwrap().push(action.idempotency_key().into());
        Ok(json!("written"))
    }
}

fn request_write() -> Vec<Frame> {
    vec![
        Frame::Call(Call {
            id: "call".into(),
            name: "write".into(),
            args: json!({}),
        }),
        Frame::Done,
    ]
}

enum FailedCommit {
    Executing,
    ToolResult,
}

async fn fail_write_commit(fault: FailedCommit) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("write.db");
    drop(SqliteStore::open(&path).unwrap());
    // Target the actual state transition, independent of the revision number.
    let field = match fault {
        FailedCommit::Executing => "$.runs[0].phase.Executing",
        FailedCommit::ToolResult => "$.runs[0].events[#-1].ToolResult",
    };
    Connection::open(&path)
        .unwrap()
        .execute_batch(&format!(
            "CREATE TRIGGER fail_commit BEFORE UPDATE ON sessions
             WHEN json_type(NEW.body, '{field}') IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'injected write failure'); END;"
        ))
        .unwrap();

    let writes = WriteLog::default();
    let open = |model| {
        let store = Arc::new(SqliteStore::open_existing(&path).unwrap());
        let runtime = Runtime::builder(model)
            .store(store.clone())
            .policy(|_: &Call| true)
            .tool(ToolSpec::new("write", json!({})), writes.clone())
            .build()
            .unwrap();
        (runtime, store)
    };
    let (runtime, store) = open(ScriptedModel::new([request_write()]));
    let run = runtime.start("session", "query", "command").unwrap();
    let stream = run.event_stream();
    assert_eq!(run.wait().await, Err(Error::Storage));
    let committed = stream.read_after(0).unwrap();
    let run_id = run.run_id().clone();
    drop((run, runtime, store));

    Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TRIGGER fail_commit;")
        .unwrap();
    let model = ScriptedModel::new([vec![Frame::Text("ok".into()), Frame::Done]]);
    let (runtime, store) = open(model.clone());
    let snapshot = store.load("session").unwrap();
    let record = &snapshot.runs[0];
    assert!(matches!(record.events.last(), Some(Event::Assistant(_))));
    let resumed = runtime.start("session", "query", "command").unwrap();
    assert_eq!(resumed.run_id(), &run_id);
    match fault {
        FailedCommit::Executing => {
            assert_eq!(snapshot.recovery_state().unwrap(), RecoveryState::Resume);
            assert_eq!(record.phase, Phase::Ready);
            assert_eq!(committed.last(), Some(&RuntimeEvent::ModelCompleted));
            assert!(writes.0.lock().unwrap().is_empty());
        }
        FailedCommit::ToolResult => {
            assert_eq!(
                snapshot.recovery_state().unwrap(),
                RecoveryState::NeedsReconciliation
            );
            let Phase::Executing(ticket) = &record.phase else {
                panic!("missing durable execution ticket");
            };
            assert!(matches!(
                committed.last(),
                Some(RuntimeEvent::ToolStarted { .. })
            ));
            assert_eq!(writes.0.lock().unwrap().as_slice(), [ticket.key.as_str()]);
            let mut updates = resumed.subscribe();
            while !matches!(resumed.phase().unwrap(), Phase::Reconcile(_)) {
                updates.changed().await.unwrap();
            }
            assert_eq!(resumed.phase().unwrap(), Phase::Reconcile(ticket.clone()));
            assert_eq!(resumed.try_cancel(), Err(Error::ReconciliationRequired));
            resumed
                .reconcile(&ticket.key, &ticket.principal, Ok(json!("written")))
                .unwrap();
        }
    }
    assert_eq!(
        resumed.wait().await.unwrap(),
        Outcome::Completed("ok".into())
    );
    assert_eq!(writes.0.lock().unwrap().len(), 1);
    let requests = model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].history.last(),
        Some(&Event::ToolResult {
            id: "call".into(),
            output: Ok(json!("written")),
        })
    );
}

#[tokio::test]
async fn failed_execution_commit_prevents_dispatch_until_resume() {
    tokio::time::timeout(WATCHDOG, fail_write_commit(FailedCommit::Executing))
        .await
        .unwrap();
}

#[tokio::test]
async fn failed_result_commit_requires_reconciliation_without_repeating_the_write() {
    tokio::time::timeout(WATCHDOG, fail_write_commit(FailedCommit::ToolResult))
        .await
        .unwrap();
}

#[tokio::test]
async fn cancellation_at_the_tool_deadline_preserves_the_pending_write() {
    #[derive(Clone, Default)]
    struct StalledWrite {
        handle: Arc<Mutex<Option<RunHandle>>>,
        attempt: Arc<OnceLock<(Result<(), Error>, CancellationToken)>>,
    }

    #[async_trait]
    impl Executor for StalledWrite {
        async fn execute(
            &self,
            _: AuthorizedAction,
            cancel: CancellationToken,
        ) -> Result<Value, String> {
            // Attempt host cancellation during the first poll, before the deadline
            // drops this pending future. No scheduling delay is needed.
            let run = self.handle.lock().unwrap().take().unwrap();
            self.attempt.set((run.try_cancel(), cancel)).unwrap();
            std::future::pending().await
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open(directory.path().join("deadline.db")).unwrap());
    let tool = StalledWrite::default();
    let runtime = Runtime::builder(ScriptedModel::new([request_write()]))
        .store(store.clone())
        .policy(|_: &Call| true)
        .tool(ToolSpec::new("write", json!({})), tool.clone())
        .tool_timeout(Duration::ZERO)
        .build()
        .unwrap();
    let run = runtime.start("session", "query", "command").unwrap();
    *tool.handle.lock().unwrap() = Some(run.clone());
    let mut updates = run.subscribe();
    tokio::time::timeout(WATCHDOG, async {
        let ticket = loop {
            if let Phase::Reconcile(ticket) = run.phase().unwrap() {
                break ticket;
            }
            updates.changed().await.unwrap();
        };
        let (result, token) = tool.attempt.get().unwrap();
        assert_eq!(result, &Err(Error::ReconciliationRequired));
        assert!(token.is_cancelled());
        assert_eq!(run.try_cancel(), Err(Error::ReconciliationRequired));
        let saved = store.load("session").unwrap();
        assert_eq!(
            saved.recovery_state().unwrap(),
            RecoveryState::NeedsReconciliation
        );
        assert_eq!(saved.runs[0].phase, Phase::Reconcile(ticket.clone()));
        run.reconcile(&ticket.key, &ticket.principal, Ok(json!("verified")))
            .unwrap();
        run.try_cancel().unwrap();
        assert_eq!(run.wait().await.unwrap(), Outcome::Cancelled);
    })
    .await
    .unwrap();
}

/// Run explicitly with `cargo test --release -p omega-sqlite --test fault_injection
/// ten_thousand_commands -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "release pressure test"]
async fn ten_thousand_commands_survive_reopen_and_replay() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("long.db");
    let store = Arc::new(SqliteStore::open(&path).unwrap());
    let runtime = Runtime::builder(Answer)
        .store(store.clone())
        .build()
        .unwrap();
    let started = std::time::Instant::now();
    for index in 0..10_000 {
        let command = format!("command-{index}");
        let run = runtime.start("long-session", "query", &command).unwrap();
        assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
        if (index + 1) % 1000 == 0 {
            eprintln!("{} commits completed in {:?}", index + 1, started.elapsed());
        }
    }
    drop(runtime);
    drop(store);

    let store = Arc::new(SqliteStore::open_existing(&path).unwrap());
    let session = store.load("long-session").unwrap();
    assert_eq!(session.runs.len(), 10_000);
    assert_eq!(session.recovery_state().unwrap(), RecoveryState::Completed);

    for offset in (0..10_000).step_by(127) {
        let page = store.page("long-session", offset, 127).unwrap();
        assert_eq!(page.revision, session.revision);
        assert_eq!(page.total, 10_000);
        assert_eq!(page.runs.len(), 127.min(10_000 - offset));
        assert_eq!(page.has_more, offset + page.runs.len() < 10_000);
        for (i, record) in page.runs.iter().enumerate() {
            assert_eq!(record.command, format!("command-{}", offset + i));
        }
    }
    let count = session
        .runs
        .iter()
        .map(|record| record.events.len())
        .sum::<usize>();
    assert_eq!(
        store.summary("long-session").unwrap().unwrap().event_count,
        count
    );
    let tail = store
        .event_page("long-session", count - 4, 8)
        .unwrap()
        .unwrap();
    assert_eq!(tail.next_cursor, count);
    assert!(!tail.has_more);
    assert_eq!(
        tail.events,
        session
            .runs
            .iter()
            .flat_map(|record| record.events.iter())
            .skip(count - 4)
            .cloned()
            .collect::<Vec<_>>()
    );
    let first = store.command("long-session", Some("command-0")).unwrap();
    assert_eq!(first.runs[0].events, session.runs[0].events);
    let model = ScriptedModel::new([]);
    let replay = Runtime::builder(model.clone())
        .store(store)
        .build()
        .unwrap()
        .start("long-session", "query", "command-0")
        .unwrap();
    assert_eq!(
        replay.wait().await.unwrap(),
        Outcome::Completed("ok".into())
    );
    assert!(model.requests().is_empty());
}
