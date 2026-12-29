//! Rebuildable SQLite view of the JSONL history. Never authoritative.
//!
//! It caches one listing row per session, keyed by the history file's length and
//! modification time, so a changed file is always read again.

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, params};

use super::{Origin, SessionSummary};

/// What SQLite adds to the name of a database for the files beside it, with the database itself.
const SIDECARS: [&str; 4] = ["", "-wal", "-shm", "-journal"];

#[derive(Debug, Clone, Copy)]
pub(super) struct Stamp {
    len: i64,
    modified_ns: i64,
}

impl Stamp {
    pub(super) fn of(meta: &std::fs::Metadata) -> Self {
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        Self {
            len: i64::try_from(meta.len()).unwrap_or(i64::MAX),
            modified_ns: modified
                .and_then(|d| i64::try_from(d.as_nanos()).ok())
                .unwrap_or(0),
        }
    }
}

pub(super) struct Projection(Connection);

impl Projection {
    /// A damaged database is renamed aside and an empty one takes its place.
    pub(super) fn open(path: &Path) -> rusqlite::Result<Self> {
        for sidecar in SIDECARS {
            let mut file = path.as_os_str().to_owned();
            file.push(sidecar);
            // SQLite writes through a link in the place of any of them.
            if crate::state::check(Path::new(&file)).is_err() {
                return Err(rusqlite::Error::InvalidPath(file.into()));
            }
        }
        match Self::connect(path) {
            Err(error)
                if matches!(
                    error.sqlite_error_code(),
                    Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
                ) =>
            {
                let aside = format!(".corrupt-{}", uuid::Uuid::new_v4().simple());
                for sidecar in SIDECARS {
                    let mut from = path.as_os_str().to_owned();
                    let mut to = from.clone();
                    from.push(sidecar);
                    to.push(&aside);
                    to.push(sidecar);
                    // A missing sidecar is normal; a failed move resurfaces on reconnect.
                    let _ = std::fs::rename(from, to);
                }
                Self::connect(path)
            }
            other => other,
        }
    }

    fn connect(path: &Path) -> rusqlite::Result<Self> {
        // Created here so it is private; SQLite gives its sidecars the same mode.
        // A failure shows up as the open error below.
        let _ = super::private().append(true).create(true).open(path);
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_millis(200))?;
        let health: String = db.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        if health != "ok" {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                None,
            ));
        }
        // A lost cache only costs one re-read, so it is not worth an fsync.
        db.execute_batch(
            "PRAGMA synchronous = OFF;
             CREATE TABLE IF NOT EXISTS summaries (
                 id TEXT PRIMARY KEY, len INTEGER, modified_ns INTEGER,
                 started_at TEXT, updated_at TEXT, title TEXT, events INTEGER, cost_usd TEXT)",
        )?;
        Ok(Self(db))
    }

    pub(super) fn get(&self, id: &str, stamp: Stamp) -> Option<SessionSummary> {
        let (started, updated, title, events, cost_usd): (String, String, String, i64, String) =
            self.0
                .prepare_cached(
                    "SELECT started_at, updated_at, title, events, cost_usd FROM summaries
                 WHERE id = ?1 AND len = ?2 AND modified_ns = ?3",
                )
                .ok()?
                .query_row(params![id, stamp.len, stamp.modified_ns], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .ok()?;
        Some(SessionSummary {
            id: id.to_owned(),
            started_at: started.parse().ok()?,
            updated_at: updated.parse().ok()?,
            title,
            events: events.try_into().ok()?,
            cost_usd,
            unreadable: false,
            origin: Origin::Here,
        })
    }

    /// Best effort: a row that cannot be written is simply re-read next time.
    pub(super) fn put(&self, s: &SessionSummary, stamp: Stamp) {
        let _ = self.0.execute(
            "INSERT OR REPLACE INTO summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                s.id,
                stamp.len,
                stamp.modified_ns,
                s.started_at.to_rfc3339(),
                s.updated_at.to_rfc3339(),
                s.title,
                i64::try_from(s.events).unwrap_or(i64::MAX),
                s.cost_usd
            ],
        );
    }
}
