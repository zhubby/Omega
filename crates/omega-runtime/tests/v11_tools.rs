use omega_core::{Call, Event, Outcome};
use omega_runtime::{
    AuthorizedAction, CancellationToken, Executor, Frame, Model, ModelRequest, ModelStream,
    Runtime, ScriptedModel, ToolCapabilities, ToolSpec, async_trait,
};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

struct Echo;

#[async_trait]
impl Executor for Echo {
    async fn execute(
        &self,
        _action: AuthorizedAction,
        _cancel: CancellationToken,
    ) -> Result<serde_json::Value, String> {
        Ok(json!("wrong type"))
    }
}

#[test]
fn tool_spec_exposes_capabilities_and_output_schema() {
    let spec = ToolSpec::new("lookup", json!({"type": "object"}))
        .with_capabilities(ToolCapabilities::read_only())
        .with_output_schema(json!({"type": "object", "required": ["value"]}))
        .with_max_concurrency(2);
    assert!(spec.capabilities.read);
    assert!(!spec.capabilities.is_side_effecting());
    assert_eq!(spec.max_concurrency, Some(2));
    assert!(spec.output_schema.is_some());
}

#[test]
fn zero_tool_concurrency_is_rejected_at_build_time() {
    let result = Runtime::builder(ScriptedModel::new([]))
        .tool(
            ToolSpec::new("broken", json!({"type": "object"})).with_max_concurrency(0),
            Echo,
        )
        .build();
    assert!(result.is_err());
}

#[tokio::test]
async fn invalid_executor_output_is_rejected_before_model_replay() {
    let model = ScriptedModel::new([
        vec![
            Frame::Call(Call {
                id: "call".into(),
                name: "echo".into(),
                args: json!({}),
            }),
            Frame::Done,
        ],
        vec![Frame::Text("handled".into()), Frame::Done],
    ]);
    let runtime = Runtime::builder(model)
        .tool(
            ToolSpec::new("echo", json!({"type": "object"}))
                .with_output_schema(json!({"type": "object", "required": ["value"]})),
            Echo,
        )
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = runtime.start("session", "query", "command").unwrap();
    assert_eq!(
        run.wait().await.unwrap(),
        Outcome::Completed("handled".into())
    );
    assert!(run.events().unwrap().iter().any(|event| {
        matches!(event, Event::ToolResult { output: Err(error), .. } if error == "invalid output")
    }));
}

struct SlowCounter {
    active: Arc<AtomicUsize>,
    maximum: Arc<AtomicUsize>,
}

struct PerSessionModel;

impl Model for PerSessionModel {
    fn stream(&self, request: ModelRequest, _cancel: CancellationToken) -> ModelStream {
        let has_result = request
            .history
            .iter()
            .any(|event| matches!(event, Event::ToolResult { .. }));
        let frames = if has_result {
            vec![Ok(Frame::Text("done".into())), Ok(Frame::Done)]
        } else {
            vec![
                Ok(Frame::Call(Call {
                    id: "call".into(),
                    name: "slow".into(),
                    args: json!({}),
                })),
                Ok(Frame::Done),
            ]
        };
        Box::pin(futures::stream::iter(frames))
    }
}

#[async_trait]
impl Executor for SlowCounter {
    async fn execute(
        &self,
        _action: AuthorizedAction,
        _cancel: CancellationToken,
    ) -> Result<serde_json::Value, String> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.maximum.fetch_max(active, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(30)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(json!({"ok": true}))
    }
}

#[tokio::test]
async fn per_tool_concurrency_limit_serializes_calls_across_sessions() {
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let runtime = Runtime::builder(PerSessionModel)
        .tool(
            ToolSpec::new("slow", json!({"type": "object"})).with_max_concurrency(1),
            SlowCounter {
                active: active.clone(),
                maximum: maximum.clone(),
            },
        )
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let first = runtime.start("one", "query", "one").unwrap();
    let second = runtime.start("two", "query", "two").unwrap();
    let (first, second) = tokio::join!(first.wait(), second.wait());
    assert!(matches!(first, Ok(Outcome::Completed(_))));
    assert!(matches!(second, Ok(Outcome::Completed(_))));
    assert_eq!(maximum.load(Ordering::SeqCst), 1);
}
