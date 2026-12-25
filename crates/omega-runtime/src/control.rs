//! Durable user input at turn boundaries. Delivery and the corresponding
//! assistant reply commit together. A crash before that commit retries the
//! same input, with no duplication in the conversation.
use crate::{CommandId, Error, ModelReport, Record, RunHandle, TokenUsage};
use omega_core::Event;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    Steer,
    FollowUp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedInput {
    pub id: String,
    pub kind: InputKind,
    pub text: String,
    /// Event index of the assistant reply that consumed this input.
    pub delivered_at: Option<usize>,
    pub withdrawn: bool,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Control {
    pub inputs: Vec<QueuedInput>,
    pub in_flight: Option<String>,
    pub reports: Vec<ModelReport>,
    pub waiting: Option<WaitCondition>,
    pub tokens: Option<crate::TokenReport>,
    pub calibration: usize,
    pub summary: Option<crate::token_budget::Summary>,
    pub compact: bool,
    pub retried: bool,
    pub delivered_children: Vec<String>,
    pub parallel: Vec<crate::Ticket>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitCondition {
    /// Absolute Unix time, seconds. A restart never extends a deadline.
    Until(u64),
    Signal(String),
}

impl Record {
    pub fn queued_inputs(&self) -> &[QueuedInput] {
        &self.control.inputs
    }
    pub fn model_reports(&self) -> &[ModelReport] {
        &self.control.reports
    }
    pub fn token_usage(&self) -> TokenUsage {
        let mut total = TokenUsage::default();
        for report in self.model_reports() {
            total.add_usage(report.usage);
        }
        total
    }
    pub fn wait_condition(&self) -> Option<&WaitCondition> {
        self.control.waiting.as_ref()
    }
    pub(crate) fn next_input(&self, finishing: bool) -> Option<&QueuedInput> {
        self.control
            .inputs
            .iter()
            .filter(|i| i.delivered_at.is_none() && !i.withdrawn)
            .filter(|i| match self.control.in_flight.as_ref() {
                Some(id) => &i.id == id,
                None => finishing || i.kind == InputKind::Steer,
            })
            .min_by_key(|i| i.kind == InputKind::FollowUp)
    }
    pub(crate) fn projected(&self) -> Vec<Event> {
        let mut events = Vec::with_capacity(self.events.len());
        for (index, event) in self.events.iter().enumerate() {
            for input in self
                .control
                .inputs
                .iter()
                .filter(|input| input.delivered_at == Some(index))
            {
                events.push(Event::Started(input.text.clone()));
            }
            if !matches!(event, Event::Ended(_)) {
                events.push(event.clone());
            }
        }
        events
    }
}

impl RunHandle {
    pub fn steer(&self, text: impl Into<String>) -> Result<String, Error> {
        self.enqueue(InputKind::Steer, text.into())
    }
    pub fn follow_up(&self, text: impl Into<String>) -> Result<String, Error> {
        self.enqueue(InputKind::FollowUp, text.into())
    }
    fn enqueue(&self, kind: InputKind, text: String) -> Result<String, Error> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.enqueue_input(&id, kind, text)?;
        Ok(id)
    }
    /// Submit with a stable client id. Repeating a matching submission is a no-op.
    pub fn enqueue_input(
        &self,
        id: &str,
        kind: InputKind,
        text: impl Into<String>,
    ) -> Result<(), Error> {
        CommandId::new(id).map_err(|_| Error::CommandConflict)?;
        let text = text.into();
        if text.trim().is_empty() || text.len() > 65_536 {
            return Err(Error::Configuration);
        }
        if let Some(existing) =
            self.read(|r| r.control.inputs.iter().find(|i| i.id == id).cloned())?
        {
            return if existing.kind == kind && existing.text == text {
                Ok(())
            } else {
                Err(Error::CommandConflict)
            };
        }
        self.change(|r| {
            if let Some(existing) = r.control.inputs.iter().find(|i| i.id == id) {
                return if existing.kind == kind && existing.text == text {
                    Ok(())
                } else {
                    Err(Error::CommandConflict)
                };
            }
            if r.cancelled || r.joining.is_some() || r.control.inputs.len() >= 128 {
                return Err(Error::Busy);
            }
            r.control.inputs.push(QueuedInput {
                id: id.into(),
                kind,
                text,
                delivered_at: None,
                withdrawn: false,
            });
            Ok(())
        })
    }
    pub fn pending_inputs(&self) -> Result<Vec<QueuedInput>, Error> {
        self.read(|r| {
            r.control
                .inputs
                .iter()
                .filter(|q| !q.withdrawn && q.delivered_at.is_none())
                .cloned()
                .collect()
        })
    }
    /// Edit only an input which has not crossed the durable inference boundary.
    pub fn edit_input(&self, id: &str, text: &str) -> Result<(), Error> {
        if text.trim().is_empty() || text.len() > 65536 {
            return Err(Error::Configuration);
        }
        self.change(|r| {
            if r.cancelled || r.control.in_flight.as_deref() == Some(id) {
                return Err(Error::Busy);
            }
            let input = r
                .control
                .inputs
                .iter_mut()
                .find(|q| q.id == id && !q.withdrawn && q.delivered_at.is_none())
                .ok_or(Error::Stale)?;
            input.text = text.to_owned();
            Ok(())
        })
    }
    pub fn withdraw_input(&self, id: &str) -> Result<(), Error> {
        self.change(|r| {
            if r.control.in_flight.as_deref() == Some(id) {
                return Err(Error::Busy);
            }
            let entry = r
                .control
                .inputs
                .iter_mut()
                .find(|q| q.id == id && !q.withdrawn && q.delivered_at.is_none())
                .ok_or(Error::Stale)?;
            entry.withdrawn = true;
            Ok(())
        })
    }
    pub fn model_reports(&self) -> Result<Vec<ModelReport>, Error> {
        self.read(|r| r.model_reports().to_vec())
    }
    pub fn token_usage(&self) -> Result<TokenUsage, Error> {
        self.read(Record::token_usage)
    }
    pub fn wait_condition(&self) -> Result<Option<WaitCondition>, Error> {
        self.read(|r| r.control.waiting.clone())
    }
    /// Suspend at the next inference or completion boundary, after any tool batch.
    pub fn pause_until(&self, condition: WaitCondition) -> Result<(), Error> {
        if let WaitCondition::Signal(key) = &condition {
            CommandId::new(key).map_err(|_| Error::Configuration)?;
        }
        self.change(|r| {
            if r.cancelled || r.joining.is_some() || r.control.waiting.is_some() {
                return Err(Error::Busy);
            }
            r.control.waiting = Some(condition);
            Ok(())
        })
    }
    /// Authentication belongs to the host. A stale signal cannot wake a different wait.
    pub fn signal(&self, key: &str) -> Result<(), Error> {
        self.clear_wait(&WaitCondition::Signal(key.into()))
    }
    fn clear_wait(&self, expected: &WaitCondition) -> Result<(), Error> {
        self.change(|r| {
            if r.control.waiting.as_ref() != Some(expected) {
                return Err(Error::Stale);
            }
            r.control.waiting = None;
            Ok(())
        })
    }
    pub(crate) async fn wait_boundary(&self) -> Result<(), Error> {
        let mut changed = self.subscribe();
        while let Some(wait) = self.wait_condition()? {
            match wait {
                WaitCondition::Signal(_) => changed.changed().await.map_err(|_| Error::Storage)?,
                WaitCondition::Until(time) => {
                    let remaining = time.saturating_sub(crate::store::now());
                    if remaining == 0 {
                        self.clear_wait(&wait)?;
                        continue;
                    }
                    tokio::select! {
                        result=changed.changed()=>result.map_err(|_|Error::Storage)?,
                        _=tokio::time::sleep(std::time::Duration::from_secs(remaining.min(86400)))=>{}
                    }
                }
            }
        }
        Ok(())
    }
}
