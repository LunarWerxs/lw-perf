//! Storage trait, SQLite schema, and optional `SqlitePerfStore`.

use crate::span::PerfSpan;

pub const MAX_RETAINED_SESSIONS: usize = 25;

pub const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS perf_spans (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    role TEXT NOT NULL,
    span TEXT NOT NULL,
    t_ms REAL NOT NULL,
    dur_ms REAL NOT NULL,
    rss_mb REAL NOT NULL,
    rss_delta_mb REAL NOT NULL DEFAULT 0,
    cpu_ms REAL NOT NULL,
    cycles INTEGER NOT NULL,
    tid INTEGER NOT NULL DEFAULT 0,
    detail TEXT NOT NULL,
    ts INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_perf_spans_role_ts ON perf_spans (role, ts DESC);
";

pub trait PerfStorage {
    fn record_spans(&self, rows: &[PerfSpan]) -> Result<(), String>;
    fn recent_spans(
        &self,
        role: Option<&str>,
        limit_sessions: usize,
    ) -> Result<Vec<PerfSpan>, String>;
}

#[cfg(feature = "sqlite")]
pub struct SqlitePerfStore {
    conn: rusqlite::Connection,
}

#[cfg(feature = "sqlite")]
impl SqlitePerfStore {
    pub fn open(db_path: &std::path::Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let conn = rusqlite::Connection::open(db_path).map_err(|e| e.to_string())?;
        conn.busy_timeout(std::time::Duration::from_millis(3000))
            .map_err(|e| e.to_string())?;
        conn.execute_batch("PRAGMA journal_mode = DELETE;")
            .map_err(|e| e.to_string())?;
        conn.execute_batch(SCHEMA_SQL).map_err(|e| e.to_string())?;
        // Idempotent upgrades for older schemas.
        let _ = conn.execute(
            "ALTER TABLE perf_spans ADD COLUMN rss_delta_mb REAL NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE perf_spans ADD COLUMN tid INTEGER NOT NULL DEFAULT 0",
            [],
        );
        Ok(Self { conn })
    }
}

#[cfg(feature = "sqlite")]
impl PerfStorage for SqlitePerfStore {
    fn record_spans(&self, rows: &[PerfSpan]) -> Result<(), String> {
        if rows.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO perf_spans (session_id, role, span, t_ms, dur_ms, rss_mb, rss_delta_mb, cpu_ms, cycles, tid, detail, ts)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                )
                .map_err(|e| e.to_string())?;
            for r in rows {
                stmt.execute(rusqlite::params![
                    r.session_id,
                    r.role,
                    r.span,
                    r.t_ms,
                    r.dur_ms,
                    r.rss_mb,
                    r.rss_delta_mb,
                    r.cpu_ms,
                    r.cycles as i64,
                    r.tid as i64,
                    r.detail,
                    r.ts,
                ])
                .map_err(|e| e.to_string())?;
            }
        }
        tx.execute(
            "DELETE FROM perf_spans WHERE session_id NOT IN (
                SELECT session_id FROM perf_spans
                GROUP BY session_id
                ORDER BY MAX(ts) DESC, MAX(id) DESC
                LIMIT ?1
            )",
            rusqlite::params![MAX_RETAINED_SESSIONS as i64],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    }

    fn recent_spans(
        &self,
        role: Option<&str>,
        limit_sessions: usize,
    ) -> Result<Vec<PerfSpan>, String> {
        let limit = limit_sessions.max(1) as i64;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<PerfSpan> {
            Ok(PerfSpan {
                session_id: row.get(0)?,
                role: row.get(1)?,
                span: row.get(2)?,
                t_ms: row.get(3)?,
                dur_ms: row.get(4)?,
                rss_mb: row.get(5)?,
                rss_delta_mb: row.get(6)?,
                cpu_ms: row.get(7)?,
                cycles: row.get::<_, i64>(8)?.max(0) as u64,
                tid: row.get::<_, i64>(9)?.max(0) as u64,
                detail: row.get(10)?,
                ts: row.get(11)?,
            })
        };

        let mut out = Vec::new();
        if let Some(r) = role {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT session_id, role, span, t_ms, dur_ms, rss_mb, rss_delta_mb, cpu_ms, cycles, tid, detail, ts
                     FROM perf_spans
                     WHERE session_id IN (
                         SELECT session_id FROM perf_spans
                         WHERE role = ?1
                         GROUP BY session_id
                         ORDER BY MAX(ts) DESC, MAX(id) DESC
                         LIMIT ?2
                     )
                     ORDER BY ts DESC, id ASC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params![r, limit], map_row)
                .map_err(|e| e.to_string())?;
            for row in rows {
                out.push(row.map_err(|e| e.to_string())?);
            }
        } else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT session_id, role, span, t_ms, dur_ms, rss_mb, rss_delta_mb, cpu_ms, cycles, tid, detail, ts
                     FROM perf_spans
                     WHERE session_id IN (
                         SELECT session_id FROM perf_spans
                         GROUP BY session_id
                         ORDER BY MAX(ts) DESC, MAX(id) DESC
                         LIMIT ?1
                     )
                     ORDER BY ts DESC, id ASC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params![limit], map_row)
                .map_err(|e| e.to_string())?;
            for row in rows {
                out.push(row.map_err(|e| e.to_string())?);
            }
        }
        Ok(out)
    }
}
