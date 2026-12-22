use omega_core::{Call, Event, Outcome};
use omega_runtime::*;
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path, sync::Arc};

fn write(root: &Path, folder: &str, name: &str, body: &str) {
    fs::create_dir_all(root.join(folder)).unwrap();
    fs::write(
        root.join(folder).join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: Review orders\nallowed-tools: [\"read\"]\n---\n{body}"
        ),
    )
    .unwrap();
}

#[test]
fn discovery_is_lazy_and_rejects_ambiguity() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "one", "review", "");
    let catalog = SkillCatalog::discover(dir.path()).unwrap();
    assert_eq!(catalog.list().next().unwrap().name, "review");
    assert!(catalog.load("review").is_err());
    assert!(catalog.load("../one").is_err());
    write(dir.path(), "one", "other", "changed");
    assert!(catalog.load("review").is_err());
    write(dir.path(), "two", "other", "duplicate");
    assert!(SkillCatalog::discover(dir.path()).is_err());
}

#[cfg(unix)]
#[test]
fn refuses_symlink_substitution_after_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(dir.path(), "one", "review", "original");
    write(outside.path(), "one", "review", "outside");
    let catalog = SkillCatalog::discover(dir.path()).unwrap();
    let file = dir.path().join("one/SKILL.md");
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(outside.path().join("one/SKILL.md"), file).unwrap();
    assert!(catalog.load("review").is_err());
    assert!(SkillCatalog::discover(dir.path()).is_err());
}

struct Forbidden;

#[tokio::test]
async fn multiple_skills_intersect_tools_and_reject_malformed_permissions() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "one", "review", "first");
    write(dir.path(), "two", "audit", "second");
    let path = dir.path().join("two/SKILL.md");
    let source = fs::read_to_string(&path).unwrap();
    fs::write(&path, source.replace("[\"read\"]", "*")).unwrap();
    assert!(SkillCatalog::discover(dir.path()).is_err());
    fs::write(&path, source.replace("read", "write")).unwrap();
    let catalog = SkillCatalog::discover(dir.path()).unwrap();
    let model = ScriptedModel::new([vec![Frame::Done]]);
    let runtime = Runtime::builder(model.clone())
        .skill(catalog.load("review").unwrap())
        .skill(catalog.load("audit").unwrap())
        .tool(ToolSpec::new("read", json!({})), Forbidden)
        .tool(ToolSpec::new("write", json!({})), Forbidden)
        .build()
        .unwrap();
    runtime
        .start("s", "query", "cmd")
        .unwrap()
        .wait()
        .await
        .unwrap();
    let requests = model.requests();
    assert!(requests[0].tools.is_empty());
    let Event::Started(input) = &requests[0].history[0] else {
        panic!()
    };
    assert!(input.find("first").unwrap() < input.find("second").unwrap());
}

#[tokio::test]
async fn context_report_explains_enabled_skill_order_and_permissions() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "one", "review", "first");
    write(dir.path(), "two", "audit", "second");
    let catalog = SkillCatalog::discover(dir.path()).unwrap();
    let model = ScriptedModel::new([vec![Frame::Done]]);
    let run = Runtime::builder(model)
        .skill(catalog.load("review").unwrap())
        .skill(catalog.load("audit").unwrap())
        .build()
        .unwrap()
        .start("s", "query", "cmd")
        .unwrap();
    run.wait().await.unwrap();
    let report = run.context_report().unwrap().unwrap();
    assert_eq!(report.skills.len(), 2);
    assert_eq!(report.skills[0].name, "review");
    assert_eq!(report.skills[0].order, 0);
    assert_eq!(report.skills[0].description, "Review orders");
    assert_eq!(
        report.skills[0].allowed_tools,
        Some(BTreeSet::from(["read".to_owned()]))
    );
    assert_eq!(report.skills[1].name, "audit");
    assert_eq!(report.skills[1].order, 1);
    assert_eq!(report.skills[0].digest.len(), 64);
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(json["skills"][0]["name"], "review");
}

#[async_trait]
impl Executor for Forbidden {
    async fn execute(&self, _: AuthorizedAction, _: CancellationToken) -> Result<Value, String> {
        panic!("unauthorized tool ran")
    }
}

#[tokio::test]
async fn skills_narrow_host_tools_and_only_modify_model_input() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "one", "review", "Check first");
    let catalog = SkillCatalog::discover(dir.path()).unwrap();
    let model = ScriptedModel::new([
        vec![
            Frame::Call(Call {
                id: "1".into(),
                name: "write".into(),
                args: json!({}),
            }),
            Frame::Call(Call {
                id: "2".into(),
                name: "read".into(),
                args: json!({}),
            }),
            Frame::Done,
        ],
        vec![Frame::Done],
    ]);
    let runtime = Runtime::builder(model.clone())
        .skill(catalog.load("review").unwrap())
        .tool(ToolSpec::new("read", json!({})), Forbidden)
        .tool(ToolSpec::new("write", json!({})), Forbidden)
        .policy(|call: &Call| call.name == "write")
        .build()
        .unwrap();
    let run = runtime.start("s", "query", "cmd").unwrap();
    assert!(matches!(run.wait().await.unwrap(), Outcome::Completed(_)));
    assert_eq!(run.events().unwrap()[0], Event::Started("query".into()));
    assert_eq!(model.requests().len(), 2);
    for request in model.requests() {
        assert_eq!(request.tools.len(), 1);
        assert_eq!(request.tools[0].name, "read");
        assert!(
            matches!(&request.history[0], Event::Started(text) if text.matches("Check first").count() == 1 && text.ends_with("query"))
        );
    }
}

#[tokio::test]
async fn retrieval_uses_the_original_query_with_skills_enabled() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "one", "review", "Review carefully");
    let catalog = SkillCatalog::discover(dir.path()).unwrap();
    let model = ScriptedModel::new([vec![Frame::Done]]);
    let context = ContextManager::new(ContextBudget::characters(200)).with_source(
        LiteralContextSource::new("orders", [ContextDocument::new("1", "alpha shipped")]),
    );
    let runtime = Runtime::builder(model.clone())
        .skill(catalog.load("review").unwrap())
        .context(context)
        .build()
        .unwrap();
    let run = runtime.start("s", "alpha", "cmd").unwrap();
    assert!(matches!(run.wait().await.unwrap(), Outcome::Completed(_)));
    let requests = model.requests();
    let Event::Started(input) = &requests[0].history[0] else {
        panic!("missing user input")
    };
    assert!(input.contains("Review carefully"));
    assert!(input.contains("alpha shipped"));
    assert_eq!(run.events().unwrap()[0], Event::Started("alpha".into()));
    let report = run.context_report().unwrap().unwrap();
    assert_eq!(report.estimated_characters, input.chars().count());
    assert_eq!(report.retrieval_sources[0].included, 1);
}

#[tokio::test]
async fn instructions_count_toward_budget_and_pin_active_configuration() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "one", "review", "original");
    let catalog = SkillCatalog::discover(dir.path()).unwrap();
    let store = Arc::new(MemoryStore::default());
    let model = ScriptedModel::new([vec![Frame::Done]]);
    let build = || {
        Runtime::builder(model.clone())
            .store(store.clone())
            .skill(catalog.load("review").unwrap())
            .context(ContextManager::new(ContextBudget::characters(5)))
            .build()
            .unwrap()
    };
    let run = build().start("s", "query", "cmd").unwrap();
    write(dir.path(), "one", "review", "modified");
    assert!(matches!(
        build().start("s", "query", "cmd"),
        Err(Error::Configuration)
    ));
    assert!(
        matches!(run.wait().await.unwrap(), Outcome::Failed(reason) if reason.contains("context budget"))
    );
    assert!(model.requests().is_empty());
}
