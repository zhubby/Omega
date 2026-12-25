//! Provider-neutral, credential-free telemetry. Reports are separate from the
//! model stream so adapters implementing the original Model trait still work.
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl TokenUsage {
    pub fn add_usage(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ModelErrorKind {
    Authentication,
    RateLimit,
    ContextOverflow,
    Truncated,
    Transport,
    InvalidRequest,
    Cancelled,
    Timeout,
    Other,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelReport {
    pub provider: String,
    pub model: String,
    pub response_id: Option<String>,
    pub stop_reason: String,
    pub usage: TokenUsage,
    pub error: Option<ModelErrorKind>,
    pub duration_ms: u64,
    pub first_token_ms: Option<u64>,
}

#[derive(Clone, Default)]
pub struct ModelObserver(Arc<Mutex<Vec<ModelReport>>>);

impl ModelObserver {
    /// Record one provider attempt, including a failed attempt before retry.
    pub fn report(&self, report: ModelReport) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(report);
    }
    pub fn reports(&self) -> Vec<ModelReport> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn take(&self) -> Vec<ModelReport> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

pub(crate) struct Attempt {
    pub observer: ModelObserver,
    pub start: std::time::Instant,
    pub first: std::sync::OnceLock<u64>,
}
impl Attempt {
    pub fn new() -> Self {
        Self {
            observer: Default::default(),
            start: std::time::Instant::now(),
            first: Default::default(),
        }
    }
    pub fn finish(self, error: Option<ModelErrorKind>) -> Vec<ModelReport> {
        let mut reports = self.observer.take();
        let synthetic = reports.is_empty();
        if synthetic {
            reports.push(ModelReport::default());
        }
        if let Some(report) = reports.last_mut() {
            if report.error.is_none() {
                report.error = error;
            }
            if report.stop_reason.is_empty() {
                report.stop_reason = if report.error.is_some() {
                    "error"
                } else {
                    "done"
                }
                .into();
            }
            report.first_token_ms = report.first_token_ms.or(self.first.get().copied());
            if synthetic {
                report.duration_ms = self.start.elapsed().as_millis() as u64;
            }
        }
        reports
    }
}
