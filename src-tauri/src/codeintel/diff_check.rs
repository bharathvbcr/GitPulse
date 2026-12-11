//! In-process range-based breaking-change detection over one `devmap-store` session.
//!
//! Replaces the 16-file `devmap preview` CLI fan-out for committed ranges,
//! pull-request diffs, and landing-queue candidate verification. Walks every
//! eligible changed source file in `since..until` (no 16-file cap), honors
//! cooperative [`Cancel`] tokens, runs route shape checks, and fails closed
//! whenever analysis is degraded or incomplete.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use devmap_extract::fallback::scan_declarations_in;
use devmap_extract::languages::LivenessUnit;
use devmap_extract::{detect_language, is_indexable_source, MAX_SOURCE_BYTES};
use devmap_query::api_routes::{route_map, shape_check_over, ScanBudget};
use devmap_query::{graph_core_for_store_cancellable, Cancel};
use devmap_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::git_cli::{git_captured, git_text};

use super::{open_repo_map_with_stacked, resolve_repo};

/// Default minimum confidence threshold for external callers to count as breaking.
pub const DEFAULT_MIN_CONFIDENCE: f32 = 0.5;

/// Classification of a breaking-change finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeintelDiffCheckFindingKind {
    SymbolRemoved,
    SignatureChanged,
    ApiShapeMismatch,
}

/// One confident external caller affected by a removed or signature-changed symbol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeintelDiffCheckCaller {
    pub file: String,
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub confidence: f32,
}

impl Eq for CodeintelDiffCheckCaller {}

/// A single breaking-change finding produced by [`diff_check_range`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelDiffCheckFinding {
    pub kind: CodeintelDiffCheckFindingKind,
    pub file: String,
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken_callers: Vec<CodeintelDiffCheckCaller>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mismatched_fields: Vec<String>,
}

/// Fail-closed diagnostic recorded whenever any part of the range check was degraded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelDiffCheckDegraded {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub message: String,
}

/// Result of running an in-process range-based breaking-change check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelDiffCheckReport {
    pub available: bool,
    pub complete: bool,
    pub cancelled: bool,
    pub since: String,
    pub until: String,
    pub files_total: usize,
    pub files_checked: usize,
    pub files_skipped_non_source: usize,
    pub symbols_removed: usize,
    pub symbols_signature_changed: usize,
    pub symbols_changed: usize,
    pub findings: Vec<CodeintelDiffCheckFinding>,
    pub degraded: Vec<CodeintelDiffCheckDegraded>,
}

impl CodeintelDiffCheckReport {
    /// Returns `true` when the check found breaking changes or could not complete cleanly.
    pub fn has_breaking_or_degraded(&self) -> bool {
        !self.available
            || !self.complete
            || self.cancelled
            || !self.findings.is_empty()
            || !self.degraded.is_empty()
    }

    /// Returns `true` when there is at least one breaking-change finding.
    pub fn has_breaking_findings(&self) -> bool {
        !self.findings.is_empty()
    }

    /// Concise human-readable summary suitable for gate refusals and verifier errors.
    pub fn summary_reason(&self) -> String {
        if self.cancelled {
            return "DevMap breaking-change check was cancelled".to_string();
        }
        if !self.findings.is_empty() {
            let mut removed = 0usize;
            let mut sig = 0usize;
            let mut api = 0usize;
            for f in &self.findings {
                match f.kind {
                    CodeintelDiffCheckFindingKind::SymbolRemoved => removed += 1,
                    CodeintelDiffCheckFindingKind::SignatureChanged => sig += 1,
                    CodeintelDiffCheckFindingKind::ApiShapeMismatch => api += 1,
                }
            }
            return format!(
                "DevMap detected {} breaking change(s) ({removed} removed symbol(s), \
                 {sig} signature change(s), {api} API shape mismatch(es)) across {} checked file(s)",
                self.findings.len(),
                self.files_checked
            );
        }
        if !self.degraded.is_empty() {
            let first = &self.degraded[0];
            return format!(
                "DevMap breaking-change check degraded ({}): {}",
                first.code, first.message
            );
        }
        if !self.available || !self.complete {
            return "DevMap breaking-change check did not complete".to_string();
        }
        format!(
            "DevMap checked {} file(s) with no breaking changes",
            self.files_checked
        )
    }

    fn unavailable(
        since: impl Into<String>,
        until: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            available: false,
            complete: false,
            cancelled: false,
            since: since.into(),
            until: until.into(),
            files_total: 0,
            files_checked: 0,
            files_skipped_non_source: 0,
            symbols_removed: 0,
            symbols_signature_changed: 0,
            symbols_changed: 0,
            findings: Vec::new(),
            degraded: vec![CodeintelDiffCheckDegraded {
                code: code.into(),
                file: None,
                message: message.into(),
            }],
        }
    }
}

/// Whether `rel_path` is an eligible source file for range breaking-change analysis.
///
/// Matches `devmap::cli::preview_path_eligible` so fixtures, testdata, prose, and
/// data files are skipped before symbol diffing.
pub fn is_diff_check_eligible(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    if norm.trim().is_empty() {
        return false;
    }
    if !is_indexable_source(&norm) {
        return false;
    }
    if devmap_extract::wiring::is_fixture_path(&norm) {
        return false;
    }
    let lang = detect_language(Path::new(&norm));
    !matches!(
        devmap_extract::languages::liveness_unit_for_language(lang),
        LivenessUnit::Data
    )
}

/// Returns `true` when `repo_path` has a readable DevMap store with at least one
/// committed generation.
pub fn has_committed_devmap_store(repo_path: &str) -> bool {
    let Ok((store, _)) = open_repo_map_with_stacked(repo_path) else {
        return false;
    };
    matches!(store.latest_generation_id(), Ok(Some(_)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffFileStatus {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone)]
struct DiffFileEntry {
    status: DiffFileStatus,
    path: String,
}

#[derive(Debug, Clone)]
struct ScannedDecl {
    name: String,
    qualified_name: String,
    line: u32,
    header_norm: String,
}

/// Run an in-process range-based breaking-change check over `since..until` (defaulting
/// `until` to `"HEAD"`) using a single `devmap-store` session and no 16-file cap.
pub fn diff_check_range(
    repo_path: &str,
    since: &str,
    until: Option<&str>,
    cancel: Option<&Cancel>,
) -> CodeintelDiffCheckReport {
    let since_trimmed = since.trim();
    let until_trimmed = until
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD");
    if since_trimmed.is_empty() {
        return CodeintelDiffCheckReport::unavailable(
            since_trimmed,
            until_trimmed,
            "invalid_revision",
            "base revision `since` must not be empty",
        );
    }

    let owned_cancel = cancel.cloned().unwrap_or_default();
    if owned_cancel.is_cancelled() {
        return cancelled_report(since_trimmed, until_trimmed, 0, 0, 0);
    }

    let repo = match resolve_repo(repo_path) {
        Ok(r) => r,
        Err(e) => {
            return CodeintelDiffCheckReport::unavailable(
                since_trimmed,
                until_trimmed,
                "invalid_repo",
                e.into_message(),
            );
        }
    };

    let (store, _stacked) = match open_repo_map_with_stacked(repo_path) {
        Ok(pair) => pair,
        Err(e) => {
            return CodeintelDiffCheckReport::unavailable(
                since_trimmed,
                until_trimmed,
                "store_unavailable",
                e.into_message(),
            );
        }
    };

    diff_check_with_store(
        &repo,
        &store,
        since_trimmed,
        until_trimmed,
        DEFAULT_MIN_CONFIDENCE,
        &owned_cancel,
    )
}

/// Core range check operating against an already-opened [`Store`].
pub(crate) fn diff_check_with_store(
    repo: &Path,
    store: &Store,
    since: &str,
    until: &str,
    min_confidence: f32,
    cancel: &Cancel,
) -> CodeintelDiffCheckReport {
    if cancel.is_cancelled() {
        return cancelled_report(since, until, 0, 0, 0);
    }

    let gen_id = match store.latest_generation_id() {
        Ok(Some(id)) => id,
        Ok(None) => {
            return CodeintelDiffCheckReport::unavailable(
                since,
                until,
                "no_committed_generation",
                "DevMap store has no committed generation; run `devmap build` first",
            );
        }
        Err(e) => {
            return CodeintelDiffCheckReport::unavailable(
                since,
                until,
                "store_error",
                format!("failed to read DevMap generation: {e}"),
            );
        }
    };

    let indexed_head_sha = store
        .latest_generation_head_sha()
        .ok()
        .flatten()
        .unwrap_or_default();
    let since_sha = resolve_commit_oid(repo, since);
    let until_sha = resolve_commit_oid(repo, until);
    let store_matches_until = !indexed_head_sha.is_empty()
        && until_sha
            .as_deref()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(&indexed_head_sha));
    let store_matches_since = !indexed_head_sha.is_empty()
        && since_sha
            .as_deref()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(&indexed_head_sha));

    let changed_entries = match list_changed_files(repo, since, until) {
        Ok(entries) => entries,
        Err(msg) => {
            return CodeintelDiffCheckReport::unavailable(since, until, "git_diff_failed", msg);
        }
    };

    let files_total = changed_entries.len();
    let mut files_checked = 0usize;
    let mut files_skipped_non_source = 0usize;
    let mut symbols_removed = 0usize;
    let mut symbols_signature_changed = 0usize;
    let mut symbols_changed = 0usize;
    let mut findings: Vec<CodeintelDiffCheckFinding> = Vec::new();
    let mut degraded: Vec<CodeintelDiffCheckDegraded> = Vec::new();

    for entry in &changed_entries {
        if cancel.is_cancelled() {
            let mut report = CodeintelDiffCheckReport {
                available: true,
                complete: false,
                cancelled: true,
                since: since.to_string(),
                until: until.to_string(),
                files_total,
                files_checked,
                files_skipped_non_source,
                symbols_removed,
                symbols_signature_changed,
                symbols_changed,
                findings,
                degraded,
            };
            report.degraded.push(CodeintelDiffCheckDegraded {
                code: "cancelled".to_string(),
                file: Some(entry.path.clone()),
                message: "breaking-change check was cancelled before finishing all files"
                    .to_string(),
            });
            return report;
        }

        if !is_diff_check_eligible(&entry.path) {
            files_skipped_non_source += 1;
            continue;
        }

        // Read base and head blobs as needed.
        let base_source = match entry.status {
            DiffFileStatus::Added => None,
            DiffFileStatus::Modified | DiffFileStatus::Deleted => {
                match read_git_blob_checked(repo, since, &entry.path) {
                    Ok(src) => Some(src),
                    Err((code, message)) => {
                        degraded.push(CodeintelDiffCheckDegraded {
                            code,
                            file: Some(entry.path.clone()),
                            message,
                        });
                        continue;
                    }
                }
            }
        };

        let head_source = match entry.status {
            DiffFileStatus::Deleted => None,
            DiffFileStatus::Added | DiffFileStatus::Modified => {
                match read_git_blob_checked(repo, until, &entry.path) {
                    Ok(src) => Some(src),
                    Err((code, message)) => {
                        degraded.push(CodeintelDiffCheckDegraded {
                            code,
                            file: Some(entry.path.clone()),
                            message,
                        });
                        continue;
                    }
                }
            }
        };

        let stored_extraction = match store.latest_extraction_for_path(&entry.path) {
            Ok(ext) => ext,
            Err(e) => {
                degraded.push(CodeintelDiffCheckDegraded {
                    code: "store_read_error".to_string(),
                    file: Some(entry.path.clone()),
                    message: format!("failed to read indexed extraction: {e}"),
                });
                continue;
            }
        };

        // Check missing-from-index:
        // - If store matches `until` (HEAD), deleted files are legitimately absent.
        // - If store matches `since` (base), added files are legitimately absent.
        // - Otherwise, modified files must be present in the index.
        if stored_extraction.is_none() {
            let legitimately_absent = (entry.status == DiffFileStatus::Deleted
                && store_matches_until)
                || (entry.status == DiffFileStatus::Added && store_matches_since)
                || (entry.status == DiffFileStatus::Added && !store_matches_until);
            if !legitimately_absent {
                degraded.push(CodeintelDiffCheckDegraded {
                    code: "file_not_indexed".to_string(),
                    file: Some(entry.path.clone()),
                    message: format!(
                        "changed file `{}` is missing from the DevMap index",
                        entry.path
                    ),
                });
                continue;
            }
        }

        files_checked += 1;

        // Newly added files cannot remove or break existing callers on their own.
        let Some(base_src) = base_source.as_deref() else {
            continue;
        };

        let lang = detect_language(Path::new(&entry.path));
        let base_decls =
            scan_file_declarations(lang, &entry.path, base_src, stored_extraction.as_ref());
        let head_decls = head_source
            .as_deref()
            .map(|src| scan_file_declarations(lang, &entry.path, src, stored_extraction.as_ref()))
            .unwrap_or_default();

        let head_by_name: HashMap<&str, Vec<&ScannedDecl>> = {
            let mut m: HashMap<&str, Vec<&ScannedDecl>> = HashMap::new();
            for d in &head_decls {
                m.entry(d.name.as_str()).or_default().push(d);
            }
            m
        };

        let mut removed_decls: Vec<&ScannedDecl> = Vec::new();
        let mut sig_changed_decls: Vec<&ScannedDecl> = Vec::new();

        for base_d in &base_decls {
            match head_by_name.get(base_d.name.as_str()) {
                None => {
                    removed_decls.push(base_d);
                }
                Some(head_matches) => {
                    let any_same_header = head_matches
                        .iter()
                        .any(|hd| hd.header_norm == base_d.header_norm);
                    if any_same_header {
                        symbols_changed += 1;
                    } else {
                        sig_changed_decls.push(base_d);
                    }
                }
            }
        }

        symbols_removed += removed_decls.len();
        symbols_signature_changed += sig_changed_decls.len();

        if removed_decls.is_empty() && sig_changed_decls.is_empty() {
            continue;
        }

        // Collect all candidate symbol names (both qualified and bare) for one callers_page call.
        let mut query_names: BTreeSet<String> = BTreeSet::new();
        for d in removed_decls.iter().chain(sig_changed_decls.iter()) {
            query_names.insert(d.qualified_name.clone());
            query_names.insert(d.name.clone());
        }
        let query_vec: Vec<String> = query_names.into_iter().collect();

        let callers_by_target = match store.callers_page(&query_vec, &entry.path, min_confidence) {
            Ok(Some(page)) => {
                let mut grouped: HashMap<String, Vec<CodeintelDiffCheckCaller>> = HashMap::new();
                for edge in page.callers {
                    grouped.entry(edge.target_symbol.clone()).or_default().push(
                        CodeintelDiffCheckCaller {
                            file: edge.source_file,
                            symbol: edge.source_symbol,
                            line: None,
                            confidence: edge.confidence,
                        },
                    );
                }
                grouped
            }
            Ok(None) => HashMap::new(),
            Err(e) => {
                degraded.push(CodeintelDiffCheckDegraded {
                    code: "callers_query_failed".to_string(),
                    file: Some(entry.path.clone()),
                    message: format!("failed to query callers for `{}`: {e}", entry.path),
                });
                continue;
            }
        };

        // For removed symbols, also check generation_unresolved when store was built post-removal.
        let unresolved_by_name: HashMap<String, Vec<CodeintelDiffCheckCaller>> =
            if !removed_decls.is_empty() {
                let bare_names: Vec<String> = removed_decls
                    .iter()
                    .map(|d| d.name.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                match store.unresolved_sites_naming(gen_id, &bare_names, 32) {
                    Ok(Some(by_name)) => {
                        let mut grouped: HashMap<String, Vec<CodeintelDiffCheckCaller>> =
                            HashMap::new();
                        for (name, (rows, _truncated)) in by_name {
                            for row in rows {
                                if row.source_file == entry.path {
                                    continue;
                                }
                                grouped.entry(name.clone()).or_default().push(
                                    CodeintelDiffCheckCaller {
                                        file: row.source_file,
                                        symbol: row.source_symbol,
                                        line: None,
                                        confidence: min_confidence,
                                    },
                                );
                            }
                        }
                        grouped
                    }
                    _ => HashMap::new(),
                }
            } else {
                HashMap::new()
            };

        for d in removed_decls {
            let callers = merge_callers(
                callers_by_target.get(&d.qualified_name),
                callers_by_target.get(&d.name),
                unresolved_by_name.get(&d.name),
            );
            if !callers.is_empty() {
                findings.push(CodeintelDiffCheckFinding {
                    kind: CodeintelDiffCheckFindingKind::SymbolRemoved,
                    file: entry.path.clone(),
                    symbol: d.qualified_name.clone(),
                    line: Some(d.line),
                    broken_callers: callers,
                    route: None,
                    mismatched_fields: Vec::new(),
                });
            }
        }

        for d in sig_changed_decls {
            let callers = merge_callers(
                callers_by_target.get(&d.qualified_name),
                callers_by_target.get(&d.name),
                None,
            );
            if !callers.is_empty() {
                findings.push(CodeintelDiffCheckFinding {
                    kind: CodeintelDiffCheckFindingKind::SignatureChanged,
                    file: entry.path.clone(),
                    symbol: d.qualified_name.clone(),
                    line: Some(d.line),
                    broken_callers: callers,
                    route: None,
                    mismatched_fields: Vec::new(),
                });
            }
        }
    }

    // Route shape checks (only when eligible files were checked and not cancelled).
    if !cancel.is_cancelled() && files_checked > 0 {
        run_route_shape_check(repo, store, cancel, &mut findings, &mut degraded);
    } else if cancel.is_cancelled() {
        degraded.push(CodeintelDiffCheckDegraded {
            code: "cancelled".to_string(),
            file: None,
            message: "breaking-change check cancelled before route shape check".to_string(),
        });
        return CodeintelDiffCheckReport {
            available: true,
            complete: false,
            cancelled: true,
            since: since.to_string(),
            until: until.to_string(),
            files_total,
            files_checked,
            files_skipped_non_source,
            symbols_removed,
            symbols_signature_changed,
            symbols_changed,
            findings,
            degraded,
        };
    }

    let complete = degraded.is_empty();
    CodeintelDiffCheckReport {
        available: true,
        complete,
        cancelled: false,
        since: since.to_string(),
        until: until.to_string(),
        files_total,
        files_checked,
        files_skipped_non_source,
        symbols_removed,
        symbols_signature_changed,
        symbols_changed,
        findings,
        degraded,
    }
}

fn cancelled_report(
    since: &str,
    until: &str,
    files_total: usize,
    files_checked: usize,
    files_skipped_non_source: usize,
) -> CodeintelDiffCheckReport {
    CodeintelDiffCheckReport {
        available: true,
        complete: false,
        cancelled: true,
        since: since.to_string(),
        until: until.to_string(),
        files_total,
        files_checked,
        files_skipped_non_source,
        symbols_removed: 0,
        symbols_signature_changed: 0,
        symbols_changed: 0,
        findings: Vec::new(),
        degraded: vec![CodeintelDiffCheckDegraded {
            code: "cancelled".to_string(),
            file: None,
            message: "breaking-change check was cancelled".to_string(),
        }],
    }
}

fn resolve_commit_oid(repo: &Path, rev: &str) -> Option<String> {
    git_text(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

fn list_changed_files(repo: &Path, since: &str, until: &str) -> Result<Vec<DiffFileEntry>, String> {
    let range = format!("{since}..{until}");
    let run = git_captured(
        repo,
        &["diff", "--name-status", "-z", "--no-renames", &range],
    )
    .map_err(|e| format!("git diff failed for {range}: {}", e.message()))?;
    if run.cancelled || run.status_code != 0 {
        return Err(format!(
            "git diff --name-status failed for {range}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }

    let mut out = Vec::new();
    let mut parts = run.stdout.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(status_bytes) = parts.next() {
        let Some(path_bytes) = parts.next() else {
            break;
        };
        let status_str = String::from_utf8_lossy(status_bytes);
        let status = match status_str.chars().next() {
            Some('A') => DiffFileStatus::Added,
            Some('D') => DiffFileStatus::Deleted,
            _ => DiffFileStatus::Modified,
        };
        let path = String::from_utf8_lossy(path_bytes).replace('\\', "/");
        if !path.is_empty() {
            out.push(DiffFileEntry { status, path });
        }
    }
    Ok(out)
}

fn read_git_blob_checked(
    repo: &Path,
    rev: &str,
    rel_path: &str,
) -> Result<String, (String, String)> {
    let spec = format!("{rev}:{rel_path}");
    let run = git_captured(repo, &["show", &spec]).map_err(|e| {
        (
            "source_unreadable".to_string(),
            format!("could not read {spec}: {}", e.message()),
        )
    })?;
    if run.cancelled || run.status_code != 0 {
        return Err((
            "source_unreadable".to_string(),
            format!(
                "git show {spec} failed: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            ),
        ));
    }
    if (run.stdout.len() as u64) > MAX_SOURCE_BYTES {
        return Err((
            "source_too_large".to_string(),
            format!(
                "{rel_path} at {rev} is {} bytes, exceeding MAX_SOURCE_BYTES ({MAX_SOURCE_BYTES})",
                run.stdout.len()
            ),
        ));
    }
    String::from_utf8(run.stdout).map_err(|_| {
        (
            "source_unreadable".to_string(),
            format!("{rel_path} at {rev} is not valid UTF-8"),
        )
    })
}

fn scan_file_declarations(
    language: &str,
    rel_path: &str,
    source: &str,
    stored: Option<&devmap_extract::model::Extraction>,
) -> Vec<ScannedDecl> {
    let scan = scan_declarations_in(language, rel_path, source);
    let mut stored_qnames: HashMap<&str, &str> = HashMap::new();
    if let Some(ext) = stored {
        for sym in &ext.symbols {
            stored_qnames
                .entry(sym.name.as_str())
                .or_insert(sym.qualified_name.as_str());
        }
    }

    let mut out = Vec::with_capacity(scan.symbols.len());
    for sym in scan.symbols {
        let line = sym.span.line_range(source).0;
        let header_norm = extract_normalized_header(source, sym.span.start_byte, sym.span.end_byte);
        let qualified_name = stored_qnames
            .get(sym.name.as_str())
            .map(|q| (*q).to_string())
            .unwrap_or_else(|| sym.qualified_name.clone());
        out.push(ScannedDecl {
            name: sym.name,
            qualified_name,
            line,
            header_norm,
        });
    }
    out
}

/// Extract a normalized declaration header from `source` starting at `start`,
/// stopping at `{`, `=>`, or `;` (or end of declaration line) and collapsing whitespace.
fn extract_normalized_header(source: &str, start: usize, end: usize) -> String {
    let bytes = source.as_bytes();
    let start = start.min(bytes.len());
    let limit = (start.saturating_add(512))
        .min(bytes.len())
        .max(end.min(bytes.len()));
    let slice = source.get(start..limit).unwrap_or("");
    let mut header = String::new();
    let mut chars = slice.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' || c == ';' {
            break;
        }
        if c == '=' && chars.peek() == Some(&'>') {
            break;
        }
        if c == '\n' || c == '\r' {
            // Stop at newline once we've closed parentheses (handles Python `:` and Rust `-> T`)
            if !header.contains('(') || header.contains(')') {
                break;
            }
            header.push(' ');
            continue;
        }
        header.push(c);
    }
    header.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn merge_callers(
    by_qname: Option<&Vec<CodeintelDiffCheckCaller>>,
    by_name: Option<&Vec<CodeintelDiffCheckCaller>>,
    by_unresolved: Option<&Vec<CodeintelDiffCheckCaller>>,
) -> Vec<CodeintelDiffCheckCaller> {
    let mut dedup: BTreeMap<(String, String, Option<u32>), CodeintelDiffCheckCaller> =
        BTreeMap::new();
    for list in [by_qname, by_name, by_unresolved].into_iter().flatten() {
        for c in list {
            dedup
                .entry((c.file.clone(), c.symbol.clone(), c.line))
                .or_insert_with(|| c.clone());
        }
    }
    dedup.into_values().collect()
}

fn run_route_shape_check(
    repo: &Path,
    store: &Store,
    cancel: &Cancel,
    findings: &mut Vec<CodeintelDiffCheckFinding>,
    degraded: &mut Vec<CodeintelDiffCheckDegraded>,
) {
    let graph = match graph_core_for_store_cancellable(store, cancel) {
        Ok(g) => g,
        Err(e) => {
            if !cancel.is_cancelled() {
                degraded.push(CodeintelDiffCheckDegraded {
                    code: "route_graph_failed".to_string(),
                    file: None,
                    message: format!("failed to build graph core for route shape check: {e}"),
                });
            }
            return;
        }
    };

    let mut budget = ScanBudget::default();
    budget.cancel = cancel.clone();
    let mapped = route_map(repo, &graph, &budget);
    if mapped
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || mapped
            .get("scan_incomplete")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        degraded.push(CodeintelDiffCheckDegraded {
            code: "route_scan_incomplete".to_string(),
            file: None,
            message: "API route scan did not complete within budget".to_string(),
        });
    }

    let checked = shape_check_over(&mapped, None);
    let Some(routes) = checked.get("routes").and_then(Value::as_array) else {
        return;
    };
    for route in routes {
        let mut fields: BTreeSet<String> = BTreeSet::new();
        if let Some(mismatches) = route.get("shape_mismatches").and_then(Value::as_array) {
            for m in mismatches {
                if let Some(name) = m
                    .get("field")
                    .and_then(Value::as_str)
                    .or_else(|| m.as_str())
                {
                    fields.insert(name.to_string());
                }
            }
        }
        if let Some(missing) = route.get("missing_in_handler").and_then(Value::as_array) {
            for m in missing {
                if let Some(name) = m.as_str() {
                    fields.insert(name.to_string());
                }
            }
        }
        if fields.is_empty() {
            continue;
        }
        let route_key = route
            .get("route")
            .and_then(Value::as_str)
            .or_else(|| route.get("path").and_then(Value::as_str))
            .unwrap_or("unknown")
            .to_string();
        let file = route
            .get("handler_file")
            .and_then(Value::as_str)
            .or_else(|| route.get("file").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let symbol = route
            .get("handler")
            .and_then(Value::as_str)
            .unwrap_or(&route_key)
            .to_string();
        findings.push(CodeintelDiffCheckFinding {
            kind: CodeintelDiffCheckFindingKind::ApiShapeMismatch,
            file,
            symbol,
            line: None,
            broken_callers: Vec::new(),
            route: Some(route_key),
            mismatched_fields: fields.into_iter().collect(),
        });
    }
}

#[cfg(test)]
pub(crate) fn seed_test_devmap_store(
    repo: &Path,
    head_sha: &str,
    files: &[(&str, &str, &str)],
    edges: &[(&str, &str, &str, &str, f32)],
) -> Store {
    let db = super::map_path(repo);
    std::fs::create_dir_all(db.parent().expect("db parent")).expect("mkdir codeintel");
    let store = Store::open(&db).expect("store opens and migrates");
    drop(store);

    let root = repo.to_string_lossy().into_owned();
    let conn = rusqlite::Connection::open(&db).expect("open fixture db");
    let mut path_ids: HashMap<&str, i64> = HashMap::new();
    for (idx, (path, _, _)) in files.iter().enumerate() {
        let id = (idx as i64) + 1;
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
            .expect("insert path");
        path_ids.insert(*path, id);
    }
    let analysis_json = serde_json::json!({
        "total_files": files.len(),
        "total_symbols": files.len(),
        "total_edges": edges.len(),
        "dead_symbols": [],
        "communities": [],
        "status": "Ok",
        "unresolved_calls": 0
    })
    .to_string();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (head_sha, &analysis_json, &root),
    )
    .expect("insert generation");

    for (idx, (path, sym_name, qname)) in files.iter().enumerate() {
        let id = (idx as i64) + 1;
        let extraction_json = serde_json::json!({
            "file_path": path,
            "language": "rust",
            "content_hash": id as u64,
            "parse_outcome": "Clean",
            "symbols": [{
                "name": sym_name,
                "qualified_name": qname,
                "kind": "Function",
                "span": { "start_byte": 0, "end_byte": 20 },
                "is_exported": true
            }],
            "imports": [],
            "calls": []
        })
        .to_string();
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, ?1, ?1, 'rust', '\"Clean\"', '\"ConfigScanner\"', ?2, '[]', 'v1', 'v1')",
            (id, &extraction_json),
        )
        .expect("insert file payload");
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, 1, NULL)",
            [id],
        )
        .expect("insert file row");
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (?1, 0, ?2, ?3, 'Function', 0, 20, 1)",
            (id, *sym_name, *qname),
        )
        .expect("insert payload node");
    }

    for (edge_idx, (src_file, src_sym, tgt_file, tgt_sym, conf)) in edges.iter().enumerate() {
        let src_id = *path_ids.get(src_file).expect("source file in paths");
        let tgt_id = *path_ids.get(tgt_file).expect("target file in paths");
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (?1, ?2, ?3, ?4, ?5, 'Calls', ?6, 1, NULL)",
            (edge_idx as i64, src_id, tgt_id, *src_sym, *tgt_sym, *conf),
        )
        .expect("insert edge");
    }

    conn.execute(
        "INSERT INTO build_history
           (generation_id, built_at, head_sha, files, symbols, edges,
            dead_confident, dead_ambiguous, parse_failed, languages_covered,
            build_ms, db_bytes)
         VALUES (1, 0.0, ?1, ?2, ?2, ?3, 0, 0, 0, 1, NULL, 0)",
        (head_sha, files.len() as i64, edges.len() as i64),
    )
    .expect("insert build history");
    drop(conn);

    Store::open_read_only(&db).expect("reopen read-only fixture store")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;

    #[test]
    fn diff_check_handles_more_than_16_files_without_capping() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path();

        let mut file_specs: Vec<(String, String, String)> = Vec::new();
        std::fs::create_dir_all(repo.join("src")).unwrap();

        // Create 20 source files (> MAX_PREVIEW_FILES = 16) plus one caller file.
        for i in 0..20 {
            let rel = format!("src/mod_{i:02}.rs");
            let fn_name = format!("api_{i:02}");
            let qname = format!("{rel}::{fn_name}");
            let src = format!("pub fn {fn_name}(x: i32) -> i32 {{ x + 1 }}\n");
            std::fs::write(repo.join(&rel), &src).unwrap();
            file_specs.push((rel, fn_name, qname));
        }
        let caller_src = "pub fn main_caller() { api_18(1); api_19(2); }\n";
        std::fs::write(repo.join("src/caller.rs"), caller_src).unwrap();
        file_specs.push((
            "src/caller.rs".to_string(),
            "main_caller".to_string(),
            "src/caller.rs::main_caller".to_string(),
        ));

        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-q", "-m", "base 20 files"]);
        let base_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let file_refs: Vec<(&str, &str, &str)> = file_specs
            .iter()
            .map(|(p, n, q)| (p.as_str(), n.as_str(), q.as_str()))
            .collect();
        let edges = [
            (
                "src/caller.rs",
                "src/caller.rs::main_caller",
                "src/mod_18.rs",
                "src/mod_18.rs::api_18",
                0.95f32,
            ),
            (
                "src/caller.rs",
                "src/caller.rs::main_caller",
                "src/mod_19.rs",
                "src/mod_19.rs::api_19",
                0.95f32,
            ),
        ];
        let store = seed_test_devmap_store(repo, &base_sha, &file_refs, &edges);

        // Modify all 20 files: files 0..18 body-only, file 18 signature change, file 19 removed symbol.
        for i in 0..18 {
            let rel = format!("src/mod_{i:02}.rs");
            std::fs::write(
                repo.join(&rel),
                format!("pub fn api_{i:02}(x: i32) -> i32 {{ x + 2 }}\n"),
            )
            .unwrap();
        }
        std::fs::write(
            repo.join("src/mod_18.rs"),
            "pub fn api_18(x: i32, y: i32) -> i32 { x + y }\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/mod_19.rs"), "pub fn renamed_19() {}\n").unwrap();

        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-q", "-m", "modify 20 files"]);

        let cancel = Cancel::new();
        let report = diff_check_with_store(
            repo,
            &store,
            &base_sha,
            "HEAD",
            DEFAULT_MIN_CONFIDENCE,
            &cancel,
        );

        assert!(report.available);
        assert!(report.complete, "degraded: {:?}", report.degraded);
        assert_eq!(
            report.files_checked, 20,
            "all 20 files must be checked (no 16-file cap)"
        );
        assert_eq!(report.findings.len(), 2, "findings: {:?}", report.findings);
        assert!(report.findings.iter().any(|f| {
            f.kind == CodeintelDiffCheckFindingKind::SignatureChanged
                && f.file == "src/mod_18.rs"
                && !f.broken_callers.is_empty()
        }));
        assert!(report.findings.iter().any(|f| {
            f.kind == CodeintelDiffCheckFindingKind::SymbolRemoved
                && f.file == "src/mod_19.rs"
                && !f.broken_callers.is_empty()
        }));
    }

    #[test]
    fn diff_check_honors_cooperative_cancel() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let src = "pub fn alpha() {}\n";
        std::fs::write(repo.join("src/a.rs"), src).unwrap();
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-q", "-m", "base"]);
        let base_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let store = seed_test_devmap_store(
            repo,
            &base_sha,
            &[("src/a.rs", "alpha", "src/a.rs::alpha")],
            &[],
        );
        std::fs::write(repo.join("src/a.rs"), "pub fn beta() {}\n").unwrap();
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-q", "-m", "change"]);

        let cancel = Cancel::new();
        cancel.cancel();
        let report = diff_check_with_store(
            repo,
            &store,
            &base_sha,
            "HEAD",
            DEFAULT_MIN_CONFIDENCE,
            &cancel,
        );
        assert!(report.cancelled);
        assert!(!report.complete);
        assert!(report.has_breaking_or_degraded());
    }

    #[test]
    fn diff_check_fails_closed_on_oversized_file() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let src = "pub fn small() {}\n";
        std::fs::write(repo.join("src/big.rs"), src).unwrap();
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-q", "-m", "base"]);
        let base_sha = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let store = seed_test_devmap_store(
            repo,
            &base_sha,
            &[("src/big.rs", "small", "src/big.rs::small")],
            &[],
        );

        let huge = format!(
            "pub fn small() {{}}\n// {}\n",
            "a".repeat(MAX_SOURCE_BYTES as usize + 64)
        );
        std::fs::write(repo.join("src/big.rs"), huge).unwrap();
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-q", "-m", "huge"]);

        let cancel = Cancel::new();
        let report = diff_check_with_store(
            repo,
            &store,
            &base_sha,
            "HEAD",
            DEFAULT_MIN_CONFIDENCE,
            &cancel,
        );
        assert!(!report.complete);
        assert!(report.has_breaking_or_degraded());
        assert!(report
            .degraded
            .iter()
            .any(|d| d.code == "source_too_large" && d.file.as_deref() == Some("src/big.rs")));
    }
}
