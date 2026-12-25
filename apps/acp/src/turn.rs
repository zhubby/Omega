use crate::{Input, RECONCILE, error, result, send, unresolved_write, update};
use omega::{Event, Outcome, Phase, Record, RunHandle, RuntimeEvent, Ticket};
use omega_protocol::AcpErrorCode;
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf};
use tokio::{sync::mpsc, task::JoinHandle};
use uuid::Uuid;

fn text(session: &str, kind: &str, content: &str) {
    if !content.is_empty() {
        update(
            session,
            json!({"sessionUpdate":kind,"content":{"type":"text","text":content}}),
        );
    }
}

fn kind(name: &str) -> &'static str {
    match name {
        "create_file" | "replace_text" | "edit_file" => "edit",
        "run_check" => "execute",
        "read_file" | "read_lines" => "read",
        "list_files" | "search_text" => "search",
        _ => "other",
    }
}

#[derive(Default)]
struct Transcript {
    tools: HashMap<String, String>,
    committed: usize,
    sent: usize,
}

impl Transcript {
    fn emit(&mut self, session: &str, offset: usize, value: &str) {
        if let Some(rest) = value.get(self.sent.saturating_sub(offset)..) {
            text(session, "agent_message_chunk", rest);
            self.sent += rest.len();
        }
    }
    fn event(&mut self, session: &str, event: &Event) {
        match event {
            Event::Started(input) => text(session, "user_message_chunk", input),
            Event::Assistant(reply) => {
                self.emit(session, self.committed, &reply.text);
                self.committed += reply.text.len();
                for call in &reply.calls {
                    let id = Uuid::new_v4().to_string();
                    update(
                        session,
                        json!({"sessionUpdate":"tool_call","toolCallId":id,"title":call.name,"kind":kind(&call.name),"status":"pending","rawInput":call.args}),
                    );
                    self.tools.insert(call.id.clone(), id);
                }
            }
            Event::ToolResult { id, output } => {
                if let Some(tool) = self.tools.remove(id) {
                    let status = if output.is_ok() {
                        "completed"
                    } else {
                        "failed"
                    };
                    update(
                        session,
                        json!({"sessionUpdate":"tool_call_update","toolCallId":tool,"status":status}),
                    );
                }
            }
            Event::Ended(_) => {
                for (_, tool) in self.tools.drain() {
                    update(
                        session,
                        json!({"sessionUpdate":"tool_call_update","toolCallId":tool,"status":"failed"}),
                    );
                }
            }
        }
    }
}

pub fn replay(session: &str, record: &Record) {
    let mut transcript = Transcript::default();
    for (index, event) in record.events.iter().enumerate() {
        for input in record
            .queued_inputs()
            .iter()
            .filter(|i| i.delivered_at == Some(index))
        {
            text(session, "user_message_chunk", &input.text);
        }
        transcript.event(session, event);
    }
}

pub struct Turn {
    pub run: RunHandle,
    id: Value,
    watcher: JoinHandle<()>,
    cursor: usize,
    previews: u64,
    preview_bytes: usize,
    transcript: Transcript,
    pending: Option<(String, String)>,
    cwd: PathBuf,
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.watcher.abort();
    }
}

impl Turn {
    pub fn new(
        run: RunHandle,
        id: Value,
        session: String,
        sender: mpsc::Sender<Input>,
        cwd: PathBuf,
    ) -> Self {
        let mut progress = run.subscribe();
        let mut previews = run.preview_stream().subscribe();
        let watcher = tokio::spawn(async move {
            while sender.send(Input::Progress(session.clone())).await.is_ok() {
                tokio::select! {
                    changed = progress.changed() => if changed.is_err() { break; },
                    changed = previews.changed() => if changed.is_err() { break; },
                }
            }
        });
        Self {
            run,
            id,
            watcher,
            cursor: 1,
            previews: 0,
            preview_bytes: 0,
            transcript: Transcript::default(),
            pending: None,
            cwd,
        }
    }

    pub fn permission(&mut self, session: &str, response: &Value) {
        let Some((request, key)) = &self.pending else {
            return;
        };
        if response["id"].as_str() != Some(request) {
            return;
        }
        let decision = &response["result"]["outcome"];
        let allow = response.get("error").is_none()
            && decision["outcome"] == "selected"
            && decision["optionId"] == "allow";
        if self.run.resolve(key, "acp", allow).is_ok()
            && allow
            && let Ok(Phase::Decided(ticket, true)) = self.run.phase()
            && let Some(tool) = self.transcript.tools.get(&ticket.call.id)
        {
            update(
                session,
                json!({"sessionUpdate":"tool_call_update","toolCallId":tool,"status":"in_progress"}),
            );
        }
        self.pending = None;
    }

    fn ask(&mut self, session: &str, ticket: Ticket) {
        let key = ticket.key;
        let call = ticket.call;
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, previous)| previous == &key)
        {
            return;
        }
        let Some(tool) = self.transcript.tools.get(&call.id) else {
            return;
        };
        let id = Uuid::new_v4().to_string();
        let title = match kind(&call.name) {
            "edit" => format!(
                "{} {} with the displayed diff",
                call.name, call.args["path"]
            ),
            "execute" => format!("Run approved workspace check {}", call.args["name"]),
            "other" => format!("Call {} and share its output with the model", call.name),
            "search" => format!("{} and send results to the model", call.name),
            _ => format!(
                "Read {} and send its contents to the model",
                call.args["path"]
            ),
        };
        let mut tool_call = json!({"toolCallId":tool,"title":title,"kind":kind(&call.name),"status":"pending","rawInput":call.args});
        if kind(&call.name) == "edit"
            && let Some(prepared) = ticket.prepared
        {
            let path = self.cwd.join(prepared["path"].as_str().unwrap_or_default());
            tool_call["content"] = json!([{"type":"diff","path":path,"oldText":prepared["oldText"],"newText":prepared["newText"]}]);
        }
        send(
            json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{
                "sessionId":session,"toolCall":tool_call,
                "options":[{"optionId":"allow","name":"Allow once","kind":"allow_once"},{"optionId":"reject","name":"Reject once","kind":"reject_once"}]
            }}),
        );
        self.pending = Some((id, key));
    }

    pub fn advance(&mut self, session: &str) -> bool {
        let Ok(events) = self.run.read_after(self.cursor) else {
            error(&self.id, AcpErrorCode::StorageFailure, "Unable to read run");
            return true;
        };
        for event in events {
            self.cursor += 1;
            self.transcript.event(session, &event);
            if let Event::Ended(outcome) = event {
                match outcome {
                    Outcome::Completed(_) => result(&self.id, json!({"stopReason":"end_turn"})),
                    Outcome::Cancelled => result(&self.id, json!({"stopReason":"cancelled"})),
                    Outcome::Failed(reason) if reason == "turn limit" => {
                        result(&self.id, json!({"stopReason":"max_turn_requests"}))
                    }
                    Outcome::Failed(reason) if reason == "model timeout" => error(
                        &self.id,
                        AcpErrorCode::ModelTimeout,
                        "Model response timed out",
                    ),
                    Outcome::Failed(_) => error(
                        &self.id,
                        AcpErrorCode::StorageFailure,
                        "Model or tool run failed",
                    ),
                }
                return true;
            }
        }
        if let Ok(events) = self.run.preview_stream().read_after(self.previews) {
            for event in events {
                self.previews += 1;
                if let RuntimeEvent::ToolOutputDelta { call_id, text } = &event
                    && let Some(id) = self.transcript.tools.get(call_id)
                {
                    update(
                        session,
                        json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"in_progress","content":[{"type":"content","content":{"type":"text","text":text}}]}),
                    );
                }
                if let RuntimeEvent::ModelTextDelta { text } = event {
                    self.transcript.emit(session, self.preview_bytes, &text);
                    self.preview_bytes += text.len();
                }
            }
        }
        if let Ok(Phase::Waiting(ticket)) = self.run.phase() {
            self.ask(session, ticket);
        }
        if self
            .run
            .phase()
            .is_ok_and(|phase| matches!(phase, Phase::Reconcile(_)) && unresolved_write(&phase))
        {
            error(&self.id, RECONCILE.0, RECONCILE.1);
            return true;
        }
        false
    }
}
