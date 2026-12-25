use futures::stream;
use omega_core::{Call, Event, Outcome};
use omega_runtime::*;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn answer(s: &str) -> Vec<Frame> {
    vec![Frame::Text(s.into()), Frame::Done]
}
fn call(id: &str) -> Frame {
    Frame::Call(Call {
        id: id.into(),
        name: "read".into(),
        args: json!({}),
    })
}

#[tokio::test]
async fn durable_input_priorities_withdrawal_and_signal() {
    let script = ScriptedModel::new([answer("first"), answer("second"), answer("last")]);
    let log = Arc::new(Mutex::new(vec![]));
    let observer = log.clone();
    let runtime = Runtime::builder(script.clone())
        .observe(move |_, e| observer.lock().unwrap().push(e.clone()))
        .build()
        .unwrap();
    let run = runtime.start("s", "prompt", "cmd").unwrap();
    run.pause_until(WaitCondition::Signal("go".into())).unwrap();
    run.enqueue_input("a", InputKind::FollowUp, "follow")
        .unwrap();
    run.enqueue_input("a", InputKind::FollowUp, "follow")
        .unwrap();
    assert_eq!(
        run.enqueue_input("a", InputKind::Steer, "changed"),
        Err(Error::CommandConflict)
    );
    let id = run.steer("withdraw").unwrap();
    run.withdraw_input(&id).unwrap();
    run.steer("steer").unwrap();
    assert_eq!(run.pending_inputs().unwrap().len(), 2);
    assert_eq!(run.signal("stale"), Err(Error::Stale));
    tokio::task::yield_now().await;
    assert!(script.requests().is_empty());
    run.signal("go").unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("last".into()));
    let requests = script.requests();
    assert_eq!(requests.len(), 3);
    let inputs: Vec<_> = requests
        .last()
        .unwrap()
        .history
        .iter()
        .filter_map(|e| match e {
            Event::Started(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(inputs, ["prompt", "steer", "follow"]);
    assert!(run.pending_inputs().unwrap().is_empty());
    assert_eq!(run.model_reports().unwrap().len(), 3);
    assert!(matches!(
        log.lock().unwrap().last(),
        Some(RuntimeEvent::RunCompleted)
    ));
}

struct Read(Arc<tokio::sync::Barrier>, Arc<Mutex<Vec<String>>>);
#[async_trait]
impl Executor for Read {
    fn replay_safe(&self) -> bool {
        true
    }
    async fn execute(
        &self,
        action: AuthorizedAction,
        _: CancellationToken,
    ) -> Result<Value, String> {
        self.0.wait().await;
        if action.call().id == "a" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.1.lock().unwrap().push(action.call().id.clone());
        Ok(json!(action.call().id))
    }
}

#[tokio::test]
async fn reads_overlap_and_commit_in_declared_order() {
    let done = Arc::new(Mutex::new(vec![]));
    let script = ScriptedModel::new([vec![call("a"), call("b"), Frame::Done], answer("ok")]);
    let runtime = Runtime::builder(script)
        .parallel_reads(2)
        .policy(|_: &Call| true)
        .tool(
            ToolSpec::new("read", json!({}))
                .with_capabilities(ToolCapabilities::read_only())
                .independent_read(),
            Read(Arc::new(tokio::sync::Barrier::new(2)), done.clone()),
        )
        .build()
        .unwrap();
    let run = runtime.start("s", "input", "cmd").unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), run.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result, Outcome::Completed("ok".into()));
    assert_eq!(*done.lock().unwrap(), ["b", "a"]);
    let events = run.events().unwrap();
    assert!(matches!(&events[2],Event::ToolResult{id,output:Ok(v)} if id=="a" && v=="a"));
    assert!(matches!(&events[3],Event::ToolResult{id,output:Ok(v)} if id=="b" && v=="b"));
}

struct Overflow(Arc<AtomicUsize>, bool);
impl Model for Overflow {
    fn stream(&self, _: ModelRequest, _: CancellationToken) -> ModelStream {
        unreachable!()
    }
    fn stream_observed(
        &self,
        request: ModelRequest,
        _: CancellationToken,
        observer: ModelObserver,
    ) -> ModelStream {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        let overflow = n == 1 || (n > 1 && self.1);
        observer.report(ModelReport {
            error: overflow.then_some(ModelErrorKind::ContextOverflow),
            usage: TokenUsage {
                input: 8,
                output: 2,
                ..Default::default()
            },
            ..Default::default()
        });
        if overflow {
            return Box::pin(stream::iter([Err("overflow".into())]));
        }
        if n == 2 {
            assert_eq!(request.history.len(), 1);
        }
        Box::pin(stream::iter(answer("ok").into_iter().map(Ok)))
    }
}
#[tokio::test]
async fn overflow_retries_once_and_accounts_for_both_attempts() {
    for fail in [false, true] {
        let count = Arc::new(AtomicUsize::new(0));
        let rt = Runtime::builder(Overflow(count.clone(), fail))
            .token_budget(TokenBudget::new(500, 100))
            .build()
            .unwrap();
        rt.start("s", &"x".repeat(500), "1")
            .unwrap()
            .wait()
            .await
            .unwrap();
        let run = rt.start("s", "test", "2").unwrap();
        assert_eq!(
            matches!(run.wait().await.unwrap(), Outcome::Failed(_)),
            fail
        );
        assert_eq!(count.load(Ordering::SeqCst), 3);
        assert_eq!(run.token_usage().unwrap().input, 16);
        let report = run.token_report().unwrap().unwrap();
        assert!(report.overflow_retry && report.compacted_events == 2);
        assert_eq!(
            run.model_reports().unwrap()[0].error,
            Some(ModelErrorKind::ContextOverflow)
        );
    }
}

#[tokio::test]
async fn mandatory_prompt_and_tools_must_fit_before_inference() {
    let model = ScriptedModel::new([]);
    let rt = Runtime::builder(model.clone())
        .token_budget(TokenBudget::new(90, 30))
        .build()
        .unwrap();
    let run = rt.start("s", &"中文".repeat(200), "1").unwrap();
    assert!(matches!(run.wait().await.unwrap(),Outcome::Failed(s) if s.contains("context budget")));
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn parent_receives_child_result_exactly_once() {
    let model = ScriptedModel::new([answer("child evidence"), answer("draft"), answer("final")]);
    let rt = Runtime::builder(model.clone())
        .child_feedback(true)
        .build()
        .unwrap();
    let parent = rt.start("s", "ask", "parent").unwrap();
    parent
        .pause_until(WaitCondition::Signal("go".into()))
        .unwrap();
    let child = rt
        .start_child(&parent, Subtask::new("child", "search", 1, 0))
        .unwrap();
    child.wait().await.unwrap();
    parent.signal("go").unwrap();
    assert_eq!(
        parent.wait().await.unwrap(),
        Outcome::Completed("final".into())
    );
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        matches!(requests[2].history.last(),Some(Event::Started(s)) if s.contains("child evidence"))
    );
}

#[tokio::test]
async fn compaction_preserves_original_history_and_caches_excerpts() {
    let model = ScriptedModel::new([answer("ok"), answer("ok"), answer("ok")]);
    let store = Arc::new(MemoryStore::default());
    let rt = Runtime::builder(model.clone())
        .store(store.clone())
        .token_budget(TokenBudget::new(800, 200))
        .build()
        .unwrap();
    rt.start("s", &"中".repeat(480), "a")
        .unwrap()
        .wait()
        .await
        .unwrap();
    let run = rt.start("s", "next", "b").unwrap();
    run.compact().unwrap();
    run.wait().await.unwrap();
    assert_eq!(run.token_report().unwrap().unwrap().compacted_events, 2);
    let saved = store.load("s").unwrap();
    assert!(saved.runs[1].compacted_summary().is_some());
    assert_eq!(saved.runs[0].events[0], Event::Started("中".repeat(480)));
    let last = rt.start("s", &"x".repeat(300), "c").unwrap();
    last.wait().await.unwrap();
    assert!(last.token_report().unwrap().unwrap().reused_summary);
    let request = model.requests().pop().unwrap();
    assert!(
        matches!(request.history.last(),Some(Event::Started(s)) if s.contains("[Earlier conversation excerpts") && s.ends_with(&"x".repeat(300)))
    );
}

struct PartialOverflow;
impl Model for PartialOverflow {
    fn stream(&self, _: ModelRequest, _: CancellationToken) -> ModelStream {
        unreachable!()
    }
    fn stream_observed(
        &self,
        _: ModelRequest,
        _: CancellationToken,
        observer: ModelObserver,
    ) -> ModelStream {
        observer.report(ModelReport {
            error: Some(ModelErrorKind::ContextOverflow),
            ..Default::default()
        });
        Box::pin(stream::iter([
            Ok(Frame::Text("partial".into())),
            Err("overflow".into()),
        ]))
    }
}
#[tokio::test]
async fn no_overflow_retry_after_stream_content() {
    let runtime = Runtime::builder(PartialOverflow)
        .token_budget(TokenBudget::new(500, 100))
        .build()
        .unwrap();
    let run = runtime.start("s", "question", "a").unwrap();
    assert_eq!(
        run.wait().await.unwrap(),
        Outcome::Failed("overflow".into())
    );
    assert_eq!(run.model_reports().unwrap().len(), 1);
}
