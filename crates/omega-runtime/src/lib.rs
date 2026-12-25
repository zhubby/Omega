mod coding;
mod content;
mod context;
mod control;
mod engineering;
mod environment;
mod memory;
pub use memory::ConversationFacts;
mod model_report;
mod observability;
mod parallel;
mod ports;
mod skills;
mod store;
mod subtasks;
mod token_budget;

pub use async_trait::async_trait;
pub use coding::*;
pub use content::*;
pub use context::*;
pub use control::*;
pub use engineering::*;
pub use environment::*;
pub use model_report::*;
pub use observability::redact_identifier;
pub use ports::*;
pub use skills::*;
pub use store::*;
pub use subtasks::{Subtask, SubtaskBudget, SubtaskReport};
pub use token_budget::*;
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

#[derive(serde::Serialize)]
#[serde(untagged)]
enum ToolIdentity<'a> {
    Legacy(&'a str, &'a serde_json::Value, &'a str),
    Current(
        &'a str,
        &'a serde_json::Value,
        &'a Option<serde_json::Value>,
        ToolCapabilities,
        Option<usize>,
        &'a str,
    ),
}
impl<'a> ToolIdentity<'a> {
    fn new(t: &'a ConfiguredTool, legacy: bool) -> Self {
        if legacy {
            Self::Legacy(&t.name, &t.schema, &t.binding)
        } else {
            Self::Current(
                &t.name,
                &t.schema,
                &t.output_schema,
                t.capabilities,
                t.max_concurrency,
                &t.binding,
            )
        }
    }
}
struct Registered {
    spec: ConfiguredTool,
    schema: jsonschema::Validator,
    output_schema: Option<jsonschema::Validator>,
    executor: Box<dyn Executor>,
    concurrency: Option<Arc<Semaphore>>,
}

type VisibilityRule = dyn Fn(&str, &[Event]) -> bool + Send + Sync;
type ApprovalRule = dyn Fn(&Call, ToolCapabilities) -> bool + Send + Sync;
type Observer = dyn Fn(&RunId, &RuntimeEvent) + Send + Sync;
pub struct Builder {
    approval: Option<(String, u64)>,
    approval_rule: Option<Box<ApprovalRule>>,
    visibility: Vec<Box<VisibilityRule>>,
    observer: Option<Arc<Observer>>,
    parallelism: usize,
    tokens: Option<TokenBudget>,
    summary_model: Option<(String, Box<dyn Model>)>,
    history_window: Option<usize>,
    child_feedback: bool,
    model_timeout: Option<Duration>,
    tool_timeout: Option<Duration>,
    version: String,
    model: Box<dyn Model>,
    tools: Vec<(ConfiguredTool, Box<dyn Executor>)>,
    logic: Box<dyn RunLogic>,
    policy: Box<dyn Policy>,
    context: Box<dyn ContextBuilder>,
    skills: Vec<Skill>,
    store: Arc<dyn RunStore>,
    limits: (usize, usize),
    subtask_limits: (usize, usize),
}

impl Builder {
    /// Narrow both model-facing and callable tools. Filters are conjunctive.
    /// Expressions may inspect only committed events of the current command.
    /// Include changes in the host version to invalidate stale approvals.
    pub fn tool_visibility(
        mut self,
        rule: impl Fn(&str, &[Event]) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.visibility.push(Box::new(rule));
        self
    }
    fn visible(&self, name: &str, events: &[Event]) -> bool {
        self.visibility.iter().all(|rule| rule(name, events))
    }
    /// Restrict inference to the last N prior commands, plus the active command.
    /// This does not remove any persisted history or change replay semantics.
    pub fn history_window(mut self, prior: usize) -> Self {
        self.history_window = Some(prior);
        self
    }
    /// Limit the number of independent reads in each batch. Serial by default.
    pub fn parallel_reads(mut self, limit: usize) -> Self {
        self.parallelism = limit;
        self
    }
    /// Filter approvals for already-authorized tools. Never bypasses policy.
    /// Change the host version whenever the rule changes.
    pub fn approval_when(
        mut self,
        rule: impl Fn(&Call, ToolCapabilities) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.approval_rule = Some(Box::new(rule));
        self
    }
    /// Nonblocking post-commit lifecycle hook. Observer failures do not affect the run.
    pub fn observe(
        mut self,
        observer: impl Fn(&RunId, &RuntimeEvent) + Send + Sync + 'static,
    ) -> Self {
        self.observer = Some(Arc::new(observer));
        self
    }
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
    pub fn tool(
        mut self,
        spec: impl Into<ConfiguredTool>,
        executor: impl Executor + 'static,
    ) -> Self {
        self.tools.push((spec.into(), Box::new(executor)));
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
        if self
            .tokens
            .is_some_and(|b| b.reserve >= b.window || b.reserve == 0)
            || !(1..=64).contains(&self.parallelism)
            || (self.approval_rule.is_some() && self.approval.is_none())
        {
            return Err(Error::Configuration);
        }
        let mut tools = BTreeMap::new();
        for (spec, executor) in self.tools.drain(..) {
            if spec.name.trim().is_empty() || tools.contains_key(&spec.name) {
                return Err(Error::InvalidTool(spec.spec.name));
            }
            if spec.parallel
                && (spec.capabilities != ToolCapabilities::read_only() || !executor.replay_safe())
            {
                return Err(Error::InvalidTool(
                    "parallel tools must be replay-safe independent reads".into(),
                ));
            }
            if spec
                .max_concurrency
                .is_some_and(|v| v == 0 || v > Semaphore::MAX_PERMITS)
            {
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
            gates: Default::default(),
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
            approval_rule: None,
            visibility: vec![],
            observer: None,
            parallelism: 1,
            tokens: None,
            summary_model: None,
            history_window: None,
            child_feedback: false,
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

    fn configuration(&self) -> Result<RunConfig, Error> {
        let current = self.identity(false)?;
        // v1.0 serialized no control fields. Accept its exact identity only
        // where all control values are unchanged defaults.
        let legacy = (!self.0.tools.is_empty()
            && self.0.tools.values().all(|t| {
                t.spec.capabilities == ToolCapabilities::none()
                    && t.spec.output_schema.is_none()
                    && t.spec.max_concurrency.is_none()
                    && !t.spec.parallel
            }))
        .then(|| self.identity(true))
        .transpose()?;
        Ok(RunConfig {
            current,
            legacy,
            input_blocks: vec![],
        })
    }
    fn identity(&self, legacy: bool) -> Result<String, Error> {
        let config = &self.0.config;
        let mut identity = serde_json::to_string(&(
            &config.version,
            &config.approval,
            config.limits,
            self.0
                .tools
                .values()
                .map(|tool| {
                    let t = &tool.spec;
                    ToolIdentity::new(t, legacy)
                })
                .collect::<Vec<_>>(),
        ))
        .map_err(|_| Error::Configuration)?;
        let parallel: Vec<_> = self
            .0
            .tools
            .values()
            .filter(|t| t.spec.parallel)
            .map(|t| &t.spec.name)
            .collect();
        if let Some(prior) = config.history_window {
            identity = serde_json::to_string(&(identity, "history-window-v1", prior))
                .map_err(|_| Error::Configuration)?;
        }
        if config.tokens.is_some() || config.child_feedback {
            identity = serde_json::to_string(&(identity, config.tokens, config.child_feedback))
                .map_err(|_| Error::Configuration)?;
        }
        if let Some((name, _)) = &config.summary_model {
            identity = serde_json::to_string(&(identity, "summary-model", name))
                .map_err(|_| Error::Configuration)?;
        }
        if !config.visibility.is_empty() {
            identity =
                serde_json::to_string(&(identity, "restricted-tools-v1", config.visibility.len()))
                    .map_err(|_| Error::Configuration)?;
        }
        if config.approval_rule.is_some() {
            identity = serde_json::to_string(&(identity, "approval-rule-v1"))
                .map_err(|_| Error::Configuration)?;
        }
        if !parallel.is_empty() {
            identity = serde_json::to_string(&(identity, "parallel-v1", parallel))
                .map_err(|_| Error::Configuration)?;
        }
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

    fn session_gate(&self, session: &str) -> Result<Arc<std::sync::Mutex<()>>, Error> {
        let mut gates = self.0.gates.lock().map_err(|_| Error::Storage)?;
        gates.retain(|_, gate| gate.strong_count() > 0);
        let entry = gates.entry(session.into()).or_default();
        if let Some(gate) = entry.upgrade() {
            return Ok(gate);
        }
        let gate = Arc::new(std::sync::Mutex::new(()));
        *entry = Arc::downgrade(&gate);
        Ok(gate)
    }

    /// Run synchronous storage and validation work off the async worker.
    pub async fn start_async(
        &self,
        session: &str,
        input: &str,
        command: &str,
    ) -> Result<RunHandle, Error> {
        let runtime = self.clone();
        let (session, input, command) = (session.to_owned(), input.to_owned(), command.to_owned());
        tokio::task::spawn_blocking(move || runtime.start(&session, &input, &command))
            .await
            .map_err(|_| Error::Storage)?
    }

    /// Reattach to a background run with its persisted original input.
    pub fn resume(&self, session: &str, command: &str) -> Result<RunHandle, Error> {
        let snapshot = self.0.config.store.load(session)?;
        snapshot.validate()?;
        let record = snapshot
            .runs
            .into_iter()
            .find(|r| r.command == command)
            .ok_or(Error::Stale)?;
        let Some(Event::Started(input)) = record.events.first() else {
            return Err(Error::Stale);
        };
        self.start_with_blocks(session, input, command, record.content.input)
    }

    fn stored_reconciliation(&self, session: &str) -> Result<(Session, Ticket), Error> {
        let snapshot = self.0.config.store.load(session)?;
        snapshot.recovery_state()?;
        let record = snapshot.runs.last().ok_or(Error::Stale)?;
        if !self.configuration()?.accepts(&record.config) {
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
        let gate = self.session_gate(session)?;
        let _guard = gate.lock().map_err(|_| Error::Storage)?;
        let mut handles = self.0.handles.lock().map_err(|_| Error::Storage)?;
        handles.retain(|_, run| run.strong_count() > 0);
        if handles.keys().any(|(key, _)| key == session) {
            return Err(Error::Busy);
        }
        drop(handles);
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
        let gate = self.session_gate(session)?;
        let _guard = gate.lock().map_err(|_| Error::Storage)?;
        let mut handles = self.0.handles.lock().map_err(|_| Error::Storage)?;
        handles.retain(|_, run| run.strong_count() > 0);
        if handles.keys().any(|(key, _)| key == session) {
            return Err(Error::Busy);
        }
        drop(handles);
        let (mut snapshot, pending) = self.stored_reconciliation(session)?;
        if snapshot.revision != revision {
            return Err(Error::Conflict);
        }
        if &pending != ticket {
            return Err(Error::Stale);
        }
        snapshot.resolve_effect(revision, ticket, &ticket.principal, output)?;
        self.0.config.store.commit_latest(session, &snapshot)?;
        tracing::info!(target: "omega::runtime", session = %redact_identifier(session),
            call_id = %redact_identifier(&ticket.call.id), "stored_reconciliation_resolved");
        Ok(())
    }

    pub fn start(&self, session: &str, input: &str, command: &str) -> Result<RunHandle, Error> {
        self.start_with_blocks(session, input, command, vec![])
    }

    /// Start a command with ordered text and inline images. The same command
    /// id requires identical content, even when the text is unchanged.
    pub fn start_content(
        &self,
        session: &str,
        blocks: Vec<InputBlock>,
        command: &str,
    ) -> Result<RunHandle, Error> {
        if let [InputBlock::Text(text)] = blocks.as_slice() {
            return self.start(session, text, command);
        }
        let input = InputBlock::project(&blocks)?;
        if blocks.iter().any(InputBlock::is_image) && !self.0.config.model.supports_images() {
            return Err(Error::Configuration);
        }
        self.start_with_blocks(session, &input, command, blocks)
    }

    fn start_with_blocks(
        &self,
        session: &str,
        input: &str,
        command: &str,
        blocks: Vec<InputBlock>,
    ) -> Result<RunHandle, Error> {
        tracing::info!(
            target: "omega::runtime",
            session = %redact_identifier(session),
            command = %redact_identifier(command),
            input_bytes = input.len(),
            "run_start_requested"
        );
        let host = tokio::runtime::Handle::try_current().map_err(|_| Error::NoRuntime)?;
        let gate = self.session_gate(session)?;
        let _guard = gate.lock().map_err(|_| Error::Storage)?;
        let mut handles = self.0.handles.lock().map_err(|_| Error::Storage)?;
        let key = (session.to_owned(), command.to_owned());
        handles.retain(|_, run| run.strong_count() > 0);
        if let Some(inner) = handles.get(&key).and_then(std::sync::Weak::upgrade) {
            let handle = RunHandle(inner);
            if !handle.read(|run| {
                matches!(run.events.first(), Some(Event::Started(text)) if text == input)
                    && run.content.input == blocks
            })? {
                return Err(Error::CommandConflict);
            }
            drop(handles);
            tracing::debug!(target: "omega::runtime", run_id = %redact_identifier(handle.run_id().as_str()), "run_reused");
            return Ok(handle);
        }
        drop(handles);
        let config = &self.0.config;
        let mut identity = self.configuration()?;
        identity.input_blocks = blocks;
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
        self.0
            .handles
            .lock()
            .map_err(|_| Error::Storage)?
            .insert(key, Arc::downgrade(&handle.0));
        tracing::info!(target: "omega::runtime", run_id = %redact_identifier(handle.run_id().as_str()),
            session = %redact_identifier(session), command = %redact_identifier(command), active = fresh, "run_opened");
        drop(_guard);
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
                if let Some(observer) = &driver.config.observer
                    && task.read(|r| r.lifecycle.len() == 1).unwrap_or(false)
                {
                    let event = RuntimeEvent::RunStarted {
                        run_id: task.run_id().clone(),
                    };
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        observer(task.run_id(), &event)
                    }));
                }
                loop {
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
                    if !task.finish(outcome).await {
                        break;
                    }
                }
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
    gates: std::sync::Mutex<BTreeMap<String, std::sync::Weak<std::sync::Mutex<()>>>>,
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
            let mut decision = self.config.logic.decide(&state);
            let mut input = None;
            let mut reports = Vec::new();
            let mut layout = None;
            if state.pending().is_none()
                && !matches!(
                    decision,
                    Decision::Finish(Outcome::Failed(_) | Outcome::Cancelled)
                )
            {
                run.wait_boundary().await.map_err(|e| e.to_string())?;
                let finishing = matches!(decision, Decision::Finish(Outcome::Completed(_)));
                if state.turns() > 0 || finishing {
                    input = run
                        .read(|r| r.next_input(finishing).cloned())
                        .map_err(|e| e.to_string())?;
                    if input.is_some() {
                        decision = Decision::Infer;
                    }
                }
            }
            let event = match decision {
                Decision::Infer => {
                    if state.pending().is_some() {
                        return Err("unpaired tool calls".into());
                    }
                    if state.turns() >= run.0.scope.limits.0 {
                        return Err("turn limit".into());
                    }
                    let mut attempt = self
                        .infer(run, &state, input.as_ref(), &mut reports, false)
                        .await;
                    if attempt.is_err()
                        && self.config.tokens.is_some()
                        && reports.last().is_some_and(|r| {
                            r.error == Some(ModelErrorKind::ContextOverflow)
                                && r.first_token_ms.is_none()
                        })
                        && !run.read(|r| r.control.retried).map_err(|e| e.to_string())?
                    {
                        run.change(|r| {
                            r.control.retried = true;
                            r.control.reports.append(&mut reports);
                            Ok(())
                        })
                        .map_err(|e| e.to_string())?;
                        attempt = self
                            .infer(run, &state, input.as_ref(), &mut reports, true)
                            .await;
                    }
                    match attempt {
                        Ok(Some((reply, content))) => {
                            layout = content;
                            Event::Assistant(reply)
                        }
                        Ok(None) => continue,
                        Err(e) => {
                            if !reports.is_empty() {
                                run.change(|r| {
                                    r.control.reports.extend(reports);
                                    Ok(())
                                })
                                .map_err(|e| e.to_string())?;
                            }
                            return Err(e);
                        }
                    }
                }
                Decision::ExecuteNext => {
                    if self.read_batch(run, &mut state).await? {
                        continue;
                    }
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
            run.append(event, reports, layout)
                .map_err(|error| error.to_string())?;
        }
    }

    async fn infer(
        &self,
        run: &RunHandle,
        state: &State,
        input: Option<&QueuedInput>,
        reports: &mut Vec<ModelReport>,
        retry: bool,
    ) -> Result<Option<(Reply, Option<ReplyContent>)>, String> {
        let mut content = ContentHistory::default();
        let mut previous = run.previous(&mut content);
        let mut history = run.read(Record::projected).map_err(|e| e.to_string())?;
        if let Some(next) = input {
            history.push(Event::Started(next.text.clone()));
        }
        let last = history
            .iter()
            .rposition(|e| matches!(e, Event::Started(_)))
            .ok_or("missing user input")?;
        let mut current = history.split_off(last);
        previous.extend(history);
        let Event::Started(ref mut actual) = current[0] else {
            return Err("missing user input".into());
        };
        let query = actual.clone();
        actual.insert_str(0, &self.instructions);
        let projected = State::replay(&current).map_err(|e| e.to_string())?;
        let mut selection = self
            .config
            .context
            .build_with_query(&previous, &projected, &query)?;
        selection.report.skills = self
            .config
            .skills
            .iter()
            .enumerate()
            .map(|(order, skill)| skill.report(order))
            .collect();
        content.select(
            &selection.report.retained_ranges,
            &selection.events,
            previous.len() + current.len(),
        )?;
        let mut request = ModelRequest {
            history: selection.events,
            tools: self
                .tools
                .values()
                .filter(|tool| {
                    run.0.scope.tools.contains(&tool.spec.name)
                        && self.config.visible(&tool.spec.name, state.history())
                })
                .map(|tool| tool.spec.spec.clone())
                .collect(),
        };
        let retry = retry || run.read(|r| r.control.retried).map_err(|e| e.to_string())?;
        let untrimmed = request.history.len();
        let tokens = if let Some(budget) = self.config.tokens {
            Some(
                budget
                    .select(run, &mut request, &mut selection.report, retry, &content)
                    .await?,
            )
        } else {
            None
        };
        if untrimmed != request.history.len() {
            content.select(
                &selection.report.retained_ranges,
                &request.history,
                untrimmed,
            )?;
        }
        if content.has_images() && !self.config.model.supports_images() {
            return Err("model does not support image input".into());
        }
        match run.start_model(selection.report, input, tokens) {
            Err(Error::Stale) if !run.token().is_cancelled() => return Ok(None),
            other => other.map_err(|error| error.to_string())?,
        }
        let started = Instant::now();
        tracing::debug!(
            target: "omega::runtime",
            turns = state.turns(),
            calls = state.calls(),
            "model_request_started"
        );
        let cancel = run.token();
        let attempt = Attempt::new();
        let result = with_timeout(
            self.config.model_timeout,
            &cancel,
            self.response(run, state, request, content, cancel.clone(), &attempt),
        )
        .await;
        reports.extend(attempt.finish(match &result {
            Ok(Ok(_)) => None,
            Ok(Err(_)) => Some(ModelErrorKind::Other),
            Err(_) => Some(ModelErrorKind::Timeout),
        }));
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
            text_bytes = result.0.text.len(),
            tool_calls = result.0.calls.len(),
            "model_request_finished"
        );
        Ok(Some(result))
    }

    async fn response(
        &self,
        run: &RunHandle,
        state: &State,
        request: ModelRequest,
        content: ContentHistory,
        cancel: CancellationToken,
        attempt: &Attempt,
    ) -> Result<(Reply, Option<ReplyContent>), String> {
        let mut stream = self.config.model.stream_content(
            request,
            content.clone(),
            cancel,
            attempt.observer.clone(),
        );
        let mut layout = ReplyContent::default();
        let mut reply = Reply::default();
        while let Some(frame) = stream.next().await {
            let frame = frame?;
            if !matches!(frame, Frame::Done) {
                attempt
                    .first
                    .get_or_init(|| attempt.start.elapsed().as_millis() as u64);
            }
            match frame {
                Frame::Text(text) => {
                    reply.text.push_str(&text);
                    layout.push_text(reply.text.len());
                    run.preview(RuntimeEvent::ModelTextDelta { text });
                }
                Frame::Call(call) => {
                    run.preview(RuntimeEvent::ModelToolCallDelta {
                        call_id: call.id.clone(),
                        name: call.name.clone(),
                        arguments_delta: call.args.to_string(),
                    });
                    layout.blocks.push(ReplyBlock::Call(reply.calls.len()));
                    reply.calls.push(call);
                }
                Frame::Done => {
                    let layout = content.output().unwrap_or(layout);
                    if !layout.valid_for(&reply) {
                        return Err("invalid model reply layout".into());
                    }
                    return Ok((reply, (!layout.canonical()).then_some(layout)));
                }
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

    fn allowed(&self, run: &RunHandle, call: &Call) -> bool {
        self.config.policy.allow(call)
            && (self.config.visibility.is_empty()
                || run
                    .events()
                    .is_ok_and(|events| self.config.visible(&call.name, &events)))
    }
    fn needs_approval(&self, call: &Call, tool: &Registered) -> bool {
        self.config.approval.is_some()
            && self
                .config
                .approval_rule
                .as_ref()
                .is_none_or(|rule| rule(call, tool.spec.capabilities))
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
                    if !self.allowed(run, call) {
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
                    if self.needs_approval(call, tool) {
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
                        && self.allowed(run, call)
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
                || !self.allowed(run, call)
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
            // A queued approval can expire or be revoked while another
            // session owns the permit. No effect has started for this attempt.
            if cancel.is_cancelled() || ticket.is_expired() || !self.allowed(run, call) {
                if retry {
                    persist(Phase::Reconcile(ticket))?;
                    continue;
                }
                return Ok(Some(Err("authorization expired or revoked".into())));
            }
            let queued_ms = started.elapsed().as_millis() as u64;
            persist(Phase::Executing(ticket.clone()))?;
            let executing = Instant::now();
            let work = async {
                let action = AuthorizedAction(
                    call.clone(),
                    ticket.key.clone(),
                    ticket.prepared.clone(),
                    run.preview_writer(),
                );
                match tool.executor.execute(action, cancel.clone()).await {
                    Err(error) if tool.executor.uncertain(&error) => None,
                    result => Some(result),
                }
            };
            let attempt = AssertUnwindSafe(with_timeout(self.config.tool_timeout, &cancel, work))
                .catch_unwind()
                .await;
            tracing::debug!(target:"omega::runtime", queued_ms, execution_ms=executing.elapsed().as_millis() as u64, tool=%redact_identifier(&call.name),"tool_timing");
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
