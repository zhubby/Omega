mod support;
use omega::*;
use omega_jsonl::JsonlStore;
use std::sync::Arc;
fn answer(s: &str) -> Vec<Frame> {
    vec![Frame::Text(s.into()), Frame::Done]
}
#[test]
fn pending_input_wait_and_branch_survive_process_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs");
    for stage in 0..3 {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                let store = Arc::new(JsonlStore::open(&path).unwrap());
                let model = ScriptedModel::new([answer("first"), answer("second")]);
                let rt = Runtime::builder(model.clone())
                    .store(store.clone())
                    .build()
                    .unwrap();
                let run = rt.start("s", "initial", "1").unwrap();
                match stage {
                    0 => {
                        run.pause_until(WaitCondition::Signal("wake".into()))
                            .unwrap();
                        run.enqueue_input("id", InputKind::FollowUp, "follow")
                            .unwrap();
                        assert_eq!(store.fork("s", "1", "new"), Err(Error::Busy));
                    }
                    1 => {
                        assert_eq!(run.pending_inputs().unwrap().len(), 1);
                        run.signal("wake").unwrap();
                        assert_eq!(
                            run.wait().await.unwrap(),
                            Outcome::Completed("second".into())
                        );
                        store.fork("s", "1", "new").unwrap();
                        assert_eq!(store.fork("s", "1", "new"), Err(Error::Conflict));
                    }
                    _ => {
                        let branch = rt.start("new", "initial", "1").unwrap();
                        assert_ne!(branch.run_id(), run.run_id());
                        assert_eq!(
                            branch.wait().await.unwrap(),
                            Outcome::Completed("second".into())
                        );
                        assert!(model.requests().is_empty());
                        assert!(branch.pending_inputs().unwrap().is_empty());
                        assert!(branch.model_reports().unwrap().is_empty());
                        rt.start("new", "more", "2").unwrap().wait().await.unwrap();
                        assert_eq!(store.load("s").unwrap().runs.len(), 1);
                        assert_eq!(
                            model.requests()[0]
                                .history
                                .iter()
                                .filter(|e| matches!(e,Event::Started(s) if s=="follow"))
                                .count(),
                            1
                        );
                    }
                }
            });
    }
}
#[tokio::test]
async fn suffix_commits_keep_all_archives_and_first_open_checks_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("window");
    {
        let store = Arc::new(JsonlStore::open(&path).unwrap());
        let model = ScriptedModel::new((0..24).map(|_| answer("answer")));
        let rt = Runtime::builder(model.clone())
            .history_window(2)
            .store(store.clone())
            .build()
            .unwrap();
        for i in 0..24 {
            let id = i.to_string();
            let run = rt.start_async("s", &id, &id).await.unwrap();
            run.wait().await.unwrap();
        }
        assert_eq!(model.requests().last().unwrap().history.len(), 5);
        assert_eq!(store.load("s").unwrap().runs.len(), 24);
        assert_eq!(
            rt.start("s", "0", "0").unwrap().wait().await.unwrap(),
            Outcome::Completed("answer".into())
        );
        assert_eq!(model.requests().len(), 24);
        assert!(matches!(
            rt.start("s", "other", "1"),
            Err(Error::CommandConflict)
        ));
        assert_eq!(store.verify(), Ok(1));
    }
    // Lose an early checkpoint outside the visible history window.
    support::edit(&path, |entries| {
        let index = entries
            .iter()
            .position(|e| e["customType"] == "omega.run")
            .unwrap();
        entries.remove(index);
    });
    let rt = Runtime::builder(ScriptedModel::new([]))
        .history_window(2)
        .store(Arc::new(JsonlStore::open(&path).unwrap()))
        .build()
        .unwrap();
    assert!(matches!(rt.start("s", "new", "new"), Err(Error::Storage)));
}

struct BatchReader {
    keys: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    block: bool,
}
#[async_trait]
impl Executor for BatchReader {
    fn replay_safe(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        action: AuthorizedAction,
        _: CancellationToken,
    ) -> Result<serde_json::Value, String> {
        self.keys
            .lock()
            .unwrap()
            .push((action.call().id.clone(), action.idempotency_key().into()));
        if self.block {
            std::future::pending().await
        } else {
            Ok(serde_json::json!(action.call().id))
        }
    }
}
#[test]
fn interrupted_parallel_batch_reuses_original_keys_and_commits_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pending");
    let keys = Arc::new(std::sync::Mutex::new(Vec::new()));
    for first in [true, false] {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                let store = Arc::new(JsonlStore::open(&path).unwrap());
                let calls = ["a", "b"].map(|id| {
                    Frame::Call(Call {
                        id: id.into(),
                        name: "read".into(),
                        args: serde_json::json!({}),
                    })
                });
                let script = if first {
                    calls.into_iter().chain([Frame::Done]).collect()
                } else {
                    answer("done")
                };
                let rt = Runtime::builder(ScriptedModel::new([script]))
                    .store(store.clone())
                    .parallel_reads(2)
                    .tool(
                        ToolSpec::new("read", serde_json::json!({}))
                            .with_capabilities(ToolCapabilities::read_only())
                            .independent_read(),
                        BatchReader {
                            keys: keys.clone(),
                            block: first,
                        },
                    )
                    .policy(|_: &Call| true)
                    .build()
                    .unwrap();
                let run = rt.start("s", "prompt", "cmd").unwrap();
                if first {
                    tokio::time::timeout(std::time::Duration::from_secs(3), async {
                        while keys.lock().unwrap().len() < 2 {
                            tokio::task::yield_now().await;
                        }
                    })
                    .await
                    .unwrap();
                    assert_eq!(run.events().unwrap().len(), 2);
                } else {
                    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
                    assert_eq!(
                        run.events()
                            .unwrap()
                            .iter()
                            .filter(|e| matches!(e, Event::ToolResult { .. }))
                            .count(),
                        2
                    );
                    let keys = keys.lock().unwrap();
                    assert_eq!(keys.len(), 4);
                    assert_eq!(keys[..2], keys[2..]);
                }
            });
    }
}

#[tokio::test]
async fn named_siblings_are_atomic_and_independent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("branches");
    {
        let store = Arc::new(JsonlStore::open(&path).unwrap());
        let model = ScriptedModel::new([
            answer("root"),
            answer("one"),
            answer("two"),
            answer("three"),
        ]);
        let rt = Runtime::builder(model)
            .store(store.clone())
            .build()
            .unwrap();
        rt.start("parent", "original", "first")
            .unwrap()
            .wait()
            .await
            .unwrap();
        store
            .fork_with_summary("parent", "first", "left", Some("测试 first"))
            .unwrap();
        store.clone_session("parent", "right", None).unwrap();
        assert_eq!(
            store.clone_session("parent", "left", Some("overwritten")),
            Err(Error::Conflict)
        );
        for key in ["left", "right"] {
            let run = rt.start(key, key, "next").unwrap();
            if key == "left" {
                run.enqueue_input("q", InputKind::FollowUp, "draft")
                    .unwrap();
                run.edit_input("q", "final").unwrap();
            }
            run.wait().await.unwrap();
        }
    }
    let db = JsonlStore::open_read_only(&path).unwrap();
    assert_eq!(db.branches("").unwrap().len(), 3);
    let branch = db.branches("测试").unwrap().pop().unwrap();
    assert_eq!(branch.parent.as_deref(), Some("parent"));
    assert_eq!(branch.command.as_deref(), Some("first"));
    assert_eq!(branch.name, "left");
    assert_eq!(db.load("parent").unwrap().runs.len(), 1);
    let left = db.load("left").unwrap();
    assert_eq!(left.runs[1].queued_inputs()[0].text, "final");
    assert!(left.runs[1].queued_inputs()[0].delivered_at.is_some());
    assert!(db.load("right").unwrap().runs[1].queued_inputs().is_empty());
    db.verify().unwrap();
}

struct JournalTool;
#[async_trait]
impl Executor for JournalTool {
    async fn execute(
        &self,
        action: AuthorizedAction,
        _: CancellationToken,
    ) -> Result<serde_json::Value, String> {
        Ok(if action.call().name == "run_check" {
            serde_json::json!({"success":false,"stderr":"test_sum failed"})
        } else {
            serde_json::json!({"success":true})
        })
    }
}
#[tokio::test]
async fn compaction_persists_auditable_facts_through_three_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("facts");
    let spec = |name: &str| ToolSpec::new(name, serde_json::json!({"type":"object"}));
    for step in 0..=3 {
        let store = Arc::new(JsonlStore::open(&db).unwrap());
        let model = ScriptedModel::new(if step == 0 {
            vec![
                vec![
                    Frame::Call(Call {
                        id: "a".into(),
                        name: "edit_file".into(),
                        args: serde_json::json!({"path":"src/lib.rs"}),
                    }),
                    Frame::Call(Call {
                        id: "b".into(),
                        name: "run_check".into(),
                        args: serde_json::json!({"name":"unit"}),
                    }),
                    Frame::Done,
                ],
                answer("下一步 修复加法"),
            ]
        } else {
            vec![answer("continued")]
        });
        let summary = ScriptedModel::new([if step == 1 {
            answer("short model notes")
        } else {
            vec![Frame::Done]
        }]);
        let rt = Runtime::builder(model.clone())
            .store(store.clone())
            .token_budget(TokenBudget::new(1800, 300))
            .summary_model("test-summary", summary.clone())
            .tool(spec("edit_file"), JournalTool)
            .tool(spec("run_check"), JournalTool)
            .policy(|_: &Call| true)
            .build()
            .unwrap();
        let prompt: String = if step == 0 {
            "修复计算器\n约束 只改 lib.rs".into()
        } else {
            format!("context {step} {}", "x".repeat(1800))
        };
        let run = rt.start("s", &prompt, &format!("id{step}")).unwrap();
        if step > 0 {
            run.compact().unwrap();
        }
        assert!(matches!(run.wait().await.unwrap(), Outcome::Completed(_)));
        if step > 0 {
            let page = store.command("s", None).unwrap();
            let saved = &page.runs[0];
            let facts = saved.conversation_facts().unwrap();
            assert!(facts.goal.contains("修复计算器"));
            assert_eq!(facts.constraints, ["约束 只改 lib.rs"]);
            assert_eq!(facts.changed_files, ["src/lib.rs"]);
            assert!(facts.failed_checks[0].contains("test_sum"));
            assert_eq!(facts.next, "下一步 修复加法");
            assert_eq!(facts.source_ranges[0].0, 0);
            assert!(summary.requests()[0].tools.is_empty());
            if step == 1 {
                assert!(
                    saved
                        .compacted_summary()
                        .unwrap()
                        .contains("short model notes")
                )
            }
            assert!(
                model.requests()[0]
                    .history
                    .iter()
                    .any(|e| matches!(e,Event::Started(t) if t.contains("test_sum")))
            );
        }
    }
}
