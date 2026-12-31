use omega_jsonl::{API_VERSION, SNAPSHOT_VERSION};

#[test]
fn jsonl_contract_and_snapshot_versions_are_explicit() {
    assert_eq!(API_VERSION, 1);
    assert_eq!(SNAPSHOT_VERSION, 3);
}
