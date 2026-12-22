mod support;

#[test]
fn acp_stdio_contract() {
    let binary = support::binary();
    let output = std::process::Command::new("python3")
        .args([
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/client.py"),
            binary.to_str().unwrap(),
        ])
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
            let output = std::process::Command::new(support::binary())
                .args([option, value])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&output.stderr).contains(option));
        }
    }
}

#[test]
fn write_mode_requires_an_explicit_workspace() {
    let output = std::process::Command::new(support::binary())
        .arg("--allow-write")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--workspace-root"));
}

#[test]
fn recovery_never_creates_a_missing_database() {
    let path = std::env::temp_dir().join(format!("omega-missing-{}.db", uuid::Uuid::new_v4()));
    let output = std::process::Command::new(support::binary())
        .args([
            "--db",
            path.to_str().unwrap(),
            "--workspace-root",
            std::env::temp_dir().to_str().unwrap(),
            "--allow-write",
            "recovery",
            "list",
        ])
        .output()
        .unwrap();
    let created = path.exists();
    if created {
        std::fs::remove_file(&path).unwrap();
    }
    assert!(!created, "recovery created a new database");
    assert!(!output.status.success());
}
