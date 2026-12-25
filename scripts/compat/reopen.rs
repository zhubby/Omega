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
    let rt = Runtime::builder(ScriptedModel::new([
        vec![
            Frame::Call(Call {
                id: "e".into(),
                name: "echo".into(),
                args: json!({}),
            }),
            Frame::Done,
        ],
        vec![Frame::Text("ok".into()), Frame::Done],
    ]))
    .store(Arc::new(omega_sqlite::SqliteStore::open(path).unwrap()))
    .policy(|_: &Call| true)
    .approval("owner", 3600)
    .tool(ToolSpec::new("echo", json!({})), Echo)
    .build()
    .unwrap();
    let r = match rt.start("job", "same", "1") {
        Ok(r) => r,
        Err(e) => {
            println!("start error {e:?}");
            return;
        }
    };
    let mut s = r.subscribe();
    while !matches!(r.phase().unwrap(), Phase::Waiting(_)) {
        s.changed().await.unwrap();
    }
    println!("phase={}", r.phase().unwrap().as_str());
}
