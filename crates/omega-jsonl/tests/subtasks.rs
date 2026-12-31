use omega::*;
use omega_jsonl::JsonlStore;
use serde_json::{Value, json};
use std::sync::Arc;

struct Never;
struct RoutedModel {
    root: ScriptedModel,
    child: ScriptedModel,
}
impl Model for RoutedModel {
    fn stream(&self, request: ModelRequest, cancel: CancellationToken) -> ModelStream {
        if request.history.first() == Some(&Event::Started("root".into())) {
            self.root.stream(request, cancel)
        } else {
            self.child.stream(request, cancel)
        }
    }
}
#[async_trait]
impl Executor for Never {
    async fn execute(&self, _: AuthorizedAction, _: CancellationToken) -> Result<Value, String> {
        panic!("approval must not be bypassed")
    }
}

#[test]
fn reopen_while_joining_preserves_ticket_and_parent_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut saved = None;
    for attempt in 0..3 {
        let host = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        host.block_on(async {
            let model = ScriptedModel::new([vec![Frame::Text("parent".into()), Frame::Done]]);
            let child_model = ScriptedModel::new([vec![Frame::Call(Call { id:"c".into(), name:"write".into(), args:json!({}) }), Frame::Done]]);
            let runtime = Runtime::builder(RoutedModel { root: model.clone(), child: child_model.clone() }).store(Arc::new(JsonlStore::open(dir.path().join("sessions")).unwrap()))
                .tool(ToolSpec::new("write", json!({})), Never).policy(|_: &Call| true).approval("user", 600).build().unwrap();
            let root = runtime.start("s", "root", "main").unwrap();
            if attempt == 0 {
                let child = runtime.start_child(&root, Subtask::new("a", "child", 2, 1).allow_tool("write")).unwrap();
                let mut updates = root.subscribe();
                loop {
                    if let Phase::Waiting(ticket) = child.phase().unwrap() && root.status().unwrap() == RunStatus::WaitingChildren {
                        saved = Some((child.run_id().clone(), ticket.key));
                        break;
                    }
                    tokio::time::timeout(std::time::Duration::from_secs(2), updates.changed()).await.expect("waiting for child approval").unwrap();
                }
            } else {
                let child = runtime.child(&root, "a").unwrap();
                let (id, key) = saved.as_ref().unwrap();
                assert_eq!(child.run_id(), id);
                if attempt == 1 {
                    assert!(matches!(child.phase().unwrap(), Phase::Waiting(ticket) if &ticket.key == key));
                    child.cancel();
                }
                assert_eq!(root.wait().await.unwrap(), Outcome::Completed("parent".into()));
                assert_eq!(root.child_results().unwrap()["a"], Outcome::Cancelled);
                assert!(model.requests().is_empty());
                assert!(child_model.requests().is_empty());
            }
        });
    }
}
