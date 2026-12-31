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
            let mut cmd = Command::new(support::binary());
            cmd.current_dir(&cwd)
                .env("HOME", home.path())
                .env_remove("OMEGA_SESSION_DIR");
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
    let mut child = Command::new(support::binary())
        .current_dir(dir.path())
        .env("OMEGA_SESSION_DIR", "sessions")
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
    let mut child = Command::new(support::binary())
        .current_dir(dir.path())
        .env("OMEGA_SESSION_DIR", "sessions")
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
