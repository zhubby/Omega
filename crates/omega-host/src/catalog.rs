use crate::HostOptions;
use omega::{InputBlock, RestrictedWorkspace};
use omega_rig::RigProtocol;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
};
use url::Url;
type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    pub endpoint: String,
    pub model: String,
    pub protocol: String,
    #[serde(default)]
    pub vision: bool,
    pub context_window: usize,
    pub max_tokens: u64,
    pub key_env: Option<String>,
    pub token_file: Option<PathBuf>,
}
fn bounded(path: &Path) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(1_048_577).read_to_end(&mut buf))
        .map_err(|_| "cannot read host configuration")?;
    if buf.len() > 1_048_576 {
        return Err("host configuration too large".into());
    }
    Ok(buf)
}
fn validate(name: &str, p: &Profile) -> Result<()> {
    let url = Url::parse(&p.endpoint).map_err(|_| "invalid profile endpoint")?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        || p.model.trim().is_empty()
        || p.model.len() > 256
        || p.model.chars().any(char::is_control)
        || p.context_window > 100_000_000
        || p.max_tokens == 0
        || p.max_tokens >= p.context_window as u64
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || (url.scheme() != "https"
            && !(local && url.scheme() == "http" && p.key_env.is_none() && p.token_file.is_none()))
        || (p.key_env.is_some() && p.token_file.is_some())
        || p.key_env.as_deref().is_some_and(|s| {
            s.is_empty() || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
        || p.token_file.as_ref().is_some_and(|p| !p.is_absolute())
    {
        return Err("invalid model profile, endpoint or credential source".into());
    }
    p.protocol.parse::<RigProtocol>()?;
    Ok(())
}
impl Profile {
    pub(crate) fn key(&self) -> Result<String> {
        if let Some(path) = &self.token_file {
            let md = fs::symlink_metadata(path).map_err(|_| "login required")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if md.permissions().mode() & 0o077 != 0 {
                    return Err("token file must be private".into());
                }
            }
            if !md.is_file() {
                return Err("expected regular token file".into());
            }
            let v: Value =
                serde_json::from_slice(&bounded(path)?).map_err(|_| "invalid token file")?;
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_err(|_| "clock error")?
                .as_secs();
            if v["resource"] != self.endpoint || v["expires_at"].as_u64().unwrap_or(0) <= now + 5 {
                return Err("login expired or for different endpoint".into());
            }
            return v["access_token"]
                .as_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
                .map(str::to_owned)
                .ok_or("login required".into());
        }
        match &self.key_env {
            Some(name) => std::env::var(name)
                .ok()
                .filter(|v| !v.is_empty())
                .ok_or("missing model credential".into()),
            None => Ok("local".into()),
        }
    }
}
impl HostOptions {
    fn profiles(&self) -> Result<BTreeMap<String, Profile>> {
        let path = self
            .models_file
            .as_deref()
            .ok_or("select a trusted --models-file")?;
        let profiles: BTreeMap<String, Profile> =
            serde_json::from_slice(&bounded(path)?).map_err(|_| "invalid model catalog")?;
        if profiles.is_empty() || profiles.len() > 128 {
            return Err("expected 1 to 128 profiles".into());
        }
        let mut sources = BTreeMap::new();
        for (name, p) in &profiles {
            validate(name, p)?;
            if let Some(source) = p
                .key_env
                .as_deref()
                .or_else(|| p.token_file.as_deref().and_then(Path::to_str))
                && sources
                    .insert(source, &p.endpoint)
                    .is_some_and(|s| s != &p.endpoint)
            {
                return Err("credential source cannot be shared across endpoints".into());
            }
        }
        Ok(profiles)
    }
    pub fn model_list(&self) -> Result<Value> {
        Ok(Value::Array(self.profiles()?.iter().map(|(name,p)|json!({"id":name,"model":p.model,"protocol":p.protocol,"vision":p.vision,"context_window":p.context_window,"max_tokens":p.max_tokens,"available":p.key().is_ok()})).collect()))
    }
    pub(crate) fn selected(&self) -> Result<Option<Profile>> {
        self.profile
            .as_ref()
            .map(|alias| {
                let mut selected = self
                    .profiles()?
                    .remove(alias)
                    .ok_or("unknown model profile")?;
                if let Some(limit) = self.profile_limits.max_tokens {
                    selected.max_tokens = limit;
                }
                if let Some(window) = self.profile_limits.context_window {
                    selected.context_window = window;
                }
                validate(alias, &selected)?;
                Ok(selected)
            })
            .transpose()
    }
    pub fn select_model(&mut self, alias: &str) -> Result<()> {
        let model = self
            .profiles()?
            .remove(alias)
            .ok_or("unknown model profile")?;
        model.key()?;
        self.profile = Some(alias.into());
        Ok(())
    }
    pub fn vision(&self) -> Result<bool> {
        Ok(self.selected()?.map_or(self.vision, |p| p.vision))
    }
}
pub fn image_file(root: &Path, path: &Path) -> Result<InputBlock> {
    let relative = if path.is_absolute() {
        path.strip_prefix(root.canonicalize().map_err(|_| "invalid workspace")?)
            .map_err(|_| "image outside workspace")?
    } else {
        path
    };
    let data = RestrictedWorkspace::new(root)?
        .read_limited(relative.to_str().ok_or("invalid path")?, 4 * 1024 * 1024)?;
    let mime = match relative
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return Err("unsupported image extension".into()),
    };
    InputBlock::image_bytes(mime, &data)
}
