use cap_std::fs::{Dir, File};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

const HEADER_LIMIT: u64 = 8192;
const BODY_LIMIT: u64 = 65536;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SkillMetadata {
    pub name: String,
    pub description: String,
    pub allowed_tools: Option<BTreeSet<String>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillReport {
    pub name: String,
    pub description: String,
    pub digest: String,
    pub order: usize,
    pub allowed_tools: Option<BTreeSet<String>>,
}

#[derive(Clone)]
pub struct Skill {
    pub(crate) metadata: SkillMetadata,
    pub(crate) instructions: String,
    pub(crate) digest: [u8; 32],
}
impl Skill {
    pub(crate) fn report(&self, order: usize) -> SkillReport {
        SkillReport {
            name: self.metadata.name.clone(),
            description: self.metadata.description.clone(),
            digest: self
                .digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            order,
            allowed_tools: self.metadata.allowed_tools.clone(),
        }
    }
}

pub struct SkillCatalog {
    root: Dir,
    entries: BTreeMap<String, (PathBuf, SkillMetadata)>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

impl SkillCatalog {
    pub fn discover(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
        let mut entries = BTreeMap::new();
        for entry in root.entries()? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(invalid("skill directory links are denied"));
            }
            if !kind.is_dir() {
                continue;
            }
            let folder = PathBuf::from(entry.file_name());
            let file = match open_skill(&root, &folder) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            let metadata = header(&mut BufReader::new(file))
                .map_err(|error| invalid(format!("{}/SKILL.md: {error}", folder.display())))?;
            let name = metadata.name.clone();
            if entries.insert(name.clone(), (folder, metadata)).is_some() {
                return Err(invalid(format!("duplicate skill: {name}")));
            }
        }
        Ok(Self { root, entries })
    }

    pub fn list(&self) -> impl Iterator<Item = &SkillMetadata> {
        self.entries.values().map(|(_, metadata)| metadata)
    }

    pub fn load(&self, name: &str) -> io::Result<Skill> {
        let (folder, expected) = self
            .entries
            .get(name)
            .ok_or_else(|| invalid(format!("unknown skill: {name}")))?;
        let mut file = BufReader::new(open_skill(&self.root, folder)?);
        let metadata = header(&mut file)?;
        if &metadata != expected {
            return Err(invalid("skill metadata changed; rediscover skills"));
        }
        let mut instructions = String::new();
        file.take(BODY_LIMIT + 1)
            .read_to_string(&mut instructions)?;
        if instructions.trim().is_empty() || instructions.len() > BODY_LIMIT as usize {
            return Err(invalid(format!(
                "{name}: expected nonempty instructions up to 64 KiB"
            )));
        }
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&metadata)?);
        hash.update(instructions.as_bytes());
        Ok(Skill {
            metadata,
            instructions,
            digest: hash.finalize().into(),
        })
    }
}

fn open_skill(root: &Dir, folder: &Path) -> io::Result<File> {
    if !root.symlink_metadata(folder)?.is_dir() {
        return Err(invalid("expected a skill directory"));
    }
    let path = folder.join("SKILL.md");
    if !root.symlink_metadata(&path)?.is_file() {
        return Err(invalid("expected a regular SKILL.md file"));
    }
    root.open(path)
}

fn header(reader: &mut impl BufRead) -> io::Result<SkillMetadata> {
    let mut limited = reader.take(HEADER_LIMIT + 1);
    let mut lines = limited.by_ref().lines();
    if lines.next().transpose()?.as_deref() != Some("---") {
        return Err(invalid("missing skill header"));
    }
    let mut fields = BTreeMap::new();
    loop {
        let line = lines
            .next()
            .ok_or_else(|| invalid("unterminated or oversized skill header"))??;
        if line == "---" {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| invalid("expected key: value"))?;
        if !matches!(key, "name" | "description" | "allowed-tools")
            || value.trim().is_empty()
            || fields
                .insert(key.to_owned(), value.trim().to_owned())
                .is_some()
        {
            return Err(invalid(format!("invalid or duplicate skill field: {key}")));
        }
    }
    if limited.limit() == 0 {
        return Err(invalid("oversized skill header"));
    }
    let name = fields
        .remove("name")
        .ok_or_else(|| invalid("missing skill name"))?;
    if name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return Err(invalid("invalid skill name"));
    }
    let description = fields
        .remove("description")
        .ok_or_else(|| invalid("missing description"))?;
    let allowed_tools = fields
        .get("allowed-tools")
        .map(|value| serde_json::from_str::<BTreeSet<String>>(value))
        .transpose()?;
    Ok(SkillMetadata {
        name,
        description,
        allowed_tools,
    })
}

impl Skill {
    /// Add trusted, non-executable contextual instructions without granting any tools.
    /// The digest is part of the same recovery identity as a file-backed skill.
    pub fn context(name: &str, source: &str, instructions: String) -> io::Result<Self> {
        if name.is_empty()
            || name.len() > 64
            || name.chars().any(char::is_control)
            || source.len() > 4096
            || instructions.trim().is_empty()
            || instructions.len() > BODY_LIMIT as usize
        {
            return Err(invalid("invalid context resource"));
        }
        let metadata = SkillMetadata {
            name: name.to_owned(),
            description: source.to_owned(),
            allowed_tools: None,
        };
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&metadata)?);
        hash.update(instructions.as_bytes());
        Ok(Self {
            metadata,
            instructions,
            digest: hash.finalize().into(),
        })
    }
}
