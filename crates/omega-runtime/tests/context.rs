use omega_core::{Call, Event, Outcome, Reply, State};
use omega_runtime::{
    ContextBudget, ContextDocument, ContextManager, Frame, LiteralContextSource, Runtime,
    ScriptedModel,
};
use serde_json::json;

#[tokio::test]
async fn active_run_rejects_changed_budget_before_inference() {
    let store = std::sync::Arc::new(omega_runtime::MemoryStore::default());
    let model = ScriptedModel::new([vec![Frame::Done]]);
    let runtime = |limit| {
        Runtime::builder(model.clone())
            .store(store.clone())
            .context(manager(limit))
            .build()
            .unwrap()
    };
    let run = runtime(10).start("s", "input", "cmd").unwrap();
    assert!(matches!(
        runtime(20).start("s", "input", "cmd"),
        Err(omega_runtime::Error::Configuration)
    ));
    assert!(model.requests().is_empty());
    assert!(matches!(run.wait().await.unwrap(), Outcome::Completed(_)));
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn default_history_reports_without_trimming_or_extra_calls() {
    let model = ScriptedModel::new([
        vec![Frame::Text("好".into()), Frame::Done],
        vec![Frame::Done],
    ]);
    let runtime = Runtime::builder(model.clone()).build().unwrap();
    runtime
        .start("s", "一", "first")
        .unwrap()
        .wait()
        .await
        .unwrap();
    let run = runtime.start("s", "二", "second").unwrap();
    run.wait().await.unwrap();
    let report = run.context_report().unwrap().unwrap();
    assert_eq!(
        (
            report.selected_events,
            report.estimated_characters,
            report.dropped_events
        ),
        (3, 3, 0)
    );
    assert_eq!(model.requests().len(), 2);
    assert_eq!(
        model.requests()[1].history,
        [
            Event::Started("一".into()),
            answer("好"),
            Event::Started("二".into())
        ]
    );
}

fn manager(limit: usize) -> ContextManager {
    ContextManager::new(ContextBudget::characters(limit))
}

#[test]
fn summary_is_optional_and_shares_the_budget() {
    let history = [
        Event::Started("旧".repeat(100)),
        answer("过去"),
        Event::Started("当前".into()),
    ];
    let summarize = |dropped: &[Event]| {
        assert_eq!(dropped.len(), 2);
        Ok("简述".to_owned())
    };
    let selected = manager(30)
        .with_summarizer(summarize)
        .select_with_report(&history)
        .unwrap();
    let [Event::Started(prompt)] = selected.events.as_slice() else {
        panic!()
    };
    assert!(prompt.contains("简述") && prompt.ends_with("当前"));
    assert_eq!(selected.report.estimated_characters, prompt.chars().count());
    assert_eq!(selected.report.dropped_events, 2);
    assert_eq!(selected.report.max_characters, 30);
    assert_eq!(selected.report.retained_ranges, vec![(2, 3)]);
    assert!(selected.report.summary_included);
    assert_eq!(
        manager(3)
            .with_summarizer(summarize)
            .select(&history)
            .unwrap(),
        history[2..]
    );
}

fn answer(text: &str) -> Event {
    Event::Assistant(Reply {
        text: text.into(),
        calls: vec![],
    })
}

#[test]
fn keeps_latest_complete_rounds_and_counts_unicode() {
    let mut history = Vec::new();
    for _ in 0..500 {
        history.extend([Event::Started("旧问题".into()), answer("回答")]);
    }
    history.extend([
        Event::Started("你好".into()),
        answer("好"),
        Event::Started("现在🦀".into()),
    ]);
    let selection = manager(6).select_with_report(&history).unwrap();
    assert_eq!(selection.events, history[1000..]);
    assert_eq!(selection.report.estimated_characters, 6);
    assert_eq!(selection.report.dropped_events, 1000);
    assert_eq!(manager(5).select(&history).unwrap(), history[1002..]);
    assert!(manager(2).select(&history).is_err());
}

#[test]
fn context_report_explains_budget_and_retained_ranges() {
    let history = [
        Event::Started("old".into()),
        answer("answer"),
        Event::Started("current".into()),
    ];
    let selection = manager(7).select_with_report(&history).unwrap();
    assert_eq!(selection.report.max_characters, 7);
    assert_eq!(selection.report.retained_ranges, vec![(2, 3)]);
    assert!(!selection.report.summary_included);
    assert_eq!(selection.report.selected_events, 1);
}

#[test]
fn literal_context_source_adds_deterministic_matches_to_current_input() {
    let source = LiteralContextSource::new(
        "workspace",
        [
            ContextDocument::new("b", "second alpha note"),
            ContextDocument::new("a", "first alpha note"),
            ContextDocument::new("c", "unrelated"),
        ],
    );
    let history = [Event::Started("alpha".into())];
    let selected = manager(120)
        .with_source(source)
        .select_with_report(&history)
        .unwrap();
    let [Event::Started(input)] = selected.events.as_slice() else {
        panic!()
    };
    assert!(input.contains("first alpha note"));
    assert!(input.contains("second alpha note"));
    assert!(!input.contains("unrelated"));
    assert_eq!(selected.report.retrieval_sources.len(), 1);
    assert_eq!(selected.report.retrieval_sources[0].matched, 2);
    assert_eq!(selected.report.retrieval_sources[0].included, 2);
}

#[test]
fn retrieval_results_share_budget_and_report_dropped_matches() {
    let source = LiteralContextSource::new(
        "workspace",
        [
            ContextDocument::new("a", "alpha one"),
            ContextDocument::new("b", "alpha two"),
        ],
    );
    let selected = manager(45)
        .with_source(source)
        .select_with_report(&[Event::Started("alpha".into())])
        .unwrap();
    assert!(selected.report.estimated_characters <= 45);
    assert_eq!(selected.report.retrieval_sources[0].matched, 2);
    assert_eq!(selected.report.retrieval_sources[0].included, 1);
    assert_eq!(selected.report.retrieval_sources[0].dropped, 1);
}

#[test]
fn retrieval_is_read_only_and_empty_queries_have_no_extra_context() {
    let source = LiteralContextSource::new("workspace", [ContextDocument::new("a", "alpha")]);
    let selected = manager(30)
        .with_source(source)
        .select_with_report(&[Event::Started("   ".into())])
        .unwrap();
    assert_eq!(selected.events, [Event::Started("   ".into())]);
    assert_eq!(selected.report.retrieval_sources[0].matched, 0);
    assert_eq!(selected.report.retrieval_sources[0].included, 0);
}

#[test]
fn retains_current_input_and_atomic_multi_call_batch() {
    let mut history = vec![
        Event::Started("当前".into()),
        answer("older"),
        Event::Assistant(Reply {
            text: String::new(),
            calls: ["a", "b"]
                .map(|id| Call {
                    id: id.into(),
                    name: "x".into(),
                    args: json!({}),
                })
                .to_vec(),
        }),
    ];
    for id in ["a", "b"] {
        history.push(Event::ToolResult {
            id: id.into(),
            output: Ok(json!(1)),
        });
    }
    let selected = manager(14).select(&history).unwrap();
    assert_eq!(selected[0], history[0]);
    assert_eq!(selected[1..], history[2..]);
    assert!(State::replay(&selected).unwrap().pending().is_none());
    assert!(manager(13).select(&history).is_err());
    assert!(manager(100).select(&history[..4]).is_err());
    history.swap(3, 4);
    assert!(manager(100).select(&history).is_err());
}

#[tokio::test]
async fn over_budget_never_starts_inference() {
    let model = ScriptedModel::new([vec![Frame::Done]]);
    let runtime = Runtime::builder(model.clone())
        .context(manager(1))
        .build()
        .unwrap();
    let run = runtime.start("s", "超限", "cmd").unwrap();
    assert!(
        matches!(run.wait().await.unwrap(), Outcome::Failed(reason) if reason.contains("context budget"))
    );
    assert!(model.requests().is_empty());
}
