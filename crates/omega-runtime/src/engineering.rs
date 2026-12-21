use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fmt,
    str::FromStr,
    sync::{Arc, Mutex},
};

macro_rules! id_type {
    ($name:ident) => {
        #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
        pub struct $name(String);
        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, &'static str> {
                let value = value.into();
                if value.is_empty()
                    || value.len() > 128
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
                {
                    return Err("identifier must contain 1-128 ASCII letters, digits, '_' or '-'");
                }
                Ok(Self(value))
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl FromStr for $name {
            type Err = &'static str;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::new(value)
            }
        }
    };
}

id_type!(SessionId);
id_type!(RunId);
id_type!(CommandId);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RunStatus {
    Queued,
    Running,
    WaitingApproval,
    WaitingReconcile,
    WaitingChildren,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
}

impl RunStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingReconcile => "waiting_reconcile",
            Self::WaitingChildren => "waiting_children",
            Self::Cancelling => "cancelling",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for RunStatus {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "waiting_approval" => Ok(Self::WaitingApproval),
            "waiting_reconcile" => Ok(Self::WaitingReconcile),
            "waiting_children" => Ok(Self::WaitingChildren),
            "cancelling" => Ok(Self::Cancelling),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err("unknown run status"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RuntimeEvent {
    ChildStarted {
        command: String,
        run_id: RunId,
    },
    ChildCompleted {
        run_id: RunId,
    },
    ChildFailed {
        run_id: RunId,
    },
    ChildCancelled {
        run_id: RunId,
    },
    RunStarted {
        run_id: RunId,
    },
    ContextTrimmed {
        report: crate::ContextReport,
    },
    ModelStarted,
    ModelTextDelta {
        text: String,
    },
    ModelToolCallDelta {
        call_id: String,
        name: String,
        arguments_delta: String,
    },
    ModelCompleted,
    ToolStarted {
        call_id: String,
        name: String,
    },
    ToolOutputDelta {
        call_id: String,
        text: String,
    },
    ToolCompleted {
        call_id: String,
        ok: bool,
    },
    ApprovalRequested {
        key: String,
    },
    ReconcileRequested {
        key: String,
    },
    RunCompleted,
    RunFailed {
        reason: String,
    },
    RunCancelled,
}

#[derive(Debug, thiserror::Error, Clone, Eq, PartialEq)]
pub enum EventStreamError {
    #[error("event sequence is out of range")]
    Cursor,
    #[error("event stream is closed")]
    Closed,
}

#[derive(Clone)]
pub struct EventStream {
    writable: bool,
    inner: Arc<Mutex<EventWindow>>,
    updates: tokio::sync::watch::Sender<usize>,
}
struct EventWindow {
    events: VecDeque<RuntimeEvent>,
    capacity: usize,
    offset: usize,
}
impl EventStream {
    pub fn new(capacity: usize) -> Self {
        Self::from_history(capacity, &[])
    }
    pub(crate) fn from_history(capacity: usize, history: &[RuntimeEvent]) -> Self {
        let capacity = capacity.max(1);
        let offset = history.len().saturating_sub(capacity);
        Self {
            writable: true,
            inner: Arc::new(Mutex::new(EventWindow {
                events: history[offset..].to_vec().into(),
                capacity,
                offset,
            })),
            updates: tokio::sync::watch::channel(history.len()).0,
        }
    }
    pub(crate) fn reader(&self) -> Self {
        Self {
            writable: false,
            ..self.clone()
        }
    }
    pub fn publish(&self, event: RuntimeEvent) -> Result<u64, EventStreamError> {
        if !self.writable {
            return Err(EventStreamError::Closed);
        }
        let sequence = self.push(event)?;
        self.notify(sequence);
        Ok(sequence as u64)
    }
    pub(crate) fn push(&self, event: RuntimeEvent) -> Result<usize, EventStreamError> {
        let mut window = self.inner.lock().map_err(|_| EventStreamError::Closed)?;
        if window.events.len() == window.capacity {
            window.events.pop_front();
            window.offset += 1;
        }
        window.events.push_back(event);
        Ok(window.offset + window.events.len())
    }
    pub(crate) fn notify(&self, sequence: usize) {
        self.updates.send_if_modified(|latest| {
            let advanced = sequence > *latest;
            *latest = (*latest).max(sequence);
            advanced
        });
    }
    pub fn read_after(&self, cursor: u64) -> Result<Vec<RuntimeEvent>, EventStreamError> {
        let window = self.inner.lock().map_err(|_| EventStreamError::Closed)?;
        let cursor = usize::try_from(cursor).map_err(|_| EventStreamError::Cursor)?;
        let index = cursor
            .checked_sub(window.offset)
            .ok_or(EventStreamError::Cursor)?;
        if index > window.events.len() {
            return Err(EventStreamError::Cursor);
        }
        Ok(window.events.range(index..).cloned().collect())
    }
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<usize> {
        self.updates.subscribe()
    }
}
