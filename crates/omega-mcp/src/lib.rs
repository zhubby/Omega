#![doc = include_str!("../README.md")]
mod config;
mod discovery;
mod http;

pub use config::{McpConfig, McpSet};
use futures::StreamExt;
use omega::{
    AuthorizedAction, Builder, CancellationToken, ConfiguredTool, Executor, ToolCapabilities,
    ToolSpec, async_trait,
};
use rmcp::{
    ClientCacheConfig, ClientHandler, ServiceError, ServiceExt,
    handler::client::progress::ProgressDispatcher,
    model::{
        CallToolRequestParams, CancelledNotificationParam, ClientRequest,
        ProgressNotificationParam, Request, RequestId, ServerResult, Tool,
    },
    service::{NotificationContext, PeerRequestOptions, RoleClient, RunningService},
    transport::TokioChildProcess,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{process::Command, time::timeout};

/// Public Rust API contract version for the MCP adapter.
pub const API_VERSION: u32 = 1;

const LIMIT: Duration = Duration::from_secs(30);
type Client = Arc<RunningService<RoleClient, Progress>>;

#[derive(Default)]
struct Progress(ProgressDispatcher);

impl ClientHandler for Progress {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _: NotificationContext<RoleClient>,
    ) {
        self.0.handle_notification(params).await;
    }
}

fn valid_namespace(namespace: &str) -> bool {
    !namespace.is_empty()
        && namespace
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub struct Mcp {
    client: Client,
    endpoint: config::Endpoint,
    identity: String,
    stamp: Option<[u8; 32]>,
    extra: discovery::Discovery,
    tools: Vec<(ConfiguredTool, Tool)>,
    call_timeout: Duration,
}
struct Remote {
    connection: Arc<Connection>,
    tool: Tool,
    call_timeout: Duration,
}

impl Mcp {
    pub async fn connect(namespace: &str, program: &str, args: &[&str]) -> Result<Self, String> {
        config::Endpoint::command(namespace, program, args)?
            .open()
            .await
    }

    async fn stdio(
        endpoint: &config::Endpoint,
        program: &str,
        args: &[&str],
        limit: Duration,
    ) -> Result<Self, String> {
        let namespace = &endpoint.name;
        tracing::info!(target: "omega::mcp", namespace = %omega::redact_identifier(namespace), "mcp_connect_started");
        let cwd = endpoint
            .directory
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let mut binding = Sha256::new();
        binding.update(cwd.as_os_str().as_encoded_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = cwd.metadata().map_err(|error| error.to_string())?;
            binding.update(metadata.dev().to_le_bytes());
            binding.update(metadata.ino().to_le_bytes());
        }
        let mut command = Command::new(program);
        command
            .current_dir(&cwd)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .args(args)
            .kill_on_drop(true);
        let transport = TokioChildProcess::new(command).map_err(|error| error.to_string())?;
        let client = timeout(limit, Progress::default().serve(transport))
            .await
            .map_err(|_| "MCP initialization timeout")?
            .map_err(|_| "MCP initialization failed")?;
        let source = serde_json::to_vec(&(program, args)).map_err(|_| "invalid MCP command")?;
        let identity = hex::encode(binding.clone().chain_update(source).finalize());
        let mut mcp = Self::discover(endpoint, client, limit, identity, |tool| {
            // Preserve the original stdio binding format across upgrades.
            let definition =
                serde_json::to_vec(&(program, args, tool)).map_err(|error| error.to_string())?;
            Ok(hex::encode(
                binding.clone().chain_update(definition).finalize(),
            ))
        })
        .await?;
        // A subsequent host chdir must not change the restart directory.
        mcp.endpoint.directory = cwd;
        Ok(mcp)
    }

    async fn discover(
        endpoint: &config::Endpoint,
        client: RunningService<RoleClient, Progress>,
        limit: Duration,
        identity: String,
        binding: impl Fn(&Tool) -> Result<String, String>,
    ) -> Result<Self, String> {
        let namespace = &endpoint.name;
        // Even a server advertising a long TTL must be queried again after approval.
        client
            .set_response_cache_config(ClientCacheConfig::disabled())
            .await;
        let catalog = if client
            .peer_info()
            .is_some_and(|p| p.capabilities.tools.is_none() && p.capabilities.resources.is_some())
        {
            Vec::new()
        } else {
            timeout(limit, client.list_all_tools())
                .await
                .map_err(|_| "MCP list timeout")?
                .map_err(|_| "MCP list failed")?
        };
        tracing::info!(target: "omega::mcp", namespace = %omega::redact_identifier(namespace), tool_count = catalog.len(), "mcp_catalog_loaded");
        let mut names = HashSet::new();
        let mut tools = vec![];
        for tool in catalog {
            let name = format!("{namespace}__{}", tool.name);
            if tool.name.is_empty() || !names.insert(name.clone()) {
                return Err("duplicate or empty MCP name".into());
            }
            let mut schema = (*tool.input_schema).clone();
            if let Some(description) = tool.description.as_deref().or(tool.title.as_deref())
                && !description.trim().is_empty()
            {
                schema.insert("description".into(), description.into());
            }
            let mut spec = ToolSpec::new(name, Value::Object(schema))
                .with_capabilities(ToolCapabilities::network());
            if let Some(output) = &tool.output_schema {
                spec = spec.with_output_schema(Value::Object((**output).clone()));
            }
            spec.binding = binding(&tool)?;
            tools.push((spec, tool));
        }
        Ok(Self {
            client: Arc::new(client),
            identity,
            stamp: None,
            endpoint: endpoint.clone(),
            extra: Default::default(),
            tools,
            call_timeout: limit,
        })
    }
    /// Bound each tool recheck and invocation together. Initialization and
    /// initial catalog discovery retain their independent 30-second limits.
    pub fn call_timeout(mut self, limit: Duration) -> Self {
        self.call_timeout = limit;
        self
    }
    pub fn register(self, mut builder: Builder) -> Builder {
        let connection = Arc::new(Connection {
            current: tokio::sync::Mutex::new((self.client, self.stamp)),
            endpoint: self.endpoint,
            identity: self.identity,
            catalog: self
                .tools
                .iter()
                .map(|(s, _)| (s.name.clone(), s.binding.clone()))
                .collect(),
        });
        builder = self
            .extra
            .register(builder, connection.clone(), self.call_timeout);
        for (spec, tool) in self.tools {
            builder = builder.tool(
                spec,
                Remote {
                    connection: connection.clone(),
                    tool,
                    call_timeout: self.call_timeout,
                },
            );
        }
        builder
    }
}

// Only transport setup, catalog discovery and resource reads can reconnect.
// Never enclose tools/call in the retry boundary.
struct Connection {
    current: tokio::sync::Mutex<(Client, Option<[u8; 32]>)>,
    endpoint: config::Endpoint,
    identity: String,
    catalog: std::collections::BTreeMap<String, String>,
}
impl Connection {
    async fn refresh(&self, old: Option<&Client>) -> Result<Client, String> {
        let mut current = self.current.lock().await;
        let current_stamp = self.endpoint.token_stamp()?;
        if !current.0.is_closed()
            && current_stamp == current.1
            && old.is_none_or(|prev| !Arc::ptr_eq(prev, &current.0))
        {
            return Ok(current.0.clone());
        }
        let next = self.endpoint.open().await?;
        if next.identity != self.identity
            || next.tools.len() != self.catalog.len()
            || next
                .tools
                .iter()
                .any(|(spec, _)| self.catalog.get(&spec.name) != Some(&spec.binding))
        {
            return Err("MCP catalog or binding changed on reconnect".into());
        }
        *current = (next.client, next.stamp);
        Ok(current.0.clone())
    }
    async fn read<T, F>(&self, request: impl Fn(Client) -> F) -> Result<(Client, T), String>
    where
        F: Future<Output = Result<T, ServiceError>>,
    {
        let mut client = self.refresh(None).await?;
        let result = match request(client.clone()).await {
            Err(ServiceError::TransportClosed | ServiceError::TransportSend(_)) => {
                client = self.refresh(Some(&client)).await?;
                request(client.clone()).await
            }
            result => result,
        }
        .map_err(|_| "MCP read failed")?;
        Ok((client, result))
    }

    async fn before_call(&self, tool: &Tool) -> Result<Client, String> {
        let (client, tools) = self
            .read(|client| async move { client.list_all_tools().await })
            .await?;
        let mut matching = tools.iter().filter(|candidate| candidate.name == tool.name);
        if matching.next() != Some(tool) || matching.next().is_some() {
            return Err("MCP tool changed".into());
        }
        Ok(client)
    }
}

#[async_trait]
impl Executor for Remote {
    fn uncertain(&self, error: &str) -> bool {
        matches!(error, "MCP call interrupted" | "MCP timeout" | "cancelled")
    }
    async fn execute(
        &self,
        action: AuthorizedAction,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        let started = Instant::now();
        tracing::debug!(target: "omega::mcp", tool = %omega::redact_identifier(&self.tool.name), "mcp_call_started");
        let work = async {
            let client = self.connection.before_call(&self.tool).await?;
            let args = action
                .call()
                .args
                .as_object()
                .ok_or("expected object")?
                .clone();
            let params = CallToolRequestParams::new(self.tool.name.clone()).with_arguments(args);
            let request = client
                .send_cancellable_request(
                    ClientRequest::CallToolRequest(Request::new(params)),
                    PeerRequestOptions::no_options(),
                )
                .await
                .map_err(|_| "MCP call interrupted")?;
            let mut guard = CancelOnDrop(client.clone(), Some(request.id.clone()));
            let mut updates = client
                .service()
                .0
                .subscribe(request.progress_token.clone())
                .await;
            let response = request.await_response();
            tokio::pin!(response);
            let result = loop {
                tokio::select! {
                    response = &mut response => {
                        guard.1 = None;
                        break response.map_err(|_| "MCP call interrupted")?;
                    }
                    Some(update) = updates.next() => {
                        let text = update.message.unwrap_or_else(|| match update.total {
                            Some(total) => format!("{}/{}", update.progress, total),
                            None => update.progress.to_string(),
                        });
                        action.progress(text);
                    }
                }
            };
            let result = match result {
                ServerResult::CallToolResult(result) => result,
                // Match rmcp's call_tool handling of replies without content.
                ServerResult::EmptyResult(_) | ServerResult::TaskAckResult(_) => {
                    return Ok(Value::Array(Vec::new()));
                }
                ServerResult::CustomResult(raw)
                    if raw
                        .0
                        .as_object()
                        .is_some_and(|fields| fields.len() == 1 && raw.0["_meta"].is_object()) =>
                {
                    return Ok(Value::Array(Vec::new()));
                }
                _ => return Err("MCP call interrupted".into()),
            };
            if result.is_error == Some(true) {
                return Err("MCP tool failed".into());
            }
            match result.structured_content {
                Some(value) => Ok(value),
                None => serde_json::to_value(result.content).map_err(|error| error.to_string()),
            }
        };
        let result = tokio::select! {
            _ = cancel.cancelled() => Err("cancelled".into()),
            result = timeout(self.call_timeout, work) => result.unwrap_or_else(|_| Err("MCP timeout".into())),
        };
        tracing::debug!(target: "omega::mcp", tool = %omega::redact_identifier(&self.tool.name), ok = result.is_ok(), elapsed_ms = started.elapsed().as_millis() as u64, "mcp_call_finished");
        result
    }
}

// The runtime may drop the execution future on timeout. A notification is
// best-effort only. The original ticket remains available for reconciliation.
struct CancelOnDrop(Client, Option<RequestId>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(id) = self.1.take()
            && let Ok(host) = tokio::runtime::Handle::try_current()
        {
            let client = self.0.clone();
            host.spawn(async move {
                let message = CancelledNotificationParam::new(Some(id), None);
                let _ = timeout(Duration::from_secs(1), client.notify_cancelled(message)).await;
            });
        }
    }
}
