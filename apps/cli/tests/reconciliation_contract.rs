use serde_json::{Value, json};
use std::process::{Command, Output};
mod support;

fn events(output: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("stdout must contain only JSON Lines"))
        .collect()
}

#[test]
fn unresolved_effects_require_reconciliation_without_repeating_tools() {
    verify_unresolved("disconnect");
}

#[test]
fn timed_out_mcp_call_keeps_its_original_ticket() {
    verify_unresolved("stall");
}

fn verify_unresolved(mode: &str) {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("tool-calls");
    let invoke = |extra: &[&str]| {
        Command::new(support::binary())
            .current_dir(directory.path())
            .args([
                "--json",
                "--session-dir",
                "runs-sessions",
                "--id",
                "order-1",
                "--demo",
                "--mcp",
                "python3",
                "--arg",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../crates/omega-mcp/tests/fixture.py"
                ),
                "--arg",
                mode,
                "--tool-timeout",
                "1",
                "--arg",
                log.to_str().unwrap(),
                "order",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let waiting = invoke(&[]);
    assert_eq!(waiting.status.code(), Some(20), "{waiting:?}");
    let ticket: Value = serde_json::from_slice(&waiting.stderr).unwrap();
    assert!(!events(&waiting).is_empty());
    assert!(!log.exists());
    let repeated = invoke(&[]);
    assert_eq!(repeated.status.code(), Some(20), "{repeated:?}");
    assert_eq!(repeated.stderr, waiting.stderr);
    assert_eq!(repeated.stdout, waiting.stdout);
    assert!(!log.exists());

    let uncertain = invoke(&["--approve", ticket["key"].as_str().unwrap()]);
    assert_eq!(uncertain.status.code(), Some(21), "{uncertain:?}");
    let reconciliation: Value = serde_json::from_slice(&uncertain.stderr).unwrap();
    assert_eq!(reconciliation["key"], ticket["key"]);
    assert!(!events(&uncertain).is_empty());
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "order\n");
    let page = Command::new(support::binary())
        .current_dir(directory.path())
        .args([
            "--session-dir",
            "runs-sessions",
            "sessions",
            "replay",
            "--offset",
            "1",
            "--limit",
            "1",
        ])
        .output()
        .unwrap();
    assert_eq!(page.status.code(), Some(21));
    assert_eq!(page.stderr, uncertain.stderr);
    assert_eq!(events(&page), events(&uncertain)[1..2]);
    let still_uncertain = invoke(&[]);
    assert_eq!(
        still_uncertain.status.code(),
        Some(21),
        "{still_uncertain:?}"
    );
    assert_eq!(still_uncertain.stderr, uncertain.stderr);
    assert_eq!(events(&still_uncertain), events(&uncertain));

    let resolved = invoke(&[
        "--reconcile",
        reconciliation["key"].as_str().unwrap(),
        "--result",
        "\"operator verified\"",
    ]);
    assert!(resolved.status.success(), "{resolved:?}");
    assert!(resolved.stderr.is_empty(), "{resolved:?}");
    let history = events(&resolved);
    assert!(
        history
            .iter()
            .any(|event| event["ToolResult"]["output"]["Ok"] == "operator verified")
    );
    assert_eq!(
        history.last().unwrap(),
        &json!({"Ended": {"Completed": "demo complete"}})
    );
    let replay = invoke(&[]);
    assert!(replay.status.success(), "{replay:?}");
    assert_eq!(events(&replay), history);
    assert!(replay.stderr.is_empty());
    assert_eq!(std::fs::read_to_string(log).unwrap(), "order\n");
}
