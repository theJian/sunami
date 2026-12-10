use std::path::Path;
use std::sync::Mutex;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use sunami_proto::{DownloadState, StorageContext};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkRecord {
    pub id: i64,
    pub profile_id: String,
    pub url: String,
    pub title: String,
    pub tags: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisitRecord {
    pub url: String,
    pub title: String,
    pub visit_count: i64,
    pub last_visited_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRecord {
    pub id: String,
    pub context: StorageContext,
    pub source: Option<sunami_proto::BufferId>,
    pub url: String,
    pub save_path: String,
    pub total_bytes: Option<u64>,
    pub received_bytes: u64,
    pub state: DownloadState,
    pub started_at: i64,
}

/// Persistent SQLite storage (`WAL` mode) strictly excluding private contexts.
pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;

            CREATE TABLE IF NOT EXISTS profiles (
                id TEXT PRIMARY KEY,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS history_nodes (
                id INTEGER PRIMARY KEY,
                profile_id TEXT NOT NULL,
                buffer_session_id TEXT NOT NULL,
                parent_node_id INTEGER,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                visited_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS visits (
                id INTEGER PRIMARY KEY,
                profile_id TEXT NOT NULL,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                visit_count INTEGER NOT NULL DEFAULT 1,
                last_visited_at INTEGER NOT NULL,
                UNIQUE(profile_id, url)
            );

            CREATE TABLE IF NOT EXISTS bookmarks (
                id INTEGER PRIMARY KEY,
                profile_id TEXT NOT NULL,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                tags TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL,
                UNIQUE(profile_id, url)
            );

            CREATE TABLE IF NOT EXISTS downloads (
                id TEXT PRIMARY KEY,
                profile_id TEXT NOT NULL,
                url TEXT NOT NULL,
                save_path TEXT NOT NULL,
                total_bytes INTEGER,
                received_bytes INTEGER NOT NULL,
                state TEXT NOT NULL,
                started_at INTEGER NOT NULL
            );
            "#,
        )?;
        let tx = conn.transaction()?;
        let legacy: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('permissions') WHERE name='origin')
             AND NOT EXISTS(SELECT 1 FROM pragma_table_info('permissions') WHERE name='embedder')",
            [], |row| row.get(0),
        )?;
        if legacy {
            tx.execute_batch("ALTER TABLE permissions RENAME TO permissions_legacy")?;
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS permissions (
                profile_id TEXT NOT NULL,
                origin TEXT NOT NULL,
                embedder TEXT NOT NULL,
                permission TEXT NOT NULL,
                decision TEXT NOT NULL,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY(profile_id, origin, embedder, permission)
            );")?;
        if legacy {
            tx.execute_batch("INSERT INTO permissions (profile_id, origin, embedder, permission, decision, updated_at)
                SELECT profile_id, origin, origin, permission, decision, updated_at FROM permissions_legacy;
                DROP TABLE permissions_legacy")?;
        }
        tx.commit()?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn ensure_profile(&self, profile_id: &str, now: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO profiles (id, created_at) VALUES (?1, ?2)",
            params![profile_id, now],
        )?;
        Ok(())
    }

    /// Records a visit and history node only when `context` is persistent.
    pub fn record_visit(
        &self,
        context: &StorageContext,
        buffer_session_id: &str,
        parent_node_id: Option<i64>,
        url: &str,
        title: &str,
        now: i64,
    ) -> Result<()> {
        let Some(profile_id) = context.profile_id() else {
            return Ok(());
        };
        if url.is_empty() || url == "about:blank" {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO profiles (id, created_at) VALUES (?1, ?2)",
            params![profile_id, now],
        )?;
        conn.execute(
            "INSERT INTO history_nodes (profile_id, buffer_session_id, parent_node_id, url, title, visited_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![profile_id, buffer_session_id, parent_node_id, url, title, now],
        )?;
        conn.execute(
            "INSERT INTO visits (profile_id, url, title, visit_count, last_visited_at)
             VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(profile_id, url) DO UPDATE SET
               title = CASE WHEN excluded.title != '' THEN excluded.title ELSE visits.title END,
               visit_count = visits.visit_count + 1,
               last_visited_at = excluded.last_visited_at",
            params![profile_id, url, title, now],
        )?;
        Ok(())
    }

    pub fn update_visit_title(
        &self,
        context: &StorageContext,
        url: &str,
        title: &str,
    ) -> Result<()> {
        let Some(profile_id) = context.profile_id() else {
            return Ok(());
        };
        if title.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE visits SET title = ?3 WHERE profile_id = ?1 AND url = ?2",
            params![profile_id, url, title],
        )?;
        Ok(())
    }

    pub fn recent_visits(&self, profile_id: &str, limit: usize) -> Result<Vec<VisitRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT url, title, visit_count, last_visited_at
             FROM visits
             WHERE profile_id = ?1
             ORDER BY last_visited_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![profile_id, limit as i64], |r| {
            Ok(VisitRecord {
                url: r.get(0)?,
                title: r.get(1)?,
                visit_count: r.get(2)?,
                last_visited_at: r.get(3)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn add_bookmark(
        &self,
        profile_id: &str,
        url: &str,
        title: &str,
        tags: &str,
        now: i64,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO bookmarks (profile_id, url, title, tags, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(profile_id, url) DO UPDATE SET
               title = excluded.title,
               tags = excluded.tags",
            params![profile_id, url, title, tags, now],
        )?;
        Ok(())
    }

    pub fn delete_bookmark(&self, profile_id: &str, url: &str) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count = conn.execute(
            "DELETE FROM bookmarks WHERE profile_id = ?1 AND url = ?2",
            params![profile_id, url],
        )?;
        Ok(count)
    }

    pub fn list_bookmarks(&self, profile_id: &str) -> Result<Vec<BookmarkRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, profile_id, url, title, tags, created_at
             FROM bookmarks
             WHERE profile_id = ?1
             ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![profile_id], |r| {
            Ok(BookmarkRecord {
                id: r.get(0)?,
                profile_id: r.get(1)?,
                url: r.get(2)?,
                title: r.get(3)?,
                tags: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn allowed_permissions(&self, ctx: &StorageContext) -> Result<Vec<(String, String, String)>> {
        let Some(profile) = ctx.profile_id() else { return Ok(Vec::new()) };
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT origin, embedder, permission FROM permissions
            WHERE profile_id = ?1 AND decision = 'allow'")?;
        Ok(stmt.query_map([profile], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_permission(
        &self,
        context: &StorageContext,
        origin: &str,
        embedder: &str,
        permission: &str,
    ) -> Result<Option<bool>> {
        let Some(profile_id) = context.profile_id() else {
            return Ok(None);
        };
        let conn = self.conn.lock().unwrap();
        let decision: Option<String> = conn
            .query_row(
                "SELECT decision FROM permissions
                 WHERE profile_id = ?1 AND origin = ?2 AND embedder = ?3 AND permission = ?4",
                params![profile_id, origin, embedder, permission],
                |r| r.get(0),
            )
            .optional()?;
        Ok(decision.map(|d| d == "allow"))
    }

    pub fn set_permission(
        &self,
        context: &StorageContext,
        origin: &str,
        embedder: &str,
        permission: &str,
        allow: bool,
        now: i64,
    ) -> Result<()> {
        let Some(profile_id) = context.profile_id() else {
            return Ok(());
        };
        let decision = if allow { "allow" } else { "deny" };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO permissions (profile_id, origin, embedder, permission, decision, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(profile_id, origin, embedder, permission) DO UPDATE SET
               decision = excluded.decision,
               updated_at = excluded.updated_at",
            params![profile_id, origin, embedder, permission, decision, now],
        )?;
        Ok(())
    }

    pub fn upsert_download(&self, rec: &DownloadRecord) -> Result<()> {
        let Some(profile) = rec.context.profile_id() else { return Ok(()); };
        let state_str = match rec.state {
            DownloadState::InProgress => "in_progress",
            DownloadState::Completed => "completed",
            DownloadState::Cancelled => "cancelled",
            DownloadState::Interrupted => "interrupted",
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO downloads (id, profile_id, url, save_path, total_bytes, received_bytes, state, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
               total_bytes = excluded.total_bytes,
               received_bytes = excluded.received_bytes,
               state = excluded.state",
            params![
                rec.id,
                profile,
                rec.url,
                rec.save_path,
                rec.total_bytes.map(|v| v as i64),
                rec.received_bytes as i64,
                state_str,
                rec.started_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_downloads(&self) -> Result<Vec<DownloadRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, profile_id, url, save_path, total_bytes, received_bytes, state, started_at
             FROM downloads
             ORDER BY started_at DESC
             LIMIT 100",
        )?;
        let rows = stmt.query_map([], |r| {
            let state_raw: String = r.get(6)?;
            let state = match state_raw.as_str() {
                "completed" => DownloadState::Completed,
                "cancelled" => DownloadState::Cancelled,
                "interrupted" => DownloadState::Interrupted,
                _ => DownloadState::InProgress,
            };
            let total: Option<i64> = r.get(4)?;
            Ok(DownloadRecord {
                id: r.get(0)?,
                context: StorageContext::Profile { name: r.get(1)? },
                source: None,
                url: r.get(2)?,
                save_path: r.get(3)?,
                total_bytes: total.map(|v| v.max(0) as u64),
                received_bytes: r.get::<_, i64>(5)?.max(0) as u64,
                state,
                started_at: r.get(7)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }
}
