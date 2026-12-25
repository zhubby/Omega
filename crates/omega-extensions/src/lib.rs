//! Trusted, explicitly installed JSON Lines extensions. An extension has the
//! host's OS permissions. Lifecycle notices are best-effort and carry no data.
mod ui;
use omega::{
    AuthorizedAction, Builder, CancellationToken, Executor, RuntimeEvent, ToolCapabilities,
    ToolSpec, async_trait, redact_identifier,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, oneshot},
};
pub use ui::*;

const MAX: usize = 1 << 20;
const UNCERTAIN: &str = "extension outcome uncertain";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    extensions: Vec<Plugin>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plugin {
    namespace: String,
    #[serde(default = "v1")]
    protocol: u8,
    #[serde(default)]
    commands: Vec<UiCommand>,
    status: Option<String>,
    #[serde(default, deserialize_with = "allowlist")]
    allow_tools: Option<HashSet<String>>,
    program: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    tools: Vec<Definition>,
    #[serde(default)]
    lifecycle: bool,
    timeout_seconds: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    name: String,
    schema: Value,
}
fn v1() -> u8 {
    1
}
fn allowlist<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<HashSet<String>>, D::Error> {
    HashSet::<String>::deserialize(d).map(Some)
}
type Reply = oneshot::Sender<Result<Value, String>>;
struct Request {
    bytes: Vec<u8>,
    reply: Option<(String, Reply)>,
}
type Sender = mpsc::Sender<Request>;
struct Tool {
    protocol: u8,
    name: String,
    tx: Sender,
}
#[async_trait]
impl Executor for Tool {
    fn uncertain(&self, error: &str) -> bool {
        error == UNCERTAIN
    }
    async fn execute(
        &self,
        action: AuthorizedAction,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let key = action.idempotency_key().to_owned();
        let bytes = serde_json::to_vec(
            &json!({"v":self.protocol,"type":"call","id":key,"name":self.name,"args":action.call().args}),
        )
        .map_err(|_| "invalid extension request")?;
        if bytes.len() > MAX {
            return Err("extension request too large".into());
        }
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Request {
                bytes,
                reply: Some((key, tx)),
            })
            .map_err(|_| "extension offline or busy")?;
        tokio::select! {
            _=cancel.cancelled()=>Err(UNCERTAIN.into()),
            response=rx=>response.unwrap_or_else(|_|Err(UNCERTAIN.into()))
        }
    }
}
fn valid(name: &str) -> bool {
    (1..=24).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
fn spawn(plugin: &Plugin, limit: Duration) -> Result<Sender, String> {
    let mut child = Command::new(&plugin.program)
        .args(&plugin.args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "extension startup failed")?;
    let mut input = child.stdin.take().ok_or("no extension stdin")?;
    let mut output = BufReader::new(child.stdout.take().ok_or("no extension stdout")?);
    let (tx, mut rx) = mpsc::channel::<Request>(32);
    let protocol = plugin.protocol;
    tokio::spawn(async move {
        if protocol == 2 {
            let negotiate = async {
                input.write_all(b"{\"v\":2,\"type\":\"initialize\",\"id\":\"initialize\",\"versions\":[2]}\n").await.ok()?;
                input.flush().await.ok()?;
                let mut bytes = Vec::new();
                (&mut output)
                    .take(4097)
                    .read_until(b'\n', &mut bytes)
                    .await
                    .ok()?;
                if bytes.len() > 4096 || bytes.last() != Some(&b'\n') {
                    return None;
                }
                let r: Value = serde_json::from_slice(&bytes).ok()?;
                (r["v"] == 2
                    && r["id"] == "initialize"
                    && r["result"]["version"] == 2
                    && r.get("error").is_none())
                .then_some(())
            };
            if !matches!(tokio::time::timeout(limit, negotiate).await, Ok(Some(()))) {
                rx.close();
                while let Some(request) = rx.recv().await {
                    if let Some((_, reply)) = request.reply {
                        let _ = reply.send(Err("extension negotiation failed".into()));
                    }
                }
                let _ = child.kill().await;
                return;
            }
        }
        while let Some(mut request) = rx.recv().await {
            // A cancelled call still waiting in the mailbox must never run.
            if request
                .reply
                .as_ref()
                .is_some_and(|(_, reply)| reply.is_closed())
            {
                continue;
            }
            let work = async {
                request.bytes.push(b'\n');
                input.write_all(&request.bytes).await.ok()?;
                input.flush().await.ok()?;
                let Some((id, reply)) = request.reply else {
                    return Some(());
                };
                let mut bytes = vec![];
                (&mut output)
                    .take((MAX + 1) as u64)
                    .read_until(b'\n', &mut bytes)
                    .await
                    .ok()?;
                if bytes.len() > MAX || bytes.last() != Some(&b'\n') {
                    return None;
                }
                let response: Value = serde_json::from_slice(&bytes).ok()?;
                if response["v"] != protocol || response["id"] != id {
                    return None;
                }
                let result = match (response.get("result"), response.get("error")) {
                    (Some(value), None) => Ok(value.clone()),
                    (None, Some(Value::String(_))) => Err("extension reported failure".into()),
                    _ => return None,
                };
                let _ = reply.send(result);
                Some(())
            };
            if !matches!(tokio::time::timeout(limit, work).await, Ok(Some(()))) {
                break;
            }
        }
        let _ = child.kill().await;
    });
    Ok(tx)
}

pub struct ExtensionSet {
    tools: Vec<(ToolSpec, Tool)>,
    hooks: Vec<(u8, Sender)>,
    allow: Vec<HashSet<String>>,
}
impl Config {
    fn load(path: impl AsRef<Path>) -> Result<(Self, Vec<u8>), String> {
        let mut raw = vec![];
        std::fs::File::open(path)
            .and_then(|f| f.take((MAX + 1) as u64).read_to_end(&mut raw))
            .map_err(|_| "cannot read extension file")?;
        if raw.len() > MAX {
            return Err("extension file too large".into());
        }
        let config: Config =
            serde_json::from_slice(&raw).map_err(|_| "invalid extension configuration")?;
        if !(1..=16).contains(&config.extensions.len()) {
            return Err("expected 1 to 16 extensions".into());
        }
        let mut names = HashSet::new();
        for plugin in &config.extensions {
            let mut tools = HashSet::new();
            if !plugin.program.is_absolute()
                || !valid(&plugin.namespace)
                || !names.insert(&plugin.namespace)
                || !matches!(plugin.timeout_seconds, None | Some(1..=300))
                || plugin.tools.len() > 32
                || plugin
                    .tools
                    .iter()
                    .any(|t| !valid(&t.name) || !tools.insert(&t.name) || !t.schema.is_object())
            {
                return Err("invalid extension definition".into());
            }
        }
        Ok((config, raw))
    }
}
impl ExtensionSet {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, String> {
        tokio::runtime::Handle::try_current().map_err(|_| "Tokio runtime required")?;
        let (config, raw) = Config::load(path)?;
        ExtensionUi::from_config(&config)?;
        let mut set = Self {
            allow: vec![],
            tools: vec![],
            hooks: vec![],
        };
        for plugin in config.extensions {
            let tx = spawn(
                &plugin,
                Duration::from_secs(plugin.timeout_seconds.unwrap_or(30)),
            )?;
            if let Some(allowed) = plugin.allow_tools {
                set.allow.push(allowed);
            }
            if plugin.lifecycle || plugin.protocol == 2 {
                set.hooks.push((
                    if plugin.lifecycle { plugin.protocol } else { 0 },
                    tx.clone(),
                ));
            }
            for definition in plugin.tools {
                let name = format!("ext__{}__{}", plugin.namespace, definition.name);
                let mut spec = ToolSpec::new(name, definition.schema);
                spec.binding = hex::encode(Sha256::digest(&raw));
                set.tools.push((
                    spec,
                    Tool {
                        protocol: plugin.protocol,
                        name: definition.name,
                        tx: tx.clone(),
                    },
                ));
            }
        }
        Ok(set)
    }
    pub fn tool_names(&self) -> Vec<String> {
        self.tools.iter().map(|(s, _)| s.name.clone()).collect()
    }
    pub fn register(self, mut builder: Builder) -> Builder {
        for (spec, tool) in self.tools {
            let caps = ToolCapabilities {
                write: true,
                network: true,
                secret: true,
                destructive: true,
                ..ToolCapabilities::none()
            };
            builder = builder.tool(spec.with_capabilities(caps).with_max_concurrency(1), tool);
        }
        if !self.allow.is_empty() {
            let limits = self.allow;
            builder = builder
                .tool_visibility(move |name, _| limits.iter().all(|items| items.contains(name)));
        }
        if self.hooks.is_empty() {
            return builder;
        }
        builder.observe(move |run, event| {
            let phase = match event {
                RuntimeEvent::RunStarted { .. } => "run_started",
                RuntimeEvent::RunCompleted => "run_completed",
                RuntimeEvent::RunCancelled => "run_cancelled",
                RuntimeEvent::RunFailed { .. } => "run_failed",
                RuntimeEvent::ModelStarted => "model_started",
                RuntimeEvent::ModelCompleted => "model_completed",
                RuntimeEvent::ToolStarted { .. } => "tool_started",
                RuntimeEvent::ToolCompleted { .. } => "tool_completed",
                RuntimeEvent::ApprovalRequested { .. } => "approval_requested",
                RuntimeEvent::ReconcileRequested { .. } => "reconcile_requested",
                _ => return,
            };
            for (v, tx) in &self.hooks {
                if *v == 0 {
                    continue;
                }
                let msg =
                json!({"v":v,"type":"event","phase":phase,"run":redact_identifier(run.as_str())})
                    .to_string();

                let _ = tx.try_send(Request {
                    bytes: msg.as_bytes().to_vec(),
                    reply: None,
                });
            }
        })
    }
}
