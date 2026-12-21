#![cfg(unix)]

#[test]
fn rc_export_and_orchestration_contracts() {
    let output = std::process::Command::new("python3")
        .args([
            "-B",
            "-m",
            "unittest",
            "discover",
            "-s",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/tests"),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
