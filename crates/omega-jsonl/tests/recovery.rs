use omega::*;
use omega_jsonl::JsonlStore;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

struct WriteOnce(PathBuf);
#[async_trait]
impl Executor for WriteOnce {
    async fn execute(
        &self,
        action: AuthorizedAction,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
            .unwrap();
        writeln!(file, "{}", action.idempotency_key()).unwrap();
        file.sync_all().unwrap();
        if std::env::var("OMEGA_CRASH").as_deref() == Ok("effect") {
            std::process::exit(71)
        }
        Ok(json!("written"))
    }
}

struct Fault(JsonlStore, String);
impl RunStore for Fault {
    fn load(&self, key: &str) -> Result<Session, Error> {
        self.0.load(key)
    }
    fn commit(&self, key: &str, next: &Session) -> Result<(), Error> {
        self.0.commit(key, next)?;
        if next.revision.to_string() == self.1 {
            std::process::exit(71)
        }
        Ok(())
    }
}

fn request() -> Vec<Frame> {
    vec![
        Frame::Call(Call {
            id: "id".into(),
            name: "write".into(),
            args: json!({}),
        }),
        Frame::Done,
    ]
}
fn scenario(store: Arc<dyn RunStore>, path: PathBuf, ttl: u64) -> RunHandle {
    let mut script = vec![];
    if store
        .load("s")
        .unwrap()
        .runs
        .last()
        .is_none_or(|record| record.events.len() == 1)
    {
        script.push(request())
    }
    script.push(vec![Frame::Text("ok".into()), Frame::Done]);
    Runtime::builder(ScriptedModel::new(script))
        .store(store)
        .approval("owner", ttl)
        .policy(|_: &Call| true)
        .tool(ToolSpec::new("write", json!({})), WriteOnce(path))
        .build()
        .unwrap()
        .start("s", "query", "cmd")
        .unwrap()
}
async fn supervise(run: RunHandle) {
    let mut progress = run.subscribe();
    loop {
        if matches!(run.events().unwrap().last(), Some(Event::Ended(_))) {
            break;
        }
        match run.phase().unwrap() {
            Phase::Waiting(ticket) => {
                assert_eq!(run.resolve(&ticket.key, "other", true), Err(Error::Stale));
                run.resolve(&ticket.key, "owner", true).unwrap();
                run.resolve(&ticket.key, "owner", true).unwrap();
                assert_eq!(run.resolve(&ticket.key, "other", true), Err(Error::Stale));
            }
            Phase::Reconcile(ticket) => {
                run.reconcile(&ticket.key, "owner", Ok(json!("verified")))
                    .unwrap();
            }
            _ => (),
        }
        progress.changed().await.unwrap();
    }
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
}
#[tokio::test]
async fn crash_worker() {
    let Ok(folder) = std::env::var("OMEGA_FIXTURE_DIR") else {
        return;
    };
    let folder = PathBuf::from(folder);
    let store = Fault(
        JsonlStore::open(folder.join("sessions")).unwrap(),
        std::env::var("OMEGA_CRASH").unwrap(),
    );
    supervise(scenario(Arc::new(store), folder.join("effects"), 120)).await;
}
#[tokio::test]
async fn restart_after_every_commit() {
    for boundary in ["1", "2", "3", "4", "5", "6", "effect", "7", "8", "9", "10"] {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_worker"])
            .env("OMEGA_FIXTURE_DIR", dir.path())
            .env("OMEGA_CRASH", boundary)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(71), "{boundary}");
        let effects = dir.path().join("effects");
        let run = scenario(
            Arc::new(JsonlStore::open(dir.path().join("sessions")).unwrap()),
            effects.clone(),
            120,
        );
        tokio::time::timeout(std::time::Duration::from_secs(3), supervise(run.clone()))
            .await
            .unwrap();
        let events = run.runtime_events(0).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, RuntimeEvent::ApprovalRequested { .. }))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, RuntimeEvent::ToolStarted { .. }))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, RuntimeEvent::ToolCompleted { ok: true, .. }))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .any(|event| matches!(event, RuntimeEvent::ReconcileRequested { .. })),
            matches!(boundary, "6" | "effect")
        );
        assert_eq!(
            std::fs::read_to_string(effects)
                .unwrap_or_default()
                .lines()
                .count(),
            usize::from(boundary != "6"),
            "{boundary}"
        );
    }
}

#[tokio::test]
async fn storage_contract() {
    let dir = tempfile::tempdir().unwrap();
    let stores: [Arc<dyn RunStore>; 2] = [
        Arc::new(MemoryStore::default()),
        Arc::new(JsonlStore::open(dir.path().join("sessions")).unwrap()),
    ];
    for store in stores {
        let path = dir.path().join("never");
        let run = scenario(store.clone(), path.clone(), 0);
        assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
        let snapshot = store.load("s").unwrap();
        assert_eq!(store.commit("s", &snapshot), Err(Error::Conflict));
        assert_eq!(run.read_after(2).unwrap(), snapshot.runs[0].events[2..]);
        assert!(!path.exists());
        let runtime = Runtime::builder(ScriptedModel::new([request()]))
            .store(store.clone())
            .approval("owner", 120)
            .policy(|_: &Call| true)
            .tool(ToolSpec::new("write", json!({})), WriteOnce(path.clone()))
            .build()
            .unwrap();
        let pending = runtime.start("cancel", "q", "cmd").unwrap();
        let mut updates = pending.subscribe();
        loop {
            if let Phase::Waiting(ticket) = pending.phase().unwrap() {
                pending.try_cancel().unwrap();
                assert_eq!(
                    pending.resolve(&ticket.key, "owner", true),
                    Err(Error::Stale)
                );
                break;
            }
            updates.changed().await.unwrap();
        }
        assert_eq!(pending.wait().await.unwrap(), Outcome::Cancelled);
        assert_eq!(
            pending.runtime_events(0).unwrap().last(),
            Some(&RuntimeEvent::RunCancelled)
        );
        assert!(!path.exists());
    }
}

#[tokio::test]
async fn legacy_reopen_preserves_later_commands() {
    let store = Arc::new(MemoryStore::default());
    let runtime = Runtime::builder(ScriptedModel::new([vec![Frame::Done], vec![Frame::Done]]))
        .store(store.clone())
        .build()
        .unwrap();
    for command in ["first", "second"] {
        runtime
            .start("session", "input", command)
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let mut old = serde_json::to_value(store.load("session").unwrap()).unwrap();
    old["runs"][0].as_object_mut().unwrap().remove("lifecycle");
    let mut snapshot: Session = serde_json::from_value(old).unwrap();
    snapshot.revision += 1;
    store.commit("session", &snapshot).unwrap();
    let reopen = || {
        Runtime::builder(ScriptedModel::new([]))
            .store(store.clone())
            .build()
            .unwrap()
            .start("session", "input", "first")
            .unwrap()
    };
    let first = reopen();
    assert_eq!(first.run_id(), reopen().run_id());
    assert_eq!(
        first.runtime_events(3).unwrap(),
        [RuntimeEvent::RunCompleted]
    );
    assert_eq!(store.load("session").unwrap().runs.len(), 2);
}

#[tokio::test]
async fn trimmed_context_survives_jsonl_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history");
    for attempt in 0..2 {
        let model = ScriptedModel::new([
            vec![Frame::Text("ok".into()), Frame::Done],
            vec![Frame::Done],
        ]);
        let runtime = Runtime::builder(model.clone())
            .store(Arc::new(JsonlStore::open(&path).unwrap()))
            .context(ContextManager::new(ContextBudget::characters(4)))
            .build()
            .unwrap();
        if attempt == 0 {
            runtime
                .start("s", "旧问题", "old")
                .unwrap()
                .wait()
                .await
                .unwrap();
        }
        let run = runtime.start("s", "当前", "new").unwrap();
        assert!(matches!(run.wait().await.unwrap(), Outcome::Completed(_)));
        let report = run.context_report().unwrap().unwrap();
        assert_eq!(
            (
                report.original_events,
                report.selected_events,
                report.dropped_events,
                report.estimated_characters
            ),
            (3, 1, 2, 2)
        );
        assert_eq!(
            run.runtime_events(1).unwrap(),
            [
                RuntimeEvent::ContextTrimmed { report },
                RuntimeEvent::ModelStarted,
                RuntimeEvent::ModelCompleted,
                RuntimeEvent::RunCompleted
            ]
        );
        if attempt == 0 {
            assert_eq!(model.requests()[1].history, [Event::Started("当前".into())]);
        } else {
            assert!(model.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn completed_command_reopens_without_model() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs");
    let mut original = None;
    for attempt in 0..2 {
        let model = ScriptedModel::new([vec![Frame::Text("ok".into()), Frame::Done]]);
        let runtime = Runtime::builder(model.clone())
            .store(Arc::new(JsonlStore::open(&path).unwrap()))
            .build()
            .unwrap();
        let run = runtime.start("s", "query", "cmd").unwrap();
        assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
        assert_eq!(model.requests().len(), 1 - attempt);
        assert_eq!(run.read_after(1).unwrap().len(), 2);
        let events = run.runtime_events(0).unwrap();
        assert_eq!(events, *original.get_or_insert_with(|| events.clone()));
        assert_eq!(
            events.first(),
            Some(&RuntimeEvent::RunStarted {
                run_id: run.run_id().clone()
            })
        );
        assert!(events.contains(&RuntimeEvent::ModelStarted));
        assert!(events.contains(&RuntimeEvent::ModelCompleted));
        assert_eq!(events.last(), Some(&RuntimeEvent::RunCompleted));
    }
}

enum AfterWrite {
    Interrupt,
    Panic,
    PanicDuringClassification,
    Return,
}

struct RestartWriter {
    path: PathBuf,
    replay_safe: bool,
    after: AfterWrite,
}

#[async_trait]
impl Executor for RestartWriter {
    fn replay_safe(&self) -> bool {
        self.replay_safe
    }

    fn uncertain(&self, _error: &str) -> bool {
        if matches!(self.after, AfterWrite::PanicDuringClassification) {
            panic!("panic classifying write failure")
        }
        false
    }

    async fn execute(
        &self,
        action: AuthorizedAction,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let result = WriteOnce(self.path.clone()).execute(action, cancel).await?;
        match self.after {
            AfterWrite::Interrupt => std::future::pending().await,
            AfterWrite::Panic => panic!("panic after external write"),
            AfterWrite::PanicDuringClassification => Err("write result unknown".into()),
            AfterWrite::Return => Ok(result),
        }
    }
}

fn restart_write(saved_safe: bool, current_safe: bool, after: AfterWrite) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("effects");
    let host = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let open = |script, replay_safe, after| {
        let store = Arc::new(JsonlStore::open(dir.path().join("sessions")).unwrap());
        let runtime = Runtime::builder(ScriptedModel::new([script]))
            .store(store.clone())
            .policy(|_: &Call| true)
            .tool(
                ToolSpec::new("write", json!({})),
                RestartWriter {
                    path: log.clone(),
                    replay_safe,
                    after,
                },
            )
            .build()
            .unwrap();
        (runtime, store)
    };
    let panics = matches!(
        after,
        AfterWrite::Panic | AfterWrite::PanicDuringClassification
    );
    let ticket = host().block_on(async {
        let (runtime, store) = open(request(), saved_safe, after);
        let run = runtime.start("s", "q", "cmd").unwrap();
        let mut progress = run.subscribe();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                match run.phase().unwrap() {
                    Phase::Executing(ticket) if !panics => break ticket,
                    Phase::Reconcile(ticket) if panics => {
                        assert_eq!(
                            store.load("s").unwrap().recovery_state().unwrap(),
                            RecoveryState::NeedsReconciliation
                        );
                        assert_eq!(run.try_cancel(), Err(Error::ReconciliationRequired));
                        assert!(matches!(
                            runtime.start("s", "next", "next"),
                            Err(Error::Busy)
                        ));
                        break ticket;
                    }
                    _ => assert!(!matches!(
                        run.events().unwrap().last(),
                        Some(Event::Ended(_))
                    )),
                }
                progress.changed().await.unwrap();
            }
        })
        .await
        .unwrap()
    });
    let effect = format!("{}\n", ticket.key);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), effect);
    let retry = saved_safe && current_safe && !panics;
    host().block_on(async {
        let (runtime, _) = open(
            vec![Frame::Text("done".into()), Frame::Done],
            current_safe,
            AfterWrite::Return,
        );
        let run = runtime.start("s", "q", "cmd").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            if !retry {
                let mut progress = run.subscribe();
                while !matches!(run.phase().unwrap(), Phase::Reconcile(_)) {
                    assert!(!matches!(
                        run.events().unwrap().last(),
                        Some(Event::Ended(_))
                    ));
                    progress.changed().await.unwrap();
                }
                assert_eq!(run.phase().unwrap(), Phase::Reconcile(ticket.clone()));
                run.reconcile(&ticket.key, "host", Ok(json!("verified")))
                    .unwrap();
            }
            assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
        })
        .await
        .unwrap();
    });
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        effect.repeat(if retry { 2 } else { 1 })
    );
}

#[test]
fn restart_requires_both_replay_safety_declarations_and_reuses_the_key() {
    for (saved, current) in [(false, true), (true, false), (true, true)] {
        restart_write(saved, current, AfterWrite::Interrupt);
    }
}

#[test]
fn executor_panic_preserves_reconciliation_across_restart() {
    restart_write(false, false, AfterWrite::Panic);
    restart_write(true, true, AfterWrite::PanicDuringClassification);
}
