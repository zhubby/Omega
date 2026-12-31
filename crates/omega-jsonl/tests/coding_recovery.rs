use omega::*;
use omega_jsonl::JsonlStore;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

struct CrashStore(JsonlStore, String);
impl RunStore for CrashStore {
    fn load(&self, key: &str) -> Result<Session, Error> {
        self.0.load(key)
    }
    fn commit(&self, key: &str, next: &Session) -> Result<(), Error> {
        let record = next.runs.last().unwrap();
        let result = matches!(record.events.last(), Some(Event::ToolResult { .. }));
        if self.1 == "published" && result {
            std::process::exit(73);
        }
        self.0.commit(key, next)?;
        if matches!(
            (&*self.1, &record.phase),
            ("prepared", Phase::Waiting(_)) | ("executing", Phase::Executing(_))
        ) || self.1 == "result" && result
        {
            std::process::exit(73);
        }
        Ok(())
    }
}

fn runtime(root: &Path, store: Arc<dyn RunStore>) -> Runtime {
    let mut turns = Vec::new();
    if store
        .load("edit")
        .unwrap()
        .runs
        .last()
        .is_none_or(|record| record.events.len() == 1)
    {
        turns.push(vec![
            Frame::Call(Call {
                id: "edit-1".into(),
                name: "replace_text".into(),
                args: json!({"path":"note.txt","old_text":"before","new_text":"after"}),
            }),
            Frame::Done,
        ]);
    }
    turns.push(vec![Frame::Text("done".into()), Frame::Done]);
    CodingTools::new(RestrictedWorkspace::new(root).unwrap())
        .allow_write()
        .register(
            Runtime::builder(ScriptedModel::new(turns))
                .store(store)
                .policy(|_: &Call| true)
                .approval("owner", 300),
        )
        .build()
        .unwrap()
}

fn start(root: &Path, store: Arc<dyn RunStore>) -> RunHandle {
    runtime(root, store).start("edit", "q", "cmd").unwrap()
}

async fn phase(run: &RunHandle, expected: fn(&Phase) -> bool) -> Phase {
    let mut updates = run.subscribe();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let phase = run.phase().unwrap();
            if expected(&phase) {
                return phase;
            }
            assert!(!matches!(
                run.events().unwrap().last(),
                Some(Event::Ended(_))
            ));
            updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn coding_crash_worker() {
    let Ok(root) = std::env::var("OMEGA_CODING_ROOT") else {
        return;
    };
    let root = Path::new(&root);
    let store = Arc::new(CrashStore(
        JsonlStore::open(root.join("sessions")).unwrap(),
        std::env::var("OMEGA_CODING_BOUNDARY").unwrap(),
    ));
    let run = start(root, store);
    if let Phase::Waiting(ticket) = phase(&run, |phase| matches!(phase, Phase::Waiting(_))).await {
        run.resolve(&ticket.key, "owner", true).unwrap();
    }
    run.wait().await.unwrap();
}

#[tokio::test]
async fn coding_write_crashes_preserve_approval_and_require_reconciliation() {
    for boundary in ["prepared", "executing", "published", "result"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.txt");
        std::fs::write(&path, "before").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "coding_crash_worker"])
            .env("OMEGA_CODING_ROOT", dir.path())
            .env("OMEGA_CODING_BOUNDARY", boundary)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73), "{boundary}");
        let store = Arc::new(JsonlStore::open(dir.path().join("sessions")).unwrap());
        let expected_text = if matches!(boundary, "published" | "result") {
            "after"
        } else {
            "before"
        };
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected_text);
        if boundary == "prepared" {
            std::fs::write(&path, "external").unwrap();
        }
        let run = start(dir.path(), store);
        if boundary == "executing" {
            assert!(
                run.try_cancel().is_err(),
                "cannot discard an interrupted write"
            );
        }
        match boundary {
            "prepared" => {
                let Phase::Waiting(ticket) =
                    phase(&run, |phase| matches!(phase, Phase::Waiting(_))).await
                else {
                    unreachable!()
                };
                assert_eq!(
                    ticket.prepared,
                    Some(json!({"path":"note.txt","oldText":"before","newText":"after"}))
                );
                run.resolve(&ticket.key, "owner", true).unwrap();
            }
            "executing" | "published" => {
                let Phase::Reconcile(ticket) =
                    phase(&run, |phase| matches!(phase, Phase::Reconcile(_))).await
                else {
                    unreachable!()
                };
                assert_eq!(ticket.prepared.as_ref().unwrap()["oldText"], "before");
                assert!(run.try_cancel().is_err(), "cannot discard reconciliation");
                run.cancel();
                assert!(matches!(run.phase().unwrap(), Phase::Reconcile(_)));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), expected_text);
                assert!(
                    !run.events()
                        .unwrap()
                        .iter()
                        .any(|event| matches!(event, Event::ToolResult { .. }))
                );
                assert_eq!(
                    run.reconcile(&ticket.key, "other", Ok(Value::Null)),
                    Err(Error::Stale)
                );
                run.reconcile(&ticket.key, "owner", Ok(json!({"verified":expected_text})))
                    .unwrap();
            }
            _ => (),
        }
        assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            if boundary == "prepared" {
                "external"
            } else {
                expected_text
            }
        );
        if boundary == "prepared" {
            assert!(run.events().unwrap().iter().any(|event| matches!(event, Event::ToolResult { output:Err(error), .. } if error.contains("changed"))));
        }
    }
}

#[tokio::test]
async fn coding_restart_rejects_a_different_workspace() {
    let original = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::write(original.path().join("note.txt"), "before").unwrap();
    std::fs::write(other.path().join("note.txt"), "before").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "coding_crash_worker"])
        .env("OMEGA_CODING_ROOT", original.path())
        .env("OMEGA_CODING_BOUNDARY", "prepared")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let store = Arc::new(JsonlStore::open(original.path().join("sessions")).unwrap());
    let resumed = runtime(other.path(), store).start("edit", "q", "cmd");
    assert!(
        matches!(resumed, Err(Error::Configuration)),
        "must bind approvals to the original workspace"
    );
    assert_eq!(
        std::fs::read_to_string(other.path().join("note.txt")).unwrap(),
        "before"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn coding_restart_rejects_a_recreated_workspace_at_the_same_path() {
    let original = tempfile::tempdir().unwrap();
    let archive = tempfile::tempdir().unwrap();
    std::fs::write(original.path().join("note.txt"), "before").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "coding_crash_worker"])
        .env("OMEGA_CODING_ROOT", original.path())
        .env("OMEGA_CODING_BOUNDARY", "prepared")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let moved = archive.path().join("old-workspace");
    std::fs::rename(original.path(), &moved).unwrap();
    std::fs::create_dir(original.path()).unwrap();
    std::fs::write(original.path().join("note.txt"), "before").unwrap();
    let store = Arc::new(JsonlStore::open(moved.join("sessions")).unwrap());
    assert!(matches!(
        runtime(original.path(), store).start("edit", "q", "cmd"),
        Err(Error::Configuration)
    ));
    assert_eq!(
        std::fs::read_to_string(original.path().join("note.txt")).unwrap(),
        "before"
    );
}
