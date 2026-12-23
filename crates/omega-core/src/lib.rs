use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};

/// Public SDK contract version for the core state machine.
///
/// This value describes the compatibility surface of `omega-core`. It is
/// independent from the ACP wire protocol version and from the Cargo package
/// version. A breaking change to the types re-exported by this crate requires
/// a new major contract version.
pub const API_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<Call>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    Completed(String),
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    Started(String),
    Assistant(Reply),
    ToolResult {
        id: String,
        output: Result<Value, String>,
    },
    Ended(Outcome),
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct State {
    history: Vec<Event>,
    pending: VecDeque<Call>,
    turns: usize,
    calls: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid run transition")]
pub struct InvalidTransition;

impl State {
    pub fn replay(events: &[Event]) -> Result<Self, InvalidTransition> {
        let mut state = Self::default();
        for event in events {
            state.apply(event)?;
        }
        Ok(state)
    }

    pub fn history(&self) -> &[Event] {
        &self.history
    }
    pub fn turns(&self) -> usize {
        self.turns
    }
    pub fn calls(&self) -> usize {
        self.calls
    }
    pub fn pending(&self) -> Option<&Call> {
        self.pending.front()
    }
    pub fn outcome(&self) -> Option<&Outcome> {
        if let Some(Event::Ended(result)) = self.history.last() {
            Some(result)
        } else {
            None
        }
    }

    pub fn apply(&mut self, event: &Event) -> Result<(), InvalidTransition> {
        if self.outcome().is_some() || self.history.is_empty() != matches!(event, Event::Started(_))
        {
            return Err(InvalidTransition);
        }
        match event {
            Event::Started(_) => (),
            Event::Assistant(reply) => {
                let mut ids = HashSet::new();
                if self.pending().is_some()
                    || reply.calls.iter().any(|call| {
                        call.id.trim().is_empty()
                            || call.name.trim().is_empty()
                            || !ids.insert(&call.id)
                    })
                {
                    return Err(InvalidTransition);
                }
                self.turns += 1;
                self.pending.extend(reply.calls.iter().cloned());
            }
            Event::ToolResult { id, .. } => {
                if self.pending().map(|call| &call.id) != Some(id) {
                    return Err(InvalidTransition);
                }
                self.pending.pop_front();
                self.calls += 1;
            }
            Event::Ended(Outcome::Completed(_)) if self.pending().is_some() => {
                return Err(InvalidTransition);
            }
            Event::Ended(_) => (),
        }
        self.history.push(event.clone());
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    Infer,
    ExecuteNext,
    Finish(Outcome),
}

pub trait RunLogic: Send + Sync {
    fn decide(&self, state: &State) -> Decision;
}

pub struct AgentLoop;

impl RunLogic for AgentLoop {
    fn decide(&self, state: &State) -> Decision {
        if state.pending().is_some() {
            return Decision::ExecuteNext;
        }
        match state.history().last() {
            Some(Event::Assistant(reply)) => {
                Decision::Finish(Outcome::Completed(reply.text.clone()))
            }
            Some(Event::Ended(outcome)) => Decision::Finish(outcome.clone()),
            _ => Decision::Infer,
        }
    }
}
