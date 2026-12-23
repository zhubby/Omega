use omega_rig::API_VERSION;

#[test]
fn rig_contract_version_is_v1() {
    assert_eq!(API_VERSION, 1);
}
