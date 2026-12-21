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
