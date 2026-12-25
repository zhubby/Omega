//! A trusted host can select several MCP servers without putting credentials in JSON.
use crate::{Mcp, http, valid_namespace};
use omega::Builder;
use serde::{Deserialize, Deserializer, Serialize, de};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

/// A trusted host configuration. Only load files chosen by the operator.
/// A stdio server launches an executable with the host's OS permissions.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    #[serde(rename = "mcpServers", deserialize_with = "unique_servers")]
    servers: BTreeMap<String, Server>,
}

fn unique_servers<'de, D: Deserializer<'de>>(de: D) -> Result<BTreeMap<String, Server>, D::Error> {
    struct Map;
    impl<'de> de::Visitor<'de> for Map {
        type Value = BTreeMap<String, Server>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a map of unique MCP server names")
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut inputs: A) -> Result<Self::Value, A::Error> {
            let mut servers = BTreeMap::new();
            while let Some((key, value)) = inputs.next_entry()? {
                if servers.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate MCP server"));
                }
            }
            Ok(servers)
        }
    }
    de.deserialize_map(Map)
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Server {
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    url: Option<String>,
    bearer_token_env: Option<String>,
    bearer_token_file: Option<PathBuf>,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    defer_tools: bool,
    #[serde(default)]
    always_tools: BTreeSet<String>,
    #[serde(default)]
    allow_resources: BTreeSet<String>,
    #[serde(default)]
    allow_templates: BTreeSet<String>,
    oauth: Option<ClientCredentials>,
    #[serde(default, deserialize_with = "allowlist")]
    allow_tools: Option<BTreeSet<String>>,
    timeout_seconds: Option<u64>,
}

// A missing list exposes the catalog. Never interpret an explicit null as
// permission to expose every tool.
fn allowlist<'de, D: Deserializer<'de>>(de: D) -> Result<Option<BTreeSet<String>>, D::Error> {
    BTreeSet::deserialize(de).map(Some)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ClientCredentials {
    pub token_url: String,
    pub client_id: String,
    pub client_secret_env: String,
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// A fully initialized server group. Dropping it closes the clients unless registered.
pub struct McpSet(Vec<Mcp>, BTreeSet<String>);

#[derive(Clone)]
pub(super) struct Endpoint {
    pub name: String,
    pub directory: PathBuf,
    server: Server,
}

impl Endpoint {
    pub fn command(name: &str, program: &str, args: &[&str]) -> Result<Self, String> {
        if !valid_namespace(name) {
            return Err("invalid namespace".into());
        }
        if program.trim().is_empty() {
            return Err("empty MCP command".into());
        }
        Ok(Self {
            name: name.to_owned(),
            directory: std::env::current_dir().map_err(|_| "missing MCP working directory")?,
            server: Server {
                command: Some(program.to_owned()),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                ..Server::default()
            },
        })
    }
    pub fn token_stamp(&self) -> Result<Option<[u8; 32]>, String> {
        match (&self.server.bearer_token_file, &self.server.url) {
            (Some(path), Some(url)) => Ok(Some(http::file_token(path, url)?.1)),
            _ => Ok(None),
        }
    }
    pub async fn open(&self) -> Result<Mcp, String> {
        let server = &self.server;
        let limit = server
            .timeout_seconds
            .map_or(crate::LIMIT, Duration::from_secs);
        let mut mcp = match (&server.command, &server.url) {
            (Some(command), None) => {
                let args = server.args.iter().map(String::as_str).collect::<Vec<_>>();
                Mcp::stdio(self, command, &args, limit).await?
            }
            (None, Some(url)) => {
                http::connect(
                    self,
                    url,
                    server.bearer_token_env.as_deref(),
                    server.bearer_token_file.as_deref(),
                    server.oauth.as_ref(),
                    limit,
                )
                .await?
            }
            _ => return Err("invalid MCP transport".into()),
        };
        if let Some(allowed) = &server.allow_tools {
            mcp.tools
                .retain(|(_, tool)| allowed.contains(tool.name.as_ref()));
            if mcp.tools.len() != allowed.len() {
                return Err("missing an allowed tool".into());
            }
        }
        if !server
            .always_tools
            .iter()
            .all(|name| mcp.tools.iter().any(|(_, t)| t.name.as_ref() == name))
        {
            return Err("missing a required direct tool".into());
        }
        mcp.extra = crate::discovery::Discovery::new(
            &self.name,
            &mcp,
            server.defer_tools,
            &server.always_tools,
            &server.allow_resources,
            &server.allow_templates,
        )?;
        Ok(mcp)
    }
}

impl McpSet {
    /// Initial connection report. False indicates an unavailable optional server.
    pub fn status(&self) -> BTreeMap<String, bool> {
        self.1
            .iter()
            .cloned()
            .map(|name| (name, false))
            .chain(
                self.0
                    .iter()
                    .map(|server| (server.endpoint.name.clone(), !server.client.is_closed())),
            )
            .collect()
    }

    /// Complete, namespaced tool names for the host's policy.
    pub fn tool_names(&self) -> Vec<String> {
        self.0
            .iter()
            .flat_map(|server| {
                server
                    .tools
                    .iter()
                    .map(|(spec, _)| spec.name.clone())
                    .chain(server.extra.names())
            })
            .collect()
    }

    /// Registration leaves policy and approval decisions to the host.
    pub fn register(self, builder: Builder) -> Builder {
        self.0.into_iter().fold(builder, |b, mcp| mcp.register(b))
    }
}

impl McpConfig {
    /// Read a JSON configuration up to 1 MiB. No connection is made here.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, String> {
        const MAX: u64 = 1 << 20;
        let file = std::fs::File::open(path).map_err(|_| "cannot open MCP configuration")?;
        let mut bytes = Vec::new();
        file.take(MAX + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "cannot read MCP configuration")?;
        if bytes.len() > MAX as usize {
            return Err("MCP configuration exceeds 1 MiB".into());
        }
        let config: Self = serde_json::from_slice(&bytes).map_err(|err| {
            format!(
                "invalid MCP configuration at line {}, column {}",
                err.line(),
                err.column()
            )
        })?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
        if self.servers.is_empty() || self.servers.len() > 32 {
            return Err("expected 1 to 32 MCP servers".into());
        }
        for (namespace, server) in &self.servers {
            if !valid_namespace(namespace) {
                return Err("invalid namespace".into());
            }
            if !matches!(server.timeout_seconds, None | Some(1..=86400)) {
                return Err("MCP timeoutSeconds must be in 1..=86400".into());
            }
            if server
                .allow_tools
                .as_ref()
                .is_some_and(|tools| tools.contains(""))
            {
                return Err("empty MCP tool name".into());
            }
            if (!server.always_tools.is_empty() && !server.defer_tools)
                || server.always_tools.contains("")
                || server
                    .allow_tools
                    .as_ref()
                    .is_some_and(|allowed| !server.always_tools.is_subset(allowed))
                || server
                    .allow_resources
                    .iter()
                    .chain(&server.allow_templates)
                    .any(|s| s.trim().is_empty() || s.len() > 4096)
                || server.bearer_token_file.as_ref().is_some_and(|path| {
                    !path.is_absolute()
                        || server.bearer_token_env.is_some()
                        || server.oauth.is_some()
                        || server.url.is_none()
                })
            {
                return Err("invalid MCP credential, exposure or resource configuration".into());
            }
            match (&server.command, &server.url) {
                (Some(cmd), None)
                    if !cmd.trim().is_empty()
                        && server.bearer_token_env.is_none()
                        && server.oauth.is_none() => {}
                (None, Some(url)) if server.args.is_empty() => http::validate(
                    url,
                    server.bearer_token_env.as_deref(),
                    server.oauth.as_ref(),
                )?,
                _ => {
                    return Err(
                        "expected a stdio command or an HTTP URL with compatible options".into(),
                    );
                }
            }
        }
        Ok(())
    }

    pub async fn connect(&self) -> Result<McpSet, String> {
        self.connect_in(".").await
    }

    /// Connect configured services. Optional servers can be offline, but a
    /// configuration error is always reported before launching a process.
    pub async fn connect_in(&self, directory: impl AsRef<Path>) -> Result<McpSet, String> {
        self.validate()?;
        let mut group = Vec::new();
        let mut offline = BTreeSet::new();
        for (namespace, server) in &self.servers {
            let endpoint = Endpoint {
                name: namespace.clone(),
                directory: directory.as_ref().to_owned(),
                server: server.clone(),
            };
            match endpoint.open().await {
                Ok(mcp) => group.push(mcp),
                Err(_) if server.optional => {
                    tracing::warn!(target:"omega::mcp", namespace=%omega::redact_identifier(namespace),"mcp_optional_unavailable");
                    offline.insert(namespace.clone());
                }
                Err(error) => return Err(format!("MCP server {namespace}: {error}")),
            }
        }
        Ok(McpSet(group, offline))
    }
}
