#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn check(fail_at: &str, python_available: bool) -> (std::process::Output, String) {
    let directory = tempfile::tempdir().unwrap();
    let bin = directory.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let log = directory.path().join("commands");
    executable(
        &bin.join("cargo"),
        "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$PWD\" \"$CARGO_NET_OFFLINE\" \"$*\" >> \"$GATE_LOG\"\nif [ \"$1\" = \"$GATE_FAIL_AT\" ]; then exit 73; fi\n",
    );
    if python_available {
        executable(&bin.join("python3"), "#!/bin/sh\nexit 0\n");
    }
    let output = Command::new("/bin/sh")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/release-check.sh"
        ))
        .current_dir(directory.path())
        .env("PATH", &bin)
        .env("GATE_LOG", &log)
        .env("GATE_FAIL_AT", fail_at)
        .env("CARGO_NET_OFFLINE", "false")
        .output()
        .unwrap();
    let commands = fs::read_to_string(log).unwrap_or_default();
    (output, commands)
}

#[test]
fn release_gate_runs_all_checks_offline_from_the_repository_root() {
    let (output, commands) = check("", true);
    assert!(output.status.success(), "{output:?}");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let expected = [
        "fmt --all -- --check",
        "clippy --offline --locked --workspace --all-targets -- -D warnings",
        "test --offline --locked --workspace",
    ]
    .map(|arguments| format!("{}|true|{arguments}\n", root.display()))
    .concat();
    assert_eq!(commands, expected);
    assert!(String::from_utf8_lossy(&output.stdout).contains("Release checks passed"));
}

#[test]
fn release_gate_stops_at_each_failure_and_preserves_exit_code() {
    for (stage, expected_count) in [("fmt", 1), ("clippy", 2), ("test", 3)] {
        let (output, commands) = check(stage, true);
        assert_eq!(output.status.code(), Some(73), "{stage}: {output:?}");
        assert_eq!(commands.lines().count(), expected_count);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Release checks passed"));
    }
}

#[test]
fn release_gate_checks_python_before_running_cargo() {
    let (output, commands) = check("", false);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("python3"));
    assert!(commands.is_empty());
}
