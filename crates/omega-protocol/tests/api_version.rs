use omega_protocol::{ACP_PROTOCOL_VERSION, API_VERSION};

#[test]
fn protocol_rust_contract_and_acp_wire_versions_are_explicit() {
    assert_eq!(API_VERSION, 1);
    assert_eq!(ACP_PROTOCOL_VERSION, 1);
}
