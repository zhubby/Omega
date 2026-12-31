use futures::{StreamExt, stream};
use omega::*;
use omega_jsonl::JsonlStore;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

const LIMIT: Duration = Duration::from_millis(20);
const WATCHDOG: Duration = Duration::from_secs(3);

fn request() -> Vec<Frame> {
    vec![
        Frame::Call(Call {
            id: "id".into(),
            name: "tool".into(),
            args: json!({}),
        }),
        Frame::Done,
    ]
}

#[derive(Clone, Default)]
struct StalledTool {
    replay_safe: bool,
    attempts: Arc<Mutex<Vec<(String, CancellationToken)>>>,
}

#[async_trait]
impl Executor for StalledTool {
    fn replay_safe(&self) -> bool {
        self.replay_safe
    }

    async fn execute(
        &self,
        action: AuthorizedAction,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        self.attempts
            .lock()
            .unwrap()
            .push((action.idempotency_key().into(), cancel));
        std::future::pending().await
    }
}

#[tokio::test]
async fn model_timeout_discards_partial_calls_and_cancels_the_stream() {
    struct StalledModel(Arc<Mutex<Option<CancellationToken>>>);
    impl Model for StalledModel {
        fn stream(&self, _: ModelRequest, cancel: CancellationToken) -> ModelStream {
            *self.0.lock().unwrap() = Some(cancel);
            let partial = stream::iter(request().into_iter().take(1).map(Ok));
            Box::pin(partial.chain(stream::pending()))
        }
    }
    let token = Arc::new(Mutex::new(None));
    let tool = StalledTool::default();
    let runtime = Runtime::builder(StalledModel(token.clone()))
        .tool(ToolSpec::new("tool", json!({})), tool.clone())
        .policy(|_: &Call| true)
        .model_timeout(LIMIT)
        .build()
        .unwrap();
    let run = runtime.start("s", "input", "cmd").unwrap();
    let outcome = tokio::time::timeout(WATCHDOG, run.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome, Outcome::Failed("model timeout".into()));
    assert_eq!(
        run.events().unwrap(),
        [Event::Started("input".into()), Event::Ended(outcome)]
    );
    assert!(token.lock().unwrap().as_ref().unwrap().is_cancelled());
    assert!(tool.attempts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn safe_timeout_is_a_tool_error_and_does_not_cancel_the_run() {
    let tool = StalledTool {
        replay_safe: true,
        ..Default::default()
    };
    let model = ScriptedModel::new([
        request(),
        vec![Frame::Text("failed read".into()), Frame::Done],
    ]);
    let runtime = Runtime::builder(model.clone())
        .tool(ToolSpec::new("tool", json!({})), tool.clone())
        .policy(|_: &Call| true)
        .tool_timeout(LIMIT)
        .build()
        .unwrap();
    let run = runtime.start("s", "read", "cmd").unwrap();
    let outcome = tokio::time::timeout(WATCHDOG, run.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome, Outcome::Completed("failed read".into()));
    assert_eq!(
        model.requests()[1].history.last(),
        Some(&Event::ToolResult {
            id: "id".into(),
            output: Err("tool timeout".into()),
        })
    );
    let attempts = tool.attempts.lock().unwrap();
    assert_eq!(attempts.len(), 1);
    assert!(attempts[0].1.is_cancelled());
}

#[test]
fn timed_out_write_retains_its_ticket_and_never_runs_again_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions");
    let tool = StalledTool::default();
    let host = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let builder = |model| {
        Runtime::builder(model)
            .store(Arc::new(JsonlStore::open(&path).unwrap()))
            .tool(ToolSpec::new("tool", json!({})), tool.clone())
            .policy(|_: &Call| true)
            .approval("owner", 120)
    };
    let ticket = host().block_on(async {
        let runtime = builder(ScriptedModel::new([request()]))
            .tool_timeout(LIMIT)
            .build()
            .unwrap();
        let run = runtime.start("s", "write", "cmd").unwrap();
        let mut updates = run.subscribe();
        tokio::time::timeout(WATCHDOG, async {
            let ticket = loop {
                if let Phase::Waiting(ticket) = run.phase().unwrap() {
                    break ticket;
                }
                updates.changed().await.unwrap();
            };
            // Approval waiting does not consume the execution deadline.
            tokio::time::sleep(LIMIT * 2).await;
            run.resolve(&ticket.key, "owner", true).unwrap();
            while !matches!(run.phase().unwrap(), Phase::Reconcile(_)) {
                updates.changed().await.unwrap();
            }
            assert_eq!(run.phase().unwrap(), Phase::Reconcile(ticket.clone()));
            assert_eq!(run.try_cancel(), Err(Error::ReconciliationRequired));
            let attempts = tool.attempts.lock().unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].0, ticket.key);
            assert!(attempts[0].1.is_cancelled());
            ticket
        })
        .await
        .unwrap()
    });

    host().block_on(async {
        // Changing the deadline does not change the approved configuration.
        let runtime = builder(ScriptedModel::new([vec![
            Frame::Text("verified".into()),
            Frame::Done,
        ]]))
        .build()
        .unwrap();
        let (revision, saved) = runtime.inspect_reconciliation("s").unwrap();
        assert_eq!(ticket, saved);
        runtime
            .reconcile_stored("s", revision, &ticket, Ok(json!("written")))
            .unwrap();
        let run = runtime.start("s", "write", "cmd").unwrap();
        let outcome = tokio::time::timeout(WATCHDOG, run.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(outcome, Outcome::Completed("verified".into()));
        assert_eq!(tool.attempts.lock().unwrap().len(), 1);
    });
}
