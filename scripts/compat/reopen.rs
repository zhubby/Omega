use omega::*;
use serde_json::{Value, json};
use std::sync::Arc;

struct Echo;

#[async_trait]
impl Executor for Echo {
    async fn execute(&self, _: AuthorizedAction, _: CancellationToken) -> Result<Value, String> {
        Ok(json!("ok"))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let path = std::env::args().nth(1).unwrap();
    #[cfg(feature = "legacy")]
    let store = Arc::new(MemoryStore::default());
    #[cfg(not(feature = "legacy"))]
    let store = {
        let store = Arc::new(omega_jsonl::JsonlStore::open(path).unwrap());
        if let Some(input) = std::env::args().nth(2) {
            // Transfer the v1 SDK's public Session, including its original ticket.
            // The receiving store assigns revision one to a new session.
            let mut session: Session =
                serde_json::from_slice(&std::fs::read(input).unwrap()).unwrap();
            session.revision = 1;
            store.commit("job", &session).unwrap();
        }
        store
    };
    let original = store.load("job").unwrap();
    let model = ScriptedModel::new([
        vec![
            Frame::Call(Call {
                id: "e".into(),
                name: "echo".into(),
                args: json!({}),
            }),
            Frame::Done,
        ],
        vec![Frame::Text("ok".into()), Frame::Done],
    ]);
    let rt = Runtime::builder(model.clone())
        .store(store.clone())
        .policy(|_: &Call| true)
        .approval("owner", 3600)
        .tool(ToolSpec::new("echo", json!({})), Echo)
        .build()
        .unwrap();
    let r = rt.start("job", "same", "1").unwrap();
    let mut s = r.subscribe();
    while !matches!(r.phase().unwrap(), Phase::Waiting(_)) {
        s.changed().await.unwrap();
    }
    if let Some(record) = original.runs.last() {
        assert_eq!(record.phase, r.phase().unwrap());
        assert!(model.requests().is_empty());
    }
    #[cfg(feature = "legacy")]
    std::fs::write(
        path,
        serde_json::to_vec(&store.load("job").unwrap()).unwrap(),
    )
    .unwrap();
    println!("phase={}", r.phase().unwrap().as_str());
}
