use crate::{
    AuthorizedAction, Builder, CancellationToken, Executor, RestrictedWorkspace, ToolCapabilities,
    ToolSpec, async_trait,
};
use cap_std::fs::OpenOptions;
use omega_core::Call;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};

const FILE_BYTES: usize = 65_536;
const SCAN_BYTES: usize = 4_194_304;
const OUTPUT_BYTES: usize = 65_536;
const ENTRIES: usize = 4096;
const FILES: usize = 512;
const DEPTH: usize = 16;
const UNCERTAIN: &str = "write outcome uncertain: ";

#[derive(Clone)]
pub struct CodingTools {
    workspace: RestrictedWorkspace,
    writable: bool,
}

impl CodingTools {
    pub fn new(workspace: RestrictedWorkspace) -> Self {
        Self {
            workspace,
            writable: false,
        }
    }
    pub fn allow_write(mut self) -> Self {
        self.writable = true;
        self
    }
    pub fn register(self, mut builder: Builder) -> Builder {
        let path = json!({"type":"string","minLength":1,"maxLength":1024});
        let text = json!({"type":"string","maxLength":65536});
        let mut definitions = vec![
            ("read_file", json!({"path":path}), vec!["path"]),
            ("list_files", json!({"path":path}), vec![]),
            (
                "search_text",
                json!({"path":path,"query":{"type":"string","minLength":1,"maxLength":256},"limit":{"type":"integer","minimum":1,"maximum":50},"context":{"type":"integer","minimum":0,"maximum":2}}),
                vec!["query"],
            ),
        ];
        if self.writable {
            definitions.push((
                "create_file",
                json!({"path":path,"text":text}),
                vec!["path", "text"],
            ));
            definitions.push(("replace_text", json!({"path":path,"old_text":{"type":"string","minLength":1,"maxLength":65536},"new_text":text}), vec!["path","old_text","new_text"]));
        }
        for (name, properties, required) in definitions {
            let schema = json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
            let capabilities = match name {
                "read_file" | "list_files" | "search_text" => ToolCapabilities::read_only(),
                "create_file" | "replace_text" => ToolCapabilities::write(),
                _ => ToolCapabilities::none(),
            };
            let mut spec = ToolSpec::new(name, schema).with_capabilities(capabilities);
            spec.binding = format!("coding-v1:{}", self.workspace.identity);
            builder = builder.tool(
                spec,
                CodingTool {
                    workspace: self.workspace.clone(),
                    name,
                },
            );
        }
        builder
    }
}

struct CodingTool {
    workspace: RestrictedWorkspace,
    name: &'static str,
}

fn text(bytes: Vec<u8>) -> Result<String, String> {
    let value = String::from_utf8(bytes).map_err(|_| "expected UTF-8 text")?;
    if value.contains('\0') {
        return Err("binary text is denied".into());
    }
    Ok(value)
}

fn bounded_text(value: &str) -> Result<(), String> {
    if value.len() > FILE_BYTES || value.contains('\0') {
        return Err("expected non-binary text within the file limit".into());
    }
    Ok(())
}

fn excluded(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_none_or(|name| {
            matches!(
                name,
                ".git" | "target" | "node_modules" | ".next" | ".cache"
            ) || name.starts_with(".omega-edit-")
        })
}

impl RestrictedWorkspace {
    fn coding_path(&self, path: &str) -> Result<PathBuf, String> {
        if path == "." {
            Ok(PathBuf::from("."))
        } else {
            self.resolve(path)
        }
    }

    fn files(&self, path: &str) -> Result<(Vec<String>, bool), String> {
        let start = self.coding_path(path)?;
        let meta = self
            .root
            .symlink_metadata(&start)
            .map_err(|error| error.to_string())?;
        if meta.is_file() {
            return Ok((
                vec![start.to_str().ok_or("expected UTF-8 path")?.to_owned()],
                false,
            ));
        }
        if !meta.is_dir() {
            return Err("expected a file or directory".into());
        }
        let mut pending = vec![(start, 0)];
        let mut files = Vec::new();
        let mut visited = 0;
        let mut truncated = false;
        let mut path_bytes = 0;
        while let Some((directory, depth)) = pending.pop() {
            self.coding_path(directory.to_str().ok_or("expected UTF-8 path")?)?;
            let entries = self
                .root
                .read_dir(&directory)
                .map_err(|error| error.to_string())?;
            let mut children = Vec::new();
            for entry in entries {
                if visited == ENTRIES {
                    truncated = true;
                    break;
                }
                visited += 1;
                let entry = entry.map_err(|error| error.to_string())?;
                let child = if directory == Path::new(".") {
                    PathBuf::from(entry.file_name())
                } else {
                    directory.join(entry.file_name())
                };
                if !excluded(&child) {
                    children.push(child);
                }
            }
            children.sort();
            for child in children {
                let meta = self
                    .root
                    .symlink_metadata(&child)
                    .map_err(|error| error.to_string())?;
                if meta.is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    if depth < DEPTH {
                        pending.push((child, depth + 1));
                    } else {
                        truncated = true;
                    }
                } else if meta.is_file() {
                    let Some(name) = child.to_str() else {
                        continue;
                    };
                    let size = serde_json::to_string(name)
                        .map_err(|error| error.to_string())?
                        .len()
                        + 1;
                    if files.len() == FILES || path_bytes + size > OUTPUT_BYTES - 128 {
                        truncated = true;
                        continue;
                    }
                    path_bytes += size;
                    files.push(name.to_owned());
                }
            }
            if visited == ENTRIES {
                truncated |= !pending.is_empty();
                break;
            }
        }
        files.sort();
        Ok((files, truncated))
    }

    fn search(&self, args: &Value, cancel: &CancellationToken) -> Result<Value, String> {
        let query = args["query"].as_str().ok_or("missing query")?;
        let limit = args["limit"].as_u64().unwrap_or(50) as usize;
        let context = args["context"].as_u64().unwrap_or(0) as usize;
        let (files, mut truncated) = self.files(args["path"].as_str().unwrap_or("."))?;
        let mut scanned = 0;
        let mut matches = Vec::new();
        let mut output_bytes = 128;
        for path in files {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let target = self.resolve(&path)?;
            let size = self
                .root
                .symlink_metadata(&target)
                .map_err(|error| error.to_string())?
                .len();
            if scanned + size > SCAN_BYTES as u64 {
                truncated = true;
                break;
            }
            scanned += size;
            if size > FILE_BYTES as u64 {
                truncated = true;
                continue;
            }
            let Ok(contents) = self.read_limited(&path, FILE_BYTES).and_then(text) else {
                truncated = true;
                continue;
            };
            let lines: Vec<_> = contents.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                let Some(offset) = line.find(query) else {
                    continue;
                };
                if matches.len() == limit {
                    return Ok(json!({"matches":matches,"truncated":true}));
                }
                let snippet = |line: &&str| line.chars().take(256).collect::<String>();
                let start = if line.chars().count() > 256 {
                    let margin = 256usize.saturating_sub(query.chars().count()).min(64);
                    line[..offset].chars().count().saturating_sub(margin)
                } else {
                    0
                };
                let first = index.saturating_sub(context);
                let last = (index + 1 + context).min(lines.len());
                truncated |= lines[first..last]
                    .iter()
                    .any(|line| line.chars().count() > 256);
                let excerpt: String = line.chars().skip(start).take(256).collect();
                let item = json!({"path":path,"line":index+1,"text":excerpt,"before":lines[first..index].iter().map(snippet).collect::<Vec<_>>(),"after":lines[index+1..last].iter().map(snippet).collect::<Vec<_>>()});
                let size = item.to_string().len() + 1;
                if output_bytes + size > OUTPUT_BYTES {
                    return Ok(json!({"matches":matches,"truncated":true}));
                }
                output_bytes += size;
                matches.push(item);
            }
        }
        Ok(json!({"matches":matches,"truncated":truncated}))
    }

    fn publish(&self, snapshot: &Value, cancel: &CancellationToken) -> Result<Value, String> {
        let _guard = self
            .edits
            .lock()
            .map_err(|_| "workspace edit lock poisoned")?;
        let path = snapshot["path"].as_str().ok_or("missing prepared path")?;
        let target = self.resolve(path)?;
        let name = target.file_name().ok_or("expected file name")?;
        let parent = target
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = self
            .root
            .open_dir(parent)
            .map_err(|error| error.to_string())?;
        // cap-std can use O_PATH for directories on Linux. Open a syncable
        // descriptor through the same directory before publishing any changes.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let sync_dir = directory.open(".").map_err(|error| error.to_string())?;
        let old = snapshot["oldText"].as_str();
        let new = snapshot["newText"]
            .as_str()
            .ok_or("missing prepared text")?;
        bounded_text(new)?;
        let check = || -> Result<(), String> {
            match directory.symlink_metadata(name) {
                Ok(meta)
                    if old.is_none()
                        || !meta.is_file()
                        || meta.is_symlink()
                        || meta.len() > FILE_BYTES as u64 =>
                {
                    Err("file changed since preparation".into())
                }
                Ok(_) => {
                    let file = directory.open(name).map_err(|error| error.to_string())?;
                    let mut bytes = Vec::new();
                    file.take((FILE_BYTES + 1) as u64)
                        .read_to_end(&mut bytes)
                        .map_err(|error| error.to_string())?;
                    if Some(bytes.as_slice()) != old.map(str::as_bytes) {
                        return Err("file changed since preparation".into());
                    }
                    Ok(())
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound && old.is_none() => {
                    Ok(())
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Err("file changed since preparation".into())
                }
                Err(error) => Err(error.to_string()),
            }
        };
        check()?;
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let staging = format!(".omega-edit-{}", uuid::Uuid::new_v4());
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = directory
            .open_with(&staging, &options)
            .map_err(|error| error.to_string())?;
        let staged = (|| -> Result<(), String> {
            file.write_all(new.as_bytes())
                .map_err(|error| error.to_string())?;
            if old.is_some() {
                let permissions = directory
                    .metadata(name)
                    .map_err(|error| error.to_string())?
                    .permissions();
                file.set_permissions(permissions)
                    .map_err(|error| error.to_string())?;
            }
            file.sync_all().map_err(|error| error.to_string())?;
            check()?;
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            Ok(())
        })();
        drop(file);
        if let Err(error) = staged {
            let _ = directory.remove_file(&staging);
            return Err(error);
        }
        let publication = if old.is_some() {
            directory.rename(&staging, &directory, name)
        } else {
            directory.hard_link(&staging, &directory, name)
        };
        if let Err(error) = publication {
            let _ = directory.remove_file(&staging);
            return Err(format!("{UNCERTAIN}{error}"));
        }
        if old.is_none() {
            directory
                .remove_file(&staging)
                .map_err(|error| format!("{UNCERTAIN}{error}"))?;
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let sync_dir = directory.into_std_file();
        sync_dir
            .sync_all()
            .map_err(|error| format!("{UNCERTAIN}{error}"))?;
        Ok(json!({"path":path,"bytes":new.len()}))
    }
}

#[async_trait]
impl Executor for CodingTool {
    fn prepare(&self, call: &Call) -> Result<Option<Value>, String> {
        let path = call.args["path"].as_str().unwrap_or(".");
        if matches!(self.name, "list_files" | "search_text") {
            self.workspace.coding_path(path)?;
            return Ok(None);
        }
        let target = self.workspace.resolve(path)?;
        if self.name == "read_file" {
            return Ok(None);
        }
        let new;
        let old = if self.name == "create_file" {
            match self.workspace.root.symlink_metadata(&target) {
                Ok(_) => return Err("file already exists".into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.to_string()),
            }
            let parent = target
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            self.workspace
                .root
                .open_dir(parent)
                .map_err(|error| error.to_string())?;
            new = call.args["text"].as_str().ok_or("missing text")?.to_owned();
            None
        } else {
            let contents = self
                .workspace
                .read_limited(path, FILE_BYTES)
                .and_then(text)?;
            let needle = call.args["old_text"].as_str().ok_or("missing old_text")?;
            let first = contents
                .find(needle)
                .ok_or("old_text must match exactly once")?;
            let width = needle
                .chars()
                .next()
                .ok_or("old_text must match exactly once")?
                .len_utf8();
            if contents[first + width..].contains(needle) {
                return Err("old_text must match exactly once".into());
            }
            new = contents.replacen(
                needle,
                call.args["new_text"].as_str().ok_or("missing new_text")?,
                1,
            );
            Some(contents)
        };
        bounded_text(&new)?;
        Ok(Some(json!({"path":path,"oldText":old,"newText":new})))
    }
    fn replay_safe(&self) -> bool {
        !matches!(self.name, "create_file" | "replace_text")
    }
    fn uncertain(&self, error: &str) -> bool {
        error.starts_with(UNCERTAIN)
    }
    async fn execute(
        &self,
        action: AuthorizedAction,
        cancel: CancellationToken,
    ) -> Result<Value, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let args = &action.call().args;
        match self.name {
            "read_file" => self
                .workspace
                .read_limited(args["path"].as_str().ok_or("missing path")?, FILE_BYTES)
                .and_then(text)
                .map(Value::String),
            "list_files" => {
                let (files, truncated) =
                    self.workspace.files(args["path"].as_str().unwrap_or("."))?;
                Ok(json!({"files":files,"truncated":truncated}))
            }
            "search_text" => self.workspace.search(args, &cancel),
            _ => self
                .workspace
                .publish(action.prepared().ok_or("missing prepared edit")?, &cancel),
        }
    }
}
