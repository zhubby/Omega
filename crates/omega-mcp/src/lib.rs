use omega::{
    AuthorizedAction, Builder, CancellationToken, Executor, ToolCapabilities, ToolSpec, async_trait,
};
use rmcp::{
    ServiceExt,
    model::{CallToolRequestParams, Tool},
    service::{RoleClient, RunningService},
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
type Client = Arc<RunningService<RoleClient, ()>>;
pub struct Mcp {
    client: Client,
    tools: Vec<(ToolSpec, Tool)>,
    call_timeout: Duration,
}
struct Remote {
    client: Client,
    tool: Tool,
    call_timeout: Duration,
}

impl Mcp {
    pub async fn connect(namespace: &str, program: &str, args: &[&str]) -> Result<Self, String> {
        tracing::info!(target: "omega::mcp", namespace = %omega::redact_identifier(namespace), "mcp_connect_started");
        if namespace.is_empty()
            || !namespace
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err("invalid namespace".into());
        }
        let cwd = std::env::current_dir()
            .and_then(std::fs::canonicalize)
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
        let client = Arc::new(
            timeout(LIMIT, ().serve(transport))
                .await
                .map_err(|_| "MCP initialization timeout")?
                .map_err(|error| error.to_string())?,
        );
        let catalog = timeout(LIMIT, client.list_all_tools())
            .await
            .map_err(|_| "MCP list timeout")?
            .map_err(|error| error.to_string())?;
        tracing::info!(target: "omega::mcp", namespace = %omega::redact_identifier(namespace), tool_count = catalog.len(), "mcp_catalog_loaded");
        let mut names = HashSet::new();
        let mut tools = vec![];
        for tool in catalog {
            let name = format!("{namespace}__{}", tool.name);
            if tool.name.is_empty() || !names.insert(name.clone()) {
                return Err("duplicate or empty MCP name".into());
            }
            let mut spec = ToolSpec::new(name, Value::Object((*tool.input_schema).clone()))
                .with_capabilities(ToolCapabilities::network());
            let definition =
                serde_json::to_vec(&(program, args, &tool)).map_err(|error| error.to_string())?;
            spec.binding = hex::encode(binding.clone().chain_update(definition).finalize());
            tools.push((spec, tool));
        }
        Ok(Self {
            client,
            tools,
            call_timeout: LIMIT,
        })
    }
    /// Bound each tool recheck and invocation together. Initialization and
    /// initial catalog discovery retain their independent 30-second limits.
    pub fn call_timeout(mut self, limit: Duration) -> Self {
        self.call_timeout = limit;
        self
    }
    pub fn register(self, mut builder: Builder) -> Builder {
        for (spec, tool) in self.tools {
            builder = builder.tool(
                spec,
                Remote {
                    client: self.client.clone(),
                    tool,
                    call_timeout: self.call_timeout,
                },
            );
        }
        builder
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
            let tools = self
                .client
                .list_all_tools()
                .await
                .map_err(|_| "MCP unavailable")?;
            let mut matching = tools.iter().filter(|tool| tool.name == self.tool.name);
            if matching.next() != Some(&self.tool) || matching.next().is_some() {
                return Err("MCP tool changed".into());
            }
            let args = action
                .call()
                .args
                .as_object()
                .ok_or("expected object")?
                .clone();
            let params = CallToolRequestParams::new(self.tool.name.clone()).with_arguments(args);
            let result = self
                .client
                .peer()
                .call_tool(params)
                .await
                .map_err(|_| "MCP call interrupted")?;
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
