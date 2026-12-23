mod coding;
mod context;
mod engineering;
mod environment;
mod observability;
mod ports;
mod skills;
mod store;
mod subtasks;

pub use async_trait::async_trait;
pub use coding::*;
pub use context::*;
pub use engineering::*;
pub use environment::*;
pub use observability::redact_identifier;
pub use ports::*;
pub use skills::*;
pub use store::*;
pub use subtasks::{Subtask, SubtaskBudget, SubtaskReport};
pub use tokio_util::sync::CancellationToken;

use futures::{FutureExt, StreamExt};
use omega_core::*;
use std::{
    collections::BTreeMap,
    panic::AssertUnwindSafe,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::Instrument;

/// Public SDK contract version for the runtime APIs.
///
/// The contract version is intentionally separate from the package version so
/// hosts can record the interface they compiled against. It changes only for
/// a breaking change to the public runtime surface.
pub const API_VERSION: u32 = 1;

struct Registered {
    spec: ToolSpec,
    schema: jsonschema::Validator,
    output_schema: Option<jsonschema::Validator>,
    executor: Box<dyn Executor>,
    concurrency: Option<Arc<Semaphore>>,
}

pub struct Builder {
    approval: Option<(String, u64)>,
    model_timeout: Option<Duration>,
    tool_timeout: Option<Duration>,
    version: String,
    model: Box<dyn Model>,
    tools: Vec<(ToolSpec, Box<dyn Executor>)>,
    logic: Box<dyn RunLogic>,
    policy: Box<dyn Policy>,
    context: Box<dyn ContextBuilder>,
    skills: Vec<Skill>,
    store: Arc<dyn RunStore>,
    limits: (usize, usize),
    subtask_limits: (usize, usize),
}

impl Builder {
    /// Limit each model response, including the entire stream up to `Frame::Done`.
    /// By default the runtime imposes no deadline.
    pub fn model_timeout(mut self, limit: Duration) -> Self {
        self.model_timeout = Some(limit);
        self
    }
    /// Limit each asynchronous tool execution, excluding time awaiting approval.
    /// A timeout requests cancellation. Non-replay-safe calls require reconciliation.
    /// By default the runtime imposes no deadline.
    pub fn tool_timeout(mut self, limit: Duration) -> Self {
        self.tool_timeout = Some(limit);
        self
    }
    pub fn subtask_limits(mut self, concurrency: usize, depth: usize) -> Self {
        self.subtask_limits = (concurrency, depth.min(8));
        self
    }
    pub fn skill(mut self, skill: Skill) -> Self {
        self.skills.push(skill);
        self
    }
    pub fn approval(mut self, principal: impl Into<String>, ttl_seconds: u64) -> Self {
        self.approval = Some((principal.into(), ttl_seconds));
        self
    }
    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }
    pub fn tool(mut self, spec: ToolSpec, executor: impl Executor + 'static) -> Self {
        self.tools.push((spec, Box::new(executor)));
        self
    }
    pub fn policy(mut self, policy: impl Policy + 'static) -> Self {
        self.policy = Box::new(policy);
        self
    }
    pub fn logic(mut self, logic: impl RunLogic + 'static) -> Self {
        self.logic = Box::new(logic);
        self
    }
    pub fn context(mut self, context: impl ContextBuilder + 'static) -> Self {
        self.context = Box::new(context);
        self
    }
    pub fn store(mut self, store: Arc<dyn RunStore>) -> Self {
        self.store = store;
        self
    }
    pub fn limits(mut self, turns: usize, calls: usize) -> Self {
        self.limits = (turns, calls);
        self
    }
    pub fn build(mut self) -> Result<Runtime, Error> {
        let mut tools = BTreeMap::new();
        for (spec, executor) in self.tools.drain(..) {
            if spec.name.trim().is_empty() || tools.contains_key(&spec.name) {
                return Err(Error::InvalidTool(spec.name));
            }
            if spec.max_concurrency == Some(0) {
                return Err(Error::InvalidTool(
                    "tool concurrency must be positive".into(),
                ));
            }
            let schema = jsonschema::validator_for(&spec.schema)
                .map_err(|error| Error::InvalidTool(error.to_string()))?;
            let output_schema = spec
                .output_schema
                .as_ref()
                .map(jsonschema::validator_for)
                .transpose()
                .map_err(|error| Error::InvalidTool(error.to_string()))?;
            let concurrency = spec.max_concurrency.map(Semaphore::new).map(Arc::new);
            tools.insert(
                spec.name.clone(),
                Registered {
                    spec,
                    schema,
                    output_schema,
                    executor,
                    concurrency,
                },
            );
        }
        let mut names = std::collections::BTreeSet::new();
        let mut instructions = String::new();
        for skill in &self.skills {
            let name = &skill.metadata.name;
            if !names.insert(name) {
                return Err(Error::Configuration);
            }
            if let Some(allowed) = &skill.metadata.allowed_tools {
                tools.retain(|tool, _| allowed.contains(tool));
            }
            instructions.push_str(&format!(
                "[Skill: {name}]\n{}\n[/Skill]\n\n",
                skill.instructions
            ));
        }
        Ok(Runtime(Arc::new(Driver {
            instructions,
            handles: Default::default(),
            children: Default::default(),
            config: self,
            tools,
        })))
    }
}

#[derive(Clone)]
pub struct Runtime(Arc<Driver>);

impl Runtime {
    pub fn builder(model: impl Model + 'static) -> Builder {
        Builder {
            approval: None,
            model_timeout: None,
            tool_timeout: None,
            version: "v1".into(),
            model: Box::new(model),
            tools: vec![],
            logic: Box::new(AgentLoop),
            policy: Box::new(|_: &Call| false),
            context: Box::new(FullHistory),
            skills: vec![],
            store: Arc::new(MemoryStore::default()),
            limits: (16, 32),
            subtask_limits: (4, 3),
        }
    }

    fn configuration(&self) -> Result<String, Error> {
        let config = &self.0.config;
        let mut identity = serde_json::to_string(&(
            &config.version,
            &config.approval,
            config.limits,
            self.0
                .tools
                .values()
                .map(|tool| {
                    (
                        &tool.spec.name,
                        &tool.spec.schema,
                        &tool.spec.output_schema,
                        &tool.spec.capabilities,
                        &tool.spec.max_concurrency,
                        &tool.spec.binding,
                    )
                })
                .collect::<Vec<_>>(),
        ))
        .map_err(|_| Error::Configuration)?;
        if let Some(context) = config.context.configuration() {
            identity =
                serde_json::to_string(&(identity, context)).map_err(|_| Error::Configuration)?;
        }
        if !config.skills.is_empty() {
            let versions: Vec<_> = config
                .skills
                .iter()
                .map(|skill| (&skill.metadata.name, &skill.digest))
                .collect();
            identity =
                serde_json::to_string(&(identity, versions)).map_err(|_| Error::Configuration)?;
        }
        if config.subtask_limits != (4, 3) {
            identity = serde_json::to_string(&(identity, config.subtask_limits))
                .map_err(|_| Error::Configuration)?;
        }
        Ok(identity)
    }

    fn stored_reconciliation(&self, session: &str) -> Result<(Session, Ticket), Error> {
        let snapshot = self.0.config.store.load(session)?;
        snapshot.recovery_state()?;
        let record = snapshot.runs.last().ok_or(Error::Stale)?;
        if record.config != self.configuration()? {
            return Err(Error::Configuration);
        }
        if record.cancelled
            || matches!(record.events.last(), Some(Event::Ended(_)))
            || !record.children.is_empty()
            || record.joining.is_some()
        {
            return Err(Error::Stale);
        }
        let (Phase::Executing(ticket) | Phase::Reconcile(ticket)) = &record.phase else {
            return Err(Error::Stale);
        };
        let tool = self
            .0
            .tools
            .get(&ticket.call.name)
            .ok_or(Error::Configuration)?;
        if ticket.replay_safe
            || tool.executor.replay_safe()
            || ticket.binding != tool.spec.binding
            || !self.0.config.policy.allow(&ticket.call)
            || !self
                .0
                .config
                .approval
                .as_ref()
                .is_some_and(|(principal, _)| principal == &ticket.principal)
        {
            return Err(Error::Configuration);
        }
        let ticket = ticket.clone();
        Ok((snapshot, ticket))
    }

    pub fn inspect_reconciliation(&self, session: &str) -> Result<(i64, Ticket), Error> {
        let mut handles = self.0.handles.lock().map_err(|_| Error::Storage)?;
        handles.retain(|_, run| run.strong_count() > 0);
        if handles.keys().any(|(key, _)| key == session) {
            return Err(Error::Busy);
        }
        let (snapshot, ticket) = self.stored_reconciliation(session)?;
        Ok((snapshot.revision, ticket))
    }

    pub fn reconcile_stored(
        &self,
        session: &str,
        revision: i64,
        ticket: &Ticket,
        output: Result<serde_json::Value, String>,
    ) -> Result<(), Error> {
        let mut handles = self.0.handles.lock().map_err(|_| Error::Storage)?;
        handles.retain(|_, run| run.strong_count() > 0);
        if handles.keys().any(|(key, _)| key == session) {
            return Err(Error::Busy);
        }
        let (mut snapshot, pending) = self.stored_reconciliation(session)?;
        if snapshot.revision != revision {
            return Err(Error::Conflict);
        }
        if &pending != ticket {
            return Err(Error::Stale);
        }
        let record = snapshot.runs.last_mut().ok_or(Error::Stale)?;
        if record.lifecycle.is_empty() {
            record.initialize_lifecycle()?;
        }
        if matches!(record.phase, Phase::Executing(_)) {
            record.phase = Phase::Reconcile(pending);
            record.record_phase();
        }
        record.reconcile(&ticket.key, &ticket.principal, output)?;
        record.lifecycle.push(RuntimeEvent::ToolCompleted {
            call_id: ticket.call.id.clone(),
            ok: matches!(
                record.events.last(),
                Some(Event::ToolResult { output: Ok(_), .. })
            ),
        });
        snapshot.revision = snapshot.revision.checked_add(1).ok_or(Error::Storage)?;
        self.0.config.store.commit_latest(session, &snapshot)?;
        drop(handles);
        tracing::info!(target: "omega::runtime", session = %redact_identifier(session),
            call_id = %redact_identifier(&ticket.call.id), "stored_reconciliation_resolved");
        Ok(())
    }

    pub fn start(&self, session: &str, input: &str, command: &str) -> Result<RunHandle, Error> {
        tracing::info!(
            target: "omega::runtime",
            session = %redact_identifier(session),
            command = %redact_identifier(command),
            input_bytes = input.len(),
            "run_start_requested"
        );
        let host = tokio::runtime::Handle::try_current().map_err(|_| Error::NoRuntime)?;
        let mut handles = self.0.handles.lock().map_err(|_| Error::Storage)?;
        let key = (session.to_owned(), command.to_owned());
        handles.retain(|_, run| run.strong_count() > 0);
        if let Some(inner) = handles.get(&key).and_then(std::sync::Weak::upgrade) {
            let handle = RunHandle(inner);
            if !handle.read(
                |run| matches!(run.events.first(), Some(Event::Started(text)) if text == input),
            )? {
                return Err(Error::CommandConflict);
            }
            drop(handles);
            tracing::debug!(target: "omega::runtime", run_id = %redact_identifier(handle.run_id().as_str()), "run_reused");
            return Ok(handle);
        }
        let config = &self.0.config;
        let identity = self.configuration()?;
        let scope = subtasks::Scope {
            owner: Arc::downgrade(&self.0),
            parent: None,
            depth: 0,
            limits: config.limits,
            tools: self.0.tools.keys().cloned().collect(),
        };
        let (handle, fresh) = RunHandle::begin(
            config.store.clone(),
            session,
            input,
            command,
            identity,
            scope,
            CancellationToken::new(),
        )?;
        let mut active = Vec::new();
        self.restore_children(&handle, &mut active)?;
        handles.insert(key, Arc::downgrade(&handle.0));
        drop(handles);
        tracing::info!(target: "omega::runtime", run_id = %redact_identifier(handle.run_id().as_str()),
            session = %redact_identifier(session), command = %redact_identifier(command), active = fresh, "run_opened");
        if fresh {
            active.push(handle.clone());
        }
        for task in active {
            self.launch(&host, task);
        }
        Ok(handle)
    }

    fn launch(&self, host: &tokio::runtime::Handle, task: RunHandle) {
        let driver = self.0.clone();
        let span = tracing::info_span!(
            target: "omega::runtime",
            "omega_run",
            run_id = %redact_identifier(task.run_id().as_str()),
            session = %redact_identifier(task.session_key()),
        );
        host.spawn(
            async move {
                let started = Instant::now();
                tracing::debug!(target: "omega::runtime", "run_driver_started");
                let outcome = if let Ok(Some(outcome)) = task.read(|run| run.joining.clone()) {
                    outcome
                } else {
                    let work = AssertUnwindSafe(driver.drive(&task)).catch_unwind();
                    tokio::select! {
                        biased;
                        _ = task.cancelled() => Outcome::Cancelled,
                        result = work => match result {
                            Ok(Ok(outcome)) => outcome,
                            Ok(Err(error)) => Outcome::Failed(error),
                            Err(_) => Outcome::Failed("extension panicked".into()),
                        }
                    }
                };
                task.finish(outcome).await;
                // Only report the durable state, including cancellation while joining children.
                tracing::info!(target: "omega::runtime",
                status = task.status().as_ref().map_or("storage_error", RunStatus::as_str),
                elapsed_ms = started.elapsed().as_millis() as u64, "run_driver_finished");
            }
            .instrument(span),
        );
    }
}

struct Driver {
    children: std::sync::Mutex<BTreeMap<(RunId, String), std::sync::Weak<RunInner>>>,
    instructions: String,
    handles: std::sync::Mutex<BTreeMap<(String, String), std::sync::Weak<RunInner>>>,
    config: Builder,
    tools: BTreeMap<String, Registered>,
}

// Signal any work spawned by the adapter before dropping its future.
async fn with_timeout<F: Future>(
    limit: Option<Duration>,
    cancel: &CancellationToken,
    work: F,
) -> Result<F::Output, tokio::time::error::Elapsed> {
    let Some(limit) = limit else {
        return Ok(work.await);
    };
    tokio::pin!(work);
    tokio::time::timeout(limit, &mut work)
        .await
        .inspect_err(|_| cancel.cancel())
}

impl Driver {
    async fn drive(&self, run: &RunHandle) -> Result<Outcome, String> {
        let mut state = State::replay(&run.events().map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
        loop {
            tokio::task::yield_now().await;
            let event = match self.config.logic.decide(&state) {
                Decision::Infer => {
                    if state.pending().is_some() {
                        return Err("unpaired tool calls".into());
                    }
                    if state.turns() >= run.0.scope.limits.0 {
                        return Err("turn limit".into());
                    }
                    Event::Assistant(self.infer(run, &state).await?)
                }
                Decision::ExecuteNext => {
                    let call = state.pending().ok_or("no pending call")?;
                    if state.calls() >= run.0.scope.limits.1 {
                        return Err("call limit".into());
                    }
                    let Some(output) = self.execute(run, call, state.history().len()).await? else {
                        state = State::replay(&run.events().map_err(|error| error.to_string())?)
                            .map_err(|error| error.to_string())?;
                        continue;
                    };
                    Event::ToolResult {
                        id: call.id.clone(),
                        output,
                    }
                }
                Decision::Finish(outcome) => {
                    state
                        .apply(&Event::Ended(outcome.clone()))
                        .map_err(|error| error.to_string())?;
                    return Ok(outcome);
                }
            };
            state.apply(&event).map_err(|error| error.to_string())?;
            run.append(event).map_err(|error| error.to_string())?;
        }
    }

    async fn infer(&self, run: &RunHandle, state: &State) -> Result<Reply, String> {
        let Some(Event::Started(query)) = state.history().first() else {
            return Err("missing user input".into());
        };
        let projected;
        let state = if self.instructions.is_empty() {
            state
        } else {
            let mut history = state.history().to_vec();
            let Some(Event::Started(input)) = history.first_mut() else {
                return Err("missing skill input".into());
            };
            input.insert_str(0, &self.instructions);
            projected = State::replay(&history).map_err(|error| error.to_string())?;
            &projected
        };
        let mut selection = self
            .config
            .context
            .build_with_query(&run.previous(), state, query)?;
        selection.report.skills = self
            .config
            .skills
            .iter()
            .enumerate()
            .map(|(order, skill)| skill.report(order))
            .collect();
        let request = ModelRequest {
            history: selection.events,
            tools: self
                .tools
                .values()
                .filter(|tool| run.0.scope.tools.contains(&tool.spec.name))
                .map(|tool| tool.spec.clone())
                .collect(),
        };
        run.start_model(selection.report)
            .map_err(|error| error.to_string())?;
        let started = Instant::now();
        tracing::debug!(
            target: "omega::runtime",
            turns = state.turns(),
            calls = state.calls(),
            "model_request_started"
        );
        let cancel = run.token();
        let result = with_timeout(
            self.config.model_timeout,
            &cancel,
            self.response(run, state, request, cancel.clone()),
        )
        .await;
        let result = match result {
            Ok(Ok(reply)) => reply,
            Ok(Err(error)) => {
                tracing::warn!(target: "omega::runtime",
                    elapsed_ms = started.elapsed().as_millis() as u64, "model_request_failed");
                return Err(error);
            }
            Err(_) => {
                tracing::warn!(target: "omega::runtime",
                    elapsed_ms = started.elapsed().as_millis() as u64, "model_request_timed_out");
                return Err("model timeout".into());
            }
        };
        tracing::debug!(
            target: "omega::runtime",
            elapsed_ms = started.elapsed().as_millis() as u64,
            text_bytes = result.text.len(),
            tool_calls = result.calls.len(),
            "model_request_finished"
        );
        Ok(result)
    }

    async fn response(
        &self,
        run: &RunHandle,
        state: &State,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<Reply, String> {
        let mut stream = self.config.model.stream(request, cancel);
        let mut reply = Reply::default();
        while let Some(frame) = stream.next().await {
            match frame? {
                Frame::Text(text) => {
                    reply.text.push_str(&text);
                    run.preview(RuntimeEvent::ModelTextDelta { text });
                }
                Frame::Call(call) => {
                    run.preview(RuntimeEvent::ModelToolCallDelta {
                        call_id: call.id.clone(),
                        name: call.name.clone(),
                        arguments_delta: call.args.to_string(),
                    });
                    reply.calls.push(call);
                }
                Frame::Done => return Ok(reply),
            }
            if reply.text.len() > 1_048_576
                || reply.calls.len() > run.0.scope.limits.1.saturating_sub(state.calls())
            {
                return Err("response budget exceeded".into());
            }
            tokio::task::yield_now().await;
        }
        Err("stream ended without Done".into())
    }

    async fn execute(
        &self,
        run: &RunHandle,
        call: &Call,
        cursor: usize,
    ) -> Result<Option<Result<serde_json::Value, String>>, String> {
        let Some(tool) = self
            .tools
            .get(&call.name)
            .filter(|_| run.0.scope.tools.contains(&call.name))
        else {
            return Ok(Some(Err("unknown tool".into())));
        };
        tracing::debug!(
            target: "omega::runtime",
            tool = %redact_identifier(&tool.spec.name),
            call_id = %redact_identifier(&call.id),
            "tool_request_received"
        );
        if !tool.schema.is_valid(&call.args) {
            return Ok(Some(Err("invalid arguments".into())));
        }
        let mut updates = run.subscribe();
        let persist = |phase| run.transition(phase).map_err(|error| error.to_string());
        loop {
            let Some(phase) = run
                .pending_phase(cursor)
                .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            let retry = matches!(phase, Phase::Executing(_));
            let ticket = match phase {
                Phase::Ready => {
                    if !self.config.policy.allow(call) {
                        return Ok(Some(Err("denied".into())));
                    }
                    let prepared = match tool.executor.prepare(call) {
                        Ok(prepared) => prepared,
                        Err(error) => return Ok(Some(Err(error))),
                    };
                    let (principal, ttl) = self
                        .config
                        .approval
                        .clone()
                        .unwrap_or(("host".into(), u64::MAX));
                    let ticket = Ticket {
                        key: uuid::Uuid::new_v4().to_string(),
                        call: call.clone(),
                        principal,
                        expires: now().saturating_add(ttl),
                        binding: tool.spec.binding.clone(),
                        prepared,
                        replay_safe: tool.executor.replay_safe(),
                    };
                    if self.config.approval.is_some() {
                        persist(Phase::Waiting(ticket))?;
                        tracing::info!(
                            target: "omega::runtime",
                            tool = %redact_identifier(&call.name),
                            call_id = %redact_identifier(&call.id),
                            "tool_approval_requested"
                        );
                        continue;
                    }
                    ticket
                }
                Phase::Waiting(ticket) => {
                    let remaining = ticket.expires.saturating_sub(now());
                    if remaining == 0 {
                        tracing::info!(target: "omega::runtime", "approval_expired");
                        return Ok(Some(Err("approval expired".into())));
                    }
                    let started = Instant::now();
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(remaining),
                        updates.changed(),
                    )
                    .await;
                    tracing::debug!(target: "omega::runtime",
                        elapsed_ms = started.elapsed().as_millis() as u64, "approval_wait_finished");
                    continue;
                }
                Phase::Decided(_, false) => return Ok(Some(Err("rejected".into()))),
                Phase::Decided(mut ticket, true) => {
                    // An approval can outlive the executor that prepared it.
                    ticket.replay_safe &= tool.executor.replay_safe();
                    ticket
                }
                Phase::Executing(ticket)
                    if ticket.replay_safe
                        && tool.executor.replay_safe()
                        && self.config.policy.allow(call)
                        && !ticket.is_expired() =>
                {
                    ticket
                }
                Phase::Executing(ticket) => {
                    persist(Phase::Reconcile(ticket))?;
                    tracing::warn!(target: "omega::runtime", reason = "interrupted", call_id = %redact_identifier(&call.id), "tool_execution_requires_reconciliation");
                    continue;
                }
                Phase::Reconcile(_) => {
                    updates.changed().await.map_err(|error| error.to_string())?;
                    continue;
                }
            };
            if ticket.call != *call
                || ticket.binding != tool.spec.binding
                || ticket.is_expired()
                || !self.config.policy.allow(call)
            {
                return Ok(Some(Err("authorization expired or revoked".into())));
            }
            let started = Instant::now();
            tracing::info!(
                target: "omega::runtime",
                tool = %redact_identifier(&call.name),
                call_id = %redact_identifier(&call.id),
                retry, "tool_execution_started"
            );
            let cancel = run.token();
            let _permit: Option<OwnedSemaphorePermit> = if let Some(limit) = &tool.concurrency {
                Some(tokio::select! {
                    _ = cancel.cancelled() => return Ok(Some(Err("cancelled".into()))),
                    permit = limit.clone().acquire_owned() => permit.map_err(|_| "tool concurrency closed")?,
                })
            } else {
                None
            };
            persist(Phase::Executing(ticket.clone()))?;
            let work = async {
                let action =
                    AuthorizedAction(call.clone(), ticket.key.clone(), ticket.prepared.clone());
                match tool.executor.execute(action, cancel.clone()).await {
                    Err(error) if tool.executor.uncertain(&error) => None,
                    result => Some(result),
                }
            };
            let attempt = AssertUnwindSafe(with_timeout(self.config.tool_timeout, &cancel, work))
                .catch_unwind()
                .await;
            match attempt {
                Ok(Ok(Some(result))) => {
                    let result = match result {
                        Ok(value) => {
                            if tool
                                .output_schema
                                .as_ref()
                                .is_some_and(|schema| !schema.is_valid(&value))
                            {
                                Err("invalid output".into())
                            } else {
                                Ok(value)
                            }
                        }
                        Err(error) => Err(error),
                    };
                    tracing::info!(
                        target: "omega::runtime",
                        tool = %redact_identifier(&call.name),
                        call_id = %redact_identifier(&call.id),
                        ok = result.is_ok(),
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "tool_execution_finished"
                    );
                    return Ok(Some(result));
                }
                Ok(Err(_)) if ticket.replay_safe => {
                    tracing::warn!(
                        target: "omega::runtime",
                        tool = %redact_identifier(&call.name),
                        call_id = %redact_identifier(&call.id),
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "tool_execution_timed_out"
                    );
                    return Ok(Some(Err("tool timeout".into())));
                }
                // A panic, uncertain error or timed-out write may have left an
                // external effect. Keep the same ticket for host verification.
                uncertain => {
                    let reason = match uncertain {
                        Err(_) => "panic",
                        Ok(Err(_)) => "timeout",
                        Ok(Ok(_)) => "uncertain",
                    };
                    persist(Phase::Reconcile(ticket))?;
                    tracing::warn!(
                        target: "omega::runtime",
                        reason,
                        tool = %redact_identifier(&call.name),
                        call_id = %redact_identifier(&call.id),
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "tool_execution_requires_reconciliation"
                    );
                }
            }
        }
    }
}
