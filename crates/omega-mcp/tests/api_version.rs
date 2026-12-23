use omega_mcp::API_VERSION;

#[test]
fn mcp_contract_version_is_v1() {
    assert_eq!(API_VERSION, 1);
}
