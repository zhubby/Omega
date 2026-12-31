//! Append-only JSONL session storage inspired by pi's session journals.
use jiff::Timestamp;
use omega_core::Event;
use omega_runtime::{Error, Record, RunStore, Session, SessionPage};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::{Duration, SystemTime},
};

pub const SNAPSHOT_VERSION: u32 = 3;
pub const API_VERSION: u32 = 1;
const MIN_SUPPORTED_SNAPSHOT_VERSION: u32 = 1;

pub struct EventPage {
    pub revision: i64,
    pub events: Vec<Event>,
    pub next_cursor: usize,
    pub has_more: bool,
}
pub struct SessionSummary {
    pub revision: i64,
    pub latest: Option<Record>,
    pub event_count: usize,
}

/// Directory-backed append-only JSONL journals. One file is created per session.
pub struct JsonlStore {
    root: PathBuf,
    readonly: bool,
    lock: Mutex<()>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Branch {
    pub name: String,
    pub parent: Option<String>,
    pub command: Option<String>,
    pub summary: Option<String>,
}

pub fn default_session_dir() -> Result<PathBuf, std::io::Error> {
    if let Some(path) = std::env::var_os("OMEGA_SESSION_DIR") {
        return Ok(path.into());
    }
    let cwd = std::env::current_dir()?;
    let cwd = cwd.to_string_lossy();
    let sanitized = cwd
        .trim_start_matches(['/', '\\'])
        .replace(['/', '\\', ':'], "-");
    let scoped = format!("--{sanitized}--");
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(base.join(".pi/agent/sessions").join(scoped))
}

impl JsonlStore {
    pub fn open(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let root = path.as_ref().to_path_buf();
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            readonly: false,
            lock: Mutex::new(()),
        })
    }
    pub fn open_existing(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let root = path.as_ref().to_path_buf();
        if !root.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "session directory missing",
            ));
        }
        Ok(Self {
            root,
            readonly: false,
            lock: Mutex::new(()),
        })
    }
    pub fn open_read_only(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let root = path.as_ref().to_path_buf();
        if !root.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "session directory missing",
            ));
        }
        Ok(Self {
            root,
            readonly: true,
            lock: Mutex::new(()),
        })
    }
    pub fn dir(&self) -> &Path {
        &self.root
    }
    fn files(&self) -> Result<Vec<PathBuf>, Error> {
        let mut out = Vec::new();
        for e in fs::read_dir(&self.root).map_err(|_| Error::Storage)? {
            let p = e.map_err(|_| Error::Storage)?.path();
            if p.extension().is_some_and(|x| x == "jsonl") {
                out.push(p)
            }
        }
        out.sort();
        Ok(out)
    }
    fn locate(&self, key: &str) -> Result<Option<PathBuf>, Error> {
        for p in self.files()? {
            let j = read_journal(&p)?;
            if j.name == key {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }
    pub fn session_keys(&self) -> Result<Vec<String>, Error> {
        let mut k = self
            .files()?
            .into_iter()
            .filter_map(|p| read_journal(&p).ok().map(|j| j.name))
            .collect::<Vec<_>>();
        k.sort();
        k.dedup();
        Ok(k)
    }
    pub fn verify(&self) -> Result<usize, Error> {
        let mut n = 0;
        for p in self.files()? {
            let j = read_journal(&p)?;
            j.session.validate()?;
            n += 1;
        }
        Ok(n)
    }
    pub fn branches(&self, q: &str) -> Result<Vec<Branch>, Error> {
        let q = q.to_lowercase();
        let mut out = Vec::new();
        for p in self.files()? {
            let j = read_journal(&p)?;
            let h = &j.header;
            let b = Branch {
                name: j.name,
                parent: h
                    .get("parentName")
                    .or_else(|| h.get("parentSession"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                command: h
                    .get("parentCommand")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                summary: h.get("summary").and_then(Value::as_str).map(str::to_owned),
            };
            if b.name.to_lowercase().contains(&q)
                || b.summary
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains(&q))
            {
                out.push(b)
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
    pub fn clone_session(
        &self,
        source: &str,
        destination: &str,
        summary: Option<&str>,
    ) -> Result<(), Error> {
        let p = self.command(source, None)?;
        let r = p.runs.first().ok_or(Error::Stale)?;
        self.fork_with_summary(source, &r.command, destination, summary)
    }
    pub fn fork(&self, source: &str, command: &str, destination: &str) -> Result<(), Error> {
        self.fork_with_summary(source, command, destination, None)
    }
    pub fn fork_with_summary(
        &self,
        source: &str,
        command: &str,
        destination: &str,
        summary: Option<&str>,
    ) -> Result<(), Error> {
        if summary.is_some_and(|s| s.len() > 4096 || s.chars().any(char::is_control)) {
            return Err(Error::Configuration);
        };
        omega_runtime::SessionId::new(destination).map_err(|_| Error::Configuration)?;
        let branch = self.load(source)?.branch(command)?;
        self.locate(source)?.ok_or(Error::Stale)?;
        self.write_new(destination, &branch, Some((source, command, summary)))
    }
    fn write_new(
        &self,
        key: &str,
        session: &Session,
        origin: Option<(&str, &str, Option<&str>)>,
    ) -> Result<(), Error> {
        if self.readonly {
            return Err(Error::Storage);
        };
        if session.revision <= 0 {
            return Err(Error::Conflict);
        };
        let _g = self.lock.lock().map_err(|_| Error::Storage)?;
        let _file_lock = ProcessLock::acquire(&self.root)?;
        if self.locate(key)?.is_some() {
            return Err(Error::Conflict);
        };
        let id = uuid::Uuid::new_v4().simple().to_string();
        let file_timestamp = Timestamp::now().to_string().replace([':', '.'], "-");
        let path = self.root.join(format!("{file_timestamp}_{id}.jsonl"));
        let mut h = json!({"type":"session","version":SNAPSHOT_VERSION,"name":key,"id":id,"timestamp":Timestamp::now().to_string(),"cwd":std::env::current_dir().map_err(|_|Error::Storage)?.to_string_lossy()});
        if let Some((parent, command, summary)) = origin {
            let pp = self.locate(parent)?.ok_or(Error::Stale)?;
            h["parentSession"] = Value::String(pp.to_string_lossy().into_owned());
            h["parentName"] = Value::String(parent.to_owned());
            h["parentCommand"] = Value::String(command.to_owned());
            if let Some(s) = summary {
                h["summary"] = Value::String(s.to_owned())
            }
        }
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .map_err(|_| Error::Storage)?;
        line(&mut f, &h)?;
        let tail = projection(&mut f, session, 0, None, 0, "")?;
        checkpoint(&mut f, &h, 0, session, &tail)?;
        f.sync_all().map_err(|_| Error::Storage)
    }
    fn save(
        &self,
        key: &str,
        next: &Session,
        _latest: bool,
        offset_hint: usize,
    ) -> Result<(), Error> {
        if self.readonly {
            return Err(Error::Storage);
        };
        if next.revision <= 0 {
            return Err(Error::Conflict);
        };
        let _g = self.lock.lock().map_err(|_| Error::Storage)?;
        let _file_lock = ProcessLock::acquire(&self.root)?;
        let path = self.locate(key)?.ok_or(Error::Conflict)?;
        let old = read_journal(&path)?;
        if old.session.revision != next.revision - 1 {
            return Err(Error::Conflict);
        };
        let base = offset_hint;
        if base > old.session.runs.len() {
            return Err(Error::Conflict);
        };
        let common = old.session.runs[base..]
            .iter()
            .zip(next.runs.iter())
            .take_while(|(a, b)| serde_json::to_value(a).ok() == serde_json::to_value(b).ok())
            .count();
        if common > next.runs.len() || base.checked_add(common).is_none() {
            return Err(Error::Conflict);
        };
        // The caller's suffix must begin with the exact records selected by load_for.
        // A full commit has base zero and follows the same rule.
        let checkpoint_offset = base + common;
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|_| Error::Storage)?;
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes).map_err(|_| Error::Storage)?;
        let mut keep = bytes.len();
        if let Some(pos) = bytes.iter().rposition(|b| *b == b'\n') {
            keep = pos + 1;
        }
        let mut seen = 0usize;
        let mut last_checkpoint_end = None;
        for raw in bytes[..keep].split_inclusive(|byte| *byte == b'\n') {
            seen += raw.len();
            let line = raw.strip_suffix(b"\n").unwrap_or(raw);
            if let Ok(value) = serde_json::from_slice::<Value>(line)
                && value.get("customType").and_then(Value::as_str) == Some("omega.run")
            {
                last_checkpoint_end = Some(seen);
            }
        }
        if let Some(end) = last_checkpoint_end {
            keep = end;
        }
        if keep < bytes.len() {
            f.set_len(keep as u64).map_err(|_| Error::Storage)?;
        }
        f.seek(SeekFrom::End(0)).map_err(|_| Error::Storage)?;
        let tail = projection(&mut f, next, common, Some(&old.session), base, &old.tail_id)?;
        let suffix = Session {
            revision: next.revision,
            runs: next.runs[common..].to_vec(),
        };
        checkpoint(&mut f, &old.header, checkpoint_offset, &suffix, &tail)?;
        f.sync_all().map_err(|_| Error::Storage)
    }
    pub fn command(&self, key: &str, id: Option<&str>) -> Result<SessionPage, Error> {
        let s = self.load(key)?;
        s.validate()?;
        let o = id
            .map(|x| {
                s.runs
                    .iter()
                    .position(|r| r.command == x)
                    .unwrap_or(s.runs.len())
            })
            .unwrap_or_else(|| s.runs.len().saturating_sub(1));
        s.into_page(o, 1)
    }
    pub fn summary(&self, key: &str) -> Result<Option<SessionSummary>, Error> {
        let Some(s) = self.maybe_load(key)? else {
            return Ok(None);
        };
        s.validate()?;
        let n = s.runs.iter().map(|r| r.events.len()).sum();
        Ok(Some(SessionSummary {
            revision: s.revision,
            latest: s.runs.last().cloned(),
            event_count: n,
        }))
    }
    pub fn event_page(
        &self,
        key: &str,
        cursor: usize,
        limit: usize,
    ) -> Result<Option<EventPage>, Error> {
        if limit == 0 {
            return Err(Error::Cursor);
        };
        let Some(s) = self.maybe_load(key)? else {
            return Ok(None);
        };
        s.validate()?;
        let all = s
            .runs
            .iter()
            .flat_map(|r| r.events.iter().cloned())
            .collect::<Vec<_>>();
        if cursor > all.len() {
            return Err(Error::Cursor);
        };
        let end = cursor.saturating_add(limit).min(all.len());
        Ok(Some(EventPage {
            revision: s.revision,
            events: all[cursor..end].to_vec(),
            next_cursor: end,
            has_more: end < all.len(),
        }))
    }
    fn maybe_load(&self, key: &str) -> Result<Option<Session>, Error> {
        self.locate(key)?
            .map(|p| read_journal(&p).map(|j| j.session))
            .transpose()
    }
}
impl RunStore for JsonlStore {
    fn load(&self, key: &str) -> Result<Session, Error> {
        Ok(self.maybe_load(key)?.unwrap_or_default())
    }
    fn commit(&self, key: &str, next: &Session) -> Result<(), Error> {
        if self.locate(key)?.is_none() {
            self.write_new(key, next, None)
        } else {
            self.save(key, next, false, 0)
        }
    }
    fn commit_latest(&self, key: &str, next: &Session) -> Result<(), Error> {
        if self.locate(key)?.is_none() {
            self.write_new(key, next, None)
        } else {
            self.save(key, next, true, 0)
        }
    }
    fn commit_suffix(&self, key: &str, offset: usize, next: &Session) -> Result<(), Error> {
        if self.locate(key)?.is_none() {
            self.write_new(key, next, None)
        } else {
            self.save(key, next, true, offset)
        }
    }
    fn load_for(&self, key: &str, command: &str, prior: usize) -> Result<(usize, Session), Error> {
        let s = self.load(key)?;
        s.validate()?;
        if s.runs.iter().any(|r| r.command == command) {
            return Ok((0, s));
        }
        let o = s.runs.len().saturating_sub(prior);
        Ok((
            o,
            Session {
                revision: s.revision,
                runs: s.runs[o..].to_vec(),
            },
        ))
    }
    fn page(&self, key: &str, offset: usize, limit: usize) -> Result<SessionPage, Error> {
        if limit == 0 {
            return Err(Error::Cursor);
        };
        self.load(key)?.into_page(offset, limit)
    }
}
fn line(f: &mut File, v: &Value) -> Result<(), Error> {
    serde_json::to_writer(&mut *f, v).map_err(|_| Error::Storage)?;
    f.write_all(b"\n").map_err(|_| Error::Storage)
}
fn checkpoint(
    f: &mut File,
    _h: &Value,
    offset: usize,
    s: &Session,
    parent: &str,
) -> Result<(), Error> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let p = if parent.is_empty() {
        Value::Null
    } else {
        Value::String(parent.to_owned())
    };
    line(
        f,
        &json!({"type":"custom","customType":"omega.run","id":id,"parentId":p,"timestamp":Timestamp::now().to_string(),"data":{"revision":s.revision,"offset":offset,"runs":s.runs}}),
    )
}
fn projection(
    f: &mut File,
    s: &Session,
    start: usize,
    previous: Option<&Session>,
    old_offset: usize,
    start_parent: &str,
) -> Result<String, Error> {
    let mut parent = start_parent.to_owned();
    let mut calls = std::collections::HashMap::<String, String>::new();
    if let Some(old) = previous {
        for r in &old.runs {
            for e in &r.events {
                if let Event::Assistant(reply) = e {
                    for c in &reply.calls {
                        calls.insert(c.id.clone(), c.name.clone());
                    }
                }
            }
        }
    }
    for (ri, r) in s.runs.iter().enumerate().skip(start) {
        let old_index = old_offset.saturating_add(ri);
        let skip = previous
            .and_then(|p| p.runs.get(old_index))
            .map_or(0, |old| old.events.len());
        for e in r.events.iter().skip(skip) {
            let m = match e {
                Event::Started(t) => {
                    json!({"role":"user","content":t,"timestamp":Timestamp::now().as_second()})
                }
                Event::Assistant(x) => {
                    let mut content = Vec::new();
                    if !x.text.is_empty() {
                        content.push(json!({"type":"text","text":x.text}));
                    }
                    for c in &x.calls {
                        calls.insert(c.id.clone(), c.name.clone());
                        content.push(
                            json!({"type":"toolCall","id":c.id,"name":c.name,"arguments":c.args}),
                        );
                    }
                    json!({"role":"assistant","content":content,"timestamp":Timestamp::now().as_second()})
                }
                Event::ToolResult { id, output } => {
                    let text = match output {
                        Ok(v) => v
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| v.to_string()),
                        Err(e) => e.clone(),
                    };
                    let content = vec![json!({"type":"text","text":text})];
                    json!({"role":"toolResult","toolCallId":id,"toolName":calls.get(id).cloned().unwrap_or_default(),"content":content,"isError":output.is_err(),"timestamp":Timestamp::now().as_second()})
                }
                Event::Ended(_) => continue,
            };
            let id = uuid::Uuid::new_v4().simple().to_string();
            let p = if parent.is_empty() {
                Value::Null
            } else {
                Value::String(parent.clone())
            };
            line(
                f,
                &json!({"type":"message","id":id,"parentId":p,"timestamp":Timestamp::now().to_string(),"message":m}),
            )?;
            parent = id;
        }
    }
    Ok(parent)
}
struct Journal {
    header: Value,
    name: String,
    session: Session,
    tail_id: String,
}

struct ProcessLock {
    path: PathBuf,
}

impl ProcessLock {
    fn acquire(root: &Path) -> Result<Self, Error> {
        let path = root.join(".omega-jsonl.lock");
        for _ in 0..200 {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let _ = writeln!(file, "{}", std::process::id());
                    let _ = file.sync_all();
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = fs::metadata(&path)
                        .and_then(|metadata| metadata.modified())
                        .ok()
                        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                        .is_some_and(|age| age > Duration::from_secs(60));
                    if stale {
                        let _ = fs::remove_file(&path);
                    } else {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
                Err(_) => return Err(Error::Storage),
            }
        }
        Err(Error::Storage)
    }
}

impl Drop for ProcessLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn read_journal(path: &Path) -> Result<Journal, Error> {
    let mut b = Vec::new();
    File::open(path)
        .map_err(|_| Error::Storage)?
        .read_to_end(&mut b)
        .map_err(|_| Error::Storage)?;
    let complete = b.ends_with(b"\n");
    let text = String::from_utf8(b).map_err(|_| Error::Storage)?;
    let mut ls = text.split('\n').collect::<Vec<_>>();
    if !complete {
        ls.pop();
    }
    if ls.is_empty() || ls[0].is_empty() {
        return Err(Error::Storage);
    }
    let h: Value = serde_json::from_str(ls[0]).map_err(|_| Error::Storage)?;
    if h["type"] != "session" {
        return Err(Error::Storage);
    }
    let v = h["version"].as_u64().ok_or(Error::Storage)? as u32;
    if !(MIN_SUPPORTED_SNAPSHOT_VERSION..=SNAPSHOT_VERSION).contains(&v) {
        return Err(Error::UnsupportedSnapshotVersion);
    }
    let name = h["name"].as_str().ok_or(Error::Storage)?.to_owned();
    let mut s = Session::default();
    let mut prev = String::new();
    let mut checkpoint_tail = String::new();
    for raw in &ls[1..] {
        if raw.is_empty() {
            continue;
        }
        let x: Value = serde_json::from_str(raw).map_err(|_| Error::Storage)?;
        if let Some(p) = x.get("parentId") {
            let p = p.as_str().unwrap_or("");
            if p != prev {
                return Err(Error::Storage);
            }
        }
        if let Some(id) = x.get("id").and_then(Value::as_str) {
            prev = id.to_owned()
        }
        if x["customType"] != "omega.run" {
            continue;
        }
        let d = x.get("data").ok_or(Error::Storage)?;
        let rev = d["revision"].as_i64().ok_or(Error::Storage)?;
        let off = d["offset"].as_u64().ok_or(Error::Storage)? as usize;
        let runs: Vec<Record> =
            serde_json::from_value(d["runs"].clone()).map_err(|_| Error::Storage)?;
        if rev <= 0
            || off > s.runs.len()
            || (rev != s.revision + 1 && !(s.revision == 0 && rev == 1))
        {
            return Err(Error::Storage);
        }
        s.runs.truncate(off);
        s.runs.extend(runs);
        s.revision = rev;
        checkpoint_tail = prev.clone();
    }
    Ok(Journal {
        header: h,
        name,
        session: s,
        tail_id: checkpoint_tail,
    })
}
