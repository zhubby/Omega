#![cfg(unix)]

use omega::{
    Call, Error, Event, Frame, Outcome, Phase, RunHandle, Runtime, RuntimeEvent, ScriptedModel,
    Ticket,
};
use omega_coding::{CodingHost, is_coding_tool};
use serde_json::{Value, json};
use std::{fs, time::Duration};
use tempfile::TempDir;
use tokio::time::timeout;

struct Fixture {
    workspace: TempDir,
    policy: TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            workspace: tempfile::tempdir().unwrap(),
            policy: tempfile::tempdir().unwrap(),
        }
    }
    fn with(&self, data: &Value) -> Result<CodingHost, String> {
        let file = self.policy.path().join("checks.json");
        fs::write(&file, data.to_string()).unwrap();
        CodingHost::new(self.workspace.path())?.with_checks_file(file)
    }
    fn shell(&self, script: &str) -> CodingHost {
        self.with(&json!({"checks":[{"name":"test","program":"/bin/sh","args":["-c",script],"timeout_seconds":1}]})).unwrap()
    }
}

fn request(name: &str, args: Value) -> Vec<Frame> {
    vec![
        Frame::Call(Call {
            id: "c".into(),
            name: name.into(),
            args,
        }),
        Frame::Done,
    ]
}
fn check() -> Vec<Frame> {
    request("run_check", json!({"name":"test"}))
}
fn start(host: CodingHost, request: Vec<Frame>, deadline: Option<Duration>) -> RunHandle {
    let model = ScriptedModel::new([request, vec![Frame::Text("done".into()), Frame::Done]]);
    let mut builder = Runtime::builder(model)
        .policy(|c: &Call| is_coding_tool(&c.name))
        .approval("owner", 30);
    if let Some(deadline) = deadline {
        builder = builder.tool_timeout(deadline);
    }
    host.register(builder)
        .build()
        .unwrap()
        .start("s", "run", "id")
        .unwrap()
}
async fn ticket(run: &RunHandle, reconciling: bool) -> Ticket {
    timeout(Duration::from_secs(5), async {
        let mut changes = run.subscribe();
        loop {
            match run.phase().unwrap() {
                Phase::Waiting(t) if !reconciling => return t,
                Phase::Reconcile(t) if reconciling => return t,
                _ => {}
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
async fn resolve(run: &RunHandle, allow: bool) {
    let t = ticket(run, false).await;
    run.resolve(&t.key, "owner", allow).unwrap();
}
async fn result(run: &RunHandle) -> Result<Value, String> {
    let outcome = timeout(Duration::from_secs(4), run.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome, Outcome::Completed("done".into()));
    run.events()
        .unwrap()
        .into_iter()
        .find_map(|e| match e {
            Event::ToolResult { output, .. } => Some(output),
            _ => None,
        })
        .unwrap()
}

#[test]
fn checks_require_host_owned_absolute_programs_and_closed_configuration() {
    let f = Fixture::new();
    let inside = f.workspace.path().join("checks.json");
    fs::write(
        &inside,
        r#"{"checks":[{"name":"test","program":"/bin/sh"}]}"#,
    )
    .unwrap();
    assert!(
        CodingHost::new(f.workspace.path())
            .unwrap()
            .with_checks_file(&inside)
            .is_err()
    );
    let local_program = f.workspace.path().join("program");
    std::os::unix::fs::symlink("/bin/sh", &local_program).unwrap();
    for data in [
        json!({"checks":[]}),
        json!({"checks":[{"name":"test","program":"sh"}]}),
        json!({"checks":[{"name":"test","program":local_program}]}),
        json!({"checks":[{"name":"test","program":"/bin/sh","timeout_seconds":0}]}),
        json!({"checks":[{"name":"test","program":"/bin/sh","unknown":true}]}),
        json!({"checks":[{"name":"test","program":"/bin/sh"},{"name":"test","program":"/bin/sh"}]}),
    ] {
        assert!(f.with(&data).is_err(), "{data}");
    }
}

#[tokio::test]
async fn unregistered_unknown_and_extra_arguments_cannot_start_a_process() {
    let f = Fixture::new();
    let host = CodingHost::new(f.workspace.path()).unwrap();
    assert_eq!(
        result(&start(host, check(), None)).await.unwrap_err(),
        "unknown tool"
    );
    for args in [
        json!({"name":"other"}),
        json!({"name":"test","args":["different"]}),
    ] {
        let run = start(f.shell("touch effect"), request("run_check", args), None);
        assert_eq!(result(&run).await.unwrap_err(), "invalid arguments");
    }
    let denied = start(f.shell("touch effect"), check(), None);
    resolve(&denied, false).await;
    assert_eq!(result(&denied).await.unwrap_err(), "rejected");
    assert!(!f.workspace.path().join("effect").exists());
}

#[tokio::test]
async fn approved_check_has_fixed_arguments_cwd_clean_environment_and_progress() {
    let f = Fixture::new();
    let script = "test -z \"$HOME$CARGO_MANIFEST_DIR\" || exit 22; printf yes >effect; printf '运行'; printf failure >&2; exit 7";
    let run = start(f.shell(script), check(), None);
    let t = ticket(&run, false).await;
    assert!(!t.replay_safe);
    assert_eq!(
        t.prepared,
        Some(json!({
            "name":"test","program":"/bin/sh","args":["-c",script],
            "cwd":f.workspace.path().canonicalize().unwrap(),"timeout_seconds":1
        }))
    );
    let effect = f.workspace.path().join("effect");
    assert!(!effect.exists());
    run.resolve(&t.key, "owner", true).unwrap();
    let value = result(&run).await.unwrap();
    assert_eq!(
        value,
        json!({"success":false,"exit_code":7,"stdout":"运行","stderr":"failure","truncated":false})
    );
    assert_eq!(fs::read_to_string(effect).unwrap(), "yes");
    assert!(run.preview_stream().read_after(0).unwrap().iter().any(|event|matches!(event,RuntimeEvent::ToolOutputDelta{call_id,text} if call_id=="c" && text.contains("failure"))));
    assert!(
        !run.runtime_events(0)
            .unwrap()
            .iter()
            .any(|event| matches!(event, RuntimeEvent::ToolOutputDelta { .. }))
    );
}

#[tokio::test]
async fn both_output_pipes_are_drained_and_json_bounded() {
    let f = Fixture::new();
    let run = start(
        f.shell("head -c 200000 /dev/zero; head -c 200000 /dev/zero >&2"),
        check(),
        None,
    );
    resolve(&run, true).await;
    let v = result(&run).await.unwrap();
    assert_eq!(v["truncated"], true);
    assert_eq!(v["success"], true);
    assert!(v.to_string().len() <= 65_536);
    for key in ["stdout", "stderr"] {
        assert!(!v[key].as_str().unwrap().is_empty());
    }
}

#[tokio::test]
async fn internal_and_host_timeouts_retain_tickets_and_terminate_the_process_group() {
    for deadline in [None, Some(Duration::from_millis(350))] {
        let f = Fixture::new();
        let run = start(
            f.shell("sleep 20 & echo $! >child.pid; wait"),
            check(),
            deadline,
        );
        resolve(&run, true).await;
        let t = ticket(&run, true).await;
        assert_eq!(run.try_cancel(), Err(Error::ReconciliationRequired));
        let child = fs::read_to_string(f.workspace.path().join("child.pid")).unwrap();
        let pid = nix::unistd::Pid::from_raw(child.trim().parse().unwrap());
        timeout(Duration::from_secs(3), async {
            loop {
                if nix::sys::signal::kill(pid, None) == Err(nix::errno::Errno::ESRCH) {
                    break;
                }
                // A container's init may not reap zombies immediately.
                #[cfg(target_os = "linux")]
                if fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        run.reconcile(
            &t.key,
            "owner",
            Err("operator confirmed interruption".into()),
        )
        .unwrap();
        assert_eq!(
            result(&run).await.unwrap_err(),
            "operator confirmed interruption"
        );
    }
}

#[tokio::test]
async fn approval_does_not_follow_replaced_directory_or_program() {
    for change_program in [true, false] {
        let f = Fixture::new();
        let program = f.policy.path().join("host_program");
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
        let host = f
            .with(
                &json!({"checks":[{"name":"test","program":program,"args":["-c","touch effect"]}]}),
            )
            .unwrap();
        let run = start(host, check(), None);
        let t = ticket(&run, false).await;
        if change_program {
            fs::remove_file(&program).unwrap();
            std::os::unix::fs::symlink("/bin/echo", &program).unwrap();
        } else {
            fs::rename(f.workspace.path(), f.policy.path().join("old")).unwrap();
            fs::create_dir(f.workspace.path()).unwrap();
        }
        run.resolve(&t.key, "owner", true).unwrap();
        assert!(result(&run).await.unwrap_err().contains("changed"));
        assert!(!f.workspace.path().join("effect").exists());
    }
}

#[tokio::test]
async fn one_host_can_reproduce_edit_and_verify_in_a_single_run() {
    let f = Fixture::new();
    let path = f.workspace.path().join("example");
    fs::write(&path, "a b").unwrap();
    let model = ScriptedModel::new([
        check(),
        request(
            "edit_file",
            json!({"path":"example","edits":[{"old_text":"a","new_text":"A"},{"old_text":"b","new_text":"B"}]}),
        ),
        check(),
        vec![Frame::Text("passed".into()), Frame::Done],
    ]);
    let host = f.shell("test \"$(cat example)\" = 'A B'").allow_write();
    let run = host
        .register(Runtime::builder(model).policy(|c: &Call| is_coding_tool(&c.name)))
        .build()
        .unwrap()
        .start("s", "fix", "id")
        .unwrap();
    assert_eq!(
        run.wait().await.unwrap(),
        Outcome::Completed("passed".into())
    );
    let statuses = run
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|e| {
            if let Event::ToolResult { output: Ok(v), .. } = e {
                v["success"].as_bool()
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(statuses, [false, true]);
    assert_eq!(fs::read_to_string(path).unwrap(), "A B");
}

#[tokio::test]
async fn discovery_honors_nested_gitignores_and_reloads_them_between_calls() {
    let f = Fixture::new();
    let root = f.workspace.path();
    for dir in ["src/sub", "dist/sub"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for path in [
        "src/keep.log",
        "src/sub/test.log",
        "src/sub/tmp.txt",
        "src/main.rs",
        "dist/sub/artifact",
        "root.log",
        "keep.log",
    ] {
        fs::write(root.join(path), "needle").unwrap();
    }
    fs::write(root.join(".gitignore"), "*.log\ndist/\n!/keep.log\n").unwrap();
    fs::write(root.join("src/.gitignore"), "!keep.log\nsub/*.txt\n").unwrap();
    let model = ScriptedModel::new([
        request("list_files", json!({})),
        request("search_text", json!({"query":"needle", "path":"src"})),
        request("list_files", json!({"path":"dist/sub"})),
        request("read_file", json!({"path":"root.log"})),
        request("list_files", json!({})),
        vec![Frame::Text("done".into()), Frame::Done],
    ]);
    let run = CodingHost::new(root)
        .unwrap()
        .register(
            Runtime::builder(model)
                .policy(|_: &Call| true)
                .approval("owner", 60),
        )
        .build()
        .unwrap()
        .start("s", "inspect", "id")
        .unwrap();
    for i in 0..5 {
        let t = ticket(&run, false).await;
        if i == 4 {
            fs::write(root.join(".gitignore"), "*.log\ndist/\n").unwrap();
        }
        run.resolve(&t.key, "owner", true).unwrap();
    }
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("done".into()));
    let outputs = run
        .events()
        .unwrap()
        .into_iter()
        .filter_map(|event| {
            if let Event::ToolResult { output, .. } = event {
                Some(output.unwrap())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(
        outputs[0]["files"],
        json!([
            ".gitignore",
            "keep.log",
            "src/.gitignore",
            "src/keep.log",
            "src/main.rs"
        ])
    );
    let matches = outputs[1]["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0]["path"], "src/keep.log");
    assert_eq!(matches[1]["path"], "src/main.rs");
    assert_eq!(outputs[2], json!({"files":[], "truncated":false}));
    assert_eq!(outputs[3], "needle");
    assert_eq!(
        outputs[4]["files"],
        json!([
            ".gitignore",
            "src/.gitignore",
            "src/keep.log",
            "src/main.rs"
        ])
    );
}

#[tokio::test]
async fn unsafe_gitignores_do_not_prevent_host_startup_and_are_never_followed() {
    let f = Fixture::new();
    let outside = f.policy.path().join("external");
    fs::write(&outside, "secret").unwrap();
    std::os::unix::fs::symlink(&outside, f.workspace.path().join(".gitignore")).unwrap();
    fs::write(f.workspace.path().join("entry"), "public").unwrap();
    let host = CodingHost::new(f.workspace.path()).unwrap();
    let run = start(host, request("list_files", json!({})), None);
    resolve(&run, true).await;
    let error = result(&run).await.unwrap_err();
    assert!(error.contains("symbolic links"));
    assert!(!error.contains("secret"));
}

#[tokio::test]
async fn signalled_process_requires_reconciliation() {
    let f = Fixture::new();
    let run = start(f.shell("kill -TERM $$"), check(), None);
    resolve(&run, true).await;
    let t = ticket(&run, true).await;
    assert!(!t.replay_safe);
    run.reconcile(&t.key, "owner", Err("interrupted".into()))
        .unwrap();
    assert_eq!(result(&run).await.unwrap_err(), "interrupted");
}

#[test]
fn shared_workspace_policy_rejects_configs_and_programs_in_sibling_sessions() {
    let f = Fixture::new();
    let root = f.workspace.path();
    let cwd = root.join("session-a");
    let sibling = root.join("session-b");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(&sibling).unwrap();
    let host_config = f.policy.path().join("checks.json");
    let sibling_config = sibling.join("checks.json");
    let policy = json!({"checks":[{"name":"test","program":"/bin/sh"}]}).to_string();
    fs::write(&host_config, &policy).unwrap();
    fs::write(&sibling_config, policy).unwrap();
    let trusted = |file: &std::path::Path| {
        CodingHost::new(&cwd)
            .unwrap()
            .with_checks_file_for_root(file, root)
    };
    assert!(trusted(&host_config).is_ok());
    assert!(trusted(&sibling_config).is_err());
    assert!(
        CodingHost::new(&cwd)
            .unwrap()
            .with_checks_file_for_root(&host_config, &sibling)
            .is_err()
    );
    fs::remove_file(&sibling_config).unwrap();
    std::os::unix::fs::symlink(&host_config, &sibling_config).unwrap();
    assert!(trusted(&sibling_config).is_err());
    let sibling_program = sibling.join("program");
    std::os::unix::fs::symlink("/bin/sh", &sibling_program).unwrap();
    fs::write(
        &host_config,
        json!({"checks":[{"name":"test","program":sibling_program}]}).to_string(),
    )
    .unwrap();
    assert!(trusted(&host_config).is_err());
}

#[tokio::test]
async fn typed_check_expands_only_named_arguments_before_approval() {
    let f = Fixture::new();
    let policy = json!({"checks":[
        {"name":"unit","program":"/bin/sh",
         "args":["-c", "printf '%s,%s' \"$1\" \"$2\" > selected","unit","{package}","{test}"],
         "parameters":{"package":"package_name","test":"test_name"}},
        {"name":"fixed","program":"/bin/sh","args":["-c","touch selected"]}
    ]});
    let selected = f.workspace.path().join("selected");
    for args in [
        json!({"name":"fixed","params":{"test":"one"}}),
        json!({"name":"unit"}),
        json!({"name":"unit","params":{"test":"one"}}),
        json!({"name":"unit","params":{"test":"--all","package":"demo"}}),
        json!({"name":"unit","params":{"test":"one;two","package":"demo"}}),
        json!({"name":"unit","params":{"test":"ok","package":"../demo"}}),
        json!({"name":"unit","params":{"test":"ok","package":"demo","other":"x"}}),
        json!({"name":"unit","params":{"test":1,"package":"demo"}}),
    ] {
        let run = start(f.with(&policy).unwrap(), request("run_check", args), None);
        assert!(result(&run).await.is_err());
        assert!(!selected.exists());
    }
    let args = json!({"name":"unit","params":{"test":"tests::one","package":"demo-app"}});
    let run = start(f.with(&policy).unwrap(), request("run_check", args), None);
    let approval = ticket(&run, false).await;
    let preview = approval.prepared.unwrap();
    assert_eq!(preview["args"][3], "demo-app");
    assert_eq!(preview["args"][4], "tests::one");
    assert_eq!(preview["timeout_seconds"], 60);
    assert!(!selected.exists());
    run.resolve(&approval.key, "owner", true).unwrap();
    assert_eq!(result(&run).await.unwrap()["success"], true);
    assert_eq!(fs::read_to_string(selected).unwrap(), "demo-app,tests::one");
}

#[test]
fn typed_checks_require_declared_parameters_in_complete_argument_slots() {
    let f = Fixture::new();
    for (args, parameters) in [
        (json!(["prefix-{test}"]), json!({"test":"test_name"})),
        (json!(["{test}"]), json!({"test":"any"})),
        (
            json!(["{test}"]),
            json!({"test":"test_name","unused":"package_name"}),
        ),
        (json!(["{?}"]), json!({"?":"test_name"})),
    ] {
        assert!(f.with(&json!({"checks":[{"name":"unit","program":"/bin/echo","args":args, "parameters": parameters}]})).is_err());
    }
}

async fn read_tool(host: CodingHost, name: &str, args: Value) -> Result<Value, String> {
    let model = ScriptedModel::new([
        request(name, args),
        vec![Frame::Text("done".into()), Frame::Done],
    ]);
    let run = host
        .register(Runtime::builder(model).policy(|c: &Call| is_coding_tool(&c.name)))
        .build()
        .unwrap()
        .start("scan", "inspect", "1")
        .unwrap();
    result(&run).await
}

#[tokio::test]
async fn paged_regex_search_filters_paths_and_honors_ignore_rules() {
    let f = Fixture::new();
    let root = f.workspace.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/.gitignore"), "ignored.rs\n").unwrap();
    for path in [
        "src/a.rs",
        "src/b.rs",
        "src/ignored.rs",
        "src/c.txt",
        "outside.rs",
    ] {
        fs::write(root.join(path), "aaa\nfn 测试123() {}\nfn 测试45() {}\n").unwrap();
    }
    let host = || CodingHost::new(root).unwrap();
    let files = read_tool(host(), "list_files", json!({"glob":"src/*.rs","limit":1}))
        .await
        .unwrap();
    assert_eq!(
        files,
        json!({"files":["src/a.rs"],"next_offset":1,"truncated":true})
    );
    let files = read_tool(
        host(),
        "list_files",
        json!({"glob":"src/*.rs","limit":1,"offset":files["next_offset"]}),
    )
    .await
    .unwrap();
    assert_eq!(files, json!({"files":["src/b.rs"],"truncated":false}));
    let args = json!({"query":"^fn 测试[0-9]+","regex":true,"glob":"src/*.rs","limit":3});
    let first = read_tool(host(), "search_text", args.clone())
        .await
        .unwrap();
    assert_eq!(first["matches"][0]["line"], 2);
    assert_eq!(first["matches"][2]["path"], "src/b.rs");
    assert_eq!(first["truncated"], true);
    assert_eq!(first["next_offset"], 3);
    let mut next = args.clone();
    next["offset"] = first["next_offset"].clone();
    let second = read_tool(host(), "search_text", next).await.unwrap();
    assert_eq!(second["matches"].as_array().unwrap().len(), 1);
    assert_eq!(second["matches"][0]["path"], "src/b.rs");
    assert_eq!(second["matches"][0]["line"], 3);
    assert_eq!(second["truncated"], false);
    assert!(
        read_tool(
            host(),
            "search_text",
            json!({"query":"broken[","regex":true})
        )
        .await
        .is_err()
    );
    assert!(
        read_tool(host(), "list_files", json!({"glob":"["}))
            .await
            .is_err()
    );
    let literal = read_tool(host(), "search_text", json!({"query":"[0-9]+"}))
        .await
        .unwrap();
    assert_eq!(literal["matches"], json!([]));
}

#[tokio::test]
async fn large_multiedit_is_explicit_and_bound_to_reviewed_content() {
    let f = Fixture::new();
    let root = f.workspace.path();
    let target = root.join("app.rs");
    let body = "// 中文行\n".repeat(24_000);
    let before = format!("const A: i32 = 1;\n{body}const B: i32 = 2;\n");
    let after = format!("const A: i32 = 5;\n{body}const B: i32 = 6;\n");
    assert!(before.len() >= 256 * 1024);
    fs::write(&target, &before).unwrap();
    let edit = || {
        request(
            "edit_file",
            json!({
                "path":"app.rs","edits":[
                    {"old_text":"= 1;","new_text":"= 5;"},
                    {"old_text":"= 2;","new_text":"= 6;"}
                ]
            }),
        )
    };
    let host = || CodingHost::new(root).unwrap();
    let small = start(host().allow_write(), edit(), None);
    assert!(result(&small).await.unwrap_err().contains("read limit"));
    let disabled = start(host().allow_large_edits(), edit(), None);
    assert_eq!(result(&disabled).await.unwrap_err(), "unknown tool");
    for action in ["reject", "conflict", "approve"] {
        fs::write(&target, &before).unwrap();
        let run = start(host().allow_large_edits().allow_write(), edit(), None);
        let t = ticket(&run, false).await;
        let preview = t.prepared.unwrap();
        assert_eq!(preview["oldText"], before);
        assert_eq!(preview["newText"], after);
        let changed = before.replacen("中文行", "已修改", 1);
        if action == "conflict" {
            fs::write(&target, &changed).unwrap();
        }
        run.resolve(&t.key, "owner", action != "reject").unwrap();
        let outcome = result(&run).await;
        let expected = match action {
            "approve" => {
                assert_eq!(outcome.unwrap()["bytes"], after.len());
                &after
            }
            "reject" => {
                assert_eq!(outcome.unwrap_err(), "rejected");
                &before
            }
            _ => {
                assert!(outcome.unwrap_err().contains("changed"));
                &changed
            }
        };
        assert_eq!(&fs::read_to_string(&target).unwrap(), expected);
    }
}

#[tokio::test]
async fn large_edits_validate_the_final_tail_and_leave_other_limits_intact() {
    let f = Fixture::new();
    let root = f.workspace.path();
    let contents = format!("!{}", "x".repeat(4_194_303));
    fs::write(root.join("file"), &contents).unwrap();
    for args in [
        request(
            "edit_file",
            json!({"path":"file","edits":[{"old_text":"!", "new_text":"!!"}]}),
        ),
        request(
            "replace_text",
            json!({"path":"file","old_text":"!","new_text":"?"}),
        ),
        request(
            "create_file",
            json!({"path":"new","text":"中".repeat(25_000)}),
        ),
    ] {
        let host = CodingHost::new(root)
            .unwrap()
            .allow_write()
            .allow_large_edits();
        assert!(result(&start(host, args, None)).await.is_err());
    }
    assert!(!root.join("new").exists());
    assert_eq!(fs::read_to_string(root.join("file")).unwrap(), contents);
}

#[tokio::test]
async fn paged_listing_reaches_matches_after_the_original_file_count_cap() {
    let f = Fixture::new();
    let root = f.workspace.path();
    for i in 0..520 {
        fs::write(root.join(format!("file-{i:03}")), "data").unwrap();
    }
    let host = || CodingHost::new(root).unwrap();
    let first = read_tool(host(), "list_files", json!({})).await.unwrap();
    assert_eq!(first["next_offset"], 512);
    let next = read_tool(host(), "list_files", json!({"offset":512}))
        .await
        .unwrap();
    assert_eq!(next["files"][0], "file-512");
    assert_eq!(next["files"].as_array().unwrap().len(), 8);
    assert_eq!(next["truncated"], false);
    let last = read_tool(
        host(),
        "search_text",
        json!({"glob":"file-519","query":"data"}),
    )
    .await
    .unwrap();
    assert_eq!(last["matches"][0]["path"], "file-519");
    let legacy = read_tool(
        host().legacy_search(),
        "search_text",
        json!({"regex":true,"query":"data"}),
    )
    .await;
    assert_eq!(legacy, Err("invalid arguments".into()));
}
