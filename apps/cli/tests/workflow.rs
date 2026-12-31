mod support;
use serde_json::Value;
use std::process::Command;

#[test]
fn suspended_command_reopens_and_forks_without_dispatch() {
    let temp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(support::binary())
            .current_dir(temp.path())
            .env("OMEGA_SESSION_DIR", "sessions")
            .args(args)
            .output()
            .unwrap()
    };
    let common = [
        "--session-dir",
        "runs-sessions",
        "--session",
        "demo",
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
    ];
    let waiting = run(&[&common[..], &["--wait-for", "ready", "prompt"]].concat());
    assert_eq!(waiting.status.code(), Some(22), "{waiting:?}");
    let resume = run(&[&common[..], &["--signal", "ready", "sessions", "resume"]].concat());
    assert_eq!(resume.status.code(), Some(20), "{resume:?}");
    let ticket: Value = serde_json::from_slice(&resume.stderr).unwrap();
    let complete = run(&[
        &common[..],
        &[
            "--reject",
            ticket["key"].as_str().unwrap(),
            "sessions",
            "resume",
        ],
    ]
    .concat());
    assert!(complete.status.success(), "{complete:?}");
    let base = [
        "--session-dir",
        "runs-sessions",
        "--session",
        "demo",
        "--id",
        "first",
        "sessions",
    ];
    let metrics = run(&[&base[..], &["metrics"]].concat());
    let report: Value = serde_json::from_slice(&metrics.stdout).unwrap();
    assert_eq!(report["attempts"].as_array().unwrap().len(), 2);
    let fork = run(&[&base[..], &["fork", "--to", "branch"]].concat());
    assert!(fork.status.success(), "{fork:?}");
    let branch = run(&[
        "--session-dir",
        "runs-sessions",
        "--session",
        "branch",
        "sessions",
        "export",
    ]);
    assert!(branch.status.success());
    assert!(
        !String::from_utf8(branch.stdout)
            .unwrap()
            .contains(ticket["key"].as_str().unwrap())
    );
}

#[test]
fn invalid_model_options_fail_before_persisting_a_command() {
    let temp = tempfile::tempdir().unwrap();
    let output = Command::new(support::binary())
        .current_dir(temp.path())
        .env("OMEGA_SESSION_DIR", "sessions")
        .args([
            "--protocol",
            "messages",
            "--temperature",
            "1.5",
            "--id",
            "x",
            "prompt",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("temperature"));
}
