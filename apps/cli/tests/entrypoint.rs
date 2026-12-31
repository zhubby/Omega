mod support;

use std::process::{Command, Output};

fn omega(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(support::binary())
        .args(args)
        .current_dir(dir.path())
        .env("OMEGA_SESSION_DIR", "sessions")
        .output()
        .unwrap()
}

#[test]
fn no_arguments_opens_the_terminal() {
    let output = omega(&[]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("terminal · /help"));
}

#[test]
fn implicit_terminal_handles_help_version_and_option_errors() {
    let help = omega(&["--tui-mode", "line", "--help"]);
    assert!(help.status.success(), "{help:?}");
    assert!(String::from_utf8_lossy(&help.stdout).contains("--tui-mode"));
    let version = omega(&["--tui-mode", "line", "--version"]);
    assert!(version.status.success(), "{version:?}");
    assert_eq!(version.stdout, omega(&["--version"]).stdout);
    let invalid = omega(&["--demo", "--allow-write"]);
    assert_eq!(invalid.status.code(), Some(2));
    let message = String::from_utf8(invalid.stderr).unwrap();
    assert!(message.contains("--workspace-root"), "{message}");
    assert!(!message.contains("--mcp"), "{message}");
}

#[test]
fn mode_names_remain_valid_one_shot_prompts() {
    use omega::{RunStore, Session};
    let dir = tempfile::tempdir().unwrap();
    for name in ["tui", "evals", "acp"] {
        let snapshot: Session = serde_json::from_value(serde_json::json!({
            "revision": 1, "runs": [{
                "command": "saved", "events": [{"Started": name}, {"Ended": {"Failed": "unavailable"}}],
                "phase": "Ready", "cancelled": false, "config": "old"
            }]
        })).unwrap();
        omega_jsonl::JsonlStore::open(dir.path().join("sessions"))
            .unwrap()
            .commit(name, &snapshot)
            .unwrap();
        let output = Command::new(support::binary())
            .current_dir(dir.path())
            .env("OMEGA_SESSION_DIR", "sessions")
            .args(["--session", name, "--id", "saved", name])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("unavailable"),
            "{name} {output:?}"
        );
    }
}

#[test]
fn help_describes_each_mode_and_respects_its_options() {
    let root = omega(&["--help"]);
    assert!(root.status.success());
    let text = String::from_utf8(root.stdout).unwrap();
    for (name, option) in [
        ("tui", "--tui-mode"),
        ("acp", "recovery"),
        ("evals", "--suite"),
    ] {
        assert!(text.contains(name), "{text}");
        for args in [[name, "--help"], ["help", name]] {
            let help = omega(&args);
            assert!(help.status.success(), "{help:?}");
            let body = String::from_utf8(help.stdout).unwrap();
            assert!(
                body.contains(&format!("omega {name}")) && body.contains(option),
                "{body}"
            );
            assert!(!body.contains("--approve"), "{body}");
        }
    }
}

#[test]
fn evals_runs_offline_with_machine_readable_output() {
    let output = omega(&["evals", "--scenario", "recovery", "--trials", "1"]);
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["passed"], 1);
    assert_eq!(report["live"], false);
}

#[test]
fn invalid_mode_options_do_not_enter_the_terminal() {
    for args in [
        &["--id", "missing-prompt"][..],
        &["--json"],
        &["--tui-mode", "bad"],
        &["evals", "--demo"],
        &["acp", "--suite"],
        &["tui", "--id", "x"],
        &["--demo", "--id", "x", "hello"],
    ] {
        let output = omega(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
    }
}
