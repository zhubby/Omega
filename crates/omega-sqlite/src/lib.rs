use omega_core::Event;
use omega_runtime::{Error, Record, RunStore, Session, SessionPage};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{path::Path, sync::Mutex};

pub const SNAPSHOT_VERSION: u32 = 3;
/// Public Rust API contract version for the SQLite storage adapter.
pub const API_VERSION: u32 = 1;
const MIN_SUPPORTED_SNAPSHOT_VERSION: u32 = 1;

/// Events at an absolute cursor across all commands in a session.
pub struct EventPage {
    pub revision: i64,
    pub events: Vec<Event>,
    pub next_cursor: usize,
    pub has_more: bool,
}

/// The current command and count of all committed events at one revision.
pub struct SessionSummary {
    pub revision: i64,
    pub latest: Option<Record>,
    pub event_count: usize,
}

// Each process owns its own connection. SQLite WAL allows readers and writers
// from CLI, TUI and ACP to share one database file. A validated revision is
// valid until the next write through this store. Read-only connections never
// cache.
pub struct SqliteStore(
    Mutex<Connection>,
    Mutex<std::collections::HashMap<String, i64>>,
    bool,
);
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Branch {
    pub name: String,
    pub parent: Option<String>,
    pub command: Option<String>,
    pub summary: Option<String>,
}
impl SqliteStore {
    /// Filter by name or explicit summary. Never searches raw conversation text.
    pub fn branches(&self, query: &str) -> Result<Vec<Branch>, Error> {
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let linked:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='session_branches' AND type='table')",[],|r|r.get(0)).map_err(|_|Error::Storage)?;
        let mut stmt=db.prepare(if linked {
            "SELECT id,parent,command,summary FROM sessions LEFT JOIN session_branches ON sessions.id=session_branches.name ORDER BY id"
        }else{"SELECT id,NULL,NULL,NULL FROM sessions ORDER BY id"}).map_err(|_|Error::Storage)?;
        let query = query.to_lowercase();
        let mut results = Vec::new();
        let mut rows = stmt.query([]).map_err(|_| Error::Storage)?;
        while let Some(row) = rows.next().map_err(|_| Error::Storage)? {
            let b = Branch {
                name: row.get(0).map_err(|_| Error::Storage)?,
                parent: row.get(1).map_err(|_| Error::Storage)?,
                command: row.get(2).map_err(|_| Error::Storage)?,
                summary: row.get(3).map_err(|_| Error::Storage)?,
            };
            if b.name.to_lowercase().contains(&query)
                || b.summary
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains(&query))
            {
                results.push(b);
            }
        }
        Ok(results)
    }
    pub fn clone_session(
        &self,
        source: &str,
        destination: &str,
        summary: Option<&str>,
    ) -> Result<(), Error> {
        let page = self.command(source, None)?;
        let last = page.runs.first().ok_or(Error::Stale)?;
        self.fork_with_summary(source, &last.command, destination, summary)
    }
    pub fn fork_with_summary(
        &self,
        source: &str,
        command: &str,
        destination: &str,
        summary: Option<&str>,
    ) -> Result<(), Error> {
        if summary.is_some_and(|v| v.len() > 4096 || v.chars().any(char::is_control)) {
            return Err(Error::Configuration);
        }
        omega_runtime::SessionId::new(destination).map_err(|_| Error::Configuration)?;
        let branch = self.load(source)?.branch(command)?;
        self.save(
            destination,
            &branch,
            false,
            Some((source, command, summary)),
            0,
        )
    }
    /// Create a new session through a completed command. Files are untouched.
    pub fn fork(&self, source: &str, command: &str, destination: &str) -> Result<(), Error> {
        self.fork_with_summary(source, command, destination, None)
    }

    pub fn session_keys(&self) -> Result<Vec<String>, Error> {
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let mut statement = db
            .prepare("SELECT id FROM sessions ORDER BY id")
            .map_err(|_| Error::Storage)?;
        statement
            .query_map([], |row| row.get(0))
            .map_err(|_| Error::Storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Error::Storage)
    }

    /// Read the latest command, or a single command by ID. A missing command
    /// yields an empty page at the end of the session.
    pub fn command(&self, key: &str, id: Option<&str>) -> Result<SessionPage, Error> {
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let Some(row) = read_row(&db, key)? else {
            return Session::default().into_page(0, 1);
        };
        if row.version < SNAPSHOT_VERSION {
            let session = row.legacy()?;
            session.recovery_state()?;
            let offset = match id {
                Some(id) => session
                    .runs
                    .iter()
                    .position(|run| run.command == id)
                    .unwrap_or(session.runs.len()),
                None => session.runs.len().saturating_sub(1),
            };
            return session.into_page(offset, 1);
        }
        let head = row.head()?;
        let mut offset = head.archived;
        if let Some(id) = id {
            let mut query = db
                .prepare(
                    "SELECT ordinal FROM session_runs WHERE session_id=?1
                 AND json_extract(body, '$.command')=?2 LIMIT 2",
                )
                .map_err(|_| Error::Storage)?;
            let mut matches = query.query([key, id]).map_err(|_| Error::Storage)?;
            let latest = head.runs.first().is_some_and(|run| run.command == id);
            if let Some(row) = matches.next().map_err(|_| Error::Storage)? {
                offset = read_count(row, 0)?;
                if latest
                    || offset >= head.archived
                    || matches.next().map_err(|_| Error::Storage)?.is_some()
                {
                    return Err(Error::Storage);
                }
            } else if !latest {
                offset += head.runs.len();
            }
        }
        head.page(&db, key, offset, 1)
    }

    /// Count events without decoding archived commands into Rust values.
    pub fn summary(&self, key: &str) -> Result<Option<SessionSummary>, Error> {
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let Some(row) = read_row(&db, key)? else {
            return Ok(None);
        };
        let (mut runs, event_count) = if row.version < SNAPSHOT_VERSION {
            let session = row.legacy()?;
            session.recovery_state()?;
            let count = session.runs.iter().map(|run| run.events.len()).sum();
            (session.runs, count)
        } else {
            let head = row.head()?;
            let mut count = 0usize;
            for_each_archive_length(&db, key, head.archived, |_, len| {
                count = count.checked_add(len).ok_or(Error::Storage)?;
                Ok(true)
            })?;
            let offset = head.archived;
            let page = head.page(&db, key, offset, 1)?;
            let latest = page.runs.first().map_or(0, |run| run.events.len());
            (page.runs, count.checked_add(latest).ok_or(Error::Storage)?)
        };
        Ok(Some(SessionSummary {
            revision: row.revision,
            latest: runs.pop(),
            event_count,
        }))
    }

    /// Only deserialize commands intersecting the requested event window.
    /// The cursor may equal the event count, but cannot exceed it.
    pub fn event_page(
        &self,
        key: &str,
        cursor: usize,
        limit: usize,
    ) -> Result<Option<EventPage>, Error> {
        if limit == 0 {
            return Err(Error::Cursor);
        }
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let Some(row) = read_row(&db, key)? else {
            return Ok(None);
        };
        let (runs, skip, more_runs) = if row.version < SNAPSHOT_VERSION {
            let session = row.legacy()?;
            session.recovery_state()?;
            if cursor
                > session
                    .runs
                    .iter()
                    .map(|run| run.events.len())
                    .sum::<usize>()
            {
                return Err(Error::Cursor);
            }
            (session.runs, cursor, false)
        } else {
            let head = row.head()?;
            let mut start = 0;
            let mut end = 0;
            let mut scanned = 0usize;
            let mut skip = cursor;
            let stop = cursor.saturating_add(limit);
            for_each_archive_length(&db, key, head.archived, |ordinal, len| {
                scanned = scanned.checked_add(len).ok_or(Error::Storage)?;
                end = ordinal + 1;
                if scanned <= cursor {
                    start = end;
                    skip = cursor - scanned;
                }
                Ok(scanned < stop)
            })?;
            if scanned < stop {
                end += head.runs.len();
            }
            let page = head.page(&db, key, start, (end - start).max(1))?;
            if skip > page.runs.first().map_or(0, |run| run.events.len()) {
                return Err(Error::Cursor);
            }
            (page.runs, skip, page.has_more)
        };
        let mut iter = runs.into_iter().flat_map(|run| run.events).skip(skip);
        let events: Vec<_> = iter.by_ref().take(limit).collect();
        Ok(Some(EventPage {
            revision: row.revision,
            next_cursor: cursor.checked_add(events.len()).ok_or(Error::Cursor)?,
            events,
            has_more: more_runs || iter.next().is_some(),
        }))
    }

    pub fn open(path: impl AsRef<Path>) -> rusqlite::Result<Self> {
        Self::initialize(Connection::open(path)?, true)
    }

    pub fn open_existing(path: impl AsRef<Path>) -> rusqlite::Result<Self> {
        Self::initialize(
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?,
            false,
        )
    }

    /// Open an existing database for offline inspection without taking a
    /// SQLite writer lock. The returned store rejects writes at
    /// the SQLite connection level as well as through the public read APIs.
    pub fn open_read_only(path: impl AsRef<Path>) -> rusqlite::Result<Self> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("PRAGMA query_only=ON;")?;
        Ok(Self(Mutex::new(db), Default::default(), false))
    }

    fn initialize(db: Connection, create_schema: bool) -> rusqlite::Result<Self> {
        // WAL permits concurrent readers and independent process connections.
        // A short busy timeout lets a writer wait for the other process's
        // commit instead of failing spuriously with SQLITE_BUSY.
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        if create_schema {
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY,revision INTEGER NOT NULL, body TEXT NOT NULL CHECK(json_valid(body)),version INTEGER NOT NULL DEFAULT 1);",
            )?;
        }
        Ok(Self(Mutex::new(db), Default::default(), true))
    }

    /// Validate every stored session and return the number of valid sessions.
    /// This is intended for offline backups and release checks. It performs
    /// the same full recovery validation used before resuming a command.
    pub fn verify(&self) -> Result<usize, Error> {
        let keys = self.session_keys()?;
        for key in &keys {
            self.load(key)?.validate()?;
        }
        Ok(keys.len())
    }
    fn save(
        &self,
        key: &str,
        next: &Session,
        latest_only: bool,
        origin: Option<(&str, &str, Option<&str>)>,
        offset: usize,
    ) -> Result<(), Error> {
        if next.revision <= 0 {
            return Err(Error::Conflict);
        }
        let local = next.runs.len().saturating_sub(1);
        let total = offset.checked_add(next.runs.len()).ok_or(Error::Storage)?;
        let archived = offset.checked_add(local).ok_or(Error::Storage)?;
        let head = Head {
            revision: next.revision,
            archived,
            runs: &next.runs[local..],
        };
        let body = serde_json::to_string(&head).map_err(|_| Error::Storage)?;
        let mut db = self.0.lock().map_err(|_| Error::Storage)?;
        // Serialize only the write transaction. Reads from other processes
        // continue while this transaction is preparing its snapshot.
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Error::Storage)?;
        let current = read_row(&tx, key)?;
        if (origin.is_some() && current.is_some())
            || current.as_ref().map_or(0, |row| row.revision) != next.revision - 1
        {
            return Err(Error::Conflict);
        }

        // Split legacy snapshots on the first successful write. Opening or
        // inspecting an existing database must never create tables or migrate it.
        if latest_only
            && let Some(row) = current
                .as_ref()
                .filter(|row| row.version == SNAPSHOT_VERSION)
        {
            let old = row.head()?;
            let count = old.archived + old.runs.len();
            let last = next.runs.last().ok_or(Error::Storage)?;
            if count.checked_add(1) == Some(total) {
                if let Some(previous) = old.runs.first() {
                    archive(&tx, key, old.archived, previous)?;
                }
            } else if total != count
                || old
                    .runs
                    .first()
                    .is_none_or(|run| run.command != last.command)
            {
                return Err(Error::Conflict);
            }
        } else {
            if offset != 0 {
                return Err(Error::Conflict);
            }
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS session_runs(
                    session_id TEXT NOT NULL,
                    ordinal INTEGER NOT NULL CHECK(ordinal >= 0),
                    body TEXT NOT NULL CHECK(json_valid(body)),
                    PRIMARY KEY(session_id, ordinal)
                ) WITHOUT ROWID;",
            )
            .map_err(|_| Error::Storage)?;
            tx.execute("DELETE FROM session_runs WHERE session_id=?1", [key])
                .map_err(|_| Error::Storage)?;
            for (ordinal, run) in next.runs[..archived].iter().enumerate() {
                archive(&tx, key, ordinal, run)?;
            }
        }
        tx.execute_batch("CREATE INDEX IF NOT EXISTS omega_commands ON session_runs(session_id,json_extract(body,'$.command'));").map_err(|_|Error::Storage)?;
        let sql = if current.is_none() {
            "INSERT INTO sessions(id,revision,body,version) VALUES (?1,?2,?3,?4) ON CONFLICT DO NOTHING"
        } else {
            "UPDATE sessions SET revision=?2, body=?3, version=?4 WHERE id=?1 AND revision=?2-1"
        };
        if tx
            .execute(sql, params![key, next.revision, body, SNAPSHOT_VERSION])
            .map_err(|_| Error::Storage)?
            != 1
        {
            return Err(Error::Conflict);
        }
        if let Some((parent, command, summary)) = origin {
            tx.execute_batch("CREATE TABLE IF NOT EXISTS session_branches(name TEXT PRIMARY KEY, parent TEXT NOT NULL, command TEXT NOT NULL, summary TEXT);").map_err(|_|Error::Storage)?;
            tx.execute(
                "INSERT INTO session_branches VALUES (?1,?2,?3,?4)",
                params![key, parent, command, summary],
            )
            .map_err(|_| Error::Storage)?;
        }
        tx.commit().map_err(|_| Error::Storage)?;
        let mut cache = self.1.lock().map_err(|_| Error::Storage)?;
        if latest_only && (current.is_none() || cache.get(key).copied() == Some(next.revision - 1))
        {
            cache.insert(key.to_owned(), next.revision);
        } else {
            cache.remove(key);
        }
        Ok(())
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Head<R> {
    revision: i64,
    archived: usize,
    runs: R,
}

struct Snapshot {
    revision: i64,
    body: String,
    version: u32,
}

impl Snapshot {
    fn legacy(&self) -> Result<Session, Error> {
        let session: Session = serde_json::from_str(&self.body).map_err(|_| Error::Storage)?;
        if session.revision != self.revision {
            return Err(Error::Storage);
        }
        Ok(session)
    }

    fn head(&self) -> Result<Head<Vec<Record>>, Error> {
        let head: Head<Vec<Record>> =
            serde_json::from_str(&self.body).map_err(|_| Error::Storage)?;
        if head.revision != self.revision
            || head.runs.len() > 1
            || (head.archived > 0 && head.runs.is_empty())
            || head.archived.checked_add(head.runs.len()).is_none()
        {
            return Err(Error::Storage);
        }
        Ok(head)
    }
}

fn read_row(db: &Connection, key: &str) -> Result<Option<Snapshot>, Error> {
    let row = db
        .query_row(
            "SELECT revision,body,version FROM sessions WHERE id=?1",
            [key],
            |row| {
                Ok(Snapshot {
                    revision: row.get(0)?,
                    body: row.get(1)?,
                    version: row.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|_| Error::Storage)?;
    if let Some(row) = &row
        && !(MIN_SUPPORTED_SNAPSHOT_VERSION..=SNAPSHOT_VERSION).contains(&row.version)
    {
        return Err(Error::UnsupportedSnapshotVersion);
    }
    Ok(row)
}

fn archive(db: &Connection, key: &str, ordinal: usize, run: &Record) -> Result<(), Error> {
    let body = serde_json::to_string(run).map_err(|_| Error::Storage)?;
    db.execute(
        "INSERT INTO session_runs(session_id,ordinal,body) VALUES (?1,?2,?3)",
        params![
            key,
            i64::try_from(ordinal).map_err(|_| Error::Storage)?,
            body
        ],
    )
    .map_err(|_| Error::Storage)?;
    Ok(())
}

fn read_count(row: &rusqlite::Row<'_>, index: usize) -> Result<usize, Error> {
    usize::try_from(row.get::<_, i64>(index).map_err(|_| Error::Storage)?)
        .map_err(|_| Error::Storage)
}

// The primary key supplies ordinal order. Stop as soon as the requested
// window is covered, without materializing skipped command bodies.
fn for_each_archive_length(
    db: &Connection,
    key: &str,
    archived: usize,
    mut visit: impl FnMut(usize, usize) -> Result<bool, Error>,
) -> Result<(), Error> {
    let mut statement = db
        .prepare(
            "SELECT ordinal, json_array_length(body, '$.events')
         FROM session_runs WHERE session_id=?1 ORDER BY ordinal",
        )
        .map_err(|_| Error::Storage)?;
    let mut rows = statement.query([key]).map_err(|_| Error::Storage)?;
    let mut expected = 0;
    while let Some(row) = rows.next().map_err(|_| Error::Storage)? {
        let ordinal: usize = read_count(row, 0)?;
        let len: usize = read_count(row, 1)?;
        if ordinal != expected || ordinal >= archived || len == 0 {
            return Err(Error::Storage);
        }
        if !visit(ordinal, len)? {
            return Ok(());
        }
        expected += 1;
    }
    if expected != archived {
        return Err(Error::Storage);
    }
    Ok(())
}

impl Head<Vec<Record>> {
    fn page(
        self,
        db: &Connection,
        key: &str,
        offset: usize,
        limit: usize,
    ) -> Result<SessionPage, Error> {
        let total = self.archived + self.runs.len();
        let end = offset.saturating_add(limit).min(total);
        let mut runs = Vec::new();
        if offset < self.archived {
            let archive_end = end.min(self.archived);
            let mut statement = db
                .prepare(
                    "SELECT ordinal,body FROM session_runs
                 WHERE session_id=?1 AND ordinal>=?2 AND ordinal<?3 ORDER BY ordinal",
                )
                .map_err(|_| Error::Storage)?;
            let mut rows = statement
                .query(params![
                    key,
                    i64::try_from(offset).map_err(|_| Error::Storage)?,
                    i64::try_from(archive_end).map_err(|_| Error::Storage)?
                ])
                .map_err(|_| Error::Storage)?;
            while let Some(row) = rows.next().map_err(|_| Error::Storage)? {
                let ordinal: usize = read_count(row, 0)?;
                if ordinal != offset + runs.len() {
                    return Err(Error::Storage);
                }
                let body = row
                    .get_ref(1)
                    .map_err(|_| Error::Storage)?
                    .as_str()
                    .map_err(|_| Error::Storage)?;
                runs.push(serde_json::from_str(body).map_err(|_| Error::Storage)?);
            }
            if runs.len() != archive_end - offset {
                return Err(Error::Storage);
            }
        }
        if offset < total && end > self.archived {
            runs.extend(self.runs);
        }
        let page = SessionPage {
            revision: self.revision,
            offset,
            total,
            runs,
            has_more: end < total,
        };
        page.validate()?;
        Ok(page)
    }
}

impl RunStore for SqliteStore {
    fn load_for(&self, key: &str, command: &str, prior: usize) -> Result<(usize, Session), Error> {
        if self.2 {
            let db = self.0.lock().map_err(|_| Error::Storage)?;
            if let Some(row) = read_row(&db, key)?
                && row.version == SNAPSHOT_VERSION
                && self.1.lock().map_err(|_| Error::Storage)?.get(key) == Some(&row.revision)
            {
                let head = row.head()?;
                let offset = head.archived.saturating_sub(prior);
                let archived: bool = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM session_runs WHERE session_id=?1
                        AND json_extract(body,'$.command')=?2 AND ordinal<?3)",
                        params![
                            key,
                            command,
                            i64::try_from(offset).map_err(|_| Error::Storage)?
                        ],
                        |row| row.get(0),
                    )
                    .map_err(|_| Error::Storage)?;
                if !archived {
                    let page = head.page(&db, key, offset, prior.saturating_add(1))?;
                    if !page.runs.iter().any(|r| {
                        r.command == command
                            && r.events
                                .last()
                                .is_some_and(|e| matches!(e, Event::Ended(_)))
                    }) {
                        return Ok((
                            offset,
                            Session {
                                revision: page.revision,
                                runs: page.runs,
                            },
                        ));
                    }
                }
            }
        }
        // The first load after reopening always checks the entire archive.
        let session = self.load(key)?;
        session.validate()?;
        if self.2 {
            self.1
                .lock()
                .map_err(|_| Error::Storage)?
                .insert(key.into(), session.revision);
        }
        Ok((0, session))
    }
    fn commit_suffix(&self, key: &str, offset: usize, next: &Session) -> Result<(), Error> {
        self.save(key, next, true, None, offset)
    }

    fn load(&self, key: &str) -> Result<Session, Error> {
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let Some(row) = read_row(&db, key)? else {
            return Ok(Session::default());
        };
        if row.version < SNAPSHOT_VERSION {
            return row.legacy();
        }
        let head = row.head()?;
        let mut runs = Vec::new();
        let mut statement = db
            .prepare("SELECT ordinal,body FROM session_runs WHERE session_id=?1 ORDER BY ordinal")
            .map_err(|_| Error::Storage)?;
        let mut rows = statement.query([key]).map_err(|_| Error::Storage)?;
        while let Some(row) = rows.next().map_err(|_| Error::Storage)? {
            let ordinal: usize = read_count(row, 0)?;
            if ordinal != runs.len() || ordinal >= head.archived {
                return Err(Error::Storage);
            }
            let body = row
                .get_ref(1)
                .map_err(|_| Error::Storage)?
                .as_str()
                .map_err(|_| Error::Storage)?;
            runs.push(serde_json::from_str::<Record>(body).map_err(|_| Error::Storage)?);
        }
        if runs.len() != head.archived {
            return Err(Error::Storage);
        }
        runs.extend(head.runs);
        Ok(Session {
            revision: row.revision,
            runs,
        })
    }
    fn commit(&self, key: &str, next: &Session) -> Result<(), Error> {
        self.save(key, next, false, None, 0)
    }
    fn commit_latest(&self, key: &str, next: &Session) -> Result<(), Error> {
        self.save(key, next, true, None, 0)
    }

    fn page(&self, key: &str, offset: usize, limit: usize) -> Result<SessionPage, Error> {
        if limit == 0 {
            return Err(Error::Cursor);
        }
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let Some(row) = read_row(&db, key)? else {
            return Session::default().into_page(offset, limit);
        };
        if row.version < SNAPSHOT_VERSION {
            return row.legacy()?.into_page(offset, limit);
        }
        row.head()?.page(&db, key, offset, limit)
    }
}
