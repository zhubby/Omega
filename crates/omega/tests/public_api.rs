use omega::{API_VERSION, AgentLoop, Decision, RunLogic, State};

#[test]
fn facade_contract_version_is_v1() {
    assert_eq!(API_VERSION, 1);
}

#[test]
fn facade_reexports_core_state_machine_contract() {
    let state = State::default();
    assert_eq!(state.turns(), 0);
    assert_eq!(state.calls(), 0);
    assert!(state.history().is_empty());

    let decision = AgentLoop.decide(&state);
    assert_eq!(decision, Decision::Infer);
}
