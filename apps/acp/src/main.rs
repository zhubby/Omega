mod recovery;
mod turn;

use clap::Parser;
use omega::*;
use omega_protocol::{ACP_PROTOCOL_VERSION, AcpErrorCode, InitializeResponse};
use omega_rig::{Protocol, RigModel};
use omega_sqlite::SqliteStore;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::mpsc;
use turn::Turn;
use uuid::Uuid;

#[derive(Parser)]
struct Options {
    #[arg(long, default_value = "http://127.0.0.1:18991")]
    endpoint: String,
    #[arg(long, default_value = "qwen3")]
    model: String,
    /// Deadline for a complete model response, in seconds.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    model_timeout: Option<u64>,
    /// Deadline for each tool execution after approval, in seconds.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    tool_timeout: Option<u64>,
    #[arg(long, default_value = "omega-acp.db")]
    db: PathBuf,
    #[arg(long)]
    workspace_root: Option<PathBuf>,
    #[arg(long, requires = "workspace_root")]
    allow_write: bool,
    #[command(subcommand)]
    command: Option<recovery::Command>,
}

fn send(message: Value) {
    let mut output = io::stdout().lock();
    if writeln!(output, "{message}")
        .and_then(|_| output.flush())
        .is_err()
    {
        std::process::exit(1);
    }
}
fn result(id: &Value, value: Value) {
    send(json!({"jsonrpc":"2.0","id":id,"result":value}));
}
pub(crate) fn error(id: &Value, code: AcpErrorCode, message: &str) {
    send(
        json!({"jsonrpc":"2.0","id":id,"error":{"code":code.numeric(),"message":message,"data":{"code":code.name()}}}),
    );
}
fn update(session: &str, update: Value) {
    send(
        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":update}}),
    );
}

enum Input {
    Line(String),
    Progress(String),
    Eof,
}
struct Conversation {
    runtime: Runtime,
    key: String,
    cwd: PathBuf,
    active: Option<Turn>,
}
struct Agent {
    initialized: bool,
    options: Options,
    store: Arc<SqliteStore>,
    sessions: HashMap<String, Conversation>,
    sender: mpsc::Sender<Input>,
}

type Failure = (AcpErrorCode, &'static str);
const INVALID: Failure = (AcpErrorCode::InvalidParams, "Invalid params");
const STORAGE: Failure = (AcpErrorCode::StorageFailure, "Session storage failure");
const BUSY: Failure = (AcpErrorCode::SessionBusy, "Session busy");
const RECONCILE: Failure = (
    AcpErrorCode::ReconciliationRequired,
    "Write outcome uncertain; stop ACP and use omega-acp recovery inspect/resolve before loading this session",
);

fn unresolved_write(phase: &Phase) -> bool {
    matches!(phase, Phase::Executing(ticket) | Phase::Reconcile(ticket)
        if matches!(ticket.call.name.as_str(), "create_file" | "replace_text"))
}

fn phase_name(phase: &Phase) -> &'static str {
    phase.as_str()
}

fn build_runtime(
    options: &Options,
    store: Arc<SqliteStore>,
    cwd: &Path,
) -> Result<Runtime, Failure> {
    let token = if options.endpoint.starts_with("https://") {
        std::env::var("OMEGA_API_KEY").unwrap_or_else(|_| "local".into())
    } else {
        "local".into()
    };
    let model = RigModel::new(Protocol::Chat, &options.endpoint, &options.model, &token);
    let mut builder = Runtime::builder(model).store(store).version(
        json!([
            options.endpoint,
            options.model,
            "acp-v2",
            options.workspace_root.is_some(),
            options.allow_write
        ])
        .to_string(),
    );
    if let Some(seconds) = options.model_timeout {
        builder = builder.model_timeout(Duration::from_secs(seconds));
    }
    if let Some(seconds) = options.tool_timeout {
        builder = builder.tool_timeout(Duration::from_secs(seconds));
    }
    if options.workspace_root.is_some() {
        let workspace = RestrictedWorkspace::new(cwd).map_err(|_| INVALID)?;
        let mut tools = CodingTools::new(workspace);
        if options.allow_write {
            tools = tools.allow_write();
        }
        builder = tools
            .register(builder)
            .policy(|call: &Call| {
                matches!(
                    call.name.as_str(),
                    "read_file" | "list_files" | "search_text" | "create_file" | "replace_text"
                )
            })
            .approval("acp", 300);
    }
    builder.build().map_err(|_| STORAGE)
}

impl Agent {
    fn session_key(&self, params: &Value) -> Result<(String, String, PathBuf), Failure> {
        let id = Uuid::parse_str(params["sessionId"].as_str().ok_or(INVALID)?)
            .map_err(|_| INVALID)?
            .to_string();
        if params.get("cwd").is_none() {
            if let Some(conversation) = self.sessions.get(&id) {
                return Ok((conversation.key.clone(), id, conversation.cwd.clone()));
            }
            return Err(INVALID);
        }
        let cwd = Path::new(params["cwd"].as_str().ok_or(INVALID)?);
        if !cwd.is_absolute() {
            return Err(INVALID);
        }
        let cwd = cwd.canonicalize().map_err(|_| INVALID)?;
        if !cwd.is_dir()
            || self
                .options
                .workspace_root
                .as_ref()
                .is_some_and(|root| !cwd.starts_with(root))
        {
            return Err(INVALID);
        }
        let key = serde_json::to_string(&("acp-v1", &id, &cwd)).map_err(|_| INVALID)?;
        Ok((key, id, cwd))
    }

    fn history(&self, params: &Value) -> Result<(Session, String), Failure> {
        let (key, id, _) = self.session_key(params)?;
        let history = self.store.load(&key).map_err(|_| STORAGE)?;
        if history.revision == 0 {
            return Err((
                AcpErrorCode::SessionNotFound,
                "Session not found for this directory",
            ));
        }
        Ok((history, id))
    }

    fn status(&self, params: &Value) -> Result<Value, Failure> {
        let (history, id) = self.history(params)?;
        let event_count: usize = history.runs.iter().map(|record| record.events.len()).sum();
        let Some(record) = history.runs.last() else {
            return Ok(json!({
                "sessionId": id,
                "revision": history.revision,
                "eventCount": event_count,
                "phase": "idle",
                "terminal": false,
                "unresolvedWrite": false,
            }));
        };
        let terminal = matches!(record.events.last(), Some(Event::Ended(_)));
        Ok(json!({
            "sessionId": id,
            "revision": history.revision,
            "eventCount": event_count,
            "phase": phase_name(&record.phase),
            "terminal": terminal,
            "unresolvedWrite": !terminal && unresolved_write(&record.phase),
            "command": record.command,
            "contextReport": record.context_report(),
        }))
    }

    fn events(&self, params: &Value) -> Result<Value, Failure> {
        let (history, _) = self.history(params)?;
        let event_count: usize = history.runs.iter().map(|record| record.events.len()).sum();
        let parameter = |key: &str, default: usize| match params.get(key) {
            Some(value) => usize::try_from(value.as_u64().ok_or(INVALID)?).map_err(|_| INVALID),
            None => Ok(default),
        };
        let cursor = parameter("cursor", 0)?;
        let limit = parameter("limit", 64)?;
        if !(1..=128).contains(&limit) || cursor > event_count {
            return Err(INVALID);
        }
        let end = cursor.saturating_add(limit).min(event_count);
        let events = history
            .runs
            .iter()
            .flat_map(|record| &record.events)
            .skip(cursor)
            .take(limit)
            .map(|event| serde_json::to_value(event).map_err(|_| STORAGE))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(json!({
            "events": events,
            "nextCursor": end,
            "hasMore": end < event_count,
        }))
    }

    fn subtasks(&self, params: &Value) -> Result<Value, Failure> {
        let (history, id) = self.history(params)?;
        let root = history
            .runs
            .last()
            .map(Record::subtask_report)
            .transpose()
            .map_err(|_| STORAGE)?;
        Ok(json!({
            "sessionId": id,
            "revision": history.revision,
            "root": root,
        }))
    }

    async fn open(&mut self, params: &Value, load: bool) -> Result<Value, Failure> {
        let cwd = Path::new(params["cwd"].as_str().ok_or(INVALID)?);
        if !cwd.is_absolute() || !params["mcpServers"].as_array().is_some_and(Vec::is_empty) {
            return Err(INVALID);
        }
        let cwd = cwd.canonicalize().map_err(|_| INVALID)?;
        if !cwd.is_dir()
            || self
                .options
                .workspace_root
                .as_ref()
                .is_some_and(|root| !cwd.starts_with(root))
        {
            return Err(INVALID);
        }
        let id = if load {
            Uuid::parse_str(params["sessionId"].as_str().ok_or(INVALID)?).map_err(|_| INVALID)?
        } else {
            Uuid::new_v4()
        }
        .to_string();
        if self
            .sessions
            .get(&id)
            .is_some_and(|session| session.active.is_some())
        {
            return Err(BUSY);
        }
        let key = serde_json::to_string(&("acp-v1", &id, &cwd)).map_err(|_| INVALID)?;
        let mut history = self.store.load(&key).map_err(|_| STORAGE)?;
        if load && history.revision == 0 {
            return Err((
                AcpErrorCode::SessionNotFound,
                "Session not found for this directory",
            ));
        }
        if load
            && history
                .runs
                .last()
                .is_some_and(|record| unresolved_write(&record.phase))
        {
            return Err(RECONCILE);
        }
        if !load {
            history.revision = 1;
            self.store.commit(&key, &history).map_err(|_| STORAGE)?;
        }
        let runtime = build_runtime(&self.options, self.store.clone(), &cwd)?;
        if load {
            if let Some(record) = history.runs.last_mut()
                && !matches!(record.events.last(), Some(Event::Ended(_)))
            {
                let Some(Event::Started(input)) = record.events.first() else {
                    return Err(STORAGE);
                };
                let run = runtime
                    .start(&key, input, &record.command)
                    .map_err(|_| STORAGE)?;
                run.try_cancel().map_err(|_| STORAGE)?;
                run.wait().await.map_err(|_| STORAGE)?;
                record.events = run.events().map_err(|_| STORAGE)?;
            }
            for record in &history.runs {
                turn::replay(&id, record);
            }
        }
        self.sessions.insert(
            id.clone(),
            Conversation {
                runtime,
                key,
                cwd,
                active: None,
            },
        );
        Ok(if load {
            json!({})
        } else {
            json!({"sessionId":id})
        })
    }

    async fn request(
        &mut self,
        method: &str,
        id: &Value,
        params: &Value,
    ) -> Result<Option<Value>, Failure> {
        if method == "initialize" {
            if self.initialized {
                return Err(INVALID);
            }
            let version = params["protocolVersion"].as_u64().ok_or(INVALID)?;
            if version != ACP_PROTOCOL_VERSION {
                return Err((
                    AcpErrorCode::ProtocolVersionUnsupported,
                    "Unsupported protocol version",
                ));
            }
            self.initialized = true;
            return Ok(Some(
                serde_json::to_value(InitializeResponse::new("omega", env!("CARGO_PKG_VERSION")))
                    .map_err(|_| STORAGE)?,
            ));
        }
        if !self.initialized {
            return Err((AcpErrorCode::InvalidRequest, "Initialize first"));
        }
        match method {
            "session/status" => self.status(params).map(Some),
            "session/events" => self.events(params).map(Some),
            "session/subtasks" => self.subtasks(params).map(Some),
            "session/new" | "session/load" => {
                self.open(params, method == "session/load").await.map(Some)
            }
            "session/prompt" => {
                let session = params["sessionId"].as_str().ok_or(INVALID)?;
                let conversation = self.sessions.get_mut(session).ok_or(INVALID)?;
                if conversation.active.is_some() {
                    return Err(BUSY);
                }
                let blocks = params["prompt"].as_array().ok_or(INVALID)?;
                let mut parts = Vec::new();
                for block in blocks {
                    let text = match block["type"].as_str() {
                        Some("text") => block["text"].as_str(),
                        Some("resource") => block["resource"]["text"].as_str(),
                        Some("resource_link") => block["uri"].as_str(),
                        _ => None,
                    }
                    .ok_or(INVALID)?;
                    parts.push(text);
                }
                let input = parts.join("\n");
                if input.trim().is_empty() {
                    return Err(INVALID);
                }
                let run = conversation
                    .runtime
                    .start(&conversation.key, &input, &Uuid::new_v4().to_string())
                    .map_err(|error| if error == Error::Busy { BUSY } else { STORAGE })?;
                conversation.active = Some(Turn::new(
                    run,
                    id.clone(),
                    session.to_owned(),
                    self.sender.clone(),
                    conversation.cwd.clone(),
                ));
                Ok(None)
            }
            _ => Err((AcpErrorCode::MethodNotFound, "Method not found")),
        }
    }

    async fn line(&mut self, line: &str) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return error(&Value::Null, AcpErrorCode::ParseError, "Parse error");
        };
        let id = &message["id"];
        if message["jsonrpc"] != "2.0" || !(id.is_null() || id.is_string() || id.is_i64()) {
            return error(
                &Value::Null,
                AcpErrorCode::InvalidRequest,
                "Invalid request",
            );
        }
        let params = &message["params"];
        let Some(method) = message["method"].as_str() else {
            if message.get("result").is_none() && message.get("error").is_none() {
                return error(id, AcpErrorCode::InvalidRequest, "Invalid request");
            }
            for (session, conversation) in &mut self.sessions {
                if let Some(turn) = &mut conversation.active {
                    turn.permission(session, &message);
                }
            }
            return;
        };
        if method == "session/cancel" {
            if let Some(active) = params["sessionId"]
                .as_str()
                .and_then(|key| self.sessions.get(key))
                .and_then(|session| session.active.as_ref())
                && !active
                    .run
                    .phase()
                    .is_ok_and(|phase| unresolved_write(&phase))
            {
                active.run.cancel();
            }
            return;
        }
        if id.is_null() {
            return;
        }
        match self.request(method, id, params).await {
            Ok(Some(value)) => result(id, value),
            Ok(None) => (),
            Err((code, reason)) => error(id, code, reason),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut options = Options::parse();
    if let Some(root) = &options.workspace_root {
        options.workspace_root = Some(root.canonicalize()?);
    }
    let store = Arc::new(if options.command.is_some() {
        SqliteStore::open_existing(&options.db)?
    } else {
        SqliteStore::open(&options.db)?
    });
    if let Some(command) = &options.command {
        return recovery::run(&options, store, command);
    }
    let (sender, mut receiver) = mpsc::channel(64);
    let mut agent = Agent {
        initialized: false,
        options,
        store,
        sessions: HashMap::new(),
        sender: sender.clone(),
    };
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            let mut line = String::new();
            match stdin.by_ref().take(4_194_305).read_line(&mut line) {
                Ok(1..=4_194_304) => {
                    if sender.blocking_send(Input::Line(line)).is_err() {
                        return;
                    }
                }
                _ => break,
            }
        }
        let _ = sender.blocking_send(Input::Eof);
    });
    while let Some(input) = receiver.recv().await {
        match input {
            Input::Line(line) => agent.line(&line).await,
            Input::Progress(id) => {
                if let Some(session) = agent.sessions.get_mut(&id)
                    && let Some(turn) = &mut session.active
                    && turn.advance(&id)
                {
                    session.active = None;
                }
            }
            Input::Eof => break,
        }
    }
    for turn in agent
        .sessions
        .values()
        .filter_map(|session| session.active.as_ref())
    {
        if !turn.run.phase().is_ok_and(|phase| unresolved_write(&phase)) {
            turn.run.cancel();
            let _ = turn.run.wait().await;
        }
    }
    Ok(())
}
