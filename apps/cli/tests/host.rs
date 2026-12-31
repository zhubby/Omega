use std::process::Command;
mod support;

#[test]
fn list_skills_without_runtime_or_session_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("skills/example")).unwrap();
    std::fs::write(
        dir.path().join("skills/example/SKILL.md"),
        "---\nname: example\ndescription: Example\n---\nsecret body",
    )
    .unwrap();
    let result = Command::new(support::binary())
        .current_dir(dir.path())
        .env("OMEGA_SESSION_DIR", "sessions")
        .args(["--skills-dir", "skills", "--list-skills"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let output = String::from_utf8(result.stdout).unwrap();
    assert!(output.contains("example") && !output.contains("secret body"));
    assert!(!dir.path().join("sessions").exists());
}

#[test]
fn resume_cli_approval() {
    approval(false);
}

#[test]
fn resume_cli_pins_skill_content() {
    approval(true);
}

fn approval(with_skill: bool) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("tool-calls");
    let folder = dir.path().join(".omega/skills/review");
    let body = "---\nname: review\ndescription: Review orders\nallowed-tools: [\"remote__order\"]\n---\nCheck status";
    if with_skill {
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("SKILL.md"), body).unwrap();
    }
    let invoke = |extra: &[&str]| {
        let mut command = Command::new(support::binary());
        if with_skill {
            command.args(["--skill", "review"]);
        }
        command
            .current_dir(dir.path())
            .env("OMEGA_SESSION_DIR", "sessions")
            .args([
                "--session-dir",
                "test-sessions",
                "--id",
                "q1",
                "--demo",
                "--mcp",
                "python3",
                "--arg",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../crates/omega-mcp/tests/fixture.py"
                ),
                "--arg",
                "ok",
                "--arg",
                log.to_str().unwrap(),
                "order",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let waiting = invoke(&[]);
    assert_eq!(waiting.status.code(), Some(20), "{:?}", waiting);
    for line in String::from_utf8_lossy(&waiting.stdout).lines() {
        serde_json::from_str::<serde_json::Value>(line).unwrap();
    }
    assert!(!log.exists());
    let ticket: serde_json::Value = serde_json::from_slice(&waiting.stderr).unwrap();
    if with_skill {
        std::fs::write(folder.join("SKILL.md"), format!("{body} changed")).unwrap();
        let rejected = invoke(&["--approve", ticket["key"].as_str().unwrap()]);
        assert!(!rejected.status.success());
        assert!(
            String::from_utf8_lossy(&rejected.stderr).contains("Configuration"),
            "{rejected:?}"
        );
        std::fs::write(folder.join("SKILL.md"), body).unwrap();
    }
    let result = invoke(&["--approve", ticket["key"].as_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).contains("shipped"));
    for line in String::from_utf8_lossy(&result.stdout).lines() {
        serde_json::from_str::<serde_json::Value>(line).unwrap();
    }
    assert_eq!(invoke(&[]).stdout, result.stdout);
    assert_eq!(std::fs::read_to_string(log).unwrap(), "order\n");
}

fn order(
    cwd: &std::path::Path,
    session_dir: &std::path::Path,
    id: &str,
    extra: &[&str],
) -> std::process::Output {
    Command::new(support::binary())
        .current_dir(cwd)
        .arg("--session-dir")
        .arg(session_dir)
        .args([
            "--id",
            id,
            "--demo",
            "--mcp",
            "python3",
            "--arg",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/omega-mcp/tests/fixture.py"
            ),
            "--arg",
            "ok",
            "--arg",
            "tool-calls",
            "order",
        ])
        .args(extra)
        .output()
        .unwrap()
}

#[test]
fn trace_files_correlate_approval_and_resume_without_exposing_content() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("runs-sessions");
    let id = "private-command";
    let session = "private-session";
    let invoke = |path, extra: &[&str]| {
        let mut args = vec!["--session", session, "--trace-file", path];
        args.extend_from_slice(extra);
        order(dir.path(), &session_dir, id, &args)
    };
    let waiting = invoke("waiting.jsonl", &[]);
    assert_eq!(waiting.status.code(), Some(20), "{waiting:?}");
    let ticket: omega::Ticket = serde_json::from_slice(&waiting.stderr).unwrap();
    let decision = ["--approve", &ticket.key];
    let original = std::fs::read(dir.path().join("waiting.jsonl")).unwrap();
    assert!(!invoke("waiting.jsonl", &decision).status.success());
    assert_eq!(
        std::fs::read(dir.path().join("waiting.jsonl")).unwrap(),
        original
    );
    assert!(!dir.path().join("tool-calls").exists());

    let completed = invoke("completed.jsonl", &decision);
    assert!(completed.status.success(), "{completed:?}");
    assert!(completed.stderr.is_empty());
    assert!(completed.stdout.starts_with(&waiting.stdout));
    assert!(String::from_utf8_lossy(&completed.stdout).contains("shipped"));
    for line in String::from_utf8_lossy(&completed.stdout).lines() {
        serde_json::from_str::<omega::Event>(line).unwrap();
    }

    let traces = |file: &str| {
        let path = dir.path().join(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        let log = std::fs::read_to_string(path).unwrap();
        for secret in [
            id,
            session,
            &ticket.key,
            &ticket.call.id,
            &ticket.call.name,
            "remote",
            "order",
            "shipped",
            "demo complete",
            dir.path().to_str().unwrap(),
        ] {
            assert!(!log.contains(secret), "trace leaked {secret}");
        }
        log.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect::<Vec<serde_json::Value>>()
    };
    fn entry<'a>(log: &'a [serde_json::Value], message: &str) -> &'a serde_json::Value {
        log.iter()
            .find(|row| row["fields"]["message"] == message)
            .unwrap_or_else(|| panic!("missing {message} in {log:?}"))
    }
    let first = traces("waiting.jsonl");
    let second = traces("completed.jsonl");
    let opened = &entry(&first, "run_opened")["fields"];
    assert_eq!(opened["session"], omega::redact_identifier(session));
    assert_eq!(opened["command"], omega::redact_identifier(id));
    let run = opened["run_id"].as_str().unwrap();
    assert_eq!(
        entry(&first, "tool_approval_requested")["span"]["run_id"],
        run
    );
    assert_eq!(entry(&second, "run_opened")["fields"]["run_id"], run);
    assert_eq!(entry(&second, "approval_decided")["fields"]["run_id"], run);
    for message in [
        "mcp_call_finished",
        "tool_execution_finished",
        "run_driver_finished",
    ] {
        let row = entry(&second, message);
        assert_eq!(row["span"]["run_id"], run);
        assert!(row["fields"]["elapsed_ms"].is_u64());
    }
    assert_eq!(
        entry(&second, "run_driver_finished")["fields"]["status"],
        "completed"
    );
}

#[test]
fn approval_is_bound_to_the_mcp_working_directory() {
    let first = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let session_dir = first.path().join("runs-sessions");
    let waiting = order(first.path(), &session_dir, "order", &[]);
    assert_eq!(waiting.status.code(), Some(20));
    let ticket: omega::Ticket = serde_json::from_slice(&waiting.stderr).unwrap();
    let decision = ["--approve", &ticket.key];
    let moved = order(other.path(), &session_dir, "order", &decision);
    assert!(!moved.status.success());
    assert!(String::from_utf8_lossy(&moved.stderr).contains("Configuration"));
    assert!(!other.path().join("tool-calls").exists());
    assert!(!first.path().join("tool-calls").exists());
    assert!(
        order(first.path(), &session_dir, "order", &decision)
            .status
            .success()
    );
    assert_eq!(
        std::fs::read_to_string(first.path().join("tool-calls")).unwrap(),
        "order\n"
    );
}

#[test]
fn expired_approval_resumes_without_executing_or_blocking_the_session() {
    use omega::{Phase, RunStore};
    use omega_jsonl::JsonlStore;

    for flag in [None, Some("--approve"), Some("--reject")] {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("runs-sessions");
        let waiting = order(dir.path(), &session_dir, "first", &[]);
        assert_eq!(waiting.status.code(), Some(20));
        let key = {
            let store = JsonlStore::open_existing(&session_dir).unwrap();
            let mut saved = store.load("local").unwrap();
            let Phase::Waiting(ticket) = &mut saved.runs[0].phase else {
                panic!("expected approval");
            };
            ticket.expires = 0;
            let key = ticket.key.clone();
            saved.revision += 1;
            store.commit("local", &saved).unwrap();
            key
        };
        let extra = flag
            .map(|name| vec![name, key.as_str()])
            .unwrap_or_default();
        let expired = order(dir.path(), &session_dir, "first", &extra);
        assert!(expired.status.success(), "{expired:?}");
        assert!(String::from_utf8_lossy(&expired.stdout).contains("approval expired"));
        assert_eq!(
            order(dir.path(), &session_dir, "first", &[]).stdout,
            expired.stdout
        );
        assert_eq!(
            order(dir.path(), &session_dir, "next", &[]).status.code(),
            Some(20)
        );
        assert!(!dir.path().join("tool-calls").exists());
    }
}

#[test]
fn session_commands_replay_offline_and_only_resume_dispatches() {
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("runs-sessions");
    let invoke = |args: &[&str]| {
        Command::new(support::binary())
            .current_dir(dir.path())
            .env("OMEGA_SESSION_DIR", "sessions")
            .arg("--session-dir")
            .arg(&session_dir)
            .args(args)
            .output()
            .unwrap()
    };
    for action in ["list", "inspect", "replay", "export", "resume"] {
        assert!(!invoke(&["sessions", action]).status.success());
        assert!(!session_dir.exists());
    }
    let waiting = order(dir.path(), &session_dir, "first", &[]);
    let ticket: omega::Ticket = serde_json::from_slice(&waiting.stderr).unwrap();
    let pending = invoke(&["sessions", "replay"]);
    assert_eq!(pending.status.code(), Some(20), "{pending:?}");
    assert_eq!(pending.stderr, waiting.stderr);
    assert!(
        !invoke(&["sessions", "replay", "--approve", &ticket.key])
            .status
            .success()
    );
    assert!(
        !invoke(&["sessions", "export", "--id", "first"])
            .status
            .success()
    );
    assert_eq!(pending.stdout, waiting.stdout);
    assert!(
        !invoke(&["sessions", "resume", "--id", "missing"])
            .status
            .success()
    );
    assert!(!dir.path().join("tool-calls").exists());
    let result = invoke(&[
        "sessions",
        "resume",
        "--id",
        "first",
        "--demo",
        "--mcp",
        "python3",
        "--arg",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/omega-mcp/tests/fixture.py"
        ),
        "--arg",
        "ok",
        "--arg",
        "tool-calls",
        "--approve",
        &ticket.key,
        "--model-timeout",
        "2",
        "--tool-timeout",
        "2",
    ]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        order(dir.path(), &session_dir, "second", &[]).status.code(),
        Some(20)
    );
    let session_file = std::fs::read_dir(&session_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .unwrap();
    let before = std::fs::read(&session_file).unwrap();
    let list = invoke(&["sessions", "list"]);
    assert_eq!(list.stdout, b"[\"local\"]\n");
    let inspect = invoke(&["sessions", "inspect", "--session", "local"]);
    let state: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(state["runs"][0]["status"], "completed");
    assert_eq!(state["runs"][1]["status"], "waiting_approval");
    assert!(!String::from_utf8_lossy(&inspect.stdout).contains("shipped"));
    let page = invoke(&[
        "sessions",
        "inspect",
        "--session",
        "local",
        "--offset",
        "1",
        "--limit",
        "1",
    ]);
    let page: serde_json::Value = serde_json::from_slice(&page.stdout).unwrap();
    assert_eq!(page["offset"], 1);
    assert_eq!(page["total"], 2);
    assert!(!page["hasMore"].as_bool().unwrap());
    assert_eq!(page["runs"].as_array().unwrap().len(), 1);
    let partial = invoke(&["sessions", "replay", "--id", "first", "--limit", "1"]);
    assert_eq!(partial.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&partial.stdout).lines().count(), 1);
    let exported = invoke(&["sessions", "export"]);
    let snapshot: omega::Session = serde_json::from_slice(&exported.stdout).unwrap();
    assert_eq!(snapshot.runs.len(), 2);
    for args in [
        &["sessions", "replay", "--id", "first"][..],
        &[
            "--demo",
            "--id",
            "first",
            "--mcp",
            "missing-server",
            "--skill",
            "gone",
            "order",
        ],
    ] {
        let replay = invoke(args);
        assert!(replay.status.success(), "{replay:?}");
        assert_eq!(replay.stdout, result.stdout);
    }
    let conflict = invoke(&["--id", "first", "changed", "--mcp", "missing-server"]);
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("CommandConflict"));
    assert_eq!(std::fs::read(session_file).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("tool-calls")).unwrap(),
        "order\n"
    );
}

#[test]
fn failed_commands_replay_their_exit_code_without_a_provider() {
    use omega::{RunStore, Session};
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("sessions");
    let snapshot: Session = serde_json::from_value(serde_json::json!({
        "revision":1,"runs":[{"command":"failed","events":[{"Started":"sessions"},{"Ended":{"Failed":"unavailable"}}],
        "phase":"Ready","cancelled":false,"config":"old"}]
    })).unwrap();
    omega_jsonl::JsonlStore::open(&session_dir)
        .unwrap()
        .commit("local", &snapshot)
        .unwrap();
    let invoke = |args: &[&str]| {
        Command::new(support::binary())
            .current_dir(dir.path())
            .env("OMEGA_SESSION_DIR", "sessions")
            .args(args)
            .output()
            .unwrap()
    };
    let replay = invoke(&["sessions", "replay"]);
    assert_eq!(replay.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&replay.stdout).contains("unavailable"));
    let direct = invoke(&["--id", "failed", "sessions"]);
    assert_eq!(direct.stdout, replay.stdout, "{direct:?}");
    assert_eq!(direct.status.code(), Some(1));
    for flag in ["--tool-timeout", "--model-timeout"] {
        assert_eq!(
            invoke(&["--id", "failed", flag, "0", "input"])
                .status
                .code(),
            Some(2)
        );
    }
}

#[test]
fn pagination_is_opt_in_and_does_not_change_failure_status() {
    use omega::{RunStore, Session};
    use serde_json::{Value, json};
    let dir = tempfile::tempdir().unwrap();
    let mut runs = (0..101)
        .map(|i| {
            json!({
                "command": format!("cmd-{i}"),
                "events": [{"Started":"q"}, {"Ended":"Cancelled"}],
                "phase": "Ready", "cancelled": false, "config": "old"
            })
        })
        .collect::<Vec<_>>();
    let mut events = vec![json!({"Started":"q"})];
    events.extend((0..100).map(|_| json!({"Assistant":{"text":"ok","calls":[]}})));
    events.push(json!({"Ended":{"Failed":"unavailable"}}));
    runs[100]["events"] = events.into();
    let session: Session = serde_json::from_value(json!({"revision":1, "runs":runs})).unwrap();
    omega_jsonl::JsonlStore::open(dir.path().join("sessions"))
        .unwrap()
        .commit("local", &session)
        .unwrap();
    let invoke = |args: &[&str]| {
        Command::new(support::binary())
            .current_dir(dir.path())
            .env("OMEGA_SESSION_DIR", "sessions")
            .arg("sessions")
            .args(args)
            .output()
            .unwrap()
    };

    let all = invoke(&["inspect"]);
    assert!(all.status.success());
    let state: Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(state["runs"].as_array().unwrap().len(), 101);
    assert_eq!(state.as_object().unwrap().len(), 3);
    let tail = invoke(&["inspect", "--offset", "100"]);
    let state: Value = serde_json::from_slice(&tail.stdout).unwrap();
    assert_eq!(state["runs"].as_array().unwrap().len(), 1);
    assert_eq!(state["runs"][0]["command"], "cmd-100");
    let replay = invoke(&["replay"]);
    assert_eq!(replay.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&replay.stdout).lines().count(), 102);
    let partial = invoke(&["replay", "--limit", "1"]);
    assert_eq!(partial.status.code(), Some(1));
    assert_eq!(partial.stdout, b"{\"Started\":\"q\"}\n");
    for action in ["inspect", "replay"] {
        assert_eq!(invoke(&[action, "--limit", "0"]).status.code(), Some(2));
    }
}

#[test]
fn sessions_verify_reports_a_redacted_integrity_summary() {
    use omega::{RunStore, Session};
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("verify-sessions");
    let snapshot: Session = serde_json::from_value(json!({
        "revision": 1,
        "runs": [{
            "command": "private-command",
            "events": [{"Started":"private prompt"}, {"Ended":{"Completed":"done"}}],
            "phase": "Ready", "cancelled": false, "config": "v1"
        }]
    }))
    .unwrap();
    omega_jsonl::JsonlStore::open(&session_dir)
        .unwrap()
        .commit("private-session", &snapshot)
        .unwrap();
    let output = Command::new(support::binary())
        .current_dir(&dir)
        .args([
            "sessions",
            "verify",
            "--session-dir",
            "verify-sessions",
            "--session",
            "private-session",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["valid"], true);
    assert_eq!(summary["runs"], 1);
    assert_eq!(summary["events"], 2);
    assert_eq!(summary["status"], "completed");
    assert_eq!(summary["recovery"], "completed");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private prompt"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-command"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-session"));
    assert_eq!(
        summary["session"],
        omega::redact_identifier("private-session")
    );
}

#[test]
fn sessions_verify_does_not_create_a_missing_session_directory() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(support::binary())
        .current_dir(&dir)
        .args(["sessions", "verify", "--session-dir", "missing-sessions"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!dir.path().join("missing-sessions").exists());
}
