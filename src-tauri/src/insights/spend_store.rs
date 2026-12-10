//! Atomic user-level SQLite WAL store for real-time AI spend totals.
//!
//! Lives beside `spend-breakers.json` under the per-user config directory so
//! daily spend is enforced globally across every repository and every AI
//! provider with zero transcript ingestion lag.

use crate::insights::spend::TokenUsage;
use rusqlite::{params, Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SPEND_LIVE_DB_FILE: &str = "spend-live.sqlite";

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS daily_spend (
    day_utc TEXT PRIMARY KEY,
    cost_nano_usd INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_creation_tokens INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS session_spend (
    session_id TEXT PRIMARY KEY,
    day_utc TEXT NOT NULL,
    provider TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    repo_path TEXT NOT NULL DEFAULT '',
    cost_nano_usd INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_creation_tokens INTEGER NOT NULL DEFAULT 0,
    request_count INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_session_spend_day ON session_spend(day_utc);
"#;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveSessionRecord {
    pub session_id: String,
    pub day_utc: String,
    pub provider: String,
    pub model: String,
    pub repo_path: String,
    pub cost_nano_usd: u64,
    pub usage: TokenUsage,
    pub request_count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveSpendSnapshot {
    pub today_cost_nano_usd: u64,
    pub month_cost_nano_usd: u64,
    pub sessions: Vec<LiveSessionRecord>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpendTotals {
    pub daily_cost_nano_usd: u64,
    pub session_cost_nano_usd: u64,
}

#[derive(Debug, Clone)]
pub struct SpendStore {
    db_path: PathBuf,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn i64_to_u64(v: i64) -> u64 {
    if v <= 0 {
        0
    } else {
        v as u64
    }
}

fn u64_to_i64_sat(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

impl SpendStore {
    /// Opens (creating if needed) and verifies the user-level spend store
    /// beside `spend-breakers.json`. Fails closed if the directory or SQLite
    /// database cannot be opened or initialized.
    pub fn open_and_verify(config_dir: &Path) -> Result<Self, String> {
        let db_path = config_dir.join(SPEND_LIVE_DB_FILE);
        Self::open_at_path(&db_path)
    }

    pub fn open_at_path(db_path: &Path) -> Result<Self, String> {
        let dir = db_path
            .parent()
            .ok_or_else(|| format!("Invalid spend store path: {}", db_path.display()))?;
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Could not create spend store directory: {e}"))?;

        let store = Self {
            db_path: db_path.to_path_buf(),
        };
        let conn = store.connect()?;
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|e| format!("Could not initialize spend store schema: {e}"))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if let Ok(meta) = std::fs::symlink_metadata(db_path) {
                if meta.is_file() {
                    let _ = std::fs::set_permissions(db_path, std::fs::Permissions::from_mode(0o600));
                }
            }
        }

        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.db_path
    }

    fn connect(&self) -> Result<Connection, String> {
        // Refuse symlinks on the database path itself so a planted link cannot
        // redirect writes outside the user's config directory.
        if let Ok(meta) = std::fs::symlink_metadata(&self.db_path) {
            if meta.file_type().is_symlink() || meta.is_dir() {
                return Err(format!(
                    "Refusing to open spend store at non-regular path: {}",
                    self.db_path.display()
                ));
            }
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&self.db_path, flags)
            .map_err(|e| format!("Could not open spend store {}: {e}", self.db_path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| format!("Could not configure spend store timeout: {e}"))?;
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        Ok(conn)
    }

    /// Atomically increments daily (global across all repos) and per-session
    /// nano-USD and token totals inside a single `BEGIN IMMEDIATE` transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn record_usage(
        &self,
        day_utc: &str,
        session_id: &str,
        provider: &str,
        model: &str,
        repo_path: &str,
        usage: TokenUsage,
        cost_nano_usd: u64,
    ) -> Result<SpendTotals, String> {
        let mut conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("Could not begin spend transaction: {e}"))?;

        let ts = now_ms();
        let cost_i = u64_to_i64_sat(cost_nano_usd);
        let in_i = u64_to_i64_sat(usage.input);
        let out_i = u64_to_i64_sat(usage.output);
        let cr_i = u64_to_i64_sat(usage.cache_read);
        let cc_i = u64_to_i64_sat(usage.cache_creation);

        tx.execute(
            r#"
            INSERT INTO daily_spend (
                day_utc, cost_nano_usd, input_tokens, output_tokens,
                cache_read_tokens, cache_creation_tokens, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(day_utc) DO UPDATE SET
                cost_nano_usd = cost_nano_usd + excluded.cost_nano_usd,
                input_tokens = input_tokens + excluded.input_tokens,
                output_tokens = output_tokens + excluded.output_tokens,
                cache_read_tokens = cache_read_tokens + excluded.cache_read_tokens,
                cache_creation_tokens = cache_creation_tokens + excluded.cache_creation_tokens,
                updated_at_ms = excluded.updated_at_ms
            "#,
            params![day_utc, cost_i, in_i, out_i, cr_i, cc_i, ts],
        )
        .map_err(|e| format!("Could not update daily spend: {e}"))?;

        tx.execute(
            r#"
            INSERT INTO session_spend (
                session_id, day_utc, provider, model, repo_path,
                cost_nano_usd, input_tokens, output_tokens,
                cache_read_tokens, cache_creation_tokens, request_count, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11)
            ON CONFLICT(session_id) DO UPDATE SET
                day_utc = excluded.day_utc,
                provider = CASE WHEN excluded.provider != '' THEN excluded.provider ELSE session_spend.provider END,
                model = CASE WHEN excluded.model != '' THEN excluded.model ELSE session_spend.model END,
                repo_path = CASE WHEN excluded.repo_path != '' THEN excluded.repo_path ELSE session_spend.repo_path END,
                cost_nano_usd = cost_nano_usd + excluded.cost_nano_usd,
                input_tokens = input_tokens + excluded.input_tokens,
                output_tokens = output_tokens + excluded.output_tokens,
                cache_read_tokens = cache_read_tokens + excluded.cache_read_tokens,
                cache_creation_tokens = cache_creation_tokens + excluded.cache_creation_tokens,
                request_count = request_count + 1,
                updated_at_ms = excluded.updated_at_ms
            "#,
            params![
                session_id, day_utc, provider, model, repo_path, cost_i, in_i, out_i, cr_i, cc_i,
                ts
            ],
        )
        .map_err(|e| format!("Could not update session spend: {e}"))?;

        let daily_nano: i64 = tx
            .query_row(
                "SELECT cost_nano_usd FROM daily_spend WHERE day_utc = ?1",
                params![day_utc],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let session_nano: i64 = tx
            .query_row(
                "SELECT cost_nano_usd FROM session_spend WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .unwrap_or(0);

        tx.commit()
            .map_err(|e| format!("Could not commit spend transaction: {e}"))?;

        Ok(SpendTotals {
            daily_cost_nano_usd: i64_to_u64(daily_nano),
            session_cost_nano_usd: i64_to_u64(session_nano),
        })
    }

    /// Reads the current atomic daily and per-session nano-USD totals.
    pub fn read_totals(&self, day_utc: &str, session_id: &str) -> Result<SpendTotals, String> {
        let conn = self.connect()?;
        let daily_nano: i64 = match conn.query_row(
            "SELECT cost_nano_usd FROM daily_spend WHERE day_utc = ?1",
            params![day_utc],
            |row| row.get(0),
        ) {
            Ok(v) => v,
            Err(rusqlite::Error::QueryReturnedNoRows) => 0,
            Err(e) => return Err(format!("Could not read daily spend total: {e}")),
        };
        let session_nano: i64 = match conn.query_row(
            "SELECT cost_nano_usd FROM session_spend WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        ) {
            Ok(v) => v,
            Err(rusqlite::Error::QueryReturnedNoRows) => 0,
            Err(e) => return Err(format!("Could not read session spend total: {e}")),
        };
        Ok(SpendTotals {
            daily_cost_nano_usd: i64_to_u64(daily_nano),
            session_cost_nano_usd: i64_to_u64(session_nano),
        })
    }

    /// Reads a live snapshot of global daily spend, monthly spend (`YYYY-MM`),
    /// and all sessions recorded in that month for merging into `SpendSummary`.
    pub fn read_summary_snapshot(
        &self,
        day_utc: &str,
        period_ym: &str,
    ) -> Result<LiveSpendSnapshot, String> {
        let conn = self.connect()?;
        let today_cost_nano_usd: u64 = match conn.query_row(
            "SELECT cost_nano_usd FROM daily_spend WHERE day_utc = ?1",
            params![day_utc],
            |row| row.get::<_, i64>(0),
        ) {
            Ok(v) => i64_to_u64(v),
            Err(rusqlite::Error::QueryReturnedNoRows) => 0,
            Err(e) => return Err(format!("Could not read live daily spend: {e}")),
        };

        let period_like = format!("{period_ym}-%");
        let month_cost_nano_usd: u64 = match conn.query_row(
            "SELECT COALESCE(SUM(cost_nano_usd), 0) FROM daily_spend WHERE day_utc LIKE ?1",
            params![&period_like],
            |row| row.get::<_, i64>(0),
        ) {
            Ok(v) => i64_to_u64(v),
            Err(rusqlite::Error::QueryReturnedNoRows) => 0,
            Err(e) => return Err(format!("Could not read live monthly spend: {e}")),
        };

        let mut stmt = conn
            .prepare(
                r#"
                SELECT session_id, day_utc, provider, model, repo_path,
                       cost_nano_usd, input_tokens, output_tokens,
                       cache_read_tokens, cache_creation_tokens, request_count
                FROM session_spend
                WHERE day_utc LIKE ?1
                ORDER BY cost_nano_usd DESC, session_id ASC
                "#,
            )
            .map_err(|e| format!("Could not query live session spend: {e}"))?;

        let rows = stmt
            .query_map(params![&period_like], |row| {
                Ok(LiveSessionRecord {
                    session_id: row.get(0)?,
                    day_utc: row.get(1)?,
                    provider: row.get(2)?,
                    model: row.get(3)?,
                    repo_path: row.get(4)?,
                    cost_nano_usd: i64_to_u64(row.get(5)?),
                    usage: TokenUsage {
                        input: i64_to_u64(row.get(6)?),
                        output: i64_to_u64(row.get(7)?),
                        cache_read: i64_to_u64(row.get(8)?),
                        cache_creation: i64_to_u64(row.get(9)?),
                    },
                    request_count: i64_to_u64(row.get(10)?),
                })
            })
            .map_err(|e| format!("Could not iterate live session spend: {e}"))?;

        let mut sessions = Vec::new();
        for r in rows {
            if let Ok(rec) = r {
                sessions.push(rec);
            }
        }

        Ok(LiveSpendSnapshot {
            today_cost_nano_usd,
            month_cost_nano_usd,
            sessions,
        })
    }
}

/// Best-effort read of the live spend snapshot if the database already exists
/// in `config_dir` (never creates an empty database on pure read queries).
pub fn read_existing_snapshot(
    config_dir: &Path,
    day_utc: &str,
    period_ym: &str,
) -> Option<LiveSpendSnapshot> {
    let db_path = config_dir.join(SPEND_LIVE_DB_FILE);
    let meta = std::fs::symlink_metadata(&db_path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let store = SpendStore { db_path };
    store.read_summary_snapshot(day_utc, period_ym).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_daily_and_session_totals_accumulate_across_repos() {
        let dir = tempfile::tempdir().unwrap();
        let store = SpendStore::open_and_verify(dir.path()).unwrap();

        let t1 = store
            .record_usage(
                "2026-12-10",
                "sess-a",
                "anthropic",
                "claude-sonnet-4-6",
                "/repo-one",
                TokenUsage {
                    input: 1000,
                    output: 500,
                    cache_read: 200,
                    cache_creation: 0,
                },
                1_500_000_000,
            )
            .unwrap();
        assert_eq!(t1.daily_cost_nano_usd, 1_500_000_000);
        assert_eq!(t1.session_cost_nano_usd, 1_500_000_000);

        let t2 = store
            .record_usage(
                "2026-12-10",
                "sess-b",
                "openai",
                "gpt-4o",
                "/repo-two",
                TokenUsage {
                    input: 2000,
                    output: 1000,
                    cache_read: 0,
                    cache_creation: 0,
                },
                2_000_000_000,
            )
            .unwrap();
        assert_eq!(t2.daily_cost_nano_usd, 3_500_000_000);
        assert_eq!(t2.session_cost_nano_usd, 2_000_000_000);

        let totals_a = store.read_totals("2026-12-10", "sess-a").unwrap();
        assert_eq!(totals_a.daily_cost_nano_usd, 3_500_000_000);
        assert_eq!(totals_a.session_cost_nano_usd, 1_500_000_000);

        let snap = store.read_summary_snapshot("2026-12-10", "2026-12").unwrap();
        assert_eq!(snap.today_cost_nano_usd, 3_500_000_000);
        assert_eq!(snap.month_cost_nano_usd, 3_500_000_000);
        assert_eq!(snap.sessions.len(), 2);
    }

    #[test]
    fn open_fails_closed_when_db_path_is_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(SPEND_LIVE_DB_FILE)).unwrap();
        let err = SpendStore::open_and_verify(dir.path()).unwrap_err();
        assert!(err.contains("non-regular path"), "{err}");
    }
}
