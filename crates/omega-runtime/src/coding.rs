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
    sync::Arc,
};

const FILE_BYTES: usize = 65_536;
const SCAN_BYTES: usize = 4_194_304;
const OUTPUT_BYTES: usize = 65_536;
const ENTRIES: usize = 4096;
const FILES: usize = 512;
const DEPTH: usize = 16;
const UNCERTAIN: &str = "write outcome uncertain: ";

type DiscoveryFilter = dyn FnMut(&RestrictedWorkspace, &Path, bool) -> Result<bool, String>;
type FilterFactory = Arc<dyn Fn() -> Box<DiscoveryFilter> + Send + Sync>;

/// Per-scan matcher supplied by the coding host. Called only after workspace
/// traversal and ignore checks. Return the first matching UTF-8 byte offset.
pub trait SearchPattern {
    fn matches_path(&self, path: &str) -> bool;
    fn find(&self, line: &str) -> Option<usize>;
}

type PatternFactory = fn(&Value) -> Result<Box<dyn SearchPattern>, String>;

#[derive(Clone)]
pub struct CodingTools {
    workspace: RestrictedWorkspace,
    writable: bool,
    extended: bool,
    filter: Option<FilterFactory>,
    patterns: Option<PatternFactory>,
    large_edits: bool,
}

impl CodingTools {
    pub fn new(workspace: RestrictedWorkspace) -> Self {
        Self {
            workspace,
            writable: false,
            extended: false,
            filter: None,
            patterns: None,
            large_edits: false,
        }
    }
    pub fn allow_write(mut self) -> Self {
        self.writable = true;
        self
    }

    /// Enable line pages and multi-edit patches. Existing sessions registered
    /// without this option keep their original tool catalog and schemas.
    pub fn extended(mut self) -> Self {
        self.extended = true;
        self
    }

    /// Allow edit_file to prepare and publish up to 4 MiB. Does not
    /// enable writes by itself or change the limit on create_file.
    pub fn allow_large_edits(mut self) -> Self {
        self.large_edits = true;
        self
    }

    /// Register the paged search and listing schemas with a glob/regex
    /// compiler. Use None to retain the original literal-only schemas.
    pub fn with_search_patterns(mut self, compiler: Option<PatternFactory>) -> Self {
        self.patterns = compiler;
        self
    }

    /// Build a fresh directory traversal filter per list or search. The
    /// predicate receives the workspace, relative path and directory flag.
    /// Return false to skip an entry and its descendants. Explicit file
    /// paths bypass discovery, so this filter is not an access policy.
    pub fn with_discovery_filter<F>(
        mut self,
        create: impl Fn() -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: FnMut(&RestrictedWorkspace, &Path, bool) -> Result<bool, String> + 'static,
    {
        self.filter = Some(Arc::new(move || Box::new(create())));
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
        if self.extended {
            definitions.push((
                "read_lines",
                json!({
                    "path": path,
                    "start":{"type":"integer","minimum":1,"maximum":SCAN_BYTES+1},
                    "limit":{"type":"integer","minimum":1,"maximum":1000},
                    "offset":{"type":"integer","minimum":0,"maximum":SCAN_BYTES}
                }),
                vec!["path", "start"],
            ));
        }
        if self.writable {
            definitions.push((
                "create_file",
                json!({"path":path,"text":text}),
                vec!["path", "text"],
            ));
            definitions.push(("replace_text", json!({"path":path,"old_text":{"type":"string","minLength":1,"maxLength":65536},"new_text":text}), vec!["path","old_text","new_text"]));
            if self.extended {
                definitions.push((
                    "edit_file",
                    json!({
                        "path":path,
                        "edits":{"type":"array","minItems":1,"maxItems":32,"items":{
                            "type":"object","additionalProperties":false,
                            "required":["old_text","new_text"],
                            "properties":{"old_text":{"type":"string","minLength":1,"maxLength":FILE_BYTES},"new_text":text}
                        }}
                    }),
                    vec!["path","edits"],
                ));
            }
        }
        for (name, mut properties, required) in definitions {
            let paged = self.patterns.is_some() && matches!(name, "search_text" | "list_files");
            if paged {
                properties["glob"] = json!({"type":"string","minLength":1,"maxLength":256});
                properties["offset"] = json!({"type":"integer","minimum":0,"maximum":SCAN_BYTES});
                if name == "search_text" {
                    properties["regex"] = json!({"type":"boolean"});
                } else {
                    properties["limit"] = json!({"type":"integer","minimum":1,"maximum":FILES});
                }
            }
            let large_edit = self.large_edits && name == "edit_file";
            let mut schema = json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
            if self.extended {
                schema["description"] = Value::from(match name {
                    "read_file" => {
                        "Read a complete UTF-8 workspace file up to 64 KiB. Use read_lines for larger files."
                    }
                    "read_lines" => {
                        "Read UTF-8 lines in a file up to 4 MiB. start is one-based, limit defaults to 200. Pass next_start and next_offset back as start and offset to continue."
                    }
                    "search_text" if paged => {
                        "Search literal text or set regex=true for a regular expression. glob filters workspace-relative paths. Pass next_offset as offset for more matches. If truncated with no next_offset, narrow the path or read the file directly."
                    }
                    "list_files" if paged => {
                        "List files below a relative path. glob filters workspace-relative paths. Pass next_offset as offset to continue. If truncated with no next_offset, narrow the path."
                    }
                    "search_text" => {
                        "Search a literal query in UTF-8 workspace files with optional context lines. Check truncated for partial scans."
                    }
                    "list_files" => {
                        "List workspace files recursively below a relative path. Check truncated for partial results."
                    }
                    "create_file" => {
                        "Create a new UTF-8 file in an existing workspace directory, up to 64 KiB."
                    }
                    "replace_text" => {
                        "Replace a unique literal occurrence in a UTF-8 workspace file up to 64 KiB."
                    }
                    "edit_file" if large_edit => {
                        "Apply up to 32 non-overlapping literal edits to one UTF-8 file up to 4 MiB. Each old_text must occur exactly once in the original. Each patch field is limited to 64 KiB."
                    }
                    "edit_file" => {
                        "Apply up to 32 non-overlapping literal edits to one UTF-8 file in a single operation. Each old_text must occur exactly once in the original. File limit 64 KiB."
                    }
                    _ => unreachable!(),
                });
            }
            let capabilities = match name {
                "read_file" | "read_lines" | "list_files" | "search_text" => {
                    ToolCapabilities::read_only()
                }
                "create_file" | "replace_text" | "edit_file" => ToolCapabilities::write(),
                _ => ToolCapabilities::none(),
            };
            let mut spec = ToolSpec::new(name, schema).with_capabilities(capabilities);
            if self.extended && capabilities.read {
                spec = spec.independent_read();
            }
            let version = if large_edit {
                "coding-large-v1"
            } else if paged {
                "coding-search-v2"
            } else {
                "coding-v1"
            };
            spec.binding = format!("{version}:{}", self.workspace.identity);
            builder = builder.tool(
                spec,
                CodingTool {
                    workspace: self.workspace.clone(),
                    name,
                    extended: self.extended,
                    filter: self.filter.clone(),
                    patterns: self.patterns,
                    file_limit: if large_edit { SCAN_BYTES } else { FILE_BYTES },
                },
            );
        }
        builder
    }
}

#[derive(Clone)]
struct CodingTool {
    workspace: RestrictedWorkspace,
    name: &'static str,
    extended: bool,
    filter: Option<FilterFactory>,
    patterns: Option<PatternFactory>,
    file_limit: usize,
}

fn edited(contents: &str, edits: &[Value], file_limit: usize) -> Result<String, String> {
    let mut patches = Vec::with_capacity(edits.len());
    for edit in edits {
        let old = edit["old_text"].as_str().ok_or("missing old_text")?;
        let new = edit["new_text"].as_str().ok_or("missing new_text")?;
        bounded_text(old, FILE_BYTES)?;
        bounded_text(new, FILE_BYTES)?;
        let unique = "old_text must match exactly once";
        let first = contents.find(old).ok_or(unique)?;
        // Search from the next character to catch overlapping matches.
        let width = old.chars().next().ok_or(unique)?.len_utf8();
        if contents[first + width..].contains(old) {
            return Err(unique.into());
        }
        patches.push((first, first + old.len(), new));
    }
    patches.sort_unstable_by_key(|patch| patch.0);
    let mut cursor = 0;
    let mut result = String::new();
    for (start, end, replacement) in patches {
        if start < cursor {
            return Err("edits overlap in the original file".into());
        }
        result.push_str(&contents[cursor..start]);
        result.push_str(replacement);
        if result.len() > file_limit {
            return Err("edited text exceeds the file limit".into());
        }
        cursor = end;
    }
    result.push_str(&contents[cursor..]);
    Ok(result)
}

fn line_page(contents: &str, args: &Value) -> Result<Value, String> {
    let start = args["start"].as_u64().ok_or("missing start")? as usize;
    let limit = args["limit"].as_u64().unwrap_or(200) as usize;
    let mut offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let mut lines = contents.split_inclusive('\n').skip(start - 1).peekable();
    if lines.peek().is_none() && (offset != 0 || start != 1) {
        return Err("start is past the last line".into());
    }
    let mut text = String::new();
    let mut remaining = OUTPUT_BYTES - 128;
    let mut next = start;
    let mut partial = false;
    // Count JSON escape bytes so even a single enormous line can be paged.
    'page: for line in lines.by_ref().take(limit) {
        let slice = line
            .get(offset..)
            .filter(|s| !s.is_empty())
            .ok_or("offset must be a UTF-8 byte boundary inside the line")?;
        for ch in slice.chars() {
            let size = match ch {
                '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
                '\0'..='\u{1f}' => 6,
                _ => ch.len_utf8(),
            };
            if size > remaining {
                partial = true;
                break 'page;
            }
            text.push(ch);
            remaining -= size;
            offset += ch.len_utf8();
        }
        offset = 0;
        next += 1;
    }
    let more = partial || lines.peek().is_some();
    Ok(
        json!({"text":text,"truncated":more,"next_start":more.then_some(next),"next_offset":more.then_some(offset)}),
    )
}

fn text(bytes: Vec<u8>) -> Result<String, String> {
    let value = String::from_utf8(bytes).map_err(|_| "expected UTF-8 text")?;
    if value.contains('\0') {
        return Err("binary text is denied".into());
    }
    Ok(value)
}

fn bounded_text(value: &str, limit: usize) -> Result<(), String> {
    if value.len() > limit || value.contains('\0') {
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

    fn files(
        &self,
        path: &str,
        cancel: &CancellationToken,
        filter: Option<&FilterFactory>,
        pattern: Option<&dyn SearchPattern>,
    ) -> Result<(Vec<String>, bool), String> {
        let start = self.coding_path(path)?;
        let meta = self
            .root
            .symlink_metadata(&start)
            .map_err(|error| error.to_string())?;
        if meta.is_file() {
            let name = start.to_str().ok_or("expected UTF-8 path")?;
            if pattern.is_some_and(|p| !p.matches_path(name)) {
                return Ok((vec![], false));
            }
            return Ok((vec![name.to_owned()], false));
        }
        if !meta.is_dir() {
            return Err("expected a file or directory".into());
        }
        let mut filter = filter.map(|create| create());
        if let Some(include) = &mut filter {
            let mut ancestor = PathBuf::new();
            for component in start.iter().filter(|c| *c != ".") {
                ancestor.push(component);
                if excluded(&ancestor) || !include(self, &ancestor, true)? {
                    return Ok((Vec::new(), false));
                }
            }
        }
        let mut pending = vec![(start, 0)];
        let mut files = Vec::new();
        let mut visited = 0;
        let mut truncated = false;
        let mut path_bytes = 0;
        while let Some((directory, depth)) = pending.pop() {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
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
                if cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                let meta = self
                    .root
                    .symlink_metadata(&child)
                    .map_err(|error| error.to_string())?;
                if meta.is_symlink() {
                    continue;
                }
                if let Some(include) = &mut filter
                    && !include(self, &child, meta.is_dir())?
                {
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
                    if pattern.is_some_and(|p| !p.matches_path(name)) {
                        continue;
                    }
                    // Paged listings sort all matches within the traversal budget
                    // before applying the page and serialized response limits.
                    if pattern.is_some() {
                        files.push(name.to_owned());
                        continue;
                    }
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

    fn search(
        &self,
        args: &Value,
        cancel: &CancellationToken,
        extended: bool,
        filter: Option<&FilterFactory>,
        pattern: Option<&dyn SearchPattern>,
    ) -> Result<Value, String> {
        let query = args["query"].as_str().ok_or("missing query")?;
        let limit = args["limit"].as_u64().unwrap_or(50) as usize;
        let context = args["context"].as_u64().unwrap_or(0) as usize;
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        let mut skip = offset;
        let (files, mut truncated) = self.files(
            args["path"].as_str().unwrap_or("."),
            cancel,
            filter,
            pattern,
        )?;
        let more = |items: Vec<Value>| {
            let next = offset + items.len();
            let mut page = json!({"matches":items,"truncated":true});
            if pattern.is_some() && next > offset {
                page["next_offset"] = json!(next);
            }
            page
        };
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
            if size > SCAN_BYTES as u64 - scanned {
                truncated = true;
                break;
            }
            let read_limit = if extended {
                size as usize
            } else {
                FILE_BYTES.min(size as usize)
            };
            scanned += size;
            let Ok(contents) = self.read_limited(&path, read_limit).and_then(text) else {
                truncated = true;
                continue;
            };
            // Keep only the preceding context, even for files with millions of short lines.
            let mut lines = contents.lines();
            let mut before = std::collections::VecDeque::new();
            let mut previous = None;
            for index in 0.. {
                if cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                let Some(line) = lines.next() else { break };
                if let Some(prev) = previous.replace(line) {
                    before.push_back(prev);
                    if before.len() > context {
                        before.pop_front();
                    }
                }
                let Some(at) = pattern.map_or_else(|| line.find(query), |p| p.find(line)) else {
                    continue;
                };
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                if matches.len() == limit {
                    return Ok(more(matches));
                }
                let snippet = |line: &str| line.chars().take(256).collect::<String>();
                let start = if line.chars().count() > 256 {
                    let margin = 256usize.saturating_sub(query.chars().count()).min(64);
                    line.get(..at)
                        .ok_or("invalid match offset")?
                        .chars()
                        .count()
                        .saturating_sub(margin)
                } else {
                    0
                };
                let after = lines.clone().take(context);
                truncated |= before
                    .iter()
                    .copied()
                    .chain([line])
                    .chain(after.clone())
                    .any(|line| line.chars().nth(256).is_some());
                let excerpt: String = line.chars().skip(start).take(256).collect();
                let item = json!({"path":path,"line":index+1,"text":excerpt,"before":before.iter().copied().map(snippet).collect::<Vec<_>>(),"after":after.map(snippet).collect::<Vec<_>>()});
                let size = item.to_string().len() + 1;
                if output_bytes + size > OUTPUT_BYTES {
                    return Ok(more(matches));
                }
                output_bytes += size;
                matches.push(item);
            }
        }
        Ok(json!({"matches":matches,"truncated":truncated}))
    }

    fn publish(
        &self,
        snapshot: &Value,
        cancel: &CancellationToken,
        file_limit: usize,
    ) -> Result<Value, String> {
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
        bounded_text(new, file_limit)?;
        let check = || -> Result<(), String> {
            match directory.symlink_metadata(name) {
                Ok(meta)
                    if old.is_none()
                        || !meta.is_file()
                        || meta.is_symlink()
                        || meta.len() > file_limit as u64 =>
                {
                    Err("file changed since preparation".into())
                }
                Ok(_) => {
                    let file = directory.open(name).map_err(|error| error.to_string())?;
                    let mut bytes = Vec::new();
                    file.take((file_limit + 1) as u64)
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
        if matches!(self.name, "read_file" | "read_lines") {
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
                .read_limited(path, self.file_limit)
                .and_then(text)?;
            let edits = if self.name == "edit_file" {
                call.args["edits"]
                    .as_array()
                    .ok_or("missing edits")?
                    .as_slice()
            } else {
                std::slice::from_ref(&call.args)
            };
            new = edited(&contents, edits, self.file_limit)?;
            Some(contents)
        };
        bounded_text(&new, self.file_limit)?;
        Ok(Some(json!({"path":path,"oldText":old,"newText":new})))
    }
    fn replay_safe(&self) -> bool {
        !matches!(self.name, "create_file" | "replace_text" | "edit_file")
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
        if !self.replay_safe() {
            return self.workspace.publish(
                action.prepared().ok_or("missing prepared edit")?,
                &cancel,
                self.file_limit,
            );
        }
        // File I/O, traversals and text scans can block the runtime worker.
        // Signal an in-flight scan even when a host timeout drops this future.
        let cancel = cancel.child_token();
        let _guard = cancel.clone().drop_guard();
        let tool = self.clone();
        tokio::task::spawn_blocking(move || tool.read(&action.call().args, &cancel))
            .await
            .map_err(|error| format!("workspace read failed: {error}"))?
    }
}

impl CodingTool {
    fn read(&self, args: &Value, cancel: &CancellationToken) -> Result<Value, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        match self.name {
            "read_file" => self
                .workspace
                .read_limited(args["path"].as_str().ok_or("missing path")?, FILE_BYTES)
                .and_then(text)
                .map(Value::String),
            "read_lines" => {
                let path = args["path"].as_str().ok_or("missing path")?;
                let contents = self
                    .workspace
                    .read_limited(path, SCAN_BYTES)
                    .and_then(text)?;
                line_page(&contents, args)
            }
            "list_files" => {
                let pattern = self.patterns.map(|compile| compile(args)).transpose()?;
                let (files, truncated) = self.workspace.files(
                    args["path"].as_str().unwrap_or("."),
                    cancel,
                    self.filter.as_ref(),
                    pattern.as_deref(),
                )?;
                let offset = args["offset"].as_u64().unwrap_or(0) as usize;
                let limit = args["limit"].as_u64().unwrap_or(FILES as u64) as usize;
                let mut page = Vec::new();
                let mut remaining = OUTPUT_BYTES - 128;
                for name in files.into_iter().skip(offset) {
                    let bytes = serde_json::to_string(&name)
                        .map_err(|e| e.to_string())?
                        .len()
                        + 1;
                    if page.len() == limit || bytes > remaining {
                        let next = offset + page.len();
                        if next == offset {
                            return Err("path does not fit in a page".into());
                        }
                        return Ok(json!({"files":page,"next_offset":next,"truncated":true}));
                    }
                    page.push(name);
                    remaining -= bytes;
                }
                Ok(json!({"files":page,"truncated":truncated}))
            }
            "search_text" => {
                let pattern = self.patterns.map(|compile| compile(args)).transpose()?;
                self.workspace.search(
                    args,
                    cancel,
                    self.extended,
                    self.filter.as_ref(),
                    pattern.as_deref(),
                )
            }
            _ => Err("unknown read tool".into()),
        }
    }
}
