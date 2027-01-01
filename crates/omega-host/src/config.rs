//! User-selected settings for local runs. Never search the current project for a config.
use crate::{HostOptions, ProfileLimits, WorkspaceOptions};
use clap::Args;
use omega_rig::{RigOptions, RigProtocol};
use serde::Deserialize;
use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use url::Url;

#[derive(Args)]
pub struct ConfigOptions {
    /// Use this TOML file instead of $XDG_CONFIG_HOME/omega/config.toml or ~/.config/omega/config.toml.
    #[arg(long, global = true, value_name = "PATH", conflicts_with = "no_config")]
    config: Option<PathBuf>,
    /// Skip the global configuration for this invocation.
    #[arg(long, global = true)]
    no_config: bool,
    /// Model server root (default: http://127.0.0.1:18991).
    #[arg(long, global = true, conflicts_with = "profile")]
    endpoint: Option<String>,
    /// Model name (default: qwen3).
    #[arg(long, global = true, conflicts_with = "profile")]
    model: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    model: ModelConfig,
    workspace: WorkspaceConfig,
    permissions: Permissions,
    mcp: Manifest,
    extensions: Manifest,
    checks: Manifest,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelConfig {
    provider: Option<String>,
    endpoint: Option<String>,
    name: Option<String>,
    models_file: Option<PathBuf>,
    profile: Option<String>,
    max_tokens: Option<u64>,
    context_window: Option<usize>,
    temperature: Option<f64>,
    max_retries: Option<u8>,
    vision: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceConfig {
    root: Option<PathBuf>,
    enabled: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    config: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Permissions {
    read: Option<ReadPermission>,
    write: Option<Operation>,
    shell: Option<Operation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ReadPermission {
    Allow,
    Ask,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Ask,
    Deny,
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn default_path() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home().map(|p| p.join(".config")))
        .map(|p| p.join("omega/config.toml"))
}

fn expand(path: PathBuf) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("expected a nonempty path".into());
    }
    if let Ok(rest) = path.strip_prefix("~") {
        return Ok(home()
            .ok_or("cannot expand ~ without an absolute HOME")?
            .join(rest));
    }
    Ok(path)
}

const MAX_SIZE: usize = 1 << 20;

impl ConfigOptions {
    /// Use the same path selection for offline configuration commands and startup.
    pub fn file_path(&self) -> Result<Option<PathBuf>, String> {
        if self.no_config {
            Ok(None)
        } else if let Some(path) = &self.config {
            expand(path.clone()).map(Some)
        } else {
            Ok(default_path())
        }
    }

    /// Read a bounded UTF-8 file, distinguishing a missing file from a read error.
    pub fn read_file(path: &Path) -> Result<Option<String>, String> {
        let metadata = match fs::metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result.map_err(|e| e.to_string())?,
        };
        if !metadata.is_file() {
            return Err("expected a regular TOML file".into());
        }
        let mut text = String::new();
        fs::File::open(path)
            .and_then(|file| file.take((MAX_SIZE + 1) as u64).read_to_string(&mut text))
            .map_err(|e| e.to_string())?;
        if text.len() > MAX_SIZE {
            return Err("configuration exceeds 1 MiB".into());
        }
        Ok(Some(text))
    }

    /// Validate the saved settings without reading credentials or starting providers.
    pub fn validate_file(path: &Path, text: &str) -> Result<(), String> {
        let model = Config::parse(path, text)?.model;
        let protocol = model.validate()?;
        if model.profile.is_some() && model.models_file.is_none() {
            return Err("model.profile requires model.models_file".into());
        }
        validate_limits(
            model.max_tokens,
            model.context_window,
            model.temperature,
            model.max_retries,
            protocol,
        )
    }
}

impl Config {
    fn parse(path: &Path, text: &str) -> Result<Self, String> {
        if text.len() > MAX_SIZE {
            return Err("configuration exceeds 1 MiB".into());
        }
        let mut cfg: Self = toml::from_str(text).map_err(|error| {
            // Do not print a potentially sensitive source line with the diagnostic.
            let offset = error.span().map_or(0, |s| s.start);
            let line = 1 + text.bytes().take(offset).filter(|b| *b == b'\n').count();
            format!("line {line}: {}", error.message())
        })?;
        // Resolve trusted manifests next to the config, never in the launch directory.
        let base = path.parent().ok_or("missing configuration directory")?;
        for entry in [
            &mut cfg.model.models_file,
            &mut cfg.mcp.config,
            &mut cfg.extensions.config,
            &mut cfg.checks.config,
        ] {
            if let Some(value) = entry.take() {
                *entry = Some(base.join(expand(value)?));
            }
        }
        cfg.workspace.root = cfg.workspace.root.map(expand).transpose()?;
        Ok(cfg)
    }
}

impl ConfigOptions {
    pub fn endpoint(&self) -> &str {
        self.endpoint.as_deref().unwrap_or("http://127.0.0.1:18991")
    }

    pub fn model(&self) -> &str {
        self.model.as_deref().unwrap_or("qwen3")
    }

    /// Show the configured model without contacting it or exposing its endpoint.
    pub fn model_list(
        &self,
        host: &HostOptions,
        messages: bool,
    ) -> Result<serde_json::Value, String> {
        if host.models_file.is_some() {
            return host.model_list();
        }
        let protocol = host.protocol.unwrap_or(if messages {
            RigProtocol::Messages
        } else {
            RigProtocol::Chat
        });
        Ok(serde_json::json!([{
            "id": "default", "model": self.model(), "protocol": protocol.as_str(),
            "vision": host.vision, "context_window": host.context_window,
            "max_tokens": host.settings().max_tokens, "available": null
        }]))
    }

    /// Resolve the effective settings before opening sessions or starting integrations.
    pub fn apply(
        &mut self,
        host: &mut HostOptions,
        workspace: &mut WorkspaceOptions,
        messages: bool,
        legacy_mcp: bool,
    ) -> Result<(), String> {
        let path = self.file_path()?;
        let cfg = match &path {
            Some(path) => Self::read_file(path)
                .and_then(|text| match text {
                    Some(text) => Config::parse(path, &text),
                    None if self.config.is_none() => Ok(Config::default()),
                    None => Err("configuration file not found".into()),
                })
                .map_err(|e| format!("{}: {e}", path.display()))?,
            None => Config::default(),
        };
        self.apply_model(host, cfg.model, messages)
            .map_err(|e| match &path {
                Some(path) => format!("{}: {e}", path.display()),
                None => e,
            })?;

        if workspace.workspace_root.is_none() {
            workspace.workspace_root = cfg.workspace.root;
            if cfg.workspace.enabled == Some(false) {
                if workspace.allow_write
                    || workspace.read_only
                    || workspace.confirm_reads
                    || host.trust_reads
                    || host.trust_project
                    || host.large_edits
                    || host.checks_file.is_some()
                {
                    return Err("workspace disabled by configuration, pass --workspace-root DIR to enable workspace options".into());
                }
                workspace.no_workspace = true;
            }
        }
        if !workspace.allow_write && matches!(cfg.permissions.write, Some(Operation::Deny)) {
            if host.large_edits {
                return Err(
                    "--large-edits requires --allow-write when permissions.write is deny".into(),
                );
            }
            workspace.read_only = true;
        }
        host.trust_reads = !workspace.no_workspace
            && !workspace.confirm_reads
            && (host.trust_reads || !matches!(cfg.permissions.read, Some(ReadPermission::Ask)));
        if !workspace.no_workspace && !matches!(cfg.permissions.shell, Some(Operation::Deny)) {
            host.checks_file = host.checks_file.take().or(cfg.checks.config);
        }
        if !legacy_mcp {
            host.mcp_config = host.mcp_config.take().or(cfg.mcp.config);
        }
        host.extensions = host.extensions.take().or(cfg.extensions.config);
        Ok(())
    }

    fn apply_model(
        &mut self,
        host: &mut HostOptions,
        model: ModelConfig,
        messages: bool,
    ) -> Result<(), String> {
        let protocol = model.validate()?;
        // A CLI model selection must not be silently replaced by a saved profile.
        if self.model.is_none()
            && self.endpoint.is_none()
            && host.protocol.is_none()
            && !messages
            && !host.vision
            && host.models_file.is_none()
        {
            host.profile = host.profile.take().or(model.profile);
        }
        host.models_file = host.models_file.take().or(model.models_file);
        if (host.profile.is_some() || host.summary_profile.is_some()) && host.models_file.is_none()
        {
            return Err("a profile requires --models-file or model.models_file".into());
        }
        host.profile_limits = ProfileLimits {
            max_tokens: host.max_tokens,
            context_window: host.context_window,
        };
        if host.profile.is_none() {
            self.model = self.model.take().or(model.name);
            self.endpoint = self.endpoint.take().or(model.endpoint);
            if !messages {
                host.protocol = host.protocol.or(protocol);
            }
            host.vision |= model.vision.unwrap_or(false);
            host.context_window = host.context_window.or(model.context_window);
            host.max_tokens = host.max_tokens.or(model.max_tokens);
        }
        host.temperature = host.temperature.or(model.temperature);
        host.max_retries = host.max_retries.or(model.max_retries);
        // A selected profile checks its effective window against its own output limit.
        let direct_window = if host.profile.is_none() {
            host.context_window
        } else {
            None
        };
        validate_limits(
            host.max_tokens,
            direct_window,
            host.temperature,
            host.max_retries,
            if messages {
                Some(RigProtocol::Messages)
            } else {
                host.protocol
            },
        )
    }
}

impl ModelConfig {
    fn validate(&self) -> Result<Option<RigProtocol>, String> {
        let protocol = match self.provider.as_deref() {
            None | Some("openai" | "chat") => None,
            Some("anthropic" | "messages") => Some(RigProtocol::Messages),
            Some("responses") => Some(RigProtocol::Responses),
            Some("gemini") => Some(RigProtocol::Gemini),
            _ => return Err("invalid model.provider, expected openai, chat, anthropic, messages, responses or gemini".into()),
        };
        if let Some(endpoint) = &self.endpoint {
            let url = Url::parse(endpoint).map_err(|_| "invalid model.endpoint")?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err("model.endpoint must be an HTTP(S) server root without credentials, query or fragment".into());
            }
        }
        if self
            .name
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.chars().any(char::is_control))
        {
            return Err("invalid model.name".into());
        }
        if self.profile.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err("model.profile must not be empty".into());
        }
        Ok(protocol)
    }
}

fn validate_limits(
    max_tokens: Option<u64>,
    context_window: Option<usize>,
    temperature: Option<f64>,
    max_retries: Option<u8>,
    protocol: Option<RigProtocol>,
) -> Result<(), String> {
    let limit = max_tokens.unwrap_or(RigOptions::default().max_tokens);
    if limit == 0 {
        return Err("model.max_tokens must be positive".into());
    }
    if context_window.is_some_and(|window| window as u64 <= limit) {
        return Err("model.context_window must exceed max_tokens".into());
    }
    let max_temp = if protocol == Some(RigProtocol::Messages) {
        1.0
    } else {
        2.0
    };
    if temperature.is_some_and(|t| !(0.0..=max_temp).contains(&t)) {
        return Err(format!(
            "model.temperature must be between 0 and {max_temp}"
        ));
    }
    if max_retries.is_some_and(|n| n > 5) {
        return Err("model.max_retries must be 0–5".into());
    }
    Ok(())
}
