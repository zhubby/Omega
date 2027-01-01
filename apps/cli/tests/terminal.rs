mod support;

use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn default_sessions_are_scoped_to_the_working_directory_and_shared_with_the_cli() {
    let home = tempfile::tempdir().unwrap();
    for project in ["one", "two"] {
        let cwd = home.path().join(project);
        fs::create_dir(&cwd).unwrap();
        let command = || {
            let mut cmd = support::command(&cwd);
            cmd.env("HOME", home.path()).env_remove("OMEGA_SESSION_DIR");
            cmd
        };
        let mut child = command()
            .args(["--demo", "--session", project])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"hello\n/quit\n")
            .unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
        let list = command().args(["sessions", "list"]).output().unwrap();
        assert!(list.status.success(), "{list:?}");
        let sessions: Vec<String> = serde_json::from_slice(&list.stdout).unwrap();
        assert_eq!(sessions, [project]);
        assert_eq!(fs::read_dir(&cwd).unwrap().count(), 0);
    }
}

#[test]
fn conversation_history_branch_and_resume() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = support::command(dir.path())
        .arg("--demo")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"hello\n/fork review\nsecond\n/status\n/resume\n/quit\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("Echo hello") && text.contains("Branched to review"),
        "{text}"
    );
    assert_eq!(text.matches("Echo second").count(), 2, "{text}");
}

#[test]
fn files_models_images_and_branch_navigation() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "workspace reference").unwrap();
    std::fs::write(dir.path().join("shot.png"), b"\x89PNG\r\n\x1a\nTEST").unwrap();
    std::fs::write(dir.path().join("models.json"),r#"{"local":{"protocol":"chat","model":"sample","vision":true,"endpoint":"http://127.0.0.1:1","max_tokens":100,"context_window":20000}}"#).unwrap();
    let mut child = support::command(dir.path())
        .args([
            "tui",
            "--demo",
            "--workspace-root",
            ".",
            "--models-file",
            "models.json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"/model local\nread @note.txt\n/clone branch first clone\n/tree first\n/switch terminal\n/image shot.png hello\n/resume\n/quit\n").unwrap();
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success()
            && text.contains("Selected local")
            && text.contains("workspace reference")
            && text.contains("branch ← terminal · first clone")
            && text.contains("Switched to terminal"),
        "{text}"
    );
    assert_eq!(text.matches("Echo hello").count(), 2, "{text}");
    assert!(!text.contains("TEST"), "{text}");
}

#[cfg(unix)]
#[test]
fn interactive_terminal_handles_unicode_paste_resize_approval_and_cancel() {
    let output = Command::new("python3")
        .args(["-B", "tests/pty.py"])
        .arg(support::binary())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn global_config_is_optional_but_invalid_or_explicitly_missing_files_fail() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    fs::create_dir(&project).unwrap();
    let config = home.path().join(".config/omega/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let run = |args: &[&str]| {
        Command::new(support::binary())
            .current_dir(&project)
            .env("HOME", home.path())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("OMEGA_SESSION_DIR")
            .args(args)
            .output()
            .unwrap()
    };

    fs::write(project.join("config.toml"), "invalid project file").unwrap();
    assert!(run(&["--demo"]).status.success());
    assert!(!config.exists());
    let missing = run(&["--demo", "--config", "absent.toml"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("absent.toml"));

    for invalid in [
        "[model",
        "[permissions]\nwrite = 'typo'",
        "[model]\napi_key = 'private-marker'",
        "[model]\nendpoint = 'https://private-marker@example.com'",
        "[model]\nmax_tokens = 0",
        "[model]\nmax_tokens = 10\ncontext_window = 10",
        "[model]\nmax_retries = 6",
    ] {
        fs::write(&config, invalid).unwrap();
        let output = run(&["--demo"]);
        assert!(!output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("config.toml"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-marker"));
    }
    assert!(run(&["--help"]).status.success());
    assert!(run(&["--no-config", "--demo"]).status.success());
    assert_eq!(
        run(&["--no-config", "--config", "chosen.toml"])
            .status
            .code(),
        Some(2)
    );
    fs::write(project.join("chosen.toml"), "[workspace]\nroot = '.'").unwrap();
    assert!(
        run(&["tui", "--config", "chosen.toml", "--demo"])
            .status
            .success()
    );
}

#[test]
fn local_config_lists_direct_models_and_respects_workspace_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join(".config/omega/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        r#"
[model]
name = "custom"
provider = "anthropic"
endpoint = "https://private.example"
max_tokens = 512
context_window = 8192
[workspace]
enabled = false
[permissions]
write = "deny"
"#,
    )
    .unwrap();
    let run = |args: &[&str]| support::command(dir.path()).args(args).output().unwrap();
    let listed = run(&["models"]);
    assert!(listed.status.success(), "{listed:?}");
    assert!(!String::from_utf8_lossy(&listed.stdout).contains("private.example"));
    let models: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(models[0]["model"], "custom");
    assert_eq!(models[0]["protocol"], "messages");
    assert_eq!(models[0]["max_tokens"], 512);
    assert_eq!(models[0]["context_window"], 8192);
    let overridden = run(&[
        "models",
        "--model",
        "cli",
        "--protocol",
        "chat",
        "--max-tokens",
        "4096",
    ]);
    let models: serde_json::Value = serde_json::from_slice(&overridden.stdout).unwrap();
    assert_eq!(models[0]["model"], "cli");
    assert_eq!(models[0]["protocol"], "chat");
    assert_eq!(models[0]["max_tokens"], 4096);
    let skipped = run(&["models", "--no-config"]);
    let models: serde_json::Value = serde_json::from_slice(&skipped.stdout).unwrap();
    assert_eq!(models[0]["model"], "qwen3");
    assert!(run(&["--demo"]).status.success());
    for flag in ["--trust-reads", "--allow-write", "--trust-project"] {
        let disabled = run(&["--demo", flag]);
        assert!(!disabled.status.success());
        assert!(String::from_utf8_lossy(&disabled.stderr).contains("--workspace-root"));
    }
    let denied = run(&["--demo", "--workspace-root", ".", "--large-edits"]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("--allow-write"));
    assert!(
        run(&[
            "--demo",
            "--workspace-root",
            ".",
            "--large-edits",
            "--allow-write"
        ])
        .status
        .success()
    );
}
