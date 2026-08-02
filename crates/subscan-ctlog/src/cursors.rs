//! Per-log ingestion cursor persistence (crash-safe resume).

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub log_url: String,
    pub kind: CursorKind,
    pub tree_size: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorKind {
    Rfc6962,
    StaticCt,
}

impl CursorKind {
    fn as_str(self) -> &'static str {
        match self {
            CursorKind::Rfc6962 => "rfc6962",
            CursorKind::StaticCt => "static-ct",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "rfc6962" => Some(CursorKind::Rfc6962),
            "static-ct" => Some(CursorKind::StaticCt),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CursorError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("unknown cursor kind: {0}")]
    BadKind(String),
}

pub struct CursorStore {
    conn: Connection,
}

impl CursorStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, CursorError> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self, CursorError> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, CursorError> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS cursors (
                log_url    TEXT PRIMARY KEY,
                kind       TEXT NOT NULL,
                tree_size  INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );",
        )?;
        Ok(Self { conn })
    }

    pub fn get(&self, log_url: &str) -> Result<Option<Cursor>, CursorError> {
        let mut stmt = self.conn.prepare(
            "SELECT log_url, kind, tree_size, updated_at FROM cursors WHERE log_url = ?1",
        )?;
        let row = stmt
            .query_row(params![log_url], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?,
                    row.get::<_, u64>(3)?,
                ))
            })
            .optional()?;

        match row {
            None => Ok(None),
            Some((url, kind_str, tree_size, updated_at)) => {
                let kind = CursorKind::from_str(&kind_str).ok_or(CursorError::BadKind(kind_str))?;
                Ok(Some(Cursor {
                    log_url: url,
                    kind,
                    tree_size,
                    updated_at,
                }))
            }
        }
    }

    /// Upsert a cursor. Never decreases tree_size: monotonic progress
    /// means a stale worker can never roll back ingestion.
    pub fn set(
        &self,
        log_url: &str,
        kind: CursorKind,
        tree_size: u64,
        updated_at: u64,
    ) -> Result<(), CursorError> {
        if let Some(existing) = self.get(log_url)? {
            if existing.tree_size > tree_size && existing.kind == kind {
                return Ok(());
            }
        }
        self.conn.execute(
            "INSERT INTO cursors (log_url, kind, tree_size, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(log_url) DO UPDATE SET
                kind = excluded.kind,
                tree_size = excluded.tree_size,
                updated_at = excluded.updated_at",
            params![log_url, kind.as_str(), tree_size, updated_at],
        )?;
        Ok(())
    }

    pub fn all(&self) -> Result<Vec<Cursor>, CursorError> {
        let mut stmt = self
            .conn
            .prepare("SELECT log_url, kind, tree_size, updated_at FROM cursors ORDER BY log_url")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, u64>(2)?,
                row.get::<_, u64>(3)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (log_url, kind, tree_size, updated_at) = row?;
            if let Some(kind) = CursorKind::from_str(&kind) {
                out.push(Cursor {
                    log_url,
                    kind,
                    tree_size,
                    updated_at,
                });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_and_get_round_trip() {
        let store = CursorStore::open_in_memory().unwrap();

        assert!(store.get("https://log.example").unwrap().is_none());

        store
            .set("https://log.example", CursorKind::StaticCt, 100, 1000)
            .unwrap();
        assert_eq!(
            store.get("https://log.example").unwrap().unwrap(),
            Cursor {
                log_url: "https://log.example".into(),
                kind: CursorKind::StaticCt,
                tree_size: 100,
                updated_at: 1000,
            }
        );

        store
            .set("https://log.example", CursorKind::StaticCt, 250, 2000)
            .unwrap();
        assert_eq!(
            store.get("https://log.example").unwrap().unwrap().tree_size,
            250
        );
    }

    #[test]
    fn monotonic_guard_blocks_rollback() {
        let store = CursorStore::open_in_memory().unwrap();
        store
            .set("https://log.example", CursorKind::StaticCt, 500, 1000)
            .unwrap();
        store
            .set("https://log.example", CursorKind::StaticCt, 300, 2000)
            .unwrap();
        assert_eq!(
            store.get("https://log.example").unwrap().unwrap().tree_size,
            500
        );
    }

    #[test]
    fn all_returns_sorted_rows() {
        let store = CursorStore::open_in_memory().unwrap();
        store
            .set("https://b.example", CursorKind::StaticCt, 1, 1)
            .unwrap();
        store
            .set("https://a.example", CursorKind::Rfc6962, 2, 2)
            .unwrap();
        let all = store.all().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].log_url, "https://a.example");
        assert_eq!(all[1].log_url, "https://b.example");
    }

    #[test]
    fn persists_across_reopen() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = tmp.path().join("cursors.db");

        {
            let store = CursorStore::open(&db).unwrap();
            store
                .set("https://x.example", CursorKind::Rfc6962, 42, 7)
                .unwrap();
        }

        let reopened = CursorStore::open(&db).unwrap();
        assert_eq!(
            reopened
                .get("https://x.example")
                .unwrap()
                .unwrap()
                .tree_size,
            42
        );
    }
}
