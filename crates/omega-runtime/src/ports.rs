use crate::{CancellationToken, async_trait};
use futures::stream::{self, BoxStream};
use omega_core::{Call, Event, State};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

/// Declares the effects a tool may have so hosts can make policy decisions
/// before registering or approving it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCapabilities {
    pub read: bool,
    pub write: bool,
    pub network: bool,
    pub secret: bool,
    pub destructive: bool,
}

impl ToolCapabilities {
    pub const fn read_only() -> Self {
        Self {
            read: true,
            ..Self::none()
        }
    }

    pub const fn write() -> Self {
        Self {
            write: true,
            ..Self::none()
        }
    }

    pub const fn network() -> Self {
        Self {
            network: true,
            ..Self::none()
        }
    }

    pub const fn none() -> Self {
        Self {
            read: false,
            write: false,
            network: false,
            secret: false,
            destructive: false,
        }
    }

    pub const fn is_side_effecting(self) -> bool {
        self.write || self.network || self.secret || self.destructive
    }
}

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub binding: String,
    pub name: String,
    pub schema: Value,
    /// Optional JSON Schema for the executor result.
    pub output_schema: Option<Value>,
    pub capabilities: ToolCapabilities,
    /// Maximum number of executions in flight for this tool. `None` is unlimited.
    pub max_concurrency: Option<usize>,
}
impl ToolSpec {
    pub fn new(name: impl Into<String>, schema: Value) -> Self {
        Self {
            binding: "v1".into(),
            name: name.into(),
            schema,
            output_schema: None,
            capabilities: ToolCapabilities::default(),
            max_concurrency: None,
        }
    }

    pub fn with_output_schema(mut self, schema: Value) -> Self {
        self.output_schema = Some(schema);
        self
    }

    pub fn with_capabilities(mut self, capabilities: ToolCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn with_max_concurrency(mut self, limit: usize) -> Self {
        self.max_concurrency = Some(limit);
        self
    }
}

#[derive(Debug, Clone)]
pub struct ModelRequest {
    pub history: Vec<Event>,
    pub tools: Vec<ToolSpec>,
}
#[derive(Debug, Clone)]
pub enum Frame {
    Text(String),
    Call(Call),
    Done,
}
pub type ModelStream = BoxStream<'static, Result<Frame, String>>;

pub trait Model: Send + Sync {
    fn stream(&self, request: ModelRequest, cancel: CancellationToken) -> ModelStream;
}

pub trait ContextBuilder: Send + Sync {
    fn build(&self, previous: &[Event], state: &State) -> Result<Vec<Event>, String>;
    fn build_with_report(
        &self,
        previous: &[Event],
        state: &State,
    ) -> Result<crate::ContextSelection, String> {
        let events = self.build(previous, state)?;
        let report = crate::ContextReport::measure(previous.len() + state.history().len(), &events);
        Ok(crate::ContextSelection { events, report })
    }
    /// `state` includes any skill instructions for the model. Retrieval should
    /// search with the original user input in `query`.
    fn build_with_query(
        &self,
        previous: &[Event],
        state: &State,
        _query: &str,
    ) -> Result<crate::ContextSelection, String> {
        self.build_with_report(previous, state)
    }
    fn configuration(&self) -> Option<String> {
        None
    }
}
pub struct FullHistory;
impl ContextBuilder for FullHistory {
    fn build(&self, previous: &[Event], state: &State) -> Result<Vec<Event>, String> {
        Ok(previous.iter().chain(state.history()).cloned().collect())
    }
}

pub trait Policy: Send + Sync {
    fn allow(&self, call: &Call) -> bool;
}
impl<Rule: Fn(&Call) -> bool + Send + Sync> Policy for Rule {
    fn allow(&self, call: &Call) -> bool {
        self(call)
    }
}

pub struct AuthorizedAction(pub(crate) Call, pub(crate) String, pub(crate) Option<Value>);
impl AuthorizedAction {
    pub fn idempotency_key(&self) -> &str {
        &self.1
    }
    pub fn call(&self) -> &Call {
        &self.0
    }
    pub fn prepared(&self) -> Option<&Value> {
        self.2.as_ref()
    }
}

#[async_trait]
pub trait Executor: Send + Sync {
    fn prepare(&self, _call: &Call) -> Result<Option<Value>, String> {
        Ok(None)
    }
    fn uncertain(&self, _error: &str) -> bool {
        false
    }
    fn replay_safe(&self) -> bool {
        false
    }
    async fn execute(
        &self,
        action: AuthorizedAction,
        cancel: CancellationToken,
    ) -> Result<Value, String>;
}

#[derive(Clone)]
pub struct ScriptedModel {
    turns: Arc<Mutex<VecDeque<Vec<Frame>>>>,
    requests: Arc<Mutex<Vec<ModelRequest>>>,
}
impl ScriptedModel {
    pub fn new(turns: impl IntoIterator<Item = Vec<Frame>>) -> Self {
        Self {
            turns: Arc::new(Mutex::new(turns.into_iter().collect())),
            requests: Arc::default(),
        }
    }
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().unwrap().clone()
    }
}
impl Model for ScriptedModel {
    fn stream(&self, request: ModelRequest, _cancel: CancellationToken) -> ModelStream {
        self.requests.lock().unwrap().push(request);
        match self.turns.lock().unwrap().pop_front() {
            Some(frames) => Box::pin(stream::iter(frames.into_iter().map(Ok))),
            None => Box::pin(stream::once(async { Err("script exhausted".into()) })),
        }
    }
}
