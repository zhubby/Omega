//! Project files are opt-in and cannot declare executable host configuration.
use omega::{Builder, Skill, SkillCatalog};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, String>;

#[derive(Default)]
pub struct Project {
    rules: Vec<(String, String)>,
    skills: BTreeMap<String, (String, std::sync::Arc<SkillCatalog>)>,
    templates: BTreeMap<String, (String, PathBuf)>,
}
fn present(path: &Path, dir: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Ok(m) if (dir && m.is_dir()) || (!dir && m.is_file()) => Ok(true),
        _ => Err(format!("invalid project resource {}", path.display())),
    }
}
fn read(path: &Path) -> Result<String> {
    if !present(path, false)? {
        return Err("missing project resource".into());
    }
    let mut content = String::new();
    fs::File::open(path)
        .and_then(|f| f.take(65537).read_to_string(&mut content))
        .map_err(|e| e.to_string())?;
    if content.len() > 65536 || content.contains('\0') || content.trim().is_empty() {
        return Err("invalid project file, expected 1..65536 text bytes".into());
    }
    Ok(content)
}
impl Project {
    pub fn discover(root: &Path, cwd: &Path) -> Result<Self> {
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let cwd = cwd.canonicalize().map_err(|e| e.to_string())?;
        let relative = cwd
            .strip_prefix(&root)
            .map_err(|_| "project directory outside authorized root")?;
        if !cwd.is_dir() || relative.components().count() > 32 {
            return Err("invalid project directory".into());
        }
        let mut project = Self::default();
        let mut path = root.clone();
        let mut dirs = vec![root.clone()];
        for component in relative.components() {
            path.push(component);
            dirs.push(path.clone())
        }
        let mut bytes = 0;
        for directory in dirs {
            let source = |path: &Path| {
                path.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            };
            let rules = directory.join("AGENTS.md");
            if present(&rules, false)? {
                let text = read(&rules)?;
                bytes += text.len();
                if bytes > 131072 {
                    return Err("project rules exceed 128 KiB".into());
                }
                project.rules.push((source(&rules), text));
            }
            let resources = directory.join(".omega");
            if !present(&resources, true)? {
                continue;
            }
            let skills = resources.join("skills");
            if present(&skills, true)? {
                let catalog = SkillCatalog::discover(&skills).map_err(|e| e.to_string())?;
                let catalog = std::sync::Arc::new(catalog);
                for meta in catalog.list() {
                    project
                        .skills
                        .insert(meta.name.clone(), (source(&skills), catalog.clone()));
                    if project.skills.len() > 128 {
                        return Err("too many skills".into());
                    }
                }
            }
            let prompts = resources.join("prompts");
            if present(&prompts, true)? {
                for entry in fs::read_dir(prompts).map_err(|e| e.to_string())? {
                    let path = entry.map_err(|e| e.to_string())?.path();
                    if path.extension().is_none_or(|e| e != "md") {
                        continue;
                    }
                    present(&path, false)?;
                    let name = path
                        .file_stem()
                        .and_then(|v| v.to_str())
                        .ok_or("invalid template name")?;
                    if name.len() > 64
                        || !name
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                    {
                        return Err("invalid template name".into());
                    }
                    project.templates.insert(name.into(), (source(&path), path));
                    if project.templates.len() > 128 {
                        return Err("too many templates".into());
                    }
                }
            }
        }
        Ok(project)
    }
    pub fn sources(&self) -> Value {
        let skills = self
            .skills
            .iter()
            .map(|(name, (path, c))| {
                let meta = c.list().find(|m| m.name == *name).unwrap();
                json!({"source":path,"name":name,"description":meta.description})
            })
            .collect::<Vec<_>>();
        json!({"rules":self.rules.iter().map(|r|&r.0).collect::<Vec<_>>(),"skills":skills,
            "templates":self.templates.values().map(|(source,_)|source).collect::<Vec<_>>()})
    }
    pub fn apply(
        &self,
        mut builder: Builder,
        names: &[String],
        prompt: Option<&str>,
    ) -> Result<Builder> {
        let add = |key: &str, source: &str, text: String| {
            Skill::context(key, source, text).map_err(|e| e.to_string())
        };
        for (index, (path, text)) in self.rules.iter().enumerate() {
            builder = builder.skill(add(
                &format!("project.rules.{index}"),
                path,
                format!("{}\n{text}", json!(path)),
            )?);
        }
        if !self.skills.is_empty() || !self.templates.is_empty() {
            builder = builder.skill(add(
                "project.resources",
                "Project resource index",
                self.sources().to_string(),
            )?);
        }
        for name in names {
            let (_, catalog) = self
                .skills
                .get(name)
                .ok_or_else(|| format!("unknown project skill {name}"))?;
            builder = builder.skill(catalog.load(name).map_err(|e| e.to_string())?);
        }
        if let Some(name) = prompt {
            let (source, path) = self.templates.get(name).ok_or("unknown project template")?;
            builder = builder.skill(add("project.template", source, read(path)?)?);
        }
        Ok(builder)
    }
}
