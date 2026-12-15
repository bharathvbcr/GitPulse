//! SQLite-backed persistence for pending PR/MR inline review drafts.
//!
//! Drafts are stored in the bundled `rusqlite` database keyed by
//! `(repo_path, forge_kind, pr_number, head_oid)` so they survive app restarts
//! and branch switches. When a PR's head advances (`current_head_oid != head_oid`),
//! drafts are flagged `is_stale = true` so the reviewer is warned before submission.
//!
//! Local agent review notes (`src/lib/diff/reviewComments.ts`) are intentionally
//! kept out of this table so local agent prompts are never published to a forge.

use super::{ForgeKind, ForgeReviewSide};
use crate::engine::sqlite_wal::enter_wal;
use crate::ipc_error::CommandError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const WAL_PATIENCE: Duration = Duration::from_secs(5);
const MAX_DRAFT_BODY_BYTES: usize = 32 * 1024;
const MAX_DRAFT_PATH_BYTES: usize = 1024;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS pr_review_drafts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_path TEXT NOT NULL,
    forge_kind TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_oid TEXT NOT NULL,
    file_path TEXT NOT NULL,
    start_line INTEGER,
    end_line INTEGER NOT NULL,
    side TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pr_review_drafts_lookup
    ON pr_review_drafts (repo_path, forge_kind, pr_number);
"#;

/// Input for creating or updating a persisted inline review draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavePrReviewDraftInput {
    pub id: Option<i64>,
    pub repo_path: String,
    pub forge_kind: ForgeKind,
    pub pr_number: u64,
    pub head_oid: String,
    pub file_path: String,
    pub start_line: Option<u32>,
    pub end_line: u32,
    pub side: ForgeReviewSide,
    pub body: String,
}

/// One persisted inline review draft row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewDraft {
    pub id: i64,
    pub repo_path: String,
    pub forge_kind: ForgeKind,
    pub pr_number: u64,
    pub head_oid: String,
    pub file_path: String,
    pub start_line: Option<u32>,
    pub end_line: u32,
    pub side: ForgeReviewSide,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    /// True when the PR's current `head_oid` differs from the draft's pinned `head_oid`.
    pub is_stale: bool,
}

/// Listing of pending drafts for one PR, with aggregate stale-head count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReviewDraftList {
    pub drafts: Vec<PrReviewDraft>,
    pub stale_count: usize,
    pub current_head_oid: Option<String>,
}

/// Handle to the local SQLite `pr_review_drafts` store.
pub struct ReviewDraftStore {
    conn: Connection,
}

impl ReviewDraftStore {
    /// Opens (and initializes if needed) the default per-user `pr_review_drafts.db`.
    pub fn open_default() -> Result<Self, CommandError> {
        let path = default_drafts_db_path()?;
        Self::open(&path)
    }

    /// Opens (and initializes if needed) a `pr_review_drafts` database at `path`.
    pub fn open(path: &Path) -> Result<Self, CommandError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                CommandError::from(format!(
                    "Cannot create review drafts directory {}: {e}",
                    parent.display()
                ))
            })?;
        }
        let conn = Connection::open(path).map_err(|e| {
            CommandError::from(format!(
                "Cannot open review drafts database {}: {e}",
                path.display()
            ))
        })?;
        let _ = enter_wal(&conn, WAL_PATIENCE);
        conn.execute_batch(SCHEMA_SQL).map_err(|e| {
            CommandError::from(format!("Failed initializing pr_review_drafts table: {e}"))
        })?;
        Ok(Self { conn })
    }

    /// Inserts a new draft or updates an existing draft when `input.id` is `Some`.
    pub fn save_draft(
        &self,
        input: &SavePrReviewDraftInput,
    ) -> Result<PrReviewDraft, CommandError> {
        validate_draft_input(input)?;
        let now = now_unix_iso_string();
        let kind_str = forge_kind_to_db(input.forge_kind);
        let side_str = review_side_to_db(input.side);

        if let Some(existing_id) = input.id {
            let changed = self
                .conn
                .execute(
                    "UPDATE pr_review_drafts
                     SET head_oid = ?1, file_path = ?2, start_line = ?3, end_line = ?4,
                         side = ?5, body = ?6, updated_at = ?7
                     WHERE id = ?8 AND repo_path = ?9 AND forge_kind = ?10 AND pr_number = ?11",
                    params![
                        input.head_oid.trim(),
                        input.file_path.trim(),
                        input.start_line.map(i64::from),
                        i64::from(input.end_line),
                        side_str,
                        input.body.trim(),
                        now,
                        existing_id,
                        input.repo_path.trim(),
                        kind_str,
                        input.pr_number as i64,
                    ],
                )
                .map_err(|e| CommandError::from(format!("Failed updating review draft: {e}")))?;
            if changed == 0 {
                return Err(CommandError::from(format!(
                    "Review draft #{existing_id} not found"
                )));
            }
            return self
                .get_draft(existing_id, Some(input.head_oid.trim()))?
                .ok_or_else(|| CommandError::from("Updated review draft disappeared"));
        }

        self.conn
            .execute(
                "INSERT INTO pr_review_drafts (
                    repo_path, forge_kind, pr_number, head_oid, file_path,
                    start_line, end_line, side, body, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    input.repo_path.trim(),
                    kind_str,
                    input.pr_number as i64,
                    input.head_oid.trim(),
                    input.file_path.trim(),
                    input.start_line.map(i64::from),
                    i64::from(input.end_line),
                    side_str,
                    input.body.trim(),
                    now,
                    now,
                ],
            )
            .map_err(|e| CommandError::from(format!("Failed inserting review draft: {e}")))?;

        let id = self.conn.last_insert_rowid();
        self.get_draft(id, Some(input.head_oid.trim()))?
            .ok_or_else(|| CommandError::from("Inserted review draft disappeared"))
    }

    /// Reads one draft by primary key.
    pub fn get_draft(
        &self,
        id: i64,
        current_head_oid: Option<&str>,
    ) -> Result<Option<PrReviewDraft>, CommandError> {
        let current = current_head_oid
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self.conn
            .query_row(
                "SELECT id, repo_path, forge_kind, pr_number, head_oid, file_path,
                        start_line, end_line, side, body, created_at, updated_at
                 FROM pr_review_drafts WHERE id = ?1",
                params![id],
                |row| row_to_draft(row, current.as_deref()),
            )
            .optional()
            .map_err(|e| CommandError::from(format!("Failed reading review draft: {e}")))
    }

    /// Lists all pending drafts for `(repo_path, forge_kind, pr_number)` and marks any
    /// draft whose `head_oid` differs from `current_head_oid` as stale.
    pub fn list_drafts(
        &self,
        repo_path: &str,
        forge_kind: ForgeKind,
        pr_number: u64,
        current_head_oid: Option<&str>,
    ) -> Result<PrReviewDraftList, CommandError> {
        let current = current_head_oid
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, repo_path, forge_kind, pr_number, head_oid, file_path,
                        start_line, end_line, side, body, created_at, updated_at
                 FROM pr_review_drafts
                 WHERE repo_path = ?1 AND forge_kind = ?2 AND pr_number = ?3
                 ORDER BY file_path ASC, end_line ASC, id ASC",
            )
            .map_err(|e| CommandError::from(format!("Failed preparing draft query: {e}")))?;

        let rows = stmt
            .query_map(
                params![
                    repo_path.trim(),
                    forge_kind_to_db(forge_kind),
                    pr_number as i64
                ],
                |row| row_to_draft(row, current.as_deref()),
            )
            .map_err(|e| CommandError::from(format!("Failed listing review drafts: {e}")))?;

        let mut drafts = Vec::new();
        for item in rows {
            drafts.push(
                item.map_err(|e| CommandError::from(format!("Failed decoding draft row: {e}")))?,
            );
        }
        let stale_count = drafts.iter().filter(|d| d.is_stale).count();
        Ok(PrReviewDraftList {
            drafts,
            stale_count,
            current_head_oid: current,
        })
    }

    /// Deletes one draft by ID. Returns `true` if a row was removed.
    pub fn delete_draft(&self, id: i64) -> Result<bool, CommandError> {
        let deleted = self
            .conn
            .execute("DELETE FROM pr_review_drafts WHERE id = ?1", params![id])
            .map_err(|e| CommandError::from(format!("Failed deleting review draft: {e}")))?;
        Ok(deleted > 0)
    }

    /// Removes all pending drafts for `(repo_path, forge_kind, pr_number)` after atomic submission.
    pub fn clear_pr_drafts(
        &self,
        repo_path: &str,
        forge_kind: ForgeKind,
        pr_number: u64,
    ) -> Result<usize, CommandError> {
        let deleted = self
            .conn
            .execute(
                "DELETE FROM pr_review_drafts WHERE repo_path = ?1 AND forge_kind = ?2 AND pr_number = ?3",
                params![
                    repo_path.trim(),
                    forge_kind_to_db(forge_kind),
                    pr_number as i64
                ],
            )
            .map_err(|e| CommandError::from(format!("Failed clearing review drafts: {e}")))?;
        Ok(deleted)
    }
}

fn validate_draft_input(input: &SavePrReviewDraftInput) -> Result<(), CommandError> {
    if input.repo_path.trim().is_empty() {
        return Err(CommandError::from(
            "Repository path is required for review draft",
        ));
    }
    if input.pr_number == 0 {
        return Err(CommandError::from(
            "Pull request number must be greater than zero",
        ));
    }
    let file_path = input.file_path.trim();
    if file_path.is_empty() || file_path.len() > MAX_DRAFT_PATH_BYTES {
        return Err(CommandError::from("Draft file path is empty or too long"));
    }
    if input.end_line == 0 {
        return Err(CommandError::from(
            "Draft end line must be greater than zero",
        ));
    }
    if let Some(start) = input.start_line {
        if start == 0 || start > input.end_line {
            return Err(CommandError::from(
                "Draft start line must be between 1 and end line",
            ));
        }
    }
    let body = input.body.trim();
    if body.is_empty() || body.len() > MAX_DRAFT_BODY_BYTES {
        return Err(CommandError::from(
            "Draft comment body is empty or too long",
        ));
    }
    Ok(())
}

fn row_to_draft(
    row: &rusqlite::Row<'_>,
    current_head_oid: Option<&str>,
) -> rusqlite::Result<PrReviewDraft> {
    let forge_kind_raw: String = row.get(2)?;
    let side_raw: String = row.get(8)?;
    let head_oid: String = row.get(4)?;
    let start_line: Option<i64> = row.get(6)?;
    let end_line: i64 = row.get(7)?;
    let is_stale = current_head_oid.is_some_and(|cur| !cur.is_empty() && cur != head_oid);

    Ok(PrReviewDraft {
        id: row.get(0)?,
        repo_path: row.get(1)?,
        forge_kind: forge_kind_from_db(&forge_kind_raw),
        pr_number: row.get::<_, i64>(3)?.max(0) as u64,
        head_oid,
        file_path: row.get(5)?,
        start_line: start_line.and_then(|v| u32::try_from(v).ok()),
        end_line: u32::try_from(end_line).unwrap_or(1),
        side: review_side_from_db(&side_raw),
        body: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
        is_stale,
    })
}

fn forge_kind_to_db(kind: ForgeKind) -> &'static str {
    match kind {
        ForgeKind::GitHub => "git_hub",
        ForgeKind::GitLab => "git_lab",
        ForgeKind::Bitbucket => "bitbucket",
    }
}

fn forge_kind_from_db(raw: &str) -> ForgeKind {
    match raw {
        "git_lab" => ForgeKind::GitLab,
        "bitbucket" => ForgeKind::Bitbucket,
        _ => ForgeKind::GitHub,
    }
}

fn review_side_to_db(side: ForgeReviewSide) -> &'static str {
    match side {
        ForgeReviewSide::Left => "left",
        ForgeReviewSide::Right => "right",
    }
}

fn review_side_from_db(raw: &str) -> ForgeReviewSide {
    match raw {
        "left" => ForgeReviewSide::Left,
        _ => ForgeReviewSide::Right,
    }
}

fn now_unix_iso_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

fn default_drafts_db_path() -> Result<PathBuf, CommandError> {
    if let Ok(override_path) = std::env::var("WAYLODE_REVIEW_DRAFTS_DB") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            CommandError::from("Cannot locate home directory for review drafts store")
        })?;
    Ok(home.join(".waylode").join("pr_review_drafts.db"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "waylode-drafts-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("pr_review_drafts.db")
    }

    #[test]
    fn persists_drafts_across_reopen_and_flags_stale_head_oid() {
        let db = temp_db_path("persist-stale");
        let head_v1 = "1111111111111111111111111111111111111111";
        let head_v2 = "2222222222222222222222222222222222222222";

        {
            let store = ReviewDraftStore::open(&db).unwrap();
            let saved = store
                .save_draft(&SavePrReviewDraftInput {
                    id: None,
                    repo_path: "/repos/waylode".to_string(),
                    forge_kind: ForgeKind::GitHub,
                    pr_number: 42,
                    head_oid: head_v1.to_string(),
                    file_path: "src/main.rs".to_string(),
                    start_line: Some(10),
                    end_line: 12,
                    side: ForgeReviewSide::Right,
                    body: "Use saturating_add here.".to_string(),
                })
                .unwrap();
            assert!(!saved.is_stale);
            assert_eq!(saved.pr_number, 42);
        }

        // Simulate app restart by opening a brand-new connection
        let reopened = ReviewDraftStore::open(&db).unwrap();
        let fresh = reopened
            .list_drafts("/repos/waylode", ForgeKind::GitHub, 42, Some(head_v1))
            .unwrap();
        assert_eq!(fresh.drafts.len(), 1);
        assert_eq!(fresh.stale_count, 0);
        assert!(!fresh.drafts[0].is_stale);

        // PR head advances -> draft is flagged stale
        let stale = reopened
            .list_drafts("/repos/waylode", ForgeKind::GitHub, 42, Some(head_v2))
            .unwrap();
        assert_eq!(stale.drafts.len(), 1);
        assert_eq!(stale.stale_count, 1);
        assert!(stale.drafts[0].is_stale);
        assert_eq!(stale.drafts[0].head_oid, head_v1);

        // Clearing drafts removes them atomically
        let cleared = reopened
            .clear_pr_drafts("/repos/waylode", ForgeKind::GitHub, 42)
            .unwrap();
        assert_eq!(cleared, 1);
        let empty = reopened
            .list_drafts("/repos/waylode", ForgeKind::GitHub, 42, Some(head_v2))
            .unwrap();
        assert!(empty.drafts.is_empty());

        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    #[test]
    fn supports_updating_and_deleting_individual_drafts_isolated_by_forge() {
        let db = temp_db_path("crud-isolation");
        let store = ReviewDraftStore::open(&db).unwrap();

        let d1 = store
            .save_draft(&SavePrReviewDraftInput {
                id: None,
                repo_path: "/repos/app".to_string(),
                forge_kind: ForgeKind::GitLab,
                pr_number: 9,
                head_oid: "aaaa".repeat(10),
                file_path: "lib.rs".to_string(),
                start_line: None,
                end_line: 25,
                side: ForgeReviewSide::Left,
                body: "Initial comment".to_string(),
            })
            .unwrap();

        let updated = store
            .save_draft(&SavePrReviewDraftInput {
                id: Some(d1.id),
                repo_path: "/repos/app".to_string(),
                forge_kind: ForgeKind::GitLab,
                pr_number: 9,
                head_oid: "aaaa".repeat(10),
                file_path: "lib.rs".to_string(),
                start_line: None,
                end_line: 25,
                side: ForgeReviewSide::Left,
                body: "Updated comment".to_string(),
            })
            .unwrap();
        assert_eq!(updated.id, d1.id);
        assert_eq!(updated.body, "Updated comment");

        // Different forge kind is isolated
        let gh_list = store
            .list_drafts("/repos/app", ForgeKind::GitHub, 9, None)
            .unwrap();
        assert!(gh_list.drafts.is_empty());

        assert!(store.delete_draft(d1.id).unwrap());
        assert!(!store.delete_draft(d1.id).unwrap());

        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }
}
