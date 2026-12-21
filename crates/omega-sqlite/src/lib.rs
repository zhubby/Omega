use omega_runtime::{Error, RunStore, Session};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{path::Path, sync::Mutex};

pub const SNAPSHOT_VERSION: u32 = 2;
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
}
impl RunStore for SqliteStore {
    fn load(&self, key: &str) -> Result<Session, Error> {
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let row = db
            .query_row(
                "SELECT revision,body,version FROM sessions WHERE id=?1",
                [key],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u32>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|_| Error::Storage)?;
        let Some((revision, body, version)) = row else {
            return Ok(Session::default());
        };
        if !(MIN_SUPPORTED_SNAPSHOT_VERSION..=SNAPSHOT_VERSION).contains(&version) {
            return Err(Error::UnsupportedSnapshotVersion);
        }
        let session: Session = serde_json::from_str(&body).map_err(|_| Error::Storage)?;
        if session.revision != revision {
            return Err(Error::Storage);
        }
        Ok(session)
    }
    fn commit(&self, key: &str, next: &Session) -> Result<(), Error> {
        let body = serde_json::to_string(next).map_err(|_| Error::Storage)?;
        let db = self.0.lock().map_err(|_| Error::Storage)?;
        let sql = if next.revision == 1 {
            "INSERT INTO sessions(id,revision,body,version) VALUES (?1,?2,?3,?4) ON CONFLICT DO NOTHING"
        } else {
            "UPDATE sessions SET revision=?2, body=?3, version=?4 WHERE id=?1 AND revision=?2-1"
        };
        match db.execute(sql, params![key, next.revision, body, SNAPSHOT_VERSION]) {
            Ok(1) => Ok(()),
            Ok(_) => Err(Error::Conflict),
            Err(_) => Err(Error::Storage),
        }
    }
}
