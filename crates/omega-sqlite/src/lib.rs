use omega_runtime::{Error, Record, RunStore, Session};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{path::Path, sync::Mutex};

pub const SNAPSHOT_VERSION: u32 = 3;
const MIN_SUPPORTED_SNAPSHOT_VERSION: u32 = 1;

pub struct SqliteStore(Mutex<Connection>);
impl SqliteStore {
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

    pub fn open(path: impl AsRef<Path>) -> rusqlite::Result<Self> {
        Self::initialize(Connection::open(path)?, true)
    }

    pub fn open_existing(path: impl AsRef<Path>) -> rusqlite::Result<Self> {
        Self::initialize(
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?,
            false,
        )
    }

    fn initialize(db: Connection, create_schema: bool) -> rusqlite::Result<Self> {
        db.busy_timeout(std::time::Duration::ZERO)?;
        db.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; PRAGMA synchronous=FULL; BEGIN EXCLUSIVE;",
        )?;
        if create_schema {
            db.execute_batch("CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY,revision INTEGER NOT NULL, body TEXT NOT NULL CHECK(json_valid(body)),version INTEGER NOT NULL DEFAULT 1);")?;
        }
        db.execute_batch("COMMIT;")?;
        Ok(Self(Mutex::new(db)))
    }
    fn save(&self, key: &str, next: &Session, latest_only: bool) -> Result<(), Error> {
        if next.revision <= 0 {
            return Err(Error::Conflict);
        }
        let archived = next.runs.len().saturating_sub(1);
        let head = Head {
            revision: next.revision,
            archived,
            runs: &next.runs[archived..],
        };
        let body = serde_json::to_string(&head).map_err(|_| Error::Storage)?;
        let mut db = self.0.lock().map_err(|_| Error::Storage)?;
        let tx = db.transaction().map_err(|_| Error::Storage)?;
        let current = read_row(&tx, key)?;
        if current.as_ref().map_or(0, |row| row.revision) != next.revision - 1 {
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
            if count.checked_add(1) == Some(next.runs.len()) {
                if let Some(previous) = old.runs.first() {
                    archive(&tx, key, old.archived, previous)?;
                }
            } else if next.runs.len() != count
                || old
                    .runs
                    .first()
                    .is_none_or(|run| run.command != last.command)
            {
                return Err(Error::Conflict);
            }
        } else {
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
        tx.commit().map_err(|_| Error::Storage)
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

impl RunStore for SqliteStore {
    fn load(&self, key: &str) -> Result<Session, Error> {
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let Some(row) = read_row(&db, key)? else {
            return Ok(Session::default());
        };
        if row.version < SNAPSHOT_VERSION {
            let session: Session = serde_json::from_str(&row.body).map_err(|_| Error::Storage)?;
            return if session.revision == row.revision {
                Ok(session)
            } else {
                Err(Error::Storage)
            };
        }
        let head = row.head()?;
        let mut runs = Vec::new();
        let mut statement = db
            .prepare("SELECT ordinal,body FROM session_runs WHERE session_id=?1 ORDER BY ordinal")
            .map_err(|_| Error::Storage)?;
        let mut rows = statement.query([key]).map_err(|_| Error::Storage)?;
        while let Some(row) = rows.next().map_err(|_| Error::Storage)? {
            let ordinal = usize::try_from(row.get::<_, i64>(0).map_err(|_| Error::Storage)?)
                .map_err(|_| Error::Storage)?;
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
        self.save(key, next, false)
    }
    fn commit_latest(&self, key: &str, next: &Session) -> Result<(), Error> {
        self.save(key, next, true)
    }
}
