use crate::{CancellationToken, EventStream, EventStreamError, RunId, RuntimeEvent};
use omega_core::{Call, Event, Outcome};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;

#[derive(Debug, thiserror::Error, Clone, PartialEq)]
pub enum Error {
    #[error("subtask exceeds parent permissions or belongs to another runtime")]
    SubtaskScope,
    #[error("subtask depth limit exceeded")]
    SubtaskDepth,
    #[error("insufficient run budget")]
    SubtaskBudget,
    #[error("session busy")]
    Busy,
    #[error("command input differs")]
    CommandConflict,
    #[error("invalid tool: {0}")]
    InvalidTool(String),
    #[error("Tokio runtime required")]
    NoRuntime,
    #[error("invalid cursor")]
    Cursor,
    #[error("storage failure")]
    Storage,
    #[error("revision conflict")]
    Conflict,
    #[error("invalid, stale or expired decision")]
    Stale,
    #[error("external effects must be reconciled before cancellation")]
    ReconciliationRequired,
    #[error("run configuration changed")]
    Configuration,
    #[error("unsupported snapshot version")]
    UnsupportedSnapshotVersion,
}

impl Error {
    /// Stable machine-readable identifier for host integrations.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::SubtaskScope => "SUBTASK_SCOPE",
            Self::SubtaskDepth => "SUBTASK_DEPTH",
            Self::SubtaskBudget => "SUBTASK_BUDGET",
            Self::Busy => "BUSY",
            Self::CommandConflict => "COMMAND_CONFLICT",
            Self::InvalidTool(_) => "INVALID_TOOL",
            Self::NoRuntime => "NO_RUNTIME",
            Self::Cursor => "CURSOR",
            Self::Storage => "STORAGE",
            Self::Conflict => "CONFLICT",
            Self::Stale => "STALE",
            Self::ReconciliationRequired => "RECONCILIATION_REQUIRED",
            Self::Configuration => "CONFIGURATION",
            Self::UnsupportedSnapshotVersion => "UNSUPPORTED_SNAPSHOT_VERSION",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Ticket {
    pub key: String,
    pub call: Call,
    pub principal: String,
    pub expires: u64,
    pub binding: String,
    #[serde(default)]
    pub prepared: Option<Value>,
    #[serde(default)]
    pub replay_safe: bool,
}
impl Ticket {
    pub fn is_expired(&self) -> bool {
        now() >= self.expires
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub enum Phase {
    #[default]
    Ready,
    Waiting(Ticket),
    Decided(Ticket, bool),
    Executing(Ticket),
    Reconcile(Ticket),
}
impl Phase {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Waiting(_) => "waiting_approval",
            Self::Decided(_, _) => "decided",
            Self::Executing(_) => "executing",
            Self::Reconcile(_) => "reconcile",
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub command: String,
    pub events: Vec<Event>,
    pub phase: Phase,
    pub cancelled: bool,
    pub config: String,
    #[serde(default)]
    pub(crate) limits: (usize, usize),
    #[serde(default)]
    pub(crate) lifecycle: Vec<RuntimeEvent>,
    #[serde(default)]
    pub(crate) children: std::collections::BTreeMap<String, crate::subtasks::ChildRecord>,
    #[serde(default)]
    pub(crate) joining: Option<Outcome>,
    #[serde(default)]
    context_report: Option<crate::ContextReport>,
    #[serde(default)]
    decisions: HashMap<String, (String, bool)>,
}
impl Record {
    pub fn context_report(&self) -> Option<&crate::ContextReport> {
        self.context_report.as_ref()
    }

    pub(crate) fn initialize_lifecycle(&mut self) -> Result<(), Error> {
        let run_id = RunId::new(format!("run-{}", uuid::Uuid::new_v4().simple()))
            .map_err(|_| Error::Storage)?;
        self.lifecycle.push(RuntimeEvent::RunStarted { run_id });
        for event in &self.events {
            if matches!(event, Event::Assistant(_)) {
                self.lifecycle.push(RuntimeEvent::ModelStarted);
            }
            if let Some(event) = committed_event(event) {
                self.lifecycle.push(event);
            }
        }
        if !matches!(self.events.last(), Some(Event::Ended(_))) {
            self.record_phase();
        }
        Ok(())
    }

    pub(crate) fn record_phase(&mut self) {
        self.lifecycle.push(match &self.phase {
            Phase::Waiting(ticket) => RuntimeEvent::ApprovalRequested {
                key: ticket.key.clone(),
            },
            Phase::Executing(ticket) => RuntimeEvent::ToolStarted {
                call_id: ticket.call.id.clone(),
                name: ticket.call.name.clone(),
            },
            Phase::Reconcile(ticket) => RuntimeEvent::ReconcileRequested {
                key: ticket.key.clone(),
            },
            _ => return,
        });
    }

    pub(crate) fn reconcile(
        &mut self,
        key: &str,
        principal: &str,
        output: Result<Value, String>,
    ) -> Result<(), Error> {
        let Phase::Reconcile(ticket) = &self.phase else {
            return Err(Error::Stale);
        };
        if self.cancelled || key != ticket.key || principal != ticket.principal {
            return Err(Error::Stale);
        }
        self.events.push(Event::ToolResult {
            id: ticket.call.id.clone(),
            output,
        });
        self.phase = Phase::Ready;
        Ok(())
    }
}

fn committed_event(event: &Event) -> Option<RuntimeEvent> {
    Some(match event {
        Event::Started(_) => return None,
        Event::Assistant(_) => RuntimeEvent::ModelCompleted,
        Event::ToolResult { id, output } => RuntimeEvent::ToolCompleted {
            call_id: id.clone(),
            ok: output.is_ok(),
        },
        Event::Ended(Outcome::Completed(_)) => RuntimeEvent::RunCompleted,
        Event::Ended(Outcome::Failed(reason)) => RuntimeEvent::RunFailed {
            reason: reason.clone(),
        },
        Event::Ended(Outcome::Cancelled) => RuntimeEvent::RunCancelled,
    })
}
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Session {
    pub revision: i64,
    pub runs: Vec<Record>,
}

/// A bounded, read-only view of a session's command history.
///
/// Stores may implement this without materializing the complete session. The
/// default implementation keeps compatibility with stores that only provide
/// snapshot loading.
#[derive(Clone, Serialize, Deserialize)]
pub struct SessionPage {
    pub revision: i64,
    pub offset: usize,
    pub total: usize,
    pub runs: Vec<Record>,
    pub has_more: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryState {
    Empty,
    Resume,
    WaitingApproval,
    NeedsReconciliation,
    Completed,
}

impl RecoveryState {
    /// Stable machine-readable name for recovery and inspection reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Resume => "resume",
            Self::WaitingApproval => "waiting_approval",
            Self::NeedsReconciliation => "needs_reconciliation",
            Self::Completed => "completed",
        }
    }
}

impl Session {
    /// Validate the complete stored history without classifying its recovery state.
    pub fn validate(&self) -> Result<(), Error> {
        validate_records(self.revision, &self.runs, false)
    }

    // A terminal handle never writes again. Its earlier history remains in the store.
    fn retain_latest(&mut self) {
        if self.runs.capacity() > 1 {
            self.runs = self.runs.pop().into_iter().collect();
        }
    }

    /// Select a read-only window from a snapshot. An offset past the end yields an empty page.
    pub fn into_page(self, offset: usize, limit: usize) -> Result<SessionPage, Error> {
        if limit == 0 {
            return Err(Error::Cursor);
        }
        let total = self.runs.len();
        let page = SessionPage {
            revision: self.revision,
            offset,
            total,
            runs: self.runs.into_iter().skip(offset).take(limit).collect(),
            has_more: offset.saturating_add(limit) < total,
        };
        page.validate()?;
        Ok(page)
    }

    pub fn recovery_state(&self) -> Result<RecoveryState, Error> {
        self.validate()?;
        let Some(record) = self.runs.last() else {
            return Ok(RecoveryState::Empty);
        };
        if matches!(record.events.last(), Some(Event::Ended(_))) {
            return Ok(RecoveryState::Completed);
        }
        match &record.phase {
            Phase::Waiting(_) => Ok(RecoveryState::WaitingApproval),
            Phase::Reconcile(_)
            | Phase::Executing(Ticket {
                replay_safe: false, ..
            }) => Ok(RecoveryState::NeedsReconciliation),
            _ => Ok(RecoveryState::Resume),
        }
    }
}

fn validate_records(revision: i64, runs: &[Record], has_more: bool) -> Result<(), Error> {
    if revision < 0 {
        return Err(Error::Storage);
    }
    let mut commands = std::collections::HashSet::new();
    for (index, record) in runs.iter().enumerate() {
        if record.events.is_empty()
            || !commands.insert(&record.command)
            || ((has_more || index + 1 < runs.len())
                && !matches!(record.events.last(), Some(Event::Ended(_))))
            || omega_core::State::replay(&record.events).is_err()
        {
            return Err(Error::Storage);
        }
    }
    Ok(())
}

impl SessionPage {
    /// Check page metadata and the returned records. Only full recovery checks
    /// command uniqueness and history integrity across page boundaries.
    pub fn validate(&self) -> Result<(), Error> {
        let remaining = self.total.saturating_sub(self.offset);
        if self.runs.len() > remaining
            || (self.runs.is_empty() && remaining != 0)
            || self.has_more != (self.runs.len() < remaining)
        {
            return Err(Error::Storage);
        }
        validate_records(self.revision, &self.runs, self.has_more)
    }
}

pub trait RunStore: Send + Sync {
    fn load(&self, session: &str) -> Result<Session, Error>;
    fn commit(&self, session: &str, next: &Session) -> Result<(), Error>;

    /// Read at most `limit` command records beginning at `offset`.
    fn page(&self, session: &str, offset: usize, limit: usize) -> Result<SessionPage, Error> {
        if limit == 0 {
            return Err(Error::Cursor);
        }
        self.load(session)?.into_page(offset, limit)
    }

    /// Commit one appended or updated final record at the next revision.
    /// The caller must leave every earlier record unchanged. Stores which
    /// only support full snapshots can use the default implementation.
    fn commit_latest(&self, session: &str, next: &Session) -> Result<(), Error> {
        self.commit(session, next)
    }
}
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, Session>>);
impl RunStore for MemoryStore {
    fn page(&self, key: &str, offset: usize, limit: usize) -> Result<SessionPage, Error> {
        if limit == 0 {
            return Err(Error::Cursor);
        }
        let sessions = self.0.lock().map_err(|_| Error::Storage)?;
        let Some(session) = sessions.get(key) else {
            return Session::default().into_page(offset, limit);
        };
        let total = session.runs.len();
        let end = offset.saturating_add(limit).min(total);
        let page = SessionPage {
            revision: session.revision,
            offset,
            total,
            runs: session.runs[offset.min(total)..end].to_vec(),
            has_more: end < total,
        };
        drop(sessions);
        page.validate()?;
        Ok(page)
    }

    fn load(&self, key: &str) -> Result<Session, Error> {
        Ok(self
            .0
            .lock()
            .map_err(|_| Error::Storage)?
            .get(key)
            .cloned()
            .unwrap_or_default())
    }
    fn commit(&self, key: &str, next: &Session) -> Result<(), Error> {
        let mut sessions = self.0.lock().map_err(|_| Error::Storage)?;
        let current = sessions.entry(key.into()).or_default();
        if current.revision.checked_add(1) != Some(next.revision) {
            return Err(Error::Conflict);
        }
        *current = next.clone();
        Ok(())
    }
    fn commit_latest(&self, key: &str, next: &Session) -> Result<(), Error> {
        let record = next.runs.last().ok_or(Error::Storage)?;
        let mut sessions = self.0.lock().map_err(|_| Error::Storage)?;
        let current = sessions.entry(key.into()).or_default();
        if current.revision.checked_add(1) != Some(next.revision) {
            return Err(Error::Conflict);
        }
        if next.runs.len() == current.runs.len() + 1 {
            current.runs.push(record.clone());
        } else if next.runs.len() == current.runs.len()
            && let Some(last) = current.runs.last_mut()
            && last.command == record.command
        {
            *last = record.clone();
        } else {
            return Err(Error::Conflict);
        }
        current.revision = next.revision;
        Ok(())
    }
}
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

struct Journal {
    session: Session,
    error: Option<Error>,
}
#[derive(Clone)]
pub struct RunHandle(pub(crate) Arc<RunInner>);

pub(crate) struct RunInner {
    pub(crate) scope: crate::subtasks::Scope,
    key: String,
    run_id: crate::RunId,
    store: Arc<dyn RunStore>,
    journal: Mutex<Journal>,
    progress: watch::Sender<usize>,
    event_stream: crate::EventStream,
    previews: EventStream,
    cancel: CancellationToken,
}
impl RunHandle {
    pub(crate) fn begin(
        store: Arc<dyn RunStore>,
        key: &str,
        input: &str,
        command: &str,
        config: String,
        scope: crate::subtasks::Scope,
        cancel: CancellationToken,
    ) -> Result<(Self, bool), Error> {
        let mut session = store.load(key)?;
        session.recovery_state()?;
        if let Some(index) = session.runs.iter().position(|run| run.command == command) {
            let record = &session.runs[index];
            if record.events.first() != Some(&Event::Started(input.into())) {
                return Err(Error::CommandConflict);
            }
            if !matches!(record.events.last(), Some(Event::Ended(_))) && record.config != config {
                return Err(Error::Configuration);
            }
            if record.lifecycle.is_empty() {
                session.runs[index].initialize_lifecycle()?;
                session.revision = session.revision.checked_add(1).ok_or(Error::Storage)?;
                store.commit(key, &session)?;
            }
            session.runs.truncate(index + 1);
        } else {
            if session
                .runs
                .last()
                .is_some_and(|run| !matches!(run.events.last(), Some(Event::Ended(_))))
            {
                return Err(Error::Busy);
            }
            let mut record = Record {
                command: command.into(),
                events: vec![Event::Started(input.into())],
                phase: Phase::Ready,
                cancelled: false,
                config,
                limits: scope.limits,
                lifecycle: Vec::new(),
                children: Default::default(),
                joining: None,
                context_report: None,
                decisions: HashMap::new(),
            };
            record.initialize_lifecycle()?;
            session.runs.push(record);
            session.revision = session.revision.checked_add(1).ok_or(Error::Storage)?;
            store.commit_latest(key, &session)?;
        }
        let record = session.runs.last().ok_or(Error::Storage)?;
        let active = !matches!(record.events.last(), Some(Event::Ended(_)));
        if record.cancelled {
            cancel.cancel()
        }
        let Some(RuntimeEvent::RunStarted { run_id }) = record.lifecycle.first() else {
            return Err(Error::Storage);
        };
        let event_stream = EventStream::from_history(256, &record.lifecycle);
        let run_id = run_id.clone();
        let progress = watch::channel(record.events.len()).0;
        if !active {
            session.retain_latest();
        }
        let handle = Self(Arc::new(RunInner {
            scope,
            key: key.into(),
            run_id,
            store,
            progress,
            event_stream,
            previews: EventStream::new(256),
            journal: Mutex::new(Journal {
                session,
                error: None,
            }),
            cancel,
        }));
        Ok((handle, active))
    }
    pub(crate) fn read<T>(&self, read: impl FnOnce(&Record) -> T) -> Result<T, Error> {
        let journal = self.0.journal.lock().map_err(|_| Error::Storage)?;
        if let Some(error) = &journal.error {
            return Err(error.clone());
        }
        Ok(read(journal.session.runs.last().ok_or(Error::Storage)?))
    }
    pub(crate) fn change(
        &self,
        edit: impl FnOnce(&mut Record) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut journal = self.0.journal.lock().map_err(|_| Error::Storage)?;
        if let Some(error) = &journal.error {
            return Err(error.clone());
        }
        let mut record = journal.session.runs.last().ok_or(Error::Storage)?.clone();
        if matches!(record.events.last(), Some(Event::Ended(_))) {
            return Err(Error::Stale);
        }
        let previous_size = record.events.len();
        let cursor = record.lifecycle.len();
        edit(&mut record)?;
        record.lifecycle.extend(
            record.events[previous_size..]
                .iter()
                .filter_map(committed_event),
        );
        let committed = record.lifecycle[cursor..].to_vec();
        let size = record.events.len();
        let terminal = matches!(record.events.last(), Some(Event::Ended(_)));
        let next = &mut journal.session;
        next.revision = next.revision.checked_add(1).ok_or(Error::Storage)?;
        let previous = std::mem::replace(next.runs.last_mut().ok_or(Error::Storage)?, record);
        let result = self.0.store.commit_latest(&self.0.key, next);
        let mut sequence = None;
        match &result {
            Ok(()) => {
                if terminal {
                    next.retain_latest();
                }
                for event in committed {
                    sequence = self.0.event_stream.push(event).ok();
                }
            }
            Err(error) => {
                *next.runs.last_mut().ok_or(Error::Storage)? = previous;
                next.revision -= 1;
                journal.error = Some(error.clone());
                self.0.cancel.cancel();
            }
        }
        drop(journal);
        if result.is_err() {
            tracing::error!(target: "omega::runtime", run_id = %crate::redact_identifier(self.run_id().as_str()), "commit_failed");
        }
        if let Some(sequence) = sequence {
            self.0.event_stream.notify(sequence);
        }
        self.0.progress.send_replace(size);
        result
    }
    pub fn phase(&self) -> Result<Phase, Error> {
        self.read(|run| run.phase.clone())
    }
    pub fn run_id(&self) -> &crate::RunId {
        &self.0.run_id
    }
    pub(crate) fn session_key(&self) -> &str {
        &self.0.key
    }
    pub fn status(&self) -> Result<crate::RunStatus, Error> {
        self.read(|run| {
            match (
                &run.phase,
                run.events.last(),
                run.cancelled || self.0.cancel.is_cancelled(),
            ) {
                (_, Some(Event::Ended(Outcome::Completed(_))), _) => crate::RunStatus::Completed,
                (_, Some(Event::Ended(Outcome::Failed(_))), _) => crate::RunStatus::Failed,
                (_, Some(Event::Ended(Outcome::Cancelled)), _) => crate::RunStatus::Cancelled,
                (_, _, true) => crate::RunStatus::Cancelling,
                _ if run.joining.is_some() => crate::RunStatus::WaitingChildren,
                (Phase::Waiting(_), _, _) => crate::RunStatus::WaitingApproval,
                (Phase::Reconcile(_), _, _) => crate::RunStatus::WaitingReconcile,
                (Phase::Ready, Some(Event::Started(_)), _) if run.lifecycle.len() == 1 => {
                    crate::RunStatus::Queued
                }
                _ => crate::RunStatus::Running,
            }
        })
    }
    pub fn event_stream(&self) -> crate::EventStream {
        self.0.event_stream.reader()
    }
    pub fn runtime_events(
        &self,
        after: u64,
    ) -> Result<Vec<crate::RuntimeEvent>, crate::EventStreamError> {
        let cursor = usize::try_from(after).map_err(|_| EventStreamError::Cursor)?;
        self.read(|run| run.lifecycle.get(cursor..).map(<[RuntimeEvent]>::to_vec))
            .map_err(|_| EventStreamError::Closed)?
            .ok_or(EventStreamError::Cursor)
    }
    pub fn preview_stream(&self) -> EventStream {
        self.0.previews.reader()
    }
    pub(crate) fn preview(&self, event: RuntimeEvent) {
        let _ = self.0.previews.publish(event);
    }
    pub fn context_report(&self) -> Result<Option<crate::ContextReport>, Error> {
        self.read(|run| run.context_report.clone())
    }
    pub(crate) fn start_model(&self, report: crate::ContextReport) -> Result<(), Error> {
        self.change(|run| {
            if run.cancelled || self.0.cancel.is_cancelled() {
                return Err(Error::Stale);
            }
            if run.remaining(self.0.scope.limits).0 == 0 {
                return Err(Error::SubtaskBudget);
            }
            if report.dropped_events > 0 {
                run.lifecycle.push(RuntimeEvent::ContextTrimmed {
                    report: report.clone(),
                });
            }
            run.context_report = Some(report);
            run.lifecycle.push(RuntimeEvent::ModelStarted);
            Ok(())
        })
    }
    pub(crate) fn pending_phase(&self, cursor: usize) -> Result<Option<Phase>, Error> {
        self.read(|run| (run.events.len() == cursor).then(|| run.phase.clone()))
    }
    pub fn resolve(&self, key: &str, principal: &str, allow: bool) -> Result<(), Error> {
        if let Some((actor, decision)) = self.read(|run| run.decisions.get(key).cloned())? {
            return if actor == principal && decision == allow {
                Ok(())
            } else {
                Err(Error::Stale)
            };
        }
        self.change(|run| {
            let Phase::Waiting(ticket) = &run.phase else {
                return Err(Error::Stale);
            };
            if run.cancelled
                || self.0.cancel.is_cancelled()
                || key != ticket.key
                || principal != ticket.principal
                || ticket.is_expired()
            {
                return Err(Error::Stale);
            }
            run.phase = Phase::Decided(ticket.clone(), allow);
            run.decisions.insert(key.into(), (principal.into(), allow));
            Ok(())
        })?;
        tracing::info!(target: "omega::runtime", run_id = %crate::redact_identifier(self.run_id().as_str()), allow, "approval_decided");
        Ok(())
    }
    pub fn reconcile(
        &self,
        key: &str,
        principal: &str,
        output: Result<Value, String>,
    ) -> Result<(), Error> {
        self.change(|run| {
            if self.0.cancel.is_cancelled() {
                return Err(Error::Stale);
            }
            run.reconcile(key, principal, output)
        })?;
        tracing::info!(target: "omega::runtime", run_id = %crate::redact_identifier(self.run_id().as_str()), "reconciliation_resolved");
        Ok(())
    }
    pub fn try_cancel(&self) -> Result<(), Error> {
        self.change(|run| {
            if run.has_unresolved_effect() {
                return Err(Error::ReconciliationRequired);
            }
            run.cancelled = true;
            Ok(())
        })?;
        self.0.cancel.cancel();
        tracing::info!(target: "omega::runtime", run_id = %crate::redact_identifier(self.run_id().as_str()), "cancellation_requested");
        Ok(())
    }
    pub fn cancel(&self) {
        let _ = self.try_cancel();
    }
    pub fn events(&self) -> Result<Vec<Event>, Error> {
        self.read_after(0)
    }
    pub fn read_after(&self, cursor: usize) -> Result<Vec<Event>, Error> {
        self.read(|run| run.events.get(cursor..).map(<[Event]>::to_vec))?
            .ok_or(Error::Cursor)
    }
    pub fn subscribe(&self) -> watch::Receiver<usize> {
        self.0.progress.subscribe()
    }
    pub async fn wait(&self) -> Result<Outcome, Error> {
        let mut progress = self.subscribe();
        loop {
            if let Some(Event::Ended(result)) = self.read(|run| run.events.last().cloned())? {
                return Ok(result);
            }
            progress.changed().await.map_err(|_| Error::Storage)?;
        }
    }
    pub(crate) fn previous(&self) -> Vec<Event> {
        let journal = self.0.journal.lock().unwrap();
        let runs = &journal.session.runs;
        runs[..runs.len() - 1]
            .iter()
            .filter(|run| matches!(run.events.last(), Some(Event::Ended(Outcome::Completed(_)))))
            .flat_map(|run| run.events[..run.events.len() - 1].iter().cloned())
            .collect()
    }
    pub(crate) fn token(&self) -> CancellationToken {
        self.0.cancel.child_token()
    }
    pub(crate) async fn cancelled(&self) {
        self.0.cancel.cancelled().await;
    }
    pub(crate) fn transition(&self, phase: Phase) -> Result<(), Error> {
        self.change(|run| {
            if run.cancelled || self.0.cancel.is_cancelled() {
                return Err(Error::Stale);
            }
            run.phase = phase;
            run.record_phase();
            Ok(())
        })
    }
    pub(crate) fn append(&self, event: Event) -> Result<(), Error> {
        self.change(|run| {
            if run.cancelled || self.0.cancel.is_cancelled() {
                return Err(Error::Stale);
            }
            if let Event::Assistant(reply) = &event
                && reply.calls.len() > run.remaining(self.0.scope.limits).1
            {
                return Err(Error::SubtaskBudget);
            }
            run.events.push(event);
            run.phase = Phase::Ready;
            Ok(())
        })
    }
    pub(crate) async fn finish(&self, outcome: Outcome) {
        let mut updates = self.subscribe();
        loop {
            let mut waiting = false;
            let result = self.change(|run| {
                let result = if run.cancelled || self.0.cancel.is_cancelled() {
                    Outcome::Cancelled
                } else {
                    outcome.clone()
                };
                waiting = run.active_children() != 0;
                if waiting {
                    run.joining = Some(result);
                } else {
                    run.joining = None;
                    run.events.push(Event::Ended(result));
                }
                Ok(())
            });
            if result.is_err() || !waiting {
                return;
            }
            while matches!(self.read(Record::active_children), Ok(count) if count > 0) {
                if updates.changed().await.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Frame, Runtime, ScriptedModel};

    #[tokio::test]
    async fn drivers_keep_active_runs_alive_and_release_terminal_history() {
        let model = ScriptedModel::new((0..8).map(|_| vec![Frame::Text("ok".into()), Frame::Done]));
        let store = Arc::new(MemoryStore::default());
        let runtime = Runtime::builder(model.clone())
            .store(store.clone())
            .build()
            .unwrap();
        let first = runtime.start("s", "input", "0").unwrap();
        let id = first.run_id().clone();
        let weak = Arc::downgrade(&first.0);
        drop(first);
        let active = runtime.start("s", "input", "0").unwrap();
        assert!(Arc::ptr_eq(&weak.upgrade().unwrap(), &active.0));
        assert!(matches!(
            runtime.start("s", "changed", "0"),
            Err(Error::CommandConflict)
        ));
        assert!(matches!(runtime.start("s", "input", "1"), Err(Error::Busy)));
        active.wait().await.unwrap();
        drop(active);
        tokio::task::yield_now().await;
        assert!(weak.upgrade().is_none());

        let mut retained = Vec::new();
        for i in 1..8 {
            let handle = runtime.start("s", "input", &i.to_string()).unwrap();
            handle.wait().await.unwrap();
            assert_eq!(handle.0.journal.lock().unwrap().session.runs.len(), 1);
            retained.push(handle);
        }
        let replay = runtime.start("s", "input", "0").unwrap();
        assert_eq!(replay.run_id(), &id);
        assert_eq!(
            replay.wait().await.unwrap(),
            Outcome::Completed("ok".into())
        );
        assert_eq!(model.requests().len(), 8);
        assert_eq!(store.load("s").unwrap().runs.len(), 8);
        drop(retained);
        let last = runtime.start("s", "input", "7").unwrap();
        assert_eq!(last.0.journal.lock().unwrap().session.runs.len(), 1);
        assert_eq!(runtime.0.handles.lock().unwrap().len(), 2);
    }
}
