//! Shared trusted host settings. No project file is discovered implicitly.
mod catalog;
mod project;
pub use catalog::image_file;
use clap::Args;
use omega::{Builder, Call, SkillCatalog, TokenBudget};
use omega_coding::{CodingHost, is_coding_tool};
use omega_rig::{RigModel, RigOptions, RigProtocol};
pub use project::Project;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Args, Clone)]
pub struct HostOptions {
    /// Operator-owned model catalog. No credentials are read from project configuration.
    #[arg(long, global = true)]
    pub models_file: Option<PathBuf>,
    #[arg(long,global=true,requires="models_file",conflicts_with_all=["vision","protocol"])]
    pub profile: Option<String>,
    /// Optional separate model for summarizing bounded session facts.
    #[arg(long, global = true, requires = "models_file")]
    pub summary_profile: Option<String>,
    /// Enable a manually configured vision-capable endpoint.
    #[arg(long, global = true)]
    pub vision: bool,
    #[arg(long, global = true, requires = "allow_write")]
    pub large_edits: bool,
    /// Reopen sessions with the original literal search schema.
    #[arg(long, global = true)]
    pub legacy_search: bool,
    /// Trust AGENTS.md and the .omega skills and prompts under this workspace.
    #[arg(long, global = true, requires = "workspace_root")]
    pub trust_project: bool,
    /// Directory inside the workspace used to resolve nested project rules.
    #[arg(long, global = true, requires = "trust_project")]
    pub project_dir: Option<PathBuf>,
    #[arg(long, global = true, requires = "trust_project")]
    pub template: Option<String>,
    /// chat, messages, responses or gemini
    #[arg(long, global = true)]
    pub protocol: Option<RigProtocol>,
    #[arg(long, global = true, default_value_t = 4096)]
    pub max_tokens: u64,
    #[arg(long, global = true)]
    pub temperature: Option<f64>,
    #[arg(long, global = true, default_value_t = 0)]
    pub max_retries: u8,
    /// Estimated input and reserved output together.
    #[arg(long, global = true)]
    pub context_window: Option<usize>,
    /// Limit prior commands loaded into model context.
    #[arg(long, global = true)]
    pub history_window: Option<usize>,
    #[arg(long, global = true, default_value_t = 1)]
    pub parallel_reads: usize,
    /// Permit independent local reads without individual approvals.
    #[arg(long, global = true, requires = "workspace_root")]
    pub trust_reads: bool,
    /// Trusted host-owned JSON file containing names and exact argument lists.
    #[arg(long, global = true, requires = "workspace_root")]
    pub checks_file: Option<PathBuf>,
    /// Trusted server definitions. This can start local programs.
    #[arg(long, global = true)]
    pub mcp_config: Option<PathBuf>,
    /// Explicit trusted JSON Lines extensions.
    #[arg(long, global = true)]
    pub extensions: Option<PathBuf>,
    #[arg(long, global = true, default_value = ".omega/skills")]
    pub skills_dir: PathBuf,
    #[arg(long, global = true, value_name = "NAME")]
    pub skill: Vec<String>,
    #[arg(global=true,long,value_parser=clap::value_parser!(u64).range(1..))]
    pub model_timeout: Option<u64>,
    #[arg(global=true,long,value_parser=clap::value_parser!(u64).range(1..))]
    pub tool_timeout: Option<u64>,
}

impl HostOptions {
    fn settings(&self) -> RigOptions {
        RigOptions {
            max_tokens: self.max_tokens,
            temperature: self.temperature,
            max_retries: self.max_retries,
        }
    }
    pub fn model(&self, endpoint: &str, name: &str, messages: bool) -> Result<RigModel, String> {
        if let Some(p) = self.selected()? {
            if messages {
                return Err("profile selects the provider protocol".into());
            }
            let mut options = self.settings();
            options.max_tokens = p.max_tokens;
            let key = p.key()?;
            let rotating = p.token_file.is_some();
            let model = RigModel::from_protocol(
                p.protocol.parse()?,
                &p.endpoint,
                &p.model,
                if rotating { "unused" } else { &key },
            )
            .with_vision(p.vision)
            .with_options(options)?;
            return Ok(if rotating {
                model.with_key_provider(move || p.key())
            } else {
                model
            });
        }
        let key = if endpoint.starts_with("https://") {
            std::env::var("OMEGA_API_KEY").unwrap_or_else(|_| "local".into())
        } else {
            "local".into()
        };
        let protocol = self.protocol.unwrap_or(if messages {
            RigProtocol::Messages
        } else {
            RigProtocol::Chat
        });
        RigModel::from_protocol(protocol, endpoint, name, &key)
            .with_vision(self.vision)
            .with_options(self.settings())
    }
    pub fn version(&self, original: String) -> String {
        let original = if self.profile.is_some() || self.vision {
            serde_json::json!([
                original,
                self.vision,
                self.profile,
                self.selected().ok().flatten()
            ])
            .to_string()
        } else {
            original
        };
        if self.protocol.is_none() && self.settings() == RigOptions::default() && !self.trust_reads
        {
            return original;
        }
        serde_json::json!([
            original,
            self.protocol.map(RigProtocol::as_str),
            self.max_tokens,
            self.temperature,
            self.max_retries,
            self.trust_reads
        ])
        .to_string()
    }
    pub fn configure(
        &self,
        builder: Builder,
        cwd: Option<&Path>,
        write: bool,
    ) -> Result<Builder, String> {
        self.configure_under(builder, cwd, cwd, write)
    }
    pub fn configure_under(
        &self,
        mut builder: Builder,
        cwd: Option<&Path>,
        workspace: Option<&Path>,
        write: bool,
    ) -> Result<Builder, String> {
        if let Some(seconds) = self.model_timeout {
            builder = builder.model_timeout(Duration::from_secs(seconds));
        }
        if let Some(seconds) = self.tool_timeout {
            builder = builder.tool_timeout(Duration::from_secs(seconds));
        }
        let profile = self.selected()?;
        if let Some(window) = profile
            .as_ref()
            .map(|p| p.context_window)
            .or(self.context_window)
        {
            builder = builder.token_budget(TokenBudget::new(
                window,
                usize::try_from(profile.as_ref().map_or(self.max_tokens, |p| p.max_tokens))
                    .map_err(|_| "invalid token limit")?,
            ));
        }
        if let Some(alias) = &self.summary_profile {
            if profile.is_none() && self.context_window.is_none() {
                return Err("summary profile requires an active context budget".into());
            }
            let mut summary = self.clone();
            summary.select_model(alias)?;
            builder = builder.summary_model(
                summary.version("summary-v1".into()),
                summary.model("", "", false)?,
            );
        }
        if let Some(n) = self.history_window {
            builder = builder.history_window(n);
        }
        if self.trust_project {
            let root = workspace.ok_or("project resources require a workspace")?;
            let at = self.project_dir.as_deref().or(cwd).unwrap_or(root);
            let project = Project::discover(root, at)?;
            builder = project.apply(builder, &self.skill, self.template.as_deref())?;
        } else if !self.skill.is_empty() {
            let catalog = SkillCatalog::discover(&self.skills_dir).map_err(|e| e.to_string())?;
            for name in &self.skill {
                builder = builder.skill(catalog.load(name).map_err(|e| e.to_string())?);
            }
        }
        if let Some(root) = cwd {
            let mut tools = CodingHost::new(root)?;
            if write {
                tools = tools.allow_write();
            }
            if self.large_edits {
                tools = tools.allow_large_edits();
            }
            if self.legacy_search {
                tools = tools.legacy_search();
            }
            if let Some(file) = &self.checks_file {
                tools = tools.with_checks_file_for_root(file, workspace.unwrap_or(root))?;
            }
            builder = tools.register(builder);
        }
        if self.trust_reads {
            builder = builder.approval_when(|call, cap| {
                !is_coding_tool(&call.name) || cap != omega::ToolCapabilities::read_only()
            });
        }
        Ok(builder.parallel_reads(self.parallel_reads))
    }
    pub async fn connect(&self, mut builder: Builder, legacy_mcp: bool) -> Result<Builder, String> {
        let mut external = Vec::new();
        if let Some(file) = &self.mcp_config {
            let set = omega_mcp::McpConfig::load(file)?.connect().await?;
            external.extend(set.tool_names());
            builder = set.register(builder);
        }
        if let Some(path) = &self.extensions {
            let set = omega_extensions::ExtensionSet::load(path)?;
            external.extend(set.tool_names());
            builder = set.register(builder);
        }
        Ok(builder.policy(move |call: &Call| {
            is_coding_tool(&call.name)
                || external.contains(&call.name)
                || (legacy_mcp && call.name.starts_with("remote__"))
        }))
    }
}
