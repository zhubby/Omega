use omega::*;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::Notify;
struct Dummy(Arc<Notify>, Arc<Notify>, Arc<AtomicUsize>);
#[async_trait]
impl Executor for Dummy {
    async fn execute(&self, _: AuthorizedAction, _: CancellationToken) -> Result<Value, String> {
        if self.2.fetch_add(1, Ordering::SeqCst) == 0 {
            self.0.notify_one();
            self.1.notified().await;
        }
        Ok(json!(true))
    }
}
async fn approve(r: &RunHandle) -> Ticket {
    let mut s = r.subscribe();
    loop {
        if let Phase::Waiting(ticket) = r.phase().unwrap() {
            assert!(!ticket.is_expired());
            r.resolve(&ticket.key, "owner", true).unwrap();
            return ticket;
        }
        s.changed().await.unwrap();
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let n = Arc::new(AtomicUsize::new(0));
    let req = vec![
        Frame::Call(Call {
            id: "e".into(),
            name: "dummy".into(),
            args: json!({}),
        }),
        Frame::Done,
    ];
    let done = vec![Frame::Text("ok".into()), Frame::Done];
    let rt = Runtime::builder(ScriptedModel::new([req.clone(), req, done.clone(), done]))
        .policy(|_: &Call| true)
        .approval("owner", 2)
        .tool(
            ToolSpec::new("dummy", json!({})).with_max_concurrency(1),
            Dummy(started.clone(), release.clone(), n.clone()),
        )
        .build()
        .unwrap();
    let a = rt.start("a", "x", "1").unwrap();
    approve(&a).await;
    started.notified().await;
    let b = rt.start("b", "x", "2").unwrap();
    let t = approve(&b).await;
    while !t.is_expired() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!(
        "before release, second approval expired={}, phase={}, total calls={}",
        t.is_expired(),
        b.phase().unwrap().as_str(),
        n.load(Ordering::SeqCst)
    );
    release.notify_one();
    let (first, second) = tokio::join!(a.wait(), b.wait());
    assert!(matches!(first.unwrap(), Outcome::Completed(_)));
    assert!(matches!(second.unwrap(), Outcome::Completed(_)));
    assert_eq!(n.load(Ordering::SeqCst), 1);
    assert!(b.events().unwrap().iter().any(|e| matches!(e, Event::ToolResult { output: Err(_), .. })));
    println!(
        "after release, total calls={}, second result={:?}",
        n.load(Ordering::SeqCst),
        b.events()
            .unwrap()
            .iter()
            .find(|e| matches!(e, Event::ToolResult { .. }))
    );
}
