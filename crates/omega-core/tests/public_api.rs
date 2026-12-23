use omega_core::{API_VERSION, AgentLoop, Decision, RunLogic, State};

#[test]
fn core_contract_version_is_v1() {
    assert_eq!(API_VERSION, 1);
}

#[test]
fn core_state_machine_has_a_stable_empty_decision() {
    assert_eq!(AgentLoop.decide(&State::default()), Decision::Infer);
}
