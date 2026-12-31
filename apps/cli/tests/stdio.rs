fn binary() -> std::path::PathBuf {
    match std::env::var_os("OMEGA_TEST_ACP_BIN") {
        Some(value) => {
            let path = std::path::PathBuf::from(value);
            assert!(
                path.is_absolute() && path.is_file(),
                "invalid ACP artifact: {path:?}"
            );
            path
        }
        None => env!("CARGO_BIN_EXE_omega").into(),
    }
}

fn acp() -> std::process::Command {
    let mut command = std::process::Command::new(binary());
    command.arg("acp");
    command
}

#[test]
fn acp_stdio_contract() {
    let output = std::process::Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/client.py"))
        .arg(binary())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn timeouts_require_positive_whole_seconds() {
    for option in ["--model-timeout", "--tool-timeout"] {
        for value in ["0", "0.5"] {
            let output = acp().args([option, value]).output().unwrap();
            assert_eq!(output.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&output.stderr).contains(option));
        }
    }
}

#[test]
fn write_mode_requires_an_explicit_workspace() {
    let output = acp().arg("--allow-write").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--workspace-root"));
}

#[test]
fn recovery_never_creates_a_missing_session_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing-sessions");
    let output = acp()
        .arg("--session-dir")
        .arg(&path)
        .arg("--workspace-root")
        .arg(dir.path())
        .args(["--allow-write", "recovery", "list"])
        .output()
        .unwrap();
    assert!(!path.exists(), "recovery created a new session directory");
    assert!(!output.status.success());
}
