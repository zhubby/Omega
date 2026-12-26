use omega_protocol::{ACP_PROTOCOL_VERSION, AcpErrorCode, CliExitCode, InitializeResponse};

#[test]
fn initialize_response_keeps_legacy_fields_and_version() {
    let value = serde_json::to_value(InitializeResponse::new("omega", "0.3.0")).unwrap();
    assert_eq!(value["protocolVersion"], ACP_PROTOCOL_VERSION);
    assert_eq!(value["agentInfo"]["name"], "omega");
    assert_eq!(value["agentCapabilities"]["loadSession"], true);
}

#[test]
fn full_initialize_and_error_contracts_match_fixed_samples() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/initialize.json")).unwrap();
    let actual = serde_json::to_value(InitializeResponse::new("omega", "0.1.0")).unwrap();
    assert_eq!(actual, expected);
    let errors = [
        AcpErrorCode::ParseError,
        AcpErrorCode::InvalidRequest,
        AcpErrorCode::MethodNotFound,
        AcpErrorCode::InvalidParams,
        AcpErrorCode::SessionBusy,
        AcpErrorCode::SessionNotFound,
        AcpErrorCode::ReconciliationRequired,
        AcpErrorCode::StorageFailure,
        AcpErrorCode::ProtocolVersionUnsupported,
        AcpErrorCode::CursorInvalid,
        AcpErrorCode::CursorExpired,
        AcpErrorCode::ConfigurationMismatch,
        AcpErrorCode::RecoveryConflict,
        AcpErrorCode::ModelTimeout,
    ];
    let actual: Vec<_> = errors
        .into_iter()
        .map(|code| serde_json::json!([code.numeric(), code.name()]))
        .collect();
    let expected: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("fixtures/error-codes.json")).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn protocol_errors_and_cli_exit_codes_are_stable() {
    assert_eq!(AcpErrorCode::SessionNotFound.numeric(), -32002);
    assert_eq!(AcpErrorCode::SessionNotFound.name(), "SESSION_NOT_FOUND");
    assert_eq!(CliExitCode::NeedsApproval as u8, 20);
    assert_eq!(CliExitCode::NeedsReconciliation as u8, 21);
}
