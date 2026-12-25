use super::*;
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiCommand {
    pub name: String,
    pub shortcut: Option<String>,
    pub template: String,
}
#[derive(Default, Debug, Clone)]
pub struct ExtensionUi {
    pub commands: Vec<UiCommand>,
    pub status: Vec<String>,
}
impl ExtensionUi {
    /// Parse the operator's manifest. This never starts the extension process.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, String> {
        let (config, _) = Config::load(path)?;
        Self::from_config(&config)
    }
    pub fn expand(&self, name: &str, input: &str) -> Result<String, String> {
        let cmd = self
            .commands
            .iter()
            .find(|c| c.name == name)
            .ok_or("unknown extension command")?;
        if input.len() > 65536 {
            return Err("command input too large".into());
        }
        let result = cmd.template.replace("{{input}}", input);
        if result.len() > 65536 || result.trim().is_empty() {
            return Err("invalid expanded command".into());
        }
        Ok(result)
    }
    pub(super) fn from_config(config: &Config) -> Result<Self, String> {
        let mut ui = Self::default();
        let mut seen = HashSet::new();
        let mut shortcuts = HashSet::new();
        for p in &config.extensions {
            if !matches!(p.protocol, 1 | 2)
                || p.commands.len() > 32
                || (p.protocol == 1
                    && (!p.commands.is_empty() || p.status.is_some() || p.allow_tools.is_some()))
            {
                return Err("invalid extension version or limits".into());
            }
            if let Some(text) = &p.status {
                if text.len() > 128 || text.chars().any(char::is_control) {
                    return Err("invalid status".into());
                }
                ui.status.push(format!("{} · {text}", p.namespace));
            }
            for c in &p.commands {
                let name = format!("{}.{}", p.namespace, c.name);
                if !valid(&c.name)
                    || !seen.insert(name.clone())
                    || c.template.is_empty()
                    || c.template.len() > 8192
                    || c.template.matches("{{input}}").count() > 1
                    || c.template.chars().any(|v| v.is_control() && v != '\n')
                {
                    return Err("invalid command".into());
                }
                if let Some(key) = &c.shortcut
                    && (!key.starts_with("alt+")
                        || key.len() != 5
                        || !key.as_bytes()[4].is_ascii_lowercase()
                        || !shortcuts.insert(key))
                {
                    return Err("invalid shortcut".into());
                }
                ui.commands.push(UiCommand { name, ..c.clone() });
            }
        }
        Ok(ui)
    }
}
