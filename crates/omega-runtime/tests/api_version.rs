use omega_runtime::API_VERSION;

#[test]
fn runtime_contract_version_is_v1() {
    assert_eq!(API_VERSION, 1);
}
