pub fn binary() -> std::path::PathBuf {
    match std::env::var_os("OMEGA_TEST_CLI_BIN") {
        Some(value) => {
            let path = std::path::PathBuf::from(value);
            assert!(
                path.is_absolute() && path.is_file(),
                "invalid CLI artifact: {path:?}"
            );
            path
        }
        None => env!("CARGO_BIN_EXE_omega").into(),
    }
}

/// Keep user model settings and executable integrations out of test processes.
pub fn command(dir: impl AsRef<std::path::Path>) -> std::process::Command {
    let mut cmd = std::process::Command::new(binary());
    cmd.current_dir(dir.as_ref())
        .env("HOME", dir.as_ref())
        .env_remove("XDG_CONFIG_HOME")
        .env("OMEGA_SESSION_DIR", "sessions");
    cmd
}
