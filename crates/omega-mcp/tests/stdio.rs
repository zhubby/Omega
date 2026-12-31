use omega::*;
use omega_mcp::Mcp;
use serde_json::json;
use std::sync::Arc;

#[test]
fn approval_survives_host_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut key = String::new();
    for initial in [true, false] {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let store = omega_jsonl::JsonlStore::open(dir.path().join("sessions")).unwrap();
                let model = if initial {
                    script()
                } else {
                    ScriptedModel::new([vec![Frame::Text("ok".into()), Frame::Done]])
                };
                let runtime = connect("ok")
                    .await
                    .unwrap()
                    .register(Runtime::builder(model))
                    .approval("host", 60)
                    .policy(|_: &Call| true)
                    .store(Arc::new(store))
                    .build()
                    .unwrap();
                let run = runtime.start("s", "query", "c").unwrap();
                let mut updates = run.subscribe();
                loop {
                    if let Phase::Waiting(ticket) = run.phase().unwrap() {
                        if initial {
                            key = ticket.key;
                            return;
                        }
                        assert_eq!(ticket.key, key);
                        run.resolve(&key, "host", true).unwrap();
                        break;
                    }
                    updates.changed().await.unwrap();
                }
                assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
                assert!(matches!(
                    &run.events().unwrap()[2],
                    Event::ToolResult { output: Ok(_), .. }
                ));
            });
    }
}

async fn connect(mode: &str) -> Result<Mcp, String> {
    Mcp::connect(
        "shop",
        "python3",
        &[
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixture.py"),
            mode,
        ],
    )
    .await
}
fn script() -> ScriptedModel {
    let call = Call {
        id: "a".into(),
        name: "shop__order".into(),
        args: json!({}),
    };
    ScriptedModel::new([
        vec![Frame::Call(call), Frame::Done],
        vec![Frame::Text("ok".into()), Frame::Done],
    ])
}
#[tokio::test]
async fn catalog_and_transport() {
    assert!(connect("duplicate").await.is_err());
    for mode in ["ok", "metadata-only", "change", "disconnect"] {
        let client = connect(mode).await.unwrap();
        let runtime = client
            .register(Runtime::builder(script()))
            .policy(|_: &Call| true)
            .build()
            .unwrap();
        let run = runtime.start("s", "query", "c").unwrap();
        let observer = run.subscribe();
        drop(observer);
        if mode == "disconnect" {
            let mut updates = run.subscribe();
            loop {
                if let Phase::Reconcile(ticket) = run.phase().unwrap() {
                    run.reconcile(&ticket.key, "host", Err("unconfirmed".into()))
                        .unwrap();
                    break;
                }
                assert!(!matches!(
                    run.events().unwrap().last(),
                    Some(Event::Ended(_))
                ));
                updates.changed().await.unwrap();
            }
        }
        assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
        let events = run.events().unwrap();
        let Event::ToolResult { output, .. } = &events[2] else {
            panic!("{events:?}")
        };
        match mode {
            "ok" => assert_eq!(output.as_ref().unwrap()[0]["text"], "shipped"),
            "metadata-only" => assert_eq!(output.as_ref().unwrap(), &json!([])),
            "change" => assert!(output.as_ref().unwrap_err().contains("changed")),
            _ => assert!(output.is_err()),
        }
    }
}
