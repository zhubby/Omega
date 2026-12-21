use cap_std::fs::Dir;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum FileScope {
    Relative(String),
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Capability {
    FileRead(FileScope),
    FileWrite(FileScope),
    ProcessExecute(String),
    NetworkConnect(String),
    EnvironmentRead(String),
    SecretAccess(String),
}
pub trait ExecutionEnvironment: Send + Sync {
    fn authorize(&self, capability: Capability) -> Result<(), String>;
    fn read(&self, path: &str) -> Result<Vec<u8>, String>;
    fn write(&self, path: &str, contents: &[u8]) -> Result<(), String>;
}
#[derive(Clone)]
pub struct RestrictedWorkspace {
    pub(crate) root: Arc<Dir>,
    pub(crate) edits: Arc<Mutex<()>>,
    pub(crate) identity: String,
}
impl RestrictedWorkspace {
    pub fn read_optional_limited(
        &self,
        path: &str,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        let target = self.resolve(path)?;
        match self.root.symlink_metadata(target) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
            Ok(_) => self.read_limited(path, limit).map(Some),
        }
    }

    pub fn read_limited(&self, path: &str, limit: usize) -> Result<Vec<u8>, String> {
        use std::io::Read;
        let target = self.resolve(path)?;
        let metadata = self
            .root
            .symlink_metadata(&target)
            .map_err(|error| error.to_string())?;
        if !metadata.is_file() || metadata.len() > limit as u64 {
            return Err("expected a regular file within the read limit".into());
        }
        let file = self.root.open(target).map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        file.take((limit as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() > limit {
            return Err("read limit exceeded".into());
        }
        Ok(bytes)
    }
    pub fn new(root: impl AsRef<Path>) -> Result<Self, String> {
        let canonical = root
            .as_ref()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let root = Dir::open_ambient_dir(&canonical, cap_std::ambient_authority())
            .map_err(|error| error.to_string())?;
        let mut identity = Sha256::new();
        identity.update(canonical.as_os_str().as_encoded_bytes());
        #[cfg(unix)]
        {
            use cap_std::fs::MetadataExt;
            let metadata = root.dir_metadata().map_err(|error| error.to_string())?;
            identity.update(metadata.dev().to_le_bytes());
            identity.update(metadata.ino().to_le_bytes());
        }
        Ok(Self {
            root: Arc::new(root),
            edits: Arc::default(),
            identity: identity
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        })
    }
    pub(crate) fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let mut candidate = PathBuf::new();
        for component in Path::new(path).components() {
            match component {
                Component::Normal(name) => candidate.push(name),
                Component::CurDir => continue,
                _ => return Err("expected a workspace-relative path".into()),
            }
            match self.root.symlink_metadata(&candidate) {
                Ok(meta) if meta.is_symlink() => return Err("symbolic links are denied".into()),
                Ok(_) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.to_string()),
            }
        }
        if candidate.as_os_str().is_empty() {
            return Err("expected a file path".into());
        }
        Ok(candidate)
    }
}
impl ExecutionEnvironment for RestrictedWorkspace {
    fn authorize(&self, capability: Capability) -> Result<(), String> {
        match capability {
            Capability::FileRead(FileScope::Relative(path))
            | Capability::FileWrite(FileScope::Relative(path)) => {
                self.resolve(&path)?;
                Ok(())
            }
            _ => Err("capability is not available in RestrictedWorkspace".into()),
        }
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        let target = self.resolve(path)?;
        self.root.read(target).map_err(|error| error.to_string())
    }
    fn write(&self, path: &str, contents: &[u8]) -> Result<(), String> {
        let target = self.resolve(path)?;
        if let Some(parent) = target.parent().filter(|path| !path.as_os_str().is_empty()) {
            self.root
                .create_dir_all(parent)
                .map_err(|error| error.to_string())?;
        }
        self.root
            .write(target, contents)
            .map_err(|error| error.to_string())
    }
}
