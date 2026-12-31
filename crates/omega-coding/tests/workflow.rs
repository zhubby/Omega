#![cfg(unix)]

//! Exercise the actual JSONL command boundary, including a fresh runtime
//! created after the first write and the second permission request.
use omega::{
    Call, CancellationToken, Event, Frame, Model, ModelRequest, ModelStream, Outcome, Phase,
    RunHandle, Runtime, ScriptedModel, Ticket,
};
use omega_coding::{CodingHost, is_coding_tool};
use omega_jsonl::JsonlStore;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::MetadataExt, path::Path, sync::Arc, time::Duration};
use tokio::time::timeout;

fn action(id: &str, name: &str, args: Value) -> Vec<Frame> {
    vec![
        Frame::Call(Call {
            id: id.into(),
            name: name.into(),
            args,
        }),
        Frame::Done,
    ]
}

async fn approval(run: &RunHandle, expected: &str) -> Ticket {
    let mut changes = run.subscribe();
    timeout(Duration::from_secs(5), async {
        loop {
            if let Phase::Waiting(t) = run.phase().unwrap() {
                assert_eq!(t.call.id, expected);
                return t;
            }
            assert!(!matches!(
                run.events().unwrap().last(),
                Some(Event::Ended(_))
            ));
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}

fn points_to(root: &Path, name: &str, value: &str) -> bool {
    fs::read_to_string(root.join(name)).as_deref().ok() == Some(value)
}

// The scripted actor gets only the request history. It has no access to the
// approval decision or the current test case through the harness.
struct Repair;
impl Model for Repair {
    fn stream(&self, request: ModelRequest, cancel: CancellationToken) -> ModelStream {
        let check = |id: &str| {
            action(
                id,
                "run_check",
                json!({"name":"unit","params":{"test":"tests::pair"}}),
            )
        };
        let patch = |id: &str, old: &str, new: &str| {
            action(
                id,
                "edit_file",
                json!({
                    "path":format!("{id}.txt"), "edits":[{"old_text":old,"new_text":new}]
                }),
            )
        };
        let results = request
            .history
            .iter()
            .filter_map(|event| match event {
                Event::ToolResult { id, output } => Some((id.as_str(), output)),
                _ => None,
            })
            .collect::<Vec<_>>();
        let response = match results.last().copied() {
            None => action("rules", "read_file", json!({"path":"AGENTS.md"})),
            Some(("rules", Ok(data)))
                if data.as_str().is_some_and(|t| t.contains("tests::pair")) =>
            {
                check("before")
            }
            Some(("before", Ok(data))) if data["success"] == false => patch("a", "1", "5"),
            Some(("a", Ok(_))) => patch("b", "2", "6"),
            Some(("b", _)) => check("after"),
            Some(("after", Ok(data))) => {
                let report = if data["success"] == true {
                    "both files updated, tests passed"
                } else if results
                    .iter()
                    .any(|(id, out)| *id == "b" && matches!(out,Err(error) if error=="rejected"))
                {
                    "a.txt changed, b.txt denied, tests still fail"
                } else {
                    "unexpected test failure"
                };
                vec![Frame::Text(report.into()), Frame::Done]
            }
            _ => vec![Frame::Text("unexpected tool result".into()), Frame::Done],
        };
        ScriptedModel::new([response]).stream(request, cancel)
    }
}

#[test]
fn repair_rechecks_one_target_after_allow_deny_or_restart_without_rewriting_the_first_file() {
    for scenario in ["allow", "reject", "restart"] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repo");
        fs::create_dir_all(root.join("fixtures")).unwrap();
        let instructions = "Only fix a.txt and b.txt. Run tests::pair and do not modify fixtures.";
        fs::write(root.join("AGENTS.md"), instructions).unwrap();
        fs::write(root.join("a.txt"), "1").unwrap();
        fs::write(root.join("b.txt"), "2").unwrap();
        fs::write(root.join("fixtures/data"), "immutable").unwrap();
        let checks = directory.path().join("checks.json");
        let script = r#"test "$1" = tests::pair || exit 9
printf '%s\n' "$1" >> "$2"
test "$(cat a.txt)" = 5 && test "$(cat b.txt)" = 6"#;
        let log = directory.path().join("targets");
        fs::write(
            &checks,
            json!({"checks":[{
                "name":"unit","program":"/bin/sh",
                "args":["-c",script,"unit","{test}",log],
                "parameters":{"test":"test_name"}
            }]})
            .to_string(),
        )
        .unwrap();
        let session_dir = directory.path().join("sessions");
        let denied = scenario == "reject";
        let answer = if denied {
            "a.txt changed, b.txt denied, tests still fail"
        } else {
            "both files updated, tests passed"
        };
        let mut first_inode = None;
        let mut pending = None;
        let stages = if scenario == "restart" { 2 } else { 1 };
        for stage in 0..stages {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let host = CodingHost::new(&root)
                        .unwrap()
                        .allow_write()
                        .with_checks_file(&checks)
                        .unwrap();
                    let store = Arc::new(JsonlStore::open(&session_dir).unwrap());
                    let runtime = host
                        .register(
                            Runtime::builder(Repair)
                                .store(store.clone())
                                .approval("owner", 120)
                                .policy(|c: &Call| {
                                    is_coding_tool(&c.name)
                                        && c.args["path"]
                                            .as_str()
                                            .is_none_or(|p| !p.starts_with("fixtures/"))
                                }),
                        )
                        .build()
                        .unwrap();
                    let run = runtime.start("session", "repair", "id").unwrap();
                    if stage == 0 {
                        for id in ["rules", "before", "a"] {
                            let t = approval(&run, id).await;
                            run.resolve(&t.key, "owner", true).unwrap();
                        }
                    }
                    let t = approval(&run, "b").await;
                    assert!(points_to(&root, "a.txt", "5"));
                    assert!(points_to(&root, "b.txt", "2"));
                    let inode = fs::metadata(root.join("a.txt")).unwrap().ino();
                    if stage == 0 {
                        first_inode = Some(inode);
                        pending = Some(t.key.clone());
                        if scenario == "restart" {
                            return;
                        }
                    }
                    assert_eq!(first_inode, Some(inode));
                    assert_eq!(pending.as_ref(), Some(&t.key));
                    run.resolve(&t.key, "owner", !denied).unwrap();
                    let t = approval(&run, "after").await;
                    run.resolve(&t.key, "owner", true).unwrap();
                    assert_eq!(
                        timeout(Duration::from_secs(5), run.wait())
                            .await
                            .unwrap()
                            .unwrap(),
                        Outcome::Completed(answer.into())
                    );
                    let results = run
                        .events()
                        .unwrap()
                        .into_iter()
                        .filter_map(|e| match e {
                            Event::ToolResult { id, output } => Some((id, output)),
                            _ => None,
                        })
                        .collect::<Vec<_>>();
                    assert_eq!(
                        results
                            .iter()
                            .map(|(id, _)| id.as_str())
                            .collect::<Vec<_>>(),
                        ["rules", "before", "a", "b", "after"]
                    );
                    assert_eq!(results[0].1.as_ref().unwrap(), instructions);
                    assert_eq!(results[1].1.as_ref().unwrap()["success"], false);
                    assert_eq!(results[2].1.as_ref().unwrap()["path"], "a.txt");
                    if denied {
                        assert_eq!(results[3].1, Err("rejected".into()));
                    } else {
                        assert_eq!(results[3].1.as_ref().unwrap()["path"], "b.txt");
                    }
                    assert_eq!(results[4].1.as_ref().unwrap()["success"], !denied);
                    assert_eq!(store.verify(), Ok(1));
                });
        }
        assert_eq!(
            fs::metadata(root.join("a.txt")).unwrap().ino(),
            first_inode.unwrap()
        );
        assert!(points_to(&root, "a.txt", "5"));
        assert!(points_to(&root, "b.txt", if denied { "2" } else { "6" }));
        assert!(points_to(&root, "fixtures/data", "immutable"));
        assert!(points_to(&root, "AGENTS.md", instructions));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 4);
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "tests::pair\ntests::pair\n"
        );
    }
}

#[test]
fn large_edit_ticket_requires_the_original_catalog_and_survives_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("repo");
    fs::create_dir(&root).unwrap();
    let session_dir = directory.path().join("sessions");
    let contents = format!("{}version = 1\n", "// 模块\n".repeat(30_000));
    fs::write(root.join("file"), &contents).unwrap();
    let mut key = None;
    for stage in ["prepare", "small", "reopen"] {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async{
            let mut host=CodingHost::new(&root).unwrap().allow_write();
            if stage!="small" {host=host.allow_large_edits();}
            let model=if stage=="prepare" {
                ScriptedModel::new([action("edit","edit_file",json!({
                    "path":"file","edits":[{"old_text":"version = 1","new_text":"version = 2"}]
                }))])
            }else{
                ScriptedModel::new([vec![Frame::Text("finished".into()),Frame::Done]])
            };
            let runtime=host.register(Runtime::builder(model.clone())
                .store(Arc::new(JsonlStore::open(&session_dir).unwrap()))
                .approval("owner",120)
                .policy(|c:&Call|is_coding_tool(&c.name)))
                .build().unwrap();
            let result=runtime.start("session","edit","id");
            if stage=="small" {
                assert!(matches!(result,Err(omega::Error::Configuration)));
                assert!(model.requests().is_empty());
                return;
            }
            let run=result.unwrap();
            let ticket=approval(&run,"edit").await;
            assert!(points_to(&root,"file",&contents));
            if stage=="prepare"{
                key=Some(ticket.key);
                return;
            }
            assert!(model.requests().is_empty());
            assert_eq!(Some(&ticket.key),key.as_ref());
            assert_eq!(ticket.prepared.as_ref().unwrap()["oldText"],contents);
            run.resolve(&ticket.key,"owner",true).unwrap();
            assert_eq!(timeout(Duration::from_secs(5),run.wait()).await.unwrap().unwrap(),Outcome::Completed("finished".into()));
        });
    }
    assert!(points_to(
        &root,
        "file",
        &contents.replace("version = 1", "version = 2")
    ));
}
