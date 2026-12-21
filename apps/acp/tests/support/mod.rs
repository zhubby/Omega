pub fn binary() -> std::path::PathBuf {
    match std::env::var_os("OMEGA_TEST_ACP_BIN") {
        Some(value) => {
            let path = std::path::PathBuf::from(value);
            assert!(
                path.is_absolute() && path.is_file(),
                "invalid ACP artifact: {path:?}"
            );
            path
        }
        None => env!("CARGO_BIN_EXE_omega-acp").into(),
    }
}
