//! In-process breaking-change engine backed by the shared `dc-breaking-check`
//! crate and the repository's local DevMap SQLite store.
//!
//! Eliminates `devmap` subprocess fan-out and the 16-file preview cap across
//! Waylode's worktree, merge-tree, land-queue, review-gate, and MCP surfaces,
//! while pinning [`SUPPORTED_STORE_SCHEMA`] so schema drift fails closed.

use std::path::Path;

use dc_breaking_check::{
    active_extractor_mode, check_buffers, check_range, BreakingCheckOptions, BreakingCheckReport,
    BreakingVerdict, DegradedReason,
};
use devmap_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    map_path, open_indexed_store_any, resolve_repo, rewrite_schema_mismatch, SUPPORTED_STORE_SCHEMA,
};
use crate::devmap::cli::{
    preview_path_eligible, PreviewFileResult, PreviewOutcome, PREVIEW_SKIP_NON_SOURCE,
};

/// Result of attempting to open the local DevMap store for in-process
/// breaking-change checks.
pub enum BreakingStoreState {
    /// Store opened and verified against [`SUPPORTED_STORE_SCHEMA`].
    Ready(Store),
    /// No DevMap database exists yet in this repository.
    Missing(String),
    /// Database exists, but schema version drifted or validation failed.
    /// Callers MUST fail closed and never silently pass or fall back.
    SchemaOrStoreError {
        reason: String,
        schema_mismatch: bool,
    },
}

/// Open the repository's DevMap store for breaking-change checks.
///
/// Prefers read-write opening on local stores so generation-keyed SQLite cache
/// entries (`breaking_file_decl_cache`, `breaking_range_verdict_cache`) persist
/// across repeated PR checks, and falls back to read-only (including stacked
/// worktree stores) when the database is read-only.
pub fn open_breaking_store(repo: &Path) -> BreakingStoreState {
    let db_path = map_path(repo);
    if db_path.exists() {
        let store = match Store::open(&db_path) {
            Ok(s) => s,
            Err(open_err) => {
                let raw = open_err.to_string();
                if let Some(friendly) = rewrite_schema_mismatch(&raw) {
                    return BreakingStoreState::SchemaOrStoreError {
                        reason: friendly,
                        schema_mismatch: true,
                    };
                }
                match Store::open_read_only(&db_path) {
                    Ok(ro) => ro,
                    Err(ro_err) => {
                        let ro_raw = ro_err.to_string();
                        if let Some(friendly) = rewrite_schema_mismatch(&ro_raw) {
                            return BreakingStoreState::SchemaOrStoreError {
                                reason: friendly,
                                schema_mismatch: true,
                            };
                        }
                        return BreakingStoreState::SchemaOrStoreError {
                            reason: format!("Failed to open devmap database: {ro_raw}"),
                            schema_mismatch: false,
                        };
                    }
                }
            }
        };
        if let Err(err) = store.validate_repo_root(repo) {
            return BreakingStoreState::SchemaOrStoreError {
                reason: err.to_string(),
                schema_mismatch: false,
            };
        }
        match store.schema_user_version() {
            Ok(ver) if ver != SUPPORTED_STORE_SCHEMA => {
                return BreakingStoreState::SchemaOrStoreError {
                    reason: format!(
                        "map built by devmap schema {ver}, this build reads {SUPPORTED_STORE_SCHEMA}"
                    ),
                    schema_mismatch: true,
                };
            }
            Err(err) => {
                return BreakingStoreState::SchemaOrStoreError {
                    reason: format!("Failed to read devmap schema version: {err}"),
                    schema_mismatch: true,
                };
            }
            Ok(_) => {}
        }
        match store.latest_generation_id() {
            Ok(Some(_)) => return BreakingStoreState::Ready(store),
            Ok(None) => {
                return BreakingStoreState::Missing(format!(
                    "No generation indexed in {}; the code map has not been built yet",
                    db_path.to_string_lossy()
                ));
            }
            Err(err) => {
                return BreakingStoreState::SchemaOrStoreError {
                    reason: format!("Failed to read devmap generation: {err}"),
                    schema_mismatch: false,
                };
            }
        }
    }

    match open_indexed_store_any(repo) {
        Ok(opened) => {
            let store = opened.into_store();
            match store.schema_user_version() {
                Ok(ver) if ver != SUPPORTED_STORE_SCHEMA => {
                    BreakingStoreState::SchemaOrStoreError {
                        reason: format!(
                            "map built by devmap schema {ver}, this build reads {SUPPORTED_STORE_SCHEMA}"
                        ),
                        schema_mismatch: true,
                    }
                }
                Err(err) => BreakingStoreState::SchemaOrStoreError {
                    reason: format!("Failed to read devmap schema version: {err}"),
                    schema_mismatch: true,
                },
                Ok(_) => BreakingStoreState::Ready(store),
            }
        }
        Err(reason) => {
            if reason.contains("map built by devmap schema ") {
                BreakingStoreState::SchemaOrStoreError {
                    reason,
                    schema_mismatch: true,
                }
            } else {
                BreakingStoreState::Missing(reason)
            }
        }
    }
}

/// Compact summary attached to PR worktrees, merge gates, and review verdicts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BreakingCheckSummary {
    pub verdict: BreakingVerdict,
    pub base_sha: String,
    pub head_sha: String,
    pub blocking_count: usize,
    pub broken_callers_count: usize,
    pub transitive_broken_callers_count: usize,
    pub updated_callers_count: usize,
    pub route_mismatches_count: usize,
    pub range_cache_hit: bool,
    pub files_evaluated: usize,
    pub file_cache_hits: usize,
    pub degraded_reason: Option<String>,
}

impl From<&BreakingCheckReport> for BreakingCheckSummary {
    fn from(rep: &BreakingCheckReport) -> Self {
        Self {
            verdict: rep.verdict,
            base_sha: rep.base_sha.clone(),
            head_sha: rep.head_sha.clone(),
            blocking_count: rep.blocking_count,
            broken_callers_count: rep.broken_callers_count,
            transitive_broken_callers_count: rep.transitive_broken_callers_count,
            updated_callers_count: rep.updated_callers_count,
            route_mismatches_count: rep.route_mismatches_count,
            range_cache_hit: rep.cache_stats.range_cache_hit,
            files_evaluated: rep.cache_stats.files_evaluated,
            file_cache_hits: rep.cache_stats.file_cache_hits,
            degraded_reason: rep.degraded.first().map(|d| d.message.clone()),
        }
    }
}

fn default_options() -> BreakingCheckOptions {
    BreakingCheckOptions {
        expected_schema_version: SUPPORTED_STORE_SCHEMA,
        ..BreakingCheckOptions::default()
    }
}

fn make_degraded(
    base_sha: &str,
    head_sha: &str,
    code: &str,
    message: String,
) -> BreakingCheckReport {
    BreakingCheckReport::degraded(
        base_sha,
        head_sha,
        None,
        DegradedReason {
            code: code.to_string(),
            path: None,
            message,
        },
        active_extractor_mode(),
    )
}

/// Evaluate breaking changes across an arbitrary git commit range
/// (`base_sha..head_sha`) in-process using the shared `dc-breaking-check` crate.
///
/// Fails closed (`BreakingVerdict::Degraded`) on schema drift, missing store,
/// or invalid repository paths.
pub fn check_breaking_range(
    repo_path: &str,
    base_sha: &str,
    head_sha: &str,
    opts: Option<BreakingCheckOptions>,
) -> BreakingCheckReport {
    let repo = match resolve_repo(repo_path) {
        Ok(p) => p,
        Err(err) => {
            return make_degraded(base_sha, head_sha, "git_diff_failed", err.into_message());
        }
    };
    let mut effective_opts = opts.unwrap_or_else(default_options);
    effective_opts.expected_schema_version = SUPPORTED_STORE_SCHEMA;
    match open_breaking_store(&repo) {
        BreakingStoreState::Ready(store) => {
            check_range(&repo, &store, base_sha, head_sha, &effective_opts)
        }
        BreakingStoreState::Missing(reason) => {
            make_degraded(base_sha, head_sha, "store_missing", reason)
        }
        BreakingStoreState::SchemaOrStoreError {
            reason,
            schema_mismatch,
        } => make_degraded(
            base_sha,
            head_sha,
            if schema_mismatch {
                "breaking_schema_mismatch"
            } else {
                "store_error"
            },
            reason,
        ),
    }
}

/// Evaluate in-memory buffer edits in-process with no 16-file cap and zero
/// `devmap` subprocess spawning.
pub fn check_breaking_buffers(
    repo_path: &str,
    buffers: &[(String, String)],
    opts: Option<BreakingCheckOptions>,
    cancel: impl FnMut() -> bool,
) -> (BreakingCheckReport, bool) {
    let repo = match resolve_repo(repo_path) {
        Ok(p) => p,
        Err(err) => {
            return (
                make_degraded("HEAD", "WORKTREE", "git_diff_failed", err.into_message()),
                false,
            );
        }
    };
    let mut effective_opts = opts.unwrap_or_else(default_options);
    effective_opts.expected_schema_version = SUPPORTED_STORE_SCHEMA;
    match open_breaking_store(&repo) {
        BreakingStoreState::Ready(store) => {
            check_buffers(&repo, &store, buffers, &effective_opts, cancel)
        }
        BreakingStoreState::Missing(reason) => (
            make_degraded("HEAD", "WORKTREE", "store_missing", reason),
            false,
        ),
        BreakingStoreState::SchemaOrStoreError {
            reason,
            schema_mismatch,
        } => (
            make_degraded(
                "HEAD",
                "WORKTREE",
                if schema_mismatch {
                    "breaking_schema_mismatch"
                } else {
                    "store_error"
                },
                reason,
            ),
            false,
        ),
    }
}

/// In-process replacement for `devmap::cli::preview_many`'s subprocess loop.
///
/// Returns `Some(PreviewOutcome)` when the local DevMap store is present (or
/// fails closed on schema drift), evaluating *all* eligible source files with
/// zero `devmap` subprocesses and no 16-file cap. Returns `None` only when no
/// local DevMap database exists yet so callers can fall back to the legacy
/// CLI probe if configured.
pub fn preview_many_in_process(
    repo_path: &str,
    files: &[(String, String)],
    cancel: impl FnMut() -> bool,
) -> Option<PreviewOutcome> {
    let repo = resolve_repo(repo_path).ok()?;
    let store = match open_breaking_store(&repo) {
        BreakingStoreState::Ready(store) => store,
        BreakingStoreState::Missing(_) => return None,
        BreakingStoreState::SchemaOrStoreError { reason, .. } => {
            return Some(PreviewOutcome {
                available: false,
                binary: None,
                lookup: None,
                reason: Some(reason),
                files: Vec::new(),
                cancelled: false,
                truncated: false,
                files_total: files.len(),
                files_omitted: 0,
            });
        }
    };

    let files_total = files.len();
    let mut ineligible = Vec::new();
    let mut eligible = Vec::new();
    for (path, content) in files {
        if preview_path_eligible(path) {
            eligible.push((path.clone(), content.clone()));
        } else {
            ineligible.push(PreviewFileResult {
                file_path: path.clone(),
                available: false,
                reason: Some(PREVIEW_SKIP_NON_SOURCE.into()),
                report: None,
            });
        }
    }

    let opts = default_options();
    let (report, cancelled) = check_buffers(&repo, &store, &eligible, &opts, cancel);

    let mut out = Vec::with_capacity(files_total);
    for file_delta in &report.files {
        let mut breaking_entries = Vec::new();
        for sym in &file_delta.symbols {
            let sym_callers: Vec<_> = file_delta
                .callers
                .iter()
                .filter(|c| c.target_symbol == sym.qualified_name)
                .collect();
            let direct_broken = sym_callers
                .iter()
                .filter(|c| !c.updated_in_diff && c.depth == 1)
                .count();
            let transitive_broken = sym_callers
                .iter()
                .filter(|c| !c.updated_in_diff && c.depth > 1)
                .count();
            let updated: Vec<_> = sym_callers
                .iter()
                .filter(|c| c.updated_in_diff)
                .copied()
                .collect();
            let broken: Vec<_> = sym_callers
                .iter()
                .filter(|c| !c.updated_in_diff)
                .copied()
                .collect();
            breaking_entries.push(json!({
                "symbol": sym.qualified_name,
                "change": sym.change,
                "kind": sym.kind,
                "line": sym.line,
                "callers": broken,
                "updated_callers": updated,
                "direct_broken_count": direct_broken,
                "transitive_broken_count": transitive_broken,
            }));
        }
        let broken_callers_count = file_delta
            .callers
            .iter()
            .filter(|c| !c.updated_in_diff)
            .count();
        let updated_callers_count = file_delta
            .callers
            .iter()
            .filter(|c| c.updated_in_diff)
            .count();
        out.push(PreviewFileResult {
            file_path: file_delta.file_path.clone(),
            available: true,
            reason: file_delta.degraded_reason.clone(),
            report: Some(json!({
                "schema": report.schema,
                "verdict": report.verdict,
                "file": file_delta.file_path,
                "cache_hit": file_delta.cache_hit,
                "breaking": breaking_entries,
                "broken_callers_count": broken_callers_count,
                "updated_callers_count": updated_callers_count,
            })),
        });
    }
    let files_omitted = ineligible.len();
    out.extend(ineligible);

    let reason = if cancelled {
        Some("preview cancelled before all files finished".into())
    } else if files_omitted > 0 && report.files.is_empty() {
        Some(format!(
            "{files_omitted} staged path(s) skipped as non-source (testdata/fixtures/prose/data)"
        ))
    } else {
        None
    };

    Some(PreviewOutcome {
        available: true,
        binary: None,
        lookup: None,
        reason,
        files: out,
        cancelled,
        truncated: false,
        files_total,
        files_omitted,
    })
}

/// Evaluate whether a commit range has breaking changes that require explicit
/// human override before proceeding (merge, land, or remote PR action).
///
/// Returns `Ok(summary)` when the check passes or when `human_override_approved`
/// explicitly acknowledges a blocking report. Returns `Err(message)` when:
/// - the store schema drifted or is unreadable (fail closed — never overridable),
/// - blocking breaking changes exist without `human_override_approved`.
pub fn enforce_breaking_gate(
    repo_path: &str,
    base_sha: &str,
    head_sha: &str,
    human_override_approved: bool,
) -> Result<BreakingCheckSummary, String> {
    let report = check_breaking_range(repo_path, base_sha, head_sha, None);
    let summary = BreakingCheckSummary::from(&report);
    match report.verdict {
        BreakingVerdict::Pass => Ok(summary),
        BreakingVerdict::Degraded => {
            let is_missing = report
                .degraded
                .first()
                .is_some_and(|d| d.code == "store_missing");
            if is_missing && !map_path(Path::new(repo_path)).exists() {
                // Repository has not built a DevMap index yet; surface summary
                // without false-blocking unindexed repos.
                return Ok(summary);
            }
            let code = report
                .degraded
                .first()
                .map(|d| d.code.as_str())
                .unwrap_or("unknown");
            let detail = report
                .degraded
                .first()
                .map(|d| d.message.as_str())
                .unwrap_or("store unavailable or schema drifted");
            Err(format!("breaking-change check degraded ({code}): {detail}"))
        }
        BreakingVerdict::Blocking => {
            if human_override_approved {
                Ok(summary)
            } else {
                Err(format!(
                    "breaking-change check blocked ({} blocking finding(s), {} direct broken caller(s), {} transitive broken caller(s), {} route mismatch(es)); explicit human approval is required to override",
                    report.blocking_count,
                    report.broken_callers_count,
                    report.transitive_broken_callers_count,
                    report.route_mismatches_count,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_text;
    use devmap_store::Store;
    use std::fs;
    use std::path::Path;

    fn init_indexed_repo() -> (tempfile::TempDir, String) {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(root)
            .status_locked()
            .unwrap()
            .success());
        crate::test_support::trust_repo(root);
        git_text(root, &["config", "user.name", "Waylode Test"]).unwrap();
        git_text(root, &["config", "user.email", "test@waylode.local"]).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/api.rs"),
            "pub fn greet(name: &str) -> String {\n    name.to_string()\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("src/caller.rs"),
            "pub fn run() -> String {\n    greet(\"hi\")\n}\n",
        )
        .unwrap();
        git_text(root, &["add", "."]).unwrap();
        git_text(root, &["commit", "-q", "-m", "base"]).unwrap();
        let base_sha = git_text(root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let db_path = map_path(root);
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        {
            let store = Store::open(&db_path).unwrap();
            store.bind_repo_root(root).unwrap();
        }
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let analysis_json = r#"{"total_files":2,"total_symbols":2,"total_edges":1,"status":"Ok","hotspots":[],"cycles":[],"dead_symbols":[],"communities":[],"file_metrics":{},"languages":{}}"#;
        conn.execute(
            "INSERT INTO generations (created_at, head_sha, analysis_json)
             VALUES (1.0, ?1, ?2)",
            rusqlite::params![base_sha, analysis_json],
        )
        .unwrap();
        let gen_id: i64 = conn.last_insert_rowid();
        conn.execute(
            "INSERT OR IGNORE INTO paths (path) VALUES (?1)",
            ["src/caller.rs"],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO paths (path) VALUES (?1)",
            ["src/api.rs"],
        )
        .unwrap();
        let sf_id: i64 = conn
            .query_row(
                "SELECT id FROM paths WHERE path = 'src/caller.rs'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let tf_id: i64 = conn
            .query_row("SELECT id FROM paths WHERE path = 'src/api.rs'", [], |r| {
                r.get(0)
            })
            .unwrap();
        conn.execute(
            "INSERT INTO edge_rows
                (source_file_id, target_file_id, source_symbol, target_symbol,
                 edge_kind, confidence, resolution, candidate_total, valid_from, valid_to)
             VALUES (?1, ?2, 'src/caller.rs::run', 'src/api.rs::greet', 'Calls', 1.0, NULL, 1, ?3, NULL)",
            rusqlite::params![sf_id, tf_id, gen_id],
        )
        .unwrap();
        drop(conn);
        crate::test_support::trust_repo(root);
        (dir, base_sha)
    }

    #[test]
    fn in_process_preview_many_evaluates_beyond_16_file_cap_without_subprocesses() {
        let (dir, _base) = init_indexed_repo();
        let repo_str = dir.path().to_string_lossy().to_string();
        let buffers: Vec<(String, String)> = (0..22)
            .map(|i| {
                (
                    format!("src/mod_{i:02}.rs"),
                    format!("pub fn f_{i}() -> i32 {{ {i} }}\n"),
                )
            })
            .collect();
        let out = preview_many_in_process(&repo_str, &buffers, || false)
            .expect("indexed store should run in-process");
        assert!(out.available);
        assert!(
            out.binary.is_none(),
            "in-process preview must not spawn devmap binary"
        );
        assert!(
            !out.truncated,
            "in-process preview must not truncate at 16 files"
        );
        assert_eq!(out.files_total, 22);
        assert_eq!(out.files_omitted, 0);
        assert_eq!(out.files.len(), 22);
    }

    #[test]
    fn range_check_caches_verdict_and_enforces_human_override_gate() {
        let (dir, base_sha) = init_indexed_repo();
        let root = dir.path();
        fs::write(
            root.join("src/api.rs"),
            "pub fn greet(name: &str, loud: bool) -> String {\n    if loud { name.to_uppercase() } else { name.to_string() }\n}\n",
        )
        .unwrap();
        git_text(root, &["add", "src/api.rs"]).unwrap();
        git_text(root, &["commit", "-q", "-m", "breaking signature"]).unwrap();
        let head_sha = git_text(root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let repo_str = root.to_string_lossy().to_string();

        let first = check_breaking_range(&repo_str, &base_sha, &head_sha, None);
        assert_eq!(first.verdict, BreakingVerdict::Blocking);
        assert!(!first.cache_stats.range_cache_hit);
        assert!(first.broken_callers_count >= 1);

        let second = check_breaking_range(&repo_str, &base_sha, &head_sha, None);
        assert_eq!(second.verdict, BreakingVerdict::Blocking);
        assert!(
            second.cache_stats.range_cache_hit,
            "second run on same (base, head, generation) must hit SQLite range cache"
        );

        let blocked = enforce_breaking_gate(&repo_str, &base_sha, &head_sha, false);
        assert!(
            blocked.is_err(),
            "blocking break must refuse without override"
        );
        let overridden = enforce_breaking_gate(&repo_str, &base_sha, &head_sha, true);
        assert!(
            overridden.is_ok(),
            "explicit human override must allow acknowledged break"
        );

        // PR worktree & merge_tree verifier hooks must match.
        assert!(crate::github::pr_worktree::verify_pr_worktree_breaking(
            root, &base_sha, &head_sha, false
        )
        .is_err());
        assert!(crate::github::pr_worktree::verify_pr_worktree_breaking(
            root, &base_sha, &head_sha, true
        )
        .is_ok());
        let mut verifier = crate::engine::merge_tree::breaking_change_verifier(
            root.to_path_buf(),
            base_sha,
            false,
        );
        assert!(verifier(Path::new("."), &head_sha).is_err());
    }
}
