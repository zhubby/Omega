use futures::stream;
use omega_core::{Call, Event, Outcome};
use omega_runtime::*;
use serde_json::{Value, json};

struct Routing;
impl Model for Routing {
    fn stream(&self, request: ModelRequest, _: CancellationToken) -> ModelStream {
        let Event::Started(input) = &request.history[0] else {
            panic!()
        };
        match input.as_str() {
            "hold" => Box::pin(stream::pending()),
            "fail" => Box::pin(stream::iter([Err("child failed".into())])),
            "attack" if request.history.len() == 1 => Box::pin(stream::iter([
                Ok(Frame::Call(Call {
                    id: "call".into(),
                    name: "write".into(),
                    args: json!({}),
                })),
                Ok(Frame::Done),
            ])),
            _ => {
                let names = request
                    .tools
                    .iter()
                    .map(|tool| tool.name.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                Box::pin(stream::iter([
                    Ok(Frame::Text(format!("{input}:{names}"))),
                    Ok(Frame::Done),
                ]))
            }
        }
    }
}

struct Forbidden;

struct Uncertain;
#[async_trait]
impl Executor for Uncertain {
    fn uncertain(&self, _: &str) -> bool {
        true
    }
    async fn execute(&self, _: AuthorizedAction, _: CancellationToken) -> Result<Value, String> {
        Err("external effect must be checked".into())
    }
}

#[tokio::test]
async fn parent_cancellation_cannot_discard_child_reconciliation() {
    let runtime = Runtime::builder(Routing)
        .tool(ToolSpec::new("write", json!({})), Uncertain)
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let parent = runtime.start("s", "hold", "main").unwrap();
    let child = runtime
        .start_child(
            &parent,
            Subtask::new("edit", "attack", 2, 1).allow_tool("write"),
        )
        .unwrap();
    let mut updates = child.subscribe();
    let ticket = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Phase::Reconcile(ticket) = child.phase().unwrap() {
                break ticket;
            }
            updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(
        parent.try_cancel().is_err(),
        "cannot cancel an unresolved child effect"
    );
    assert!(
        child.try_cancel().is_err(),
        "must keep the child reconcilable"
    );
    child
        .reconcile(&ticket.key, "host", Ok(json!("verified")))
        .unwrap();
    parent.try_cancel().unwrap();
    assert_eq!(parent.wait().await.unwrap(), Outcome::Cancelled);
    assert_eq!(child.wait().await.unwrap(), Outcome::Cancelled);
}

#[tokio::test]
async fn inherited_cancel_closes_pending_approval_immediately() {
    let runtime = Runtime::builder(Routing)
        .tool(ToolSpec::new("write", json!({})), Forbidden)
        .policy(|_: &Call| true)
        .approval("owner", 60)
        .build()
        .unwrap();
    let parent = runtime.start("s", "hold", "main").unwrap();
    let child = runtime
        .start_child(
            &parent,
            Subtask::new("a", "attack", 2, 1).allow_tool("write"),
        )
        .unwrap();
    let mut updates = child.subscribe();
    let ticket = loop {
        if let Phase::Waiting(ticket) = child.phase().unwrap() {
            break ticket;
        }
        updates.changed().await.unwrap();
    };
    parent.try_cancel().unwrap();
    assert_eq!(child.resolve(&ticket.key, "owner", true), Err(Error::Stale));
    assert_eq!(child.status().unwrap(), RunStatus::Cancelling);
    assert_eq!(parent.wait().await.unwrap(), Outcome::Cancelled);
    assert_eq!(parent.child_results().unwrap()["a"], Outcome::Cancelled);
}

#[tokio::test]
async fn competing_siblings_cannot_spend_the_same_call() {
    let runtime = Runtime::builder(Routing).limits(8, 1).build().unwrap();
    let parent = runtime.start("s", "hold", "main").unwrap();
    let barrier = std::sync::Barrier::new(2);
    let host = tokio::runtime::Handle::current();
    std::thread::scope(|scope| {
        let start = |name| {
            let _guard = host.enter();
            barrier.wait();
            runtime.start_child(&parent, Subtask::new(name, "hold", 1, 1))
        };
        let first = scope.spawn(move || start("first"));
        let second = scope.spawn(move || start("second"));
        let results = [first.join().unwrap(), second.join().unwrap()];
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(
            results
                .iter()
                .any(|result| matches!(result, Err(Error::SubtaskBudget)))
        );
    });
    assert_eq!(parent.child_commands().unwrap().len(), 1);
    parent.cancel();
    assert_eq!(parent.wait().await.unwrap(), Outcome::Cancelled);
}
#[async_trait]
impl Executor for Forbidden {
    async fn execute(&self, _: AuthorizedAction, _: CancellationToken) -> Result<Value, String> {
        panic!("child escaped its tool scope")
    }
}

#[tokio::test]
async fn isolated_children_join_without_overwriting_parent_outcome() {
    let runtime = Runtime::builder(Routing)
        .tool(ToolSpec::new("write", json!({})), Forbidden)
        .policy(|_: &Call| true)
        .build()
        .unwrap();
    let parent = runtime.start("s", "root", "main").unwrap();
    let spec = Subtask::new("one", "attack", 2, 1);
    let child = runtime.start_child(&parent, spec.clone()).unwrap();
    assert_eq!(child.parent_id(), Some(parent.run_id()));
    assert_eq!(
        runtime.start_child(&parent, spec).unwrap().run_id(),
        child.run_id()
    );
    assert!(matches!(
        runtime.start_child(&parent, Subtask::new("one", "changed", 2, 1)),
        Err(Error::CommandConflict)
    ));
    let failed = runtime
        .start_child(&parent, Subtask::new("two", "fail", 1, 0))
        .unwrap();
    assert_eq!(
        parent.wait().await.unwrap(),
        Outcome::Completed("root:write".into())
    );
    assert_eq!(
        child.wait().await.unwrap(),
        Outcome::Completed("attack:".into())
    );
    assert!(matches!(failed.wait().await.unwrap(), Outcome::Failed(_)));
    assert_eq!(parent.child_results().unwrap().len(), 2);
    assert_eq!(
        parent
            .runtime_events(0)
            .unwrap()
            .iter()
            .filter(|event| matches!(event, RuntimeEvent::ChildStarted { .. }))
            .count(),
        2
    );
    assert!(matches!(
        runtime.start_child(&parent, Subtask::new("late", "query", 1, 0)),
        Err(Error::Stale)
    ));

    let report = parent.subtask_report().unwrap();
    assert_eq!(report.command, "main");
    assert_eq!(report.depth, 0);
    assert_eq!(report.used.turns, 1);
    assert_eq!(report.children.len(), 2);
    assert_eq!(report.children[0].command, "one");
    assert_eq!(report.children[0].depth, 1);
    assert_eq!(report.children[0].limits.turns, 2);
    assert_eq!(report.children[0].used.turns, 2);
    assert!(report.children[0].terminal);
    assert!(report.children[0].outcome.is_some());
}

#[tokio::test]
async fn recursive_cancel_depth_scope_and_concurrency() {
    let runtime = Runtime::builder(Routing)
        .subtask_limits(1, 2)
        .tool(ToolSpec::new("write", json!({})), Forbidden)
        .build()
        .unwrap();
    let parent = runtime.start("s", "hold", "main").unwrap();
    let child = runtime
        .start_child(&parent, Subtask::new("a", "hold", 4, 1))
        .unwrap();
    assert!(matches!(
        runtime.start_child(&parent, Subtask::new("b", "hold", 1, 0)),
        Err(Error::Busy)
    ));
    assert!(matches!(
        runtime.start_child(&child, Subtask::new("x", "hold", 1, 1).allow_tool("write")),
        Err(Error::SubtaskScope)
    ));
    let grandchild = runtime
        .start_child(&child, Subtask::new("c", "hold", 2, 0))
        .unwrap();
    assert!(matches!(
        runtime.start_child(&grandchild, Subtask::new("d", "hold", 1, 0)),
        Err(Error::SubtaskDepth)
    ));
    let other = Runtime::builder(Routing).build().unwrap();
    assert!(matches!(
        other.start_child(&parent, Subtask::new("e", "hold", 1, 0)),
        Err(Error::SubtaskScope)
    ));
    parent.try_cancel().unwrap();
    for handle in [parent, child, grandchild] {
        assert_eq!(handle.wait().await.unwrap(), Outcome::Cancelled);
    }
}

#[tokio::test]
async fn reservations_are_not_reclaimed_or_double_charged() {
    let runtime = Runtime::builder(Routing).limits(3, 2).build().unwrap();
    let parent = runtime.start("s", "hold", "main").unwrap();
    let mut updates = parent.subscribe();
    while parent.context_report().unwrap().is_none() {
        updates.changed().await.unwrap();
    }
    let child = runtime
        .start_child(&parent, Subtask::new("a", "hold", 2, 2))
        .unwrap();
    let report = parent.subtask_report().unwrap();
    assert_eq!(report.used, SubtaskBudget { turns: 1, calls: 0 });
    assert_eq!(report.remaining, SubtaskBudget { turns: 0, calls: 0 });
    child.try_cancel().unwrap();
    assert_eq!(child.wait().await.unwrap(), Outcome::Cancelled);
    assert_eq!(parent.subtask_report().unwrap().remaining, report.remaining);
    assert!(matches!(
        runtime.start_child(&parent, Subtask::new("b", "hold", 1, 0)),
        Err(Error::SubtaskBudget)
    ));
    assert_eq!(parent.status().unwrap(), RunStatus::Running);
    parent.cancel();
    assert_eq!(parent.wait().await.unwrap(), Outcome::Cancelled);
}

#[tokio::test]
async fn released_children_reopen_without_running_or_reserving_twice() {
    let runtime = Runtime::builder(Routing).build().unwrap();
    let parent = runtime.start("s", "hold", "parent").unwrap();
    let spec = Subtask::new("child", "hello", 1, 0);
    let child = runtime.start_child(&parent, spec.clone()).unwrap();
    let id = child.run_id().clone();
    let outcome = child.wait().await.unwrap();
    let report = parent.subtask_report().unwrap();
    drop(child);
    let replay = runtime.child(&parent, "child").unwrap();
    assert_eq!(replay.run_id(), &id);
    assert_eq!(replay.wait().await.unwrap(), outcome);
    drop(replay);
    assert!(matches!(
        runtime.start_child(&parent, Subtask::new("child", "hello", 2, 0)),
        Err(Error::CommandConflict)
    ));
    assert_eq!(runtime.start_child(&parent, spec).unwrap().run_id(), &id);
    assert_eq!(parent.subtask_report().unwrap(), report);
    parent.try_cancel().unwrap();
    parent.wait().await.unwrap();
    drop(parent);
    let parent = runtime.start("s", "hold", "parent").unwrap();
    assert_eq!(runtime.child(&parent, "child").unwrap().run_id(), &id);
}
