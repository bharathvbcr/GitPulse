//! Compact coverage baseline snapshots stored in `.devcouncil/ledger.sqlite`.
//!
//! Each snapshot records the commit SHA, overall line totals/percentage,
//! per-language rollups, artifact count, staleness count, and truncation flag
//! from a local coverage scan or run. Read paths are strictly read-only and
//! tolerate older or absent ledgers without creating or migrating the database.

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::analyzer::coverage::CoverageReport;

use super::{
    canonical_repo, has_table, ids, ledger_path, open_readonly, with_conn, write_tx, LedgerError,
};

/// Per-language totals persisted inside a [`CoverageSnapshotRecord`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageLanguageSnapshot {
    pub language: String,
    pub files: usize,
    pub lines_found: usize,
    pub lines_hit: usize,
    pub percentage: f64,
}

/// Compact local coverage baseline persisted in the repository ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageSnapshotRecord {
    pub commit_sha: String,
    pub overall_found: usize,
    pub overall_hit: usize,
    pub overall_percentage: f64,
    pub languages: Vec<CoverageLanguageSnapshot>,
    pub artifacts_count: usize,
    pub stale_files: usize,
    pub truncated: bool,
    pub recorded_at: String,
}

/// Persists a compact coverage snapshot for `(repo_path, commit_sha)` in the
/// repository's local ledger.
pub fn record_snapshot(
    repo_path: &str,
    commit_sha: &str,
    report: &CoverageReport,
) -> Result<CoverageSnapshotRecord, LedgerError> {
    let canon = canonical_repo(repo_path);
    let now = ids::iso8601_utc(ids::now_millis());
    let languages: Vec<CoverageLanguageSnapshot> = report
        .languages
        .iter()
        .map(|l| CoverageLanguageSnapshot {
            language: l.language.clone(),
            files: l.files,
            lines_found: l.lines_found,
            lines_hit: l.lines_hit,
            percentage: l.percentage,
        })
        .collect();
    let languages_json = serde_json::to_string(&languages).map_err(|e| {
        LedgerError::new(
            "serialize_failed",
            format!("serialize coverage languages: {e}"),
        )
    })?;
    let artifacts_count = report.artifacts.iter().filter(|a| !a.skipped).count();
    let stale_files: usize = report.artifacts.iter().map(|a| a.stale_files).sum();
    let record = CoverageSnapshotRecord {
        commit_sha: commit_sha.to_string(),
        overall_found: report.overall.lines_found,
        overall_hit: report.overall.lines_hit,
        overall_percentage: report.overall.percentage,
        languages,
        artifacts_count,
        stale_files,
        truncated: report.truncated,
        recorded_at: now,
    };

    with_conn(&canon, |conn| {
        let tx = write_tx(conn).map_err(|e| {
            LedgerError::new("tx_failed", format!("begin coverage_snapshot tx: {e}"))
        })?;
        tx.execute(
            "INSERT INTO coverage_snapshots (
               repo_path, commit_sha, overall_found, overall_hit, overall_percentage,
               languages_json, artifacts_count, stale_files, truncated, recorded_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                canon,
                record.commit_sha,
                record.overall_found as i64,
                record.overall_hit as i64,
                record.overall_percentage,
                languages_json,
                record.artifacts_count as i64,
                record.stale_files as i64,
                i64::from(record.truncated),
                record.recorded_at,
            ],
        )
        .map_err(|e| {
            LedgerError::new("insert_failed", format!("coverage_snapshots insert: {e}"))
        })?;
        tx.commit().map_err(|e| {
            LedgerError::new("commit_failed", format!("coverage_snapshots commit: {e}"))
        })
    })?;

    Ok(record)
}

fn row_to_snapshot(row: &rusqlite::Row<'_>) -> rusqlite::Result<CoverageSnapshotRecord> {
    let commit_sha: String = row.get(0)?;
    let overall_found: i64 = row.get(1)?;
    let overall_hit: i64 = row.get(2)?;
    let overall_percentage: f64 = row.get(3)?;
    let languages_json: String = row.get(4)?;
    let artifacts_count: i64 = row.get(5)?;
    let stale_files: i64 = row.get(6)?;
    let truncated: i64 = row.get(7)?;
    let recorded_at: String = row.get(8)?;
    let languages: Vec<CoverageLanguageSnapshot> =
        serde_json::from_str(&languages_json).unwrap_or_default();
    Ok(CoverageSnapshotRecord {
        commit_sha,
        overall_found: usize::try_from(overall_found.max(0)).unwrap_or(0),
        overall_hit: usize::try_from(overall_hit.max(0)).unwrap_or(0),
        overall_percentage,
        languages,
        artifacts_count: usize::try_from(artifacts_count.max(0)).unwrap_or(0),
        stale_files: usize::try_from(stale_files.max(0)).unwrap_or(0),
        truncated: truncated != 0,
        recorded_at,
    })
}

/// Returns the most recent coverage snapshot stored for `repo_path`, without
/// creating or migrating the ledger database.
pub fn latest_snapshot_readonly(
    repo_path: &str,
) -> Result<Option<CoverageSnapshotRecord>, LedgerError> {
    let canon = canonical_repo(repo_path);
    let Some(conn) = open_readonly(&ledger_path(&canon))? else {
        return Ok(None);
    };
    if !has_table(&conn, "coverage_snapshots")? {
        return Ok(None);
    }
    conn.query_row(
        "SELECT commit_sha, overall_found, overall_hit, overall_percentage,
                languages_json, artifacts_count, stale_files, truncated, recorded_at
         FROM coverage_snapshots
         WHERE repo_path = ?1
         ORDER BY id DESC
         LIMIT 1",
        params![canon],
        row_to_snapshot,
    )
    .optional()
    .map_err(|e| LedgerError::new("query_failed", format!("coverage_snapshots latest: {e}")))
}

/// Returns the most recent coverage snapshot stored for `(repo_path, commit_sha)`,
/// without creating or migrating the ledger database.
pub fn snapshot_for_commit_readonly(
    repo_path: &str,
    commit_sha: &str,
) -> Result<Option<CoverageSnapshotRecord>, LedgerError> {
    let canon = canonical_repo(repo_path);
    let Some(conn) = open_readonly(&ledger_path(&canon))? else {
        return Ok(None);
    };
    if !has_table(&conn, "coverage_snapshots")? {
        return Ok(None);
    }
    conn.query_row(
        "SELECT commit_sha, overall_found, overall_hit, overall_percentage,
                languages_json, artifacts_count, stale_files, truncated, recorded_at
         FROM coverage_snapshots
         WHERE repo_path = ?1 AND commit_sha = ?2
         ORDER BY id DESC
         LIMIT 1",
        params![canon, commit_sha],
        row_to_snapshot,
    )
    .optional()
    .map_err(|e| LedgerError::new("query_failed", format!("coverage_snapshots by commit: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::coverage::{CoverageArtifact, CoverageLanguageSplit, CoverageTotals};

    fn sample_report(found: usize, hit: usize, pct: f64, stale_files: usize) -> CoverageReport {
        CoverageReport {
            families: Vec::new(),
            languages: vec![CoverageLanguageSplit {
                language: "Rust".into(),
                color_hex: "#dea584".into(),
                files: 2,
                lines_found: found,
                lines_hit: hit,
                percentage: pct,
            }],
            artifacts: vec![CoverageArtifact {
                path: "lcov.info".into(),
                format: "lcov".into(),
                family: "rust".into(),
                skipped: false,
                skip_reason: None,
                totals: CoverageTotals {
                    lines_found: found,
                    lines_hit: hit,
                    percentage: pct,
                },
                stale_files,
                unresolved_files: 0,
                lines_past_eof: 0,
            }],
            files: Vec::new(),
            overall: CoverageTotals {
                lines_found: found,
                lines_hit: hit,
                percentage: pct,
            },
            truncated: false,
            limit_notices: Vec::new(),
            go_modules: Vec::new(),
            go_modules_partial: false,
        }
    }

    #[test]
    fn readonly_returns_none_when_ledger_absent_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        assert_eq!(latest_snapshot_readonly(repo).unwrap(), None);
        assert_eq!(
            snapshot_for_commit_readonly(repo, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap(),
            None
        );
        assert!(
            !dir.path().join(".devcouncil/ledger.sqlite").exists(),
            "readonly lookup must never create ledger.sqlite"
        );
    }

    #[test]
    fn snapshot_round_trips_for_commit_and_latest() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        let sha1 = "1111111111111111111111111111111111111111";
        let sha2 = "2222222222222222222222222222222222222222";

        let first = record_snapshot(repo, sha1, &sample_report(100, 80, 80.0, 1)).unwrap();
        let second = record_snapshot(repo, sha2, &sample_report(100, 85, 85.0, 0)).unwrap();

        assert_eq!(first.overall_percentage, 80.0);
        assert_eq!(first.stale_files, 1);
        assert_eq!(second.overall_percentage, 85.0);

        let latest = latest_snapshot_readonly(repo).unwrap().expect("latest");
        assert_eq!(latest.commit_sha, sha2);
        assert_eq!(latest.overall_percentage, 85.0);
        assert_eq!(latest.languages.len(), 1);
        assert_eq!(latest.languages[0].language, "Rust");

        let by_sha1 = snapshot_for_commit_readonly(repo, sha1)
            .unwrap()
            .expect("sha1");
        assert_eq!(by_sha1.commit_sha, sha1);
        assert_eq!(by_sha1.overall_percentage, 80.0);
        assert_eq!(by_sha1.stale_files, 1);
    }
}
