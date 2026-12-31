use std::process::Command;
mod support;

#[test]
fn json_mode_is_accepted_for_machine_output() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("skills/example")).unwrap();
    std::fs::write(
        directory.path().join("skills/example/SKILL.md"),
        "---\nname: example\ndescription: Example\n---\nsecret body",
    )
    .unwrap();
    let result = Command::new(support::binary())
        .current_dir(directory.path())
        .env("OMEGA_SESSION_DIR", "sessions")
        .args(["--json", "--skills-dir", "skills", "--list-skills"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let value: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(value[0]["name"], "example");
    assert!(result.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&result.stdout).contains("secret body"));
    assert!(!directory.path().join("sessions").exists());
}

#[test]
fn empty_skill_catalog_is_one_json_array() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join(".omega/skills")).unwrap();
    let result = Command::new(support::binary())
        .current_dir(directory.path())
        .env("OMEGA_SESSION_DIR", "sessions")
        .args(["--json", "--list-skills"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"[]\n");
    assert!(result.stderr.is_empty());
    assert!(!directory.path().join("sessions").exists());
}
