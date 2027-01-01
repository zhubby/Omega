mod recovery;
mod turn;

use clap::Args;
use omega::*;
use omega_host::HostOptions;
use omega_jsonl::JsonlStore;
use omega_protocol::{ACP_PROTOCOL_VERSION, AcpErrorCode, InitializeResponse};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::mpsc;
use turn::Turn;
use uuid::Uuid;

#[derive(Args)]
#[command(
    version,
    mut_arg("profile", |arg| arg.requires("models_file")),
    mut_arg("summary_profile", |arg| arg.requires("models_file")),
    mut_arg("trust_project", |arg| arg.requires("workspace_root")),
    mut_arg("trust_reads", |arg| arg.requires("workspace_root")),
    mut_arg("checks_file", |arg| arg.requires("workspace_root")),
    mut_arg("large_edits", |arg| arg.requires("allow_write"))
)]
pub struct Options {
    /// Write redacted JSON Lines diagnostics to a new file.
    #[arg(long, global = true, value_name = "PATH")]
    trace_file: Option<PathBuf>,
    #[arg(long, default_value = "http://127.0.0.1:18991")]
    endpoint: String,
    #[arg(long, default_value = "qwen3")]
    model: String,
    #[command(flatten)]
    host: HostOptions,
    /// Directory for JSONL session files. Overrides OMEGA_SESSION_DIR.
    #[arg(long, global = true, value_name = "DIR")]
    session_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    workspace_root: Option<PathBuf>,
    #[arg(long, global = true, requires = "workspace_root")]
    allow_write: bool,
    /// Reopen pre-1.5 coding sessions with their original tool schemas.
    #[arg(long, global = true, requires = "workspace_root")]
    legacy_catalog: bool,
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
    vision: bool,
}
struct Agent {
    initialized: bool,
    options: Options,
    store: Arc<JsonlStore>,
    sessions: HashMap<String, Conversation>,
    sender: mpsc::Sender<Input>,
}

type Failure = (AcpErrorCode, &'static str);
const INVALID: Failure = (AcpErrorCode::InvalidParams, "Invalid params");
const SESSION_NOT_FOUND: Failure = (
    AcpErrorCode::SessionNotFound,
    "Session not found for this directory",
);
const STORAGE: Failure = (AcpErrorCode::StorageFailure, "Session storage failure");
const BUSY: Failure = (AcpErrorCode::SessionBusy, "Session busy");
const RECONCILE: Failure = (
    AcpErrorCode::ReconciliationRequired,
    "Write outcome uncertain; stop ACP and use omega acp recovery inspect/resolve before loading this session",
);

fn unresolved_write(phase: &Phase) -> bool {
    matches!(phase, Phase::Executing(ticket) | Phase::Reconcile(ticket)
        if !ticket.replay_safe)
}

fn phase_name(phase: &Phase) -> &'static str {
    phase.as_str()
}

/// Pin operator-owned manifests without starting any executable during recovery.
fn host_version(options: &Options, workspace: bool) -> Result<String, Failure> {
    let version = json!([
        options.endpoint,
        options.model,
        "acp-v2",
        workspace,
        options.allow_write
    ])
    .to_string();
    let base = options.host.version(version);
    if options.host.mcp_config.is_none() && options.host.extensions.is_none() {
        return Ok(base);
    }
    let mut digests = Vec::new();
    for file in [
        &options.host.mcp_config,
        &options.host.extensions,
        &options.host.checks_file,
    ] {
        let digest = if let Some(path) = file {
            let mut raw = Vec::new();
            std::fs::File::open(path)
                .and_then(|f| f.take(1_048_577).read_to_end(&mut raw))
                .map_err(|_| INVALID)?;
            if raw.len() > 1_048_576 {
                return Err(INVALID);
            }
            Some(hex::encode(Sha256::digest(&raw)))
        } else {
            None
        };
        digests.push(digest);
    }
    Ok(json!([
        base,
        digests,
        options.legacy_catalog,
        options.host.context_window,
        options.host.history_window
    ])
    .to_string())
}

fn runtime_builder(
    options: &Options,
    store: Arc<JsonlStore>,
    cwd: &Path,
) -> Result<Builder, Failure> {
    let model = options
        .host
        .model(&options.endpoint, &options.model, false)
        .map_err(|_| INVALID)?;
    let mut builder = Runtime::builder(model)
        .store(store)
        .version(host_version(options, options.workspace_root.is_some())?);
    if options.workspace_root.is_some()
        || options.host.mcp_config.is_some()
        || options.host.extensions.is_some()
    {
        builder = builder.approval("acp", 300);
    }
    if options.legacy_catalog {
        if options.host.checks_file.is_some() || options.host.trust_reads {
            return Err(INVALID);
        }
        let mut files = CodingTools::new(RestrictedWorkspace::new(cwd).map_err(|_| INVALID)?);
        if options.allow_write {
            files = files.allow_write();
        }
        builder = files.register(builder);
    }
    options
        .host
        .configure_under(
            builder,
            options
                .workspace_root
                .as_ref()
                .filter(|_| !options.legacy_catalog)
                .map(|_| cwd),
            options.workspace_root.as_deref(),
            options.allow_write,
        )
        .map_err(|_| INVALID)
}

// Recovery must not execute trusted programs or contact remote endpoints.
fn build_runtime(
    options: &Options,
    store: Arc<JsonlStore>,
    cwd: &Path,
) -> Result<Runtime, Failure> {
    runtime_builder(options, store, cwd)?
        .policy(|c: &Call| omega_coding::is_coding_tool(&c.name))
        .build()
        .map_err(|_| STORAGE)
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

    fn status(&self, params: &Value) -> Result<Value, Failure> {
        let (key, id, _) = self.session_key(params)?;
        let summary = self
            .store
            .summary(&key)
            .map_err(|_| STORAGE)?
            .ok_or(SESSION_NOT_FOUND)?;
        let Some(record) = summary.latest else {
            return Ok(json!({
                "sessionId": id,
                "revision": summary.revision,
                "eventCount": summary.event_count,
                "phase": "idle",
                "terminal": false,
                "unresolvedWrite": false,
            }));
        };
        let terminal = matches!(record.events.last(), Some(Event::Ended(_)));
        Ok(json!({
            "sessionId": id,
            "revision": summary.revision,
            "eventCount": summary.event_count,
            "phase": phase_name(&record.phase),
            "terminal": terminal,
            "unresolvedWrite": !terminal && unresolved_write(&record.phase),
            "command": record.command,
            "contextReport": record.context_report(),
            "tokenReport":record.token_report(),
            "usage":record.token_usage(),
            "modelReports":record.model_reports(),
            "waiting":record.wait_condition(),
            "pendingInputs":record.queued_inputs().iter().filter(|q|!q.withdrawn && q.delivered_at.is_none()).count(),
        }))
    }

    fn events(&self, params: &Value) -> Result<Value, Failure> {
        let (key, _, _) = self.session_key(params)?;
        let parameter = |key: &str, default: usize| match params.get(key) {
            Some(value) => usize::try_from(value.as_u64().ok_or(INVALID)?).map_err(|_| INVALID),
            None => Ok(default),
        };
        let cursor = parameter("cursor", 0)?;
        let limit = parameter("limit", 64)?;
        if !(1..=128).contains(&limit) {
            return Err(INVALID);
        }
        let page = self
            .store
            .event_page(&key, cursor, limit)
            .map_err(|err| match err {
                Error::Cursor => INVALID,
                _ => STORAGE,
            })?
            .ok_or(SESSION_NOT_FOUND)?;
        Ok(json!({
            "events": page.events,
            "nextCursor": page.next_cursor,
            "hasMore": page.has_more,
        }))
    }

    fn subtasks(&self, params: &Value) -> Result<Value, Failure> {
        let (key, id, _) = self.session_key(params)?;
        let history = self.store.command(&key, None).map_err(|_| STORAGE)?;
        if history.revision == 0 {
            return Err(SESSION_NOT_FOUND);
        }
        let root = history
            .runs
            .first()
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
            return Err(SESSION_NOT_FOUND);
        }
        if load
            && history
                .runs
                .last()
                .is_some_and(|record| unresolved_write(&record.phase))
        {
            return Err(RECONCILE);
        }
        let builder = runtime_builder(&self.options, self.store.clone(), &cwd)?;
        let runtime = self
            .options
            .host
            .connect(builder, false)
            .await
            .map_err(|_| INVALID)?
            .build()
            .map_err(|_| STORAGE)?;
        if !load {
            history.revision = 1;
            self.store.commit(&key, &history).map_err(|_| STORAGE)?;
        }

        if load {
            if let Some(record) = history.runs.last_mut()
                && !matches!(record.events.last(), Some(Event::Ended(_)))
            {
                let run = runtime.resume(&key, &record.command).map_err(|_| STORAGE)?;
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
                vision: self.options.host.vision().map_err(|_| INVALID)?,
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
            let mut value =
                serde_json::to_value(InitializeResponse::new("omega", env!("CARGO_PKG_VERSION")))
                    .map_err(|_| STORAGE)?;
            if self.options.host.vision().map_err(|_| INVALID)? {
                value["agentCapabilities"]["promptCapabilities"]["image"] = json!(true);
            }
            self.initialized = true;
            return Ok(Some(value));
        }
        if !self.initialized {
            return Err((AcpErrorCode::InvalidRequest, "Initialize first"));
        }
        match method {
            "session/steer" | "session/follow_up" | "session/withdraw" | "session/pause"
            | "session/signal" | "session/compact" => {
                let session = params["sessionId"].as_str().ok_or(INVALID)?;
                let turn = self
                    .sessions
                    .get(session)
                    .ok_or(INVALID)?
                    .active
                    .as_ref()
                    .ok_or(INVALID)?;
                let run = &turn.run;
                let key = || params["key"].as_str().ok_or(INVALID);
                let operation = match method {
                    "session/steer" | "session/follow_up" => {
                        let kind = if method == "session/steer" {
                            InputKind::Steer
                        } else {
                            InputKind::FollowUp
                        };
                        run.enqueue_input(key()?, kind, params["text"].as_str().ok_or(INVALID)?)
                    }
                    "session/withdraw" => run.withdraw_input(key()?),
                    "session/pause" => {
                        run.pause_until(if let Some(unix) = params["until"].as_u64() {
                            WaitCondition::Until(unix)
                        } else {
                            WaitCondition::Signal(key()?.into())
                        })
                    }
                    "session/signal" => run.signal(key()?),
                    _ => run.compact(),
                };
                operation.map_err(|e| if e == Error::Busy { BUSY } else { INVALID })?;
                Ok(Some(
                    json!({"pending":run.pending_inputs().map_err(|_|STORAGE)?.len()}),
                ))
            }
            "model/list" => self
                .options
                .host
                .model_list()
                .map(Some)
                .map_err(|_| INVALID),
            "session/set_model" => {
                let session = params["sessionId"].as_str().ok_or(INVALID)?;
                let name = params["modelId"].as_str().ok_or(INVALID)?;
                let c = self.sessions.get_mut(session).ok_or(INVALID)?;
                if c.active.is_some() {
                    return Err(BUSY);
                }
                let history = self.store.load(&c.key).map_err(|_| STORAGE)?;
                if history
                    .runs
                    .last()
                    .is_some_and(|r| !matches!(r.events.last(), Some(Event::Ended(_))))
                {
                    return Err(BUSY);
                }
                let mut host = self.options.host.clone();
                host.select_model(name).map_err(|_| INVALID)?;
                let vision = host.vision().map_err(|_| INVALID)?;
                if !vision
                    && history
                        .runs
                        .iter()
                        .any(|r| r.input_blocks().iter().any(InputBlock::is_image))
                {
                    return Err(INVALID);
                }
                let original = std::mem::replace(&mut self.options.host, host);
                let builder = runtime_builder(&self.options, self.store.clone(), &c.cwd);
                let host = std::mem::replace(&mut self.options.host, original);
                c.runtime = host
                    .connect(builder?, false)
                    .await
                    .map_err(|_| INVALID)?
                    .build()
                    .map_err(|_| STORAGE)?;
                c.vision = vision;
                Ok(Some(json!({"modelId":name})))
            }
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
                let mut has_text = false;
                let mut has_image = false;
                for block in blocks {
                    if block["type"] == "image" && conversation.vision {
                        parts.push(
                            InputBlock::image(
                                block["mimeType"].as_str().ok_or(INVALID)?,
                                block["data"].as_str().ok_or(INVALID)?,
                            )
                            .map_err(|_| INVALID)?,
                        );
                        has_image = true;
                        continue;
                    }
                    let text = match block["type"].as_str() {
                        Some("text") => block["text"].as_str(),
                        Some("resource") => block["resource"]["text"].as_str(),
                        Some("resource_link") => block["uri"].as_str(),
                        _ => None,
                    }
                    .ok_or(INVALID)?;
                    let separated = if has_text {
                        format!("\n{text}")
                    } else {
                        text.into()
                    };
                    has_text = true;
                    parts.push(InputBlock::Text(separated));
                }
                let key = conversation.key.clone();
                let runtime = conversation.runtime.clone();
                let run = tokio::task::spawn_blocking(move || {
                    let id = Uuid::new_v4().to_string();
                    if has_image {
                        return runtime.start_content(&key, parts, &id);
                    }
                    let input: String = parts
                        .into_iter()
                        .filter_map(|part| match part {
                            InputBlock::Text(t) => Some(t),
                            _ => None,
                        })
                        .collect();
                    if input.trim().is_empty() {
                        return Err(Error::Configuration);
                    }
                    runtime.start(&key, &input, &id)
                })
                .await
                .map_err(|_| STORAGE)?
                .map_err(|error| match error {
                    Error::Busy => BUSY,
                    Error::Configuration => INVALID,
                    _ => STORAGE,
                })?;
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

pub async fn run(mut options: Options) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(root) = &options.workspace_root {
        options.workspace_root = Some(root.canonicalize()?);
    }
    let session_dir = options
        .session_dir
        .take()
        .map_or_else(omega_jsonl::default_session_dir, Ok)?;
    let store = Arc::new(if options.command.is_some() {
        JsonlStore::open_existing(session_dir)?
    } else {
        JsonlStore::open(session_dir)?
    });
    if let Some(path) = &options.trace_file {
        omega_protocol::init_trace_file(path)?;
    }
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
