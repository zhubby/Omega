mod support;

use std::{fs, process::Output};

fn stdout(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn rejected(output: Output) {
    assert!(!output.status.success(), "{output:?}");
    assert!(!output.stderr.is_empty(), "{output:?}");
}

#[test]
fn config_path_and_init_respect_xdg_and_never_overwrite_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let xdg = dir.path().join("xdg");
    let path = xdg.join("omega/config.toml");
    let config = |args: &[&str]| {
        support::command(dir.path())
            .env("XDG_CONFIG_HOME", &xdg)
            .arg("config")
            .args(args)
            .output()
            .unwrap()
    };

    assert_eq!(stdout(config(&["path"])).trim(), path.to_str().unwrap());
    assert!(!xdg.exists());
    stdout(config(&["init"]));
    let template = include_str!("../../../examples/config.toml");
    assert_eq!(fs::read_to_string(&path).unwrap(), template);
    assert_eq!(stdout(config(&[])), template);
    assert_eq!(stdout(config(&["show"])), template);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }

    fs::write(&path, "[broken").unwrap();
    assert_eq!(stdout(config(&["path"])).trim(), path.to_str().unwrap());
    rejected(config(&["validate"]));
    rejected(config(&["init"]));
    assert_eq!(fs::read_to_string(&path).unwrap(), "[broken");
    assert!(!dir.path().join("sessions").exists());
}

#[test]
fn config_edits_preserve_comments_and_apply_on_the_next_launch() {
    let dir = tempfile::tempdir().unwrap();
    let config = |args: &[&str]| {
        support::command(dir.path())
            .arg("config")
            .args(args)
            .output()
            .unwrap()
    };
    let path = dir.path().join(".config/omega/config.toml");
    stdout(config(&["set", "model.name", "initial"]));
    assert_eq!(stdout(config(&["get", "model.name"])).trim(), "initial");
    fs::write(
        &path,
        "# local settings\n[model]\nname = 'initial' # keep me\n",
    )
    .unwrap();
    for (key, value) in [
        ("model.name", "local \"custom\""),
        ("model.max_tokens", "512"),
        ("model.temperature", "0.25"),
        ("model.vision", "true"),
        ("mcp.config", "~/missing.json"),
    ] {
        stdout(config(&["set", key, value]));
        assert_eq!(stdout(config(&["get", key])).trim(), value);
    }
    stdout(config(&["validate"]));
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("# local settings") && saved.contains("# keep me"));
    let list = stdout(support::command(dir.path()).arg("models").output().unwrap());
    let models: serde_json::Value = serde_json::from_str(&list).unwrap();
    assert_eq!(models[0]["model"], "local \"custom\"");
    assert_eq!(models[0]["max_tokens"], 512);
    assert_eq!(models[0]["vision"], true);

    stdout(config(&["unset", "model.name"]));
    rejected(config(&["get", "model.name"]));
    assert_eq!(stdout(config(&["get", "model.max_tokens"])).trim(), "512");
    assert!(!dir.path().join("sessions").exists());
}

#[test]
fn config_rejects_invalid_edits_without_changing_the_selected_file() {
    let dir = tempfile::tempdir().unwrap();
    let selected = dir.path().join("other.toml");
    let original = "[model]\nmax_tokens = 512\ncontext_window = 8192\n";
    fs::write(&selected, original).unwrap();
    let config = |args: &[&str]| {
        support::command(dir.path())
            .args(["config", "--config", "other.toml"])
            .args(args)
            .output()
            .unwrap()
    };
    assert_eq!(stdout(config(&["get", "model.max_tokens"])).trim(), "512");
    for (key, value) in [
        ("model.max_tokens", "8192"),
        ("model.vision", "yes"),
        ("permissions.write", "allow"),
        ("permissions.typo", "ask"),
        ("model.api_key", "secret-marker"),
    ] {
        let output = config(&["set", key, value]);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("secret-marker"));
        rejected(output);
        assert_eq!(fs::read_to_string(&selected).unwrap(), original);
    }
    stdout(config(&["set", "permissions.write", "deny"]));
    assert!(fs::read_to_string(&selected).unwrap().contains("deny"));
    rejected(
        support::command(dir.path())
            .args(["config", "--no-config", "init"])
            .output()
            .unwrap(),
    );
    assert!(!dir.path().join(".config/omega/config.toml").exists());
}

#[cfg(unix)]
#[test]
fn editor_repairs_invalid_toml_and_never_replaces_a_newer_or_valid_file_on_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.toml");
    fs::write(&path, "[broken").unwrap();
    let edit = |script: &str| {
        support::command(dir.path())
            .args(["--config", "selected.toml", "config", "edit"])
            .env_remove("VISUAL")
            .env("EDITOR", "sh 'test editor.sh'")
            .env("DRAFT_ACTION", script)
            .output()
            .unwrap()
    };
    fs::write(
        dir.path().join("test editor.sh"),
        r#"set -eu
case "$DRAFT_ACTION" in
    repair) echo 'model.name = "fixed"' > "$1.new"; mv "$1.new" "$1" ;;
    invalid) echo 'permissions.write = "invalid"' > "$1" ;;
    failed) echo 'model.name = "lost"' > "$1"; exit 1 ;;
    concurrent) echo 'model.name = "newer"' > selected.toml; echo 'model.name = "stale"' > "$1" ;;
esac
"#,
    )
    .unwrap();
    stdout(edit("repair"));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "model.name = \"fixed\"\n"
    );
    for scenario in ["invalid", "failed"] {
        rejected(edit(scenario));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "model.name = \"fixed\"\n"
        );
    }
    rejected(edit("concurrent"));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "model.name = \"newer\"\n"
    );
}

#[cfg(unix)]
#[test]
fn config_does_not_replace_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.toml");
    fs::write(&target, "model.name = 'original'").unwrap();
    let link = dir.path().join("link.toml");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    rejected(
        support::command(dir.path())
            .args([
                "config",
                "set",
                "model.name",
                "changed",
                "--config",
                "link.toml",
            ])
            .output()
            .unwrap(),
    );
    assert!(link.is_symlink());
    assert_eq!(
        fs::read_to_string(target).unwrap(),
        "model.name = 'original'"
    );
}
