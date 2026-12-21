use omega::*;

struct SingleTurn;
impl RunLogic for SingleTurn {
    fn decide(&self, state: &State) -> Decision {
        if state.turns() == 0 {
            Decision::Infer
        } else if state.pending().is_some() {
            Decision::ExecuteNext
        } else {
            Decision::Finish(Outcome::Completed("checked".into()))
        }
    }
}

#[tokio::test]
async fn custom_logic_cannot_bypass_validation_or_policy() {
    let invalid = Call {
        id: "bad".into(),
        name: "order".into(),
        args: json!({"id":"wrong"}),
    };
    let model = ScriptedModel::new([vec![Frame::Call(invalid), lookup(), Frame::Done]]);
    let count = Arc::new(AtomicUsize::new(0));
    let runtime = orders(model.clone(), count.clone())
        .logic(SingleTurn)
        .build()
        .unwrap();
    let run = runtime.start("session", "query", "cmd").unwrap();
    assert_eq!(
        run.wait().await.unwrap(),
        Outcome::Completed("checked".into())
    );
    assert!(matches!(run.read_after(2).unwrap().as_slice(),[
        Event::ToolResult{output:Err(first),..},Event::ToolResult{output:Err(second),..},Event::Ended(_)
    ] if first=="invalid arguments" && second=="denied"));
    assert_eq!(model.requests().len(), 1);
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn session_retains_all_completed_runs() {
    let model = ScriptedModel::new((0..3).map(|_| vec![Frame::Text("ok".into()), Frame::Done]));
    let runtime = Runtime::builder(model.clone()).build().unwrap();
    for command in ["first", "second", "third"] {
        runtime
            .start("session", command, command)
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    assert_eq!(model.requests()[2].history.len(), 5);
}

struct Pending;
impl Model for Pending {
    fn stream(&self, _request: ModelRequest, _cancel: CancellationToken) -> ModelStream {
        Box::pin(futures::stream::pending())
    }
}

#[tokio::test]
async fn cancellation_unlocks_session_and_notifies_observers() {
    let runtime = Runtime::builder(Pending).build().unwrap();
    let run = runtime.start("session", "query", "first").unwrap();
    let mut progress = run.subscribe();
    assert!(matches!(
        runtime.start("session", "query", "second"),
        Err(Error::Busy)
    ));
    assert!(matches!(
        runtime.start("session", "other", "first"),
        Err(Error::CommandConflict)
    ));
    tokio::task::yield_now().await;
    run.cancel();
    assert_eq!(run.wait().await.unwrap(), Outcome::Cancelled);
    progress.changed().await.unwrap();
    assert_eq!(
        run.read_after(1).unwrap(),
        vec![Event::Ended(Outcome::Cancelled)]
    );
    let next = runtime.start("session", "query", "second").unwrap();
    next.cancel();
    assert_eq!(next.wait().await.unwrap(), Outcome::Cancelled);
}

proptest::proptest! {
    #[test]
    fn replay_has_no_external_effects(prefix in 0usize..=5, repetitions in 1usize..12){
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
            let model=ScriptedModel::new([vec![lookup(),Frame::Done],vec![Frame::Text("ok".into()),Frame::Done]]);
            let count=Arc::new(AtomicUsize::new(0));
            let runtime=orders(model.clone(),count.clone()).policy(|_:&Call|true).build().unwrap();
            let run=runtime.start("customer","query","cmd").unwrap();
            run.wait().await.unwrap();
            let events=run.events().unwrap();
            for _ in 0..repetitions { State::replay(&events[..prefix]).unwrap(); }
            assert_eq!(model.requests().len(),2);
            assert_eq!(count.load(Ordering::SeqCst),1);
        });
    }
}
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn lookup() -> Frame {
    Frame::Call(Call {
        id: "a".into(),
        name: "order".into(),
        args: json!({"id":42}),
    })
}

struct Orders(Arc<AtomicUsize>);

#[async_trait]
impl Executor for Orders {
    async fn execute(
        &self,
        action: AuthorizedAction,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        assert!(!cancel.is_cancelled());
        assert_eq!(action.call().args["id"], 42);
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(json!("shipped"))
    }
}

fn orders(model: impl Model + 'static, count: Arc<AtomicUsize>) -> Builder {
    Runtime::builder(model).tool(
        ToolSpec::new(
            "order",
            json!({"type":"object","required":["id"],"properties":{"id":{"type":"integer"}}}),
        ),
        Orders(count),
    )
}

#[tokio::test]
async fn order_round_trip_and_replay() {
    let model = ScriptedModel::new([
        vec![lookup(), Frame::Done],
        vec![Frame::Text("shipped".into()), Frame::Done],
    ]);
    let count = Arc::new(AtomicUsize::new(0));
    let runtime = orders(model.clone(), count.clone())
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let run = runtime.start("customer", "query", "cmd").unwrap();
    assert_eq!(
        run.wait().await.unwrap(),
        Outcome::Completed("shipped".into())
    );
    let events = run.events().unwrap();
    assert_eq!(events.len(), 5);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Ended(_)))
            .count(),
        1
    );
    assert!(
        matches!(model.requests()[1].history.last(),Some(Event::ToolResult{id,output:Ok(value)}) if id=="a" && value=="shipped")
    );
    assert_eq!(
        runtime
            .start("customer", "query", "cmd")
            .unwrap()
            .events()
            .unwrap(),
        events
    );
    for end in 0..=events.len() {
        State::replay(&events[..end]).unwrap();
    }
    assert_eq!(model.requests().len(), 2);
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn incomplete_or_duplicate_call_never_executes() {
    for frames in [vec![lookup()], vec![lookup(), lookup(), Frame::Done]] {
        let count = Arc::new(AtomicUsize::new(0));
        let runtime = orders(ScriptedModel::new([frames]), count.clone())
            .policy(|_: &Call| true)
            .build()
            .unwrap();
        let run = runtime.start("session", "query", "cmd").unwrap();
        assert!(matches!(run.wait().await.unwrap(), Outcome::Failed(_)));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn denied_by_default_and_budget_stops_loop() {
    let count = Arc::new(AtomicUsize::new(0));
    let runtime = orders(
        ScriptedModel::new([vec![lookup(), Frame::Done]]),
        count.clone(),
    )
    .limits(1, 1)
    .build()
    .unwrap();
    let run = runtime.start("session", "query", "cmd").unwrap();
    assert!(matches!(run.wait().await.unwrap(), Outcome::Failed(_)));
    assert!(
        matches!(&run.events().unwrap()[2],Event::ToolResult{output:Err(reason),..} if reason=="denied")
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
}
