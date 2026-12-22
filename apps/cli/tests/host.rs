use std::process::Command;
mod support;

#[test]
fn list_skills_without_runtime_or_database() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("skills/example")).unwrap();
    std::fs::write(
        dir.path().join("skills/example/SKILL.md"),
        "---\nname: example\ndescription: Example\n---\nsecret body",
    )
    .unwrap();
    let result = Command::new(support::binary())
        .current_dir(dir.path())
        .args(["--skills-dir", "skills", "--list-skills"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let output = String::from_utf8(result.stdout).unwrap();
    assert!(output.contains("example") && !output.contains("secret body"));
    assert!(!dir.path().join("omega.db").exists());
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
            .args([
                "--db",
                "test.db",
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
    db: &std::path::Path,
    id: &str,
    extra: &[&str],
) -> std::process::Output {
    Command::new(support::binary())
        .current_dir(cwd)
        .arg("--db")
        .arg(db)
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
fn approval_is_bound_to_the_mcp_working_directory() {
    let first = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let db = first.path().join("runs.db");
    let waiting = order(first.path(), &db, "order", &[]);
    assert_eq!(waiting.status.code(), Some(20));
    let ticket: omega::Ticket = serde_json::from_slice(&waiting.stderr).unwrap();
    let decision = ["--approve", &ticket.key];
    let moved = order(other.path(), &db, "order", &decision);
    assert!(!moved.status.success());
    assert!(String::from_utf8_lossy(&moved.stderr).contains("Configuration"));
    assert!(!other.path().join("tool-calls").exists());
    assert!(!first.path().join("tool-calls").exists());
    assert!(
        order(first.path(), &db, "order", &decision)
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
    use omega_sqlite::SqliteStore;

    for flag in [None, Some("--approve"), Some("--reject")] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("runs.db");
        let waiting = order(dir.path(), &db, "first", &[]);
        assert_eq!(waiting.status.code(), Some(20));
        let key = {
            let store = SqliteStore::open_existing(&db).unwrap();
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
        let expired = order(dir.path(), &db, "first", &extra);
        assert!(expired.status.success(), "{expired:?}");
        assert!(String::from_utf8_lossy(&expired.stdout).contains("approval expired"));
        assert_eq!(order(dir.path(), &db, "first", &[]).stdout, expired.stdout);
        assert_eq!(order(dir.path(), &db, "next", &[]).status.code(), Some(20));
        assert!(!dir.path().join("tool-calls").exists());
    }
}

#[test]
fn session_commands_replay_offline_and_only_resume_dispatches() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.db");
    let invoke = |args: &[&str]| {
        Command::new(support::binary())
            .current_dir(dir.path())
            .arg("--db")
            .arg(&db)
            .args(args)
            .output()
            .unwrap()
    };
    for action in ["list", "inspect", "replay", "export", "resume"] {
        assert!(!invoke(&["sessions", action]).status.success());
        assert!(!db.exists());
    }
    let waiting = order(dir.path(), &db, "first", &[]);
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
        order(dir.path(), &db, "second", &[]).status.code(),
        Some(20)
    );
    let before = std::fs::read(&db).unwrap();
    let list = invoke(&["sessions", "list"]);
    assert_eq!(list.stdout, b"[\"local\"]\n");
    let inspect = invoke(&["sessions", "inspect", "--session", "local"]);
    let state: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(state["runs"][0]["status"], "completed");
    assert_eq!(state["runs"][1]["status"], "waiting_approval");
    assert!(!String::from_utf8_lossy(&inspect.stdout).contains("shipped"));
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
    assert_eq!(std::fs::read(db).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("tool-calls")).unwrap(),
        "order\n"
    );
}

#[test]
fn failed_commands_replay_their_exit_code_without_a_provider() {
    use omega::{RunStore, Session};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("omega.db");
    let snapshot: Session = serde_json::from_value(serde_json::json!({
        "revision":1,"runs":[{"command":"failed","events":[{"Started":"sessions"},{"Ended":{"Failed":"unavailable"}}],
        "phase":"Ready","cancelled":false,"config":"old"}]
    })).unwrap();
    omega_sqlite::SqliteStore::open(&db)
        .unwrap()
        .commit("local", &snapshot)
        .unwrap();
    let invoke = |args: &[&str]| {
        Command::new(support::binary())
            .current_dir(dir.path())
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
