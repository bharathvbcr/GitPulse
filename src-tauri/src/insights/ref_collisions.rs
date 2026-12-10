//! Ref-based symbol and merge-conflict collision analysis.
//!
//! Compares a target commit OID against a set of peer commit OIDs relative to a
//! common base commit without requiring local worktree checkouts or mutating the
//! repository working tree, index, or permanent object database.
//!
//! - Pairwise merge conflicts run inside a single [`ObjectQuarantine::open_stream`].
//! - Old-side diff hunks are parsed with [`entity_collision::parse_old_side_ranges`].
//! - Symbol spans are resolved from DevMap when a matching SQLite generation
//!   exists at the base commit, or directly from base-commit git blobs via
//!   vendored `devmap-extract`, falling back explicitly to `FileLevel` verdicts
//!   for unsupported, binary, oversized, or unparseable files.

use crate::codeintel::{self, CodeintelFileSymbol};
use crate::engine::git_cli::{git_captured, git_text};
use crate::engine::git_writer::is_full_oid;
use crate::engine::object_quarantine::{refuse_partial_clone, MergeCandidate, ObjectQuarantine};
use crate::engine::validate_repo_git_safe;
use crate::insights::entity_collision::{
    self, classify_parties, parse_old_side_ranges, party_edits, EntityCollisionKind,
    EntityCollisionVerdict, OldSideHunk, PartyFailure,
};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};

/// Default upper bound on peer refs checked in a single invocation.
pub const DEFAULT_MAX_PEERS: usize = 50;

/// Maximum touched files considered per commit against its base.
pub const MAX_FILES_PER_COMMIT: usize = 256;

/// Maximum diff hunks accepted per party on a single file.
const MAX_HUNKS_PER_PARTY: usize = 4096;

/// Default wall-clock budget for the full ref-based collision check.
pub const DEFAULT_BUDGET: Duration = Duration::from_secs(45);

/// Per-pair `merge-tree` deadline inside a batch stream.
const PAIR_BUDGET: Duration = Duration::from_secs(5);

/// Hidden HTML marker used to identify and upsert a single sticky PR comment.
pub const STICKY_COMMENT_MARKER: &str = "<!-- waylode-collision-check -->";

/// Maximum rows rendered in the Markdown table before summarizing the tail.
const MAX_MARKDOWN_PEERS: usize = 25;
const MAX_MARKDOWN_FILES_PER_PEER: usize = 20;
const MAX_MARKDOWN_CONFLICT_PATHS: usize = 10;

/// One peer ref or pull request to compare against the target head commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefPeer {
    pub label: String,
    pub oid: String,
    pub base_oid: Option<String>,
    pub number: Option<u64>,
    pub title: Option<String>,
    pub url: Option<String>,
}

/// Request parameters for [`check_ref_collisions`].
#[derive(Debug, Clone)]
pub struct RefCollisionRequest {
    pub repo_path: String,
    pub base_oid: String,
    pub head_oid: String,
    pub head_label: String,
    pub peers: Vec<RefPeer>,
    pub max_peers: usize,
    pub budget: Duration,
}

impl RefCollisionRequest {
    pub fn new(
        repo_path: impl Into<String>,
        base_oid: impl Into<String>,
        head_oid: impl Into<String>,
        peers: Vec<RefPeer>,
    ) -> Self {
        Self {
            repo_path: repo_path.into(),
            base_oid: base_oid.into(),
            head_oid: head_oid.into(),
            head_label: "HEAD".to_string(),
            peers,
            max_peers: DEFAULT_MAX_PEERS,
            budget: DEFAULT_BUDGET,
        }
    }
}

/// Where symbol spans for a base-commit file came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolSource {
    /// Matched a persisted DevMap SQLite generation at the base commit.
    Devmap,
    /// Extracted directly from the base-commit git blob via `devmap-extract`.
    BaseBlobExtract,
    /// Symbol spans were unavailable; verdict fell back to file-level.
    Fallback,
}

/// Per-file overlap classification between the target head and one peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileCollisionEntry {
    pub path: String,
    pub kind: EntityCollisionKind,
    pub symbol_source: SymbolSource,
    pub shared_symbols: Vec<String>,
    pub contended_lines: Vec<(u64, u64)>,
    pub reason: String,
}

/// Collision result for one peer ref/PR compared against the target head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PeerCollisionReport {
    pub label: String,
    pub oid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub same_head: bool,
    pub merge: MergeCandidate,
    pub files: Vec<FileCollisionEntry>,
    pub files_truncated: bool,
    pub has_collision: bool,
}

/// Aggregate counters across all checked peers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RefCollisionSummary {
    pub conflicting_peers: usize,
    pub merge_conflicts: usize,
    pub shared_symbol_files: usize,
    pub contended_line_files: usize,
    pub file_level_files: usize,
    pub disjoint_symbol_files: usize,
    pub unknown_merges: usize,
}

/// Complete, deterministic result of a ref-based collision check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefCollisionReport {
    pub ok: bool,
    pub error: String,
    pub base_oid: String,
    pub head_oid: String,
    pub head_label: String,
    pub peers_total: usize,
    pub peers_checked: usize,
    pub truncated: bool,
    pub has_collisions: bool,
    pub summary: RefCollisionSummary,
    pub peers: Vec<PeerCollisionReport>,
}

impl RefCollisionReport {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: scrub_text(&error.into(), 1024),
            base_oid: String::new(),
            head_oid: String::new(),
            head_label: String::new(),
            peers_total: 0,
            peers_checked: 0,
            truncated: false,
            has_collisions: false,
            summary: RefCollisionSummary::default(),
            peers: Vec::new(),
        }
    }
}

/// Runs a ref-based collision check comparing `req.head_oid` against each peer
/// in `req.peers` relative to `req.base_oid`.
///
/// Works in both bare and single-checkout repositories without creating
/// worktrees or mutating the repository's working tree, index, or permanent
/// object database.
pub fn check_ref_collisions(req: &RefCollisionRequest) -> RefCollisionReport {
    let started = Instant::now();
    let overall = started.checked_add(req.budget).unwrap_or(started);

    let repo = match validate_repo_git_safe(&req.repo_path) {
        Ok(repo) => repo,
        Err(err) => return RefCollisionReport::failed(err.into_message()),
    };
    let repo_str = repo.to_string_lossy().to_string();

    if let Err(err) = refuse_partial_clone(&repo) {
        return RefCollisionReport::failed(err.into_message());
    }

    let base_oid = match resolve_commit_oid(&repo, &req.base_oid) {
        Ok(oid) => oid,
        Err(err) => return RefCollisionReport::failed(format!("invalid --base ref: {err}")),
    };
    let head_oid = match resolve_commit_oid(&repo, &req.head_oid) {
        Ok(oid) => oid,
        Err(err) => return RefCollisionReport::failed(format!("invalid --head ref: {err}")),
    };

    // Sort peers deterministically before applying the cap so repeated runs on
    // repos with many open PRs always check the exact same bounded subset.
    let mut peers = req.peers.clone();
    peers.sort_by(|a, b| {
        a.number
            .unwrap_or(u64::MAX)
            .cmp(&b.number.unwrap_or(u64::MAX))
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.oid.cmp(&b.oid))
    });
    let peers_total = peers.len();
    let cap = req.max_peers.max(1);
    let truncated = peers_total > cap;
    peers.truncate(cap);

    let (head_files_at_base, head_files_truncated) =
        match diff_tree_paths(&repo, &base_oid, &head_oid) {
            Ok(res) => res,
            Err(err) => {
                return RefCollisionReport::failed(format!(
                    "failed to list files changed between base and head: {err}"
                ));
            }
        };
    let head_file_set: BTreeSet<String> = head_files_at_base.iter().cloned().collect();

    // Resolve all peer OIDs up front.
    let resolved_peers: Vec<(RefPeer, Result<String, String>, Option<String>)> = peers
        .into_iter()
        .map(|peer| {
            let oid_res = resolve_commit_oid(&repo, &peer.oid);
            let peer_base = peer
                .base_oid
                .as_deref()
                .and_then(|b| resolve_commit_oid(&repo, b).ok());
            (peer, oid_res, peer_base)
        })
        .collect();

    // Open one quarantine merge-tree stream for all pairwise merge checks.
    let needs_stream = resolved_peers
        .iter()
        .any(|(_, oid_res, _)| matches!(oid_res, Ok(oid) if oid != &head_oid));
    let mut stream_res = if needs_stream {
        Some(ObjectQuarantine::open_stream(&repo, overall))
    } else {
        None
    };

    // Cache symbol spans per (common_base, file_path) across all peers.
    let mut symbol_cache: HashMap<(String, String), Result<(Vec<CodeintelFileSymbol>, SymbolSource), String>> =
        HashMap::new();
    // Cache head diff hunks per (common_base, file_path).
    let mut head_hunk_cache: HashMap<(String, String), Result<Vec<OldSideHunk>, String>> =
        HashMap::new();

    let mut peer_reports = Vec::with_capacity(resolved_peers.len());
    let mut summary = RefCollisionSummary::default();

    for (peer, oid_res, peer_base_opt) in resolved_peers {
        let label = scrub_text(&peer.label, 128);
        let title = peer.title.as_deref().map(|t| scrub_text(t, 200));
        let url = peer.url.as_deref().map(|u| scrub_text(u, 512));

        let peer_oid = match oid_res {
            Ok(oid) => oid,
            Err(reason) => {
                summary.unknown_merges += 1;
                peer_reports.push(PeerCollisionReport {
                    label,
                    oid: scrub_text(&peer.oid, 128),
                    number: peer.number,
                    title,
                    url,
                    same_head: false,
                    merge: MergeCandidate::Unknown {
                        reason: scrub_text(&reason, 512),
                    },
                    files: Vec::new(),
                    files_truncated: false,
                    has_collision: false,
                });
                continue;
            }
        };

        if peer_oid == head_oid {
            peer_reports.push(PeerCollisionReport {
                label,
                oid: peer_oid,
                number: peer.number,
                title,
                url,
                same_head: true,
                merge: MergeCandidate::Clean {
                    tree: String::new(),
                },
                files: Vec::new(),
                files_truncated: false,
                has_collision: false,
            });
            continue;
        }

        // 1. Pairwise merge-tree check inside ObjectQuarantine::open_stream.
        let merge = match stream_res.as_mut() {
            Some(Ok(stream)) => {
                let pair_deadline = Instant::now()
                    .checked_add(PAIR_BUDGET)
                    .unwrap_or(overall)
                    .min(overall);
                stream.merge_candidate_until(&head_oid, &peer_oid, pair_deadline)
            }
            Some(Err(err)) => MergeCandidate::Unknown {
                reason: scrub_text(&err.to_string(), 512),
            },
            None => MergeCandidate::Unknown {
                reason: "merge-tree stream was not opened".to_string(),
            },
        };

        let mut conflict_paths: BTreeSet<String> = BTreeSet::new();
        match &merge {
            MergeCandidate::Conflict { paths, .. } => {
                summary.merge_conflicts += 1;
                conflict_paths.extend(paths.iter().cloned());
            }
            MergeCandidate::Unknown { .. } => {
                summary.unknown_merges += 1;
            }
            MergeCandidate::Clean { .. } => {}
        }

        // 2. Determine overlapping files between target head and peer.
        let peer_base = peer_base_opt.as_deref().unwrap_or(&base_oid);
        let (peer_files, peer_files_truncated) = match diff_tree_paths(&repo, peer_base, &peer_oid)
        {
            Ok(res) => res,
            Err(_) => (Vec::new(), false),
        };
        let mut overlapping: BTreeSet<String> = peer_files
            .into_iter()
            .filter(|p| head_file_set.contains(p))
            .collect();
        // Always include exact merge-tree conflict paths even if diff-tree was capped.
        overlapping.extend(conflict_paths.iter().cloned());

        // Common old-side base for symbol comparison: if both sides share the
        // same base commit, use it directly; otherwise compute their merge-base
        // so both diffs use identical old-side line coordinates.
        let common_base = if peer_base == base_oid {
            Ok(base_oid.clone())
        } else {
            merge_base(&repo, &head_oid, &peer_oid)
        };

        // 3. Classify each overlapping file.
        let mut file_entries = Vec::with_capacity(overlapping.len());
        for path in overlapping {
            let entry = match &common_base {
                Ok(cb) => classify_file_between_refs(
                    &repo,
                    &repo_str,
                    cb,
                    &head_oid,
                    &peer_oid,
                    &req.head_label,
                    &label,
                    &path,
                    &mut symbol_cache,
                    &mut head_hunk_cache,
                ),
                Err(reason) => FileCollisionEntry {
                    path: path.clone(),
                    kind: EntityCollisionKind::FileLevel,
                    symbol_source: SymbolSource::Fallback,
                    shared_symbols: Vec::new(),
                    contended_lines: Vec::new(),
                    reason: scrub_text(
                        &format!("could not determine common base commit: {reason}"),
                        512,
                    ),
                },
            };

            match entry.kind {
                EntityCollisionKind::SharedSymbol => summary.shared_symbol_files += 1,
                EntityCollisionKind::ContendedLine => summary.contended_line_files += 1,
                EntityCollisionKind::FileLevel => summary.file_level_files += 1,
                EntityCollisionKind::DisjointSymbols => summary.disjoint_symbol_files += 1,
            }
            file_entries.push(entry);
        }

        let has_merge_conflict = matches!(merge, MergeCandidate::Conflict { .. });
        let has_symbol_or_file_collision = file_entries.iter().any(|f| {
            matches!(
                f.kind,
                EntityCollisionKind::SharedSymbol
                    | EntityCollisionKind::ContendedLine
                    | EntityCollisionKind::FileLevel
            )
        });
        let has_collision = has_merge_conflict || has_symbol_or_file_collision;
        if has_collision {
            summary.conflicting_peers += 1;
        }

        peer_reports.push(PeerCollisionReport {
            label,
            oid: peer_oid,
            number: peer.number,
            title,
            url,
            same_head: false,
            merge,
            files: file_entries,
            files_truncated: head_files_truncated || peer_files_truncated,
            has_collision,
        });
    }

    let peers_checked = peer_reports.len();
    let has_collisions = summary.conflicting_peers > 0;
    let mut ok = true;
    let mut error = String::new();
    if truncated {
        ok = false;
        error = format!(
            "{peers_total} peers exceed the cap of {cap}; only the first {peers_checked} were checked"
        );
    } else if summary.unknown_merges > 0 {
        ok = false;
        error = format!(
            "{} peer merge check(s) returned unknown",
            summary.unknown_merges
        );
    }

    RefCollisionReport {
        ok,
        error: scrub_text(&error, 1024),
        base_oid,
        head_oid,
        head_label: scrub_text(&req.head_label, 128),
        peers_total,
        peers_checked,
        truncated,
        has_collisions,
        summary,
        peers: peer_reports,
    }
}

#[allow(clippy::too_many_arguments)]
fn classify_file_between_refs(
    repo: &Path,
    repo_str: &str,
    common_base: &str,
    head_oid: &str,
    peer_oid: &str,
    head_label: &str,
    peer_label: &str,
    path: &str,
    symbol_cache: &mut HashMap<
        (String, String),
        Result<(Vec<CodeintelFileSymbol>, SymbolSource), String>,
    >,
    head_hunk_cache: &mut HashMap<(String, String), Result<Vec<OldSideHunk>, String>>,
) -> FileCollisionEntry {
    let sym_key = (common_base.to_string(), path.to_string());
    let sym_result = symbol_cache
        .entry(sym_key.clone())
        .or_insert_with(|| resolve_base_symbols(repo, repo_str, common_base, path));

    let (symbols, symbol_source) = match sym_result {
        Ok((syms, src)) => (syms.as_slice(), *src),
        Err(reason) => {
            return FileCollisionEntry {
                path: path.to_string(),
                kind: EntityCollisionKind::FileLevel,
                symbol_source: SymbolSource::Fallback,
                shared_symbols: Vec::new(),
                contended_lines: Vec::new(),
                reason: scrub_text(reason, 512),
            };
        }
    };

    let head_hunks = head_hunk_cache
        .entry(sym_key)
        .or_insert_with(|| diff_old_side_hunks(repo, common_base, head_oid, path));
    let peer_hunks = diff_old_side_hunks(repo, common_base, peer_oid, path);

    let mut parties = Vec::with_capacity(2);
    let mut failures = Vec::new();

    match head_hunks {
        Ok(hunks) => match party_edits(path, symbols, hunks) {
            Ok(edits) => parties.push(edits),
            Err(reason) => failures.push(PartyFailure::other(format!("{head_label}: {reason}"))),
        },
        Err(reason) => failures.push(PartyFailure::other(format!("{head_label}: {reason}"))),
    }

    match peer_hunks {
        Ok(ref hunks) => match party_edits(path, symbols, hunks) {
            Ok(edits) => parties.push(edits),
            Err(reason) => failures.push(PartyFailure::other(format!("{peer_label}: {reason}"))),
        },
        Err(reason) => failures.push(PartyFailure::other(format!("{peer_label}: {reason}"))),
    }

    let verdict: EntityCollisionVerdict = classify_parties(path, &parties, &failures);
    let final_source = if verdict.kind == EntityCollisionKind::FileLevel && !failures.is_empty() {
        SymbolSource::Fallback
    } else {
        symbol_source
    };

    FileCollisionEntry {
        path: verdict.path,
        kind: verdict.kind,
        symbol_source: final_source,
        shared_symbols: verdict
            .shared_symbols
            .into_iter()
            .map(|s| scrub_text(&s, 200))
            .collect(),
        contended_lines: verdict.contended_lines,
        reason: scrub_text(&verdict.reason, 512),
    }
}

/// Resolves a commit ref or full OID to a verified full hex commit OID.
fn resolve_commit_oid(repo: &Path, rev: &str) -> Result<String, String> {
    let trimmed = rev.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(format!("invalid git revision {rev:?}"));
    }
    let spec = format!("{trimmed}^{{commit}}");
    let out = git_text(repo, &["rev-parse", "--verify", &spec])
        .map_err(|e| format!("could not resolve commit {trimmed:?}: {}", e.into_message()))?;
    let oid = out.trim().to_string();
    if !is_full_oid(&oid) {
        return Err(format!("resolved revision {trimmed:?} is not a full OID"));
    }
    Ok(oid)
}

fn merge_base(repo: &Path, a: &str, b: &str) -> Result<String, String> {
    let out = git_text(repo, &["merge-base", a, b])
        .map_err(|e| format!("git merge-base failed: {}", e.into_message()))?;
    let oid = out.trim().to_string();
    if !is_full_oid(&oid) {
        return Err("git merge-base did not return a full OID".to_string());
    }
    Ok(oid)
}

/// Lists paths changed between `base_oid` and `head_oid`, sorted and bounded.
fn diff_tree_paths(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
) -> Result<(Vec<String>, bool), String> {
    let run = git_captured(
        repo,
        &[
            "-c",
            "core.quotepath=off",
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--name-only",
            "-z",
            base_oid,
            head_oid,
        ],
    )
    .map_err(|e| e.into_message())?;
    let run = run.require_complete("git").map_err(|e| e.into_message())?;
    if !run.success {
        return Err(format!(
            "git diff-tree exited with status {}",
            run.status_code
        ));
    }
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for raw in run.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let path = String::from_utf8_lossy(raw).into_owned();
        paths.insert(path);
    }
    let truncated = paths.len() > MAX_FILES_PER_COMMIT;
    let out: Vec<String> = paths.into_iter().take(MAX_FILES_PER_COMMIT).collect();
    Ok((out, truncated))
}

/// Extracts old-side unified=0 diff hunks for `file_path` between `base_oid` and `head_oid`.
fn diff_old_side_hunks(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    file_path: &str,
) -> Result<Vec<OldSideHunk>, String> {
    let spec = format!(":(literal){file_path}");
    let text = git_text(
        repo,
        &[
            "-c",
            "core.quotepath=off",
            "diff",
            "--no-textconv",
            "--unified=0",
            base_oid,
            head_oid,
            "--",
            spec.as_str(),
        ],
    )
    .map_err(|e| format!("git diff failed: {}", e.into_message()))?;

    if !text.trim().is_empty() && !text.lines().any(|line| line.starts_with("@@")) {
        return Err("diff has no hunk headers (binary or mode-only change)".to_string());
    }
    let mut hunks = parse_old_side_ranges(&text);
    hunks.sort();
    hunks.dedup();
    if hunks.is_empty() {
        return Err("no hunks in diff against base commit".to_string());
    }
    if hunks.len() > MAX_HUNKS_PER_PARTY {
        return Err(format!(
            "diff has {} hunks (cap {MAX_HUNKS_PER_PARTY})",
            hunks.len()
        ));
    }
    Ok(hunks)
}

/// Resolves symbol spans for `file_path` at `base_oid`.
///
/// Prefers a matching DevMap SQLite generation when present, otherwise reads
/// the base-commit git blob directly and extracts symbol spans via vendored
/// `devmap-extract`. Fails closed with an explicit reason for unsupported,
/// binary, oversized, or unparseable files so callers fall back to `FileLevel`.
fn resolve_base_symbols(
    repo: &Path,
    repo_str: &str,
    base_oid: &str,
    file_path: &str,
) -> Result<(Vec<CodeintelFileSymbol>, SymbolSource), String> {
    // 1. Prefer DevMap SQLite store when it exists and matches `base_oid`.
    let devmap_spans = codeintel::symbols_for_file(repo_str, file_path, base_oid);
    if devmap_spans.available
        && devmap_spans.head_matches
        && !devmap_spans.truncated
        && !devmap_spans.items.is_empty()
        && devmap_spans.items.iter().all(|s| s.span_start_line != 0)
        && devmap_spans.items.iter().any(|s| s.kind != "File")
    {
        return Ok((devmap_spans.items, SymbolSource::Devmap));
    }

    // 2. Otherwise read the base-commit git blob directly.
    let object_spec = format!("{base_oid}:{file_path}");
    let run = git_captured(repo, &["cat-file", "blob", &object_spec])
        .map_err(|e| format!("failed to read base blob: {}", e.into_message()))?;
    if run.incomplete.is_some() || (run.stdout.len() as u64) > devmap_extract::MAX_SOURCE_BYTES {
        return Err(format!(
            "base blob exceeds {} byte symbol-extraction limit",
            devmap_extract::MAX_SOURCE_BYTES
        ));
    }
    if !run.success {
        return Err("file does not exist at base commit (added or renamed)".to_string());
    }
    if run.stdout.contains(&0) {
        return Err("base blob is binary".to_string());
    }
    let source = String::from_utf8(run.stdout)
        .map_err(|_| "base blob is not valid UTF-8".to_string())?;

    extract_symbols_from_source(file_path, &source)
        .map(|syms| (syms, SymbolSource::BaseBlobExtract))
}

/// Extracts symbol line spans from `source` using vendored `devmap-extract`
/// declaration scanning plus conservative body-extent resolution.
pub(crate) fn extract_symbols_from_source(
    file_path: &str,
    source: &str,
) -> Result<Vec<CodeintelFileSymbol>, String> {
    let lang = devmap_extract::detect_language(Path::new(file_path));
    if !devmap_extract::fallback::applies_to(lang) {
        return Err(format!(
            "unsupported language '{lang}' for symbol extraction"
        ));
    }
    let scan = devmap_extract::fallback::scan_declarations_in(lang, file_path, source);
    if scan.truncated > 0 || scan.skipped_long_lines > 0 || scan.unread_bytes > 0 {
        return Err(format!(
            "symbol extraction incomplete for '{lang}' (truncated={}, skipped_long_lines={}, unread_bytes={})",
            scan.truncated, scan.skipped_long_lines, scan.unread_bytes
        ));
    }
    if scan.symbols.is_empty() {
        return Err(format!("no declarations extracted for '{lang}' file"));
    }

    let line_starts = compute_line_starts(source);
    let mut out = Vec::with_capacity(scan.symbols.len());

    for sym in &scan.symbols {
        let (start_line, raw_end_line) = sym.span.line_range(source);
        let start_line = start_line as u32;
        let raw_end_line = raw_end_line as u32;
        if start_line == 0 {
            continue;
        }
        let end_line = if raw_end_line > start_line || matches!(lang, "css" | "html" | "lean") {
            raw_end_line.max(start_line)
        } else if is_brace_delimited(lang) {
            resolve_brace_body_end_line(source, &line_starts, sym.span.start_byte, start_line)?
        } else if lang == "python" {
            resolve_python_body_end_line(source, start_line)
        } else {
            return Err(format!(
                "body span resolution unsupported for language '{lang}'"
            ));
        };

        out.push(CodeintelFileSymbol {
            symbol_name: sym.name.clone(),
            qualified_name: sym.qualified_name.clone(),
            kind: sym.kind.as_str().to_string(),
            span_start_line: start_line,
            span_end_line: end_line.max(start_line),
        });
    }

    if out.is_empty() {
        return Err(format!("no usable symbol spans extracted for '{lang}' file"));
    }
    Ok(out)
}

fn is_brace_delimited(lang: &str) -> bool {
    matches!(
        lang,
        "rust"
            | "javascript"
            | "typescript"
            | "tsx"
            | "jsx"
            | "go"
            | "java"
            | "c"
            | "cpp"
            | "csharp"
            | "c_sharp"
            | "swift"
            | "kotlin"
            | "scala"
            | "dart"
            | "php"
            | "solidity"
            | "objc"
            | "cuda"
            | "hcl"
            | "protobuf"
            | "proto"
            | "svelte"
            | "astro"
    )
}

fn compute_line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn byte_to_line_1based(line_starts: &[usize], byte_idx: usize) -> u32 {
    match line_starts.binary_search(&byte_idx) {
        Ok(i) => (i + 1) as u32,
        Err(i) => i.max(1) as u32,
    }
}

/// Scans forward from `start_byte` in a brace-delimited language to find the
/// closing `}` (or terminating `;` before any `{`) of a declaration.
///
/// Fails closed if braces do not balance before EOF.
fn resolve_brace_body_end_line(
    source: &str,
    line_starts: &[usize],
    start_byte: usize,
    start_line: u32,
) -> Result<u32, String> {
    let bytes = source.as_bytes();
    let mut i = start_byte.min(bytes.len());
    let mut depth: i32 = 0;
    let mut saw_open_brace = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut in_double_quote = false;
    let mut in_backtick = false;
    let mut in_single_quote = false;

    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();

        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if in_block_comment {
            if b == b'*' && next == Some(b'/') {
                in_block_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_double_quote {
            if b == b'\\' && next.is_some() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double_quote = false;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'\\' && next.is_some() {
                i += 2;
                continue;
            }
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        if in_single_quote {
            if b == b'\\' && next.is_some() {
                i += 2;
                continue;
            }
            if b == b'\'' || b == b'\n' {
                in_single_quote = false;
            }
            i += 1;
            continue;
        }

        if b == b'/' && next == Some(b'/') {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'/' && next == Some(b'*') {
            in_block_comment = true;
            i += 2;
            continue;
        }
        if b == b'"' {
            in_double_quote = true;
            i += 1;
            continue;
        }
        if b == b'`' {
            in_backtick = true;
            i += 1;
            continue;
        }
        if b == b'\'' {
            // Avoid mistaking Rust lifetimes like `'a` for a char literal:
            // only enter single-quote mode when a closing `'` appears within
            // 4 bytes (covers `'x'`, `'\n'`, `'\x7f'`).
            let has_close = bytes
                .get(i + 1..(i + 6).min(bytes.len()))
                .is_some_and(|slice| slice.contains(&b'\''));
            if has_close {
                in_single_quote = true;
            }
            i += 1;
            continue;
        }

        if b == b'{' {
            saw_open_brace = true;
            depth += 1;
        } else if b == b'}' {
            if !saw_open_brace {
                return Err("unexpected closing brace before declaration body".to_string());
            }
            depth -= 1;
            if depth == 0 {
                return Ok(byte_to_line_1based(line_starts, i).max(start_line));
            }
        } else if b == b';' && !saw_open_brace {
            return Ok(byte_to_line_1based(line_starts, i).max(start_line));
        }

        i += 1;
    }

    if saw_open_brace {
        Err("unbalanced braces while resolving symbol spans".to_string())
    } else {
        Ok(start_line)
    }
}

/// Resolves the end line of a Python `def` or `class` declaration using indentation.
fn resolve_python_body_end_line(source: &str, start_line: u32) -> u32 {
    let lines: Vec<&str> = source.lines().collect();
    let idx = (start_line as usize).saturating_sub(1);
    let Some(decl_line) = lines.get(idx) else {
        return start_line;
    };
    let decl_indent = leading_indent(decl_line);
    let mut end_line = start_line;

    for (offset, line) in lines.iter().enumerate().skip(idx + 1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if leading_indent(line) <= decl_indent {
            break;
        }
        end_line = (offset + 1) as u32;
    }
    end_line
}

fn leading_indent(line: &str) -> usize {
    line.bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .map(|b| if b == b'\t' { 4 } else { 1 })
        .sum()
}

/// Scrubs secrets, strips control characters and HTML comment terminators, and
/// bounds length so reports never leak credentials or break Markdown/HTML.
fn scrub_text(raw: &str, max_chars: usize) -> String {
    let redacted = dc_redact::redact_secrets(raw);
    let mut out = String::with_capacity(redacted.len().min(max_chars));
    for ch in redacted.chars() {
        if out.chars().count() >= max_chars {
            out.push('…');
            break;
        }
        if ch == '\n' || ch == '\r' || ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out.replace("-->", "--\\>")
}

fn short_oid(oid: &str) -> &str {
    let end = oid.len().min(10);
    &oid[..end]
}

fn md_escape_cell(text: &str) -> String {
    text.replace('|', "\\|").replace('`', "'")
}

/// Renders a bounded, deterministic Markdown report suitable for terminals,
/// GitHub Step Summaries, and sticky PR comments.
pub fn render_markdown(report: &RefCollisionReport, include_marker: bool) -> String {
    let mut out = String::new();
    if include_marker {
        out.push_str(STICKY_COMMENT_MARKER);
        out.push('\n');
    }

    if !report.ok && !report.has_collisions && report.peers_checked == 0 {
        out.push_str("### Waylode Collision Check — Error\n\n");
        out.push_str(&format!("> {}\n", report.error));
        return out;
    }

    if report.has_collisions {
        out.push_str("### Waylode Collision Check — Collisions Detected\n\n");
    } else {
        out.push_str("### Waylode Collision Check — Clean\n\n");
    }

    out.push_str(&format!(
        "Comparing `{}` (`{}`) against **{}** peer(s) from base `{}`.\n\n",
        md_escape_cell(&report.head_label),
        short_oid(&report.head_oid),
        report.peers_checked,
        short_oid(&report.base_oid),
    ));

    if !report.ok && !report.error.is_empty() {
        out.push_str(&format!("> **Warning:** {}\n\n", report.error));
    }

    if !report.has_collisions && report.summary.disjoint_symbol_files == 0 {
        out.push_str("No overlapping symbols or merge conflicts detected.\n");
        return out;
    }

    let interesting: Vec<&PeerCollisionReport> = report
        .peers
        .iter()
        .filter(|p| p.has_collision || !p.files.is_empty() || matches!(p.merge, MergeCandidate::Unknown { .. }))
        .collect();

    if interesting.is_empty() {
        out.push_str("No overlapping symbols or merge conflicts detected.\n");
        return out;
    }

    out.push_str("| Peer | Merge | Overlapping Files & Symbols |\n");
    out.push_str("| --- | --- | --- |\n");

    for peer in interesting.iter().take(MAX_MARKDOWN_PEERS) {
        let peer_col = if let Some(ref url) = peer.url {
            if url.starts_with("https://") {
                format!("[{}]({}) (`{}`)", md_escape_cell(&peer.label), url, short_oid(&peer.oid))
            } else {
                format!("{} (`{}`)", md_escape_cell(&peer.label), short_oid(&peer.oid))
            }
        } else {
            format!("{} (`{}`)", md_escape_cell(&peer.label), short_oid(&peer.oid))
        };

        let merge_col = match &peer.merge {
            MergeCandidate::Clean { .. } => "Clean".to_string(),
            MergeCandidate::Conflict { paths, paths_total } => {
                let shown: Vec<String> = paths
                    .iter()
                    .take(MAX_MARKDOWN_CONFLICT_PATHS)
                    .map(|p| format!("`{}`", md_escape_cell(p)))
                    .collect();
                let extra = paths_total.saturating_sub(shown.len());
                if extra > 0 {
                    format!("**Conflict** ({} + {extra} more)", shown.join(", "))
                } else {
                    format!("**Conflict** ({})", shown.join(", "))
                }
            }
            MergeCandidate::Unknown { reason } => {
                format!("Unknown ({})", md_escape_cell(reason))
            }
        };

        let mut file_parts = Vec::new();
        for f in peer.files.iter().take(MAX_MARKDOWN_FILES_PER_PEER) {
            let desc = match f.kind {
                EntityCollisionKind::SharedSymbol => format!(
                    "`{}`: **shared symbol(s)** {}",
                    md_escape_cell(&f.path),
                    f.shared_symbols
                        .iter()
                        .map(|s| format!("`{}`", md_escape_cell(s)))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                EntityCollisionKind::ContendedLine => {
                    format!("`{}`: **contended lines**", md_escape_cell(&f.path))
                }
                EntityCollisionKind::FileLevel => format!(
                    "`{}`: file-level ({})",
                    md_escape_cell(&f.path),
                    md_escape_cell(&f.reason)
                ),
                EntityCollisionKind::DisjointSymbols => {
                    format!("`{}`: disjoint symbols", md_escape_cell(&f.path))
                }
            };
            file_parts.push(desc);
        }
        if peer.files.len() > MAX_MARKDOWN_FILES_PER_PEER {
            file_parts.push(format!(
                "+ {} more file(s)",
                peer.files.len() - MAX_MARKDOWN_FILES_PER_PEER
            ));
        }
        let files_col = if file_parts.is_empty() {
            "—".to_string()
        } else {
            file_parts.join("<br>")
        };

        out.push_str(&format!("| {peer_col} | {merge_col} | {files_col} |\n"));
    }

    if interesting.len() > MAX_MARKDOWN_PEERS {
        out.push_str(&format!(
            "\n*Showing first {MAX_MARKDOWN_PEERS} of {} peers with findings.*\n",
            interesting.len()
        ));
    }

    out.push_str(&format!(
        "\n**Summary:** {} conflicting peer(s), {} merge conflict(s), {} shared-symbol file(s), {} file-level fallback(s), {} disjoint-symbol file(s).\n",
        report.summary.conflicting_peers,
        report.summary.merge_conflicts,
        report.summary.shared_symbol_files,
        report.summary.file_level_files,
        report.summary.disjoint_symbol_files,
    ));

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Waylode Test")
            .env("GIT_AUTHOR_EMAIL", "test@waylode.invalid")
            .env("GIT_COMMITTER_NAME", "Waylode Test")
            .env("GIT_COMMITTER_EMAIL", "test@waylode.invalid")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_repo_with_base() -> (tempfile::TempDir, String) {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        run_git(root, &["init", "-b", "main"]);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "pub fn alpha(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 2;\n    b\n}\n\npub fn beta(y: i32) -> i32 {\n    let c = y + 10;\n    let d = c * 3;\n    d\n}\n",
        )
        .unwrap();
        fs::write(root.join("notes.md"), "# Notes\n\nline one\nline two\n").unwrap();
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-m", "base"]);
        let base_oid = run_git(root, &["rev-parse", "HEAD"]);
        (dir, base_oid)
    }

    fn commit_branch(
        root: &Path,
        base_oid: &str,
        branch: &str,
        rel_path: &str,
        content: &str,
    ) -> String {
        run_git(root, &["checkout", "-b", branch, base_oid]);
        fs::write(root.join(rel_path), content).unwrap();
        run_git(root, &["add", rel_path]);
        run_git(root, &["commit", "-m", branch]);
        run_git(root, &["rev-parse", "HEAD"])
    }

    #[test]
    fn detects_shared_symbol_disjoint_symbols_and_file_level_in_single_and_bare_repo() {
        let (dir, base_oid) = init_repo_with_base();
        let root = dir.path();

        // Target branch edits alpha() line 2 and notes.md line 3.
        let head_oid = {
            run_git(root, &["checkout", "-b", "pr-head", &base_oid]);
            fs::write(
                root.join("src/lib.rs"),
                "pub fn alpha(x: i32) -> i32 {\n    let a = x + 100;\n    let b = a * 2;\n    b\n}\n\npub fn beta(y: i32) -> i32 {\n    let c = y + 10;\n    let d = c * 3;\n    d\n}\n",
            )
            .unwrap();
            fs::write(root.join("notes.md"), "# Notes\n\nline one edited by head\nline two\n")
                .unwrap();
            run_git(root, &["add", "."]);
            run_git(root, &["commit", "-m", "head"]);
            run_git(root, &["rev-parse", "HEAD"])
        };

        // Peer 1 edits alpha() line 3 -> SharedSymbol (same function, different line, merge-tree clean or conflict).
        let peer_shared = commit_branch(
            root,
            &base_oid,
            "peer-shared",
            "src/lib.rs",
            "pub fn alpha(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 99;\n    b\n}\n\npub fn beta(y: i32) -> i32 {\n    let c = y + 10;\n    let d = c * 3;\n    d\n}\n",
        );

        // Peer 2 edits beta() line 9 -> DisjointSymbols, merge-tree Clean.
        let peer_disjoint = commit_branch(
            root,
            &base_oid,
            "peer-disjoint",
            "src/lib.rs",
            "pub fn alpha(x: i32) -> i32 {\n    let a = x + 1;\n    let b = a * 2;\n    b\n}\n\npub fn beta(y: i32) -> i32 {\n    let c = y + 10;\n    let d = c * 42;\n    d\n}\n",
        );

        // Peer 3 edits notes.md (markdown -> unsupported language -> FileLevel fallback).
        let peer_markdown = commit_branch(
            root,
            &base_oid,
            "peer-md",
            "notes.md",
            "# Notes\n\nline one edited by peer\nline two\n",
        );

        // Clone to a bare repository to verify bare-repo support with zero worktrees.
        let bare_dir = tempfile::TempDir::new().unwrap();
        run_git(
            bare_dir.path(),
            &["clone", "--bare", root.to_str().unwrap(), "."],
        );

        for repo_path in [root, bare_dir.path()] {
            let req = RefCollisionRequest::new(
                repo_path.to_str().unwrap(),
                &base_oid,
                &head_oid,
                vec![
                    RefPeer {
                        label: "PR #1".to_string(),
                        oid: peer_shared.clone(),
                        base_oid: None,
                        number: Some(1),
                        title: Some("Edit alpha".to_string()),
                        url: Some("https://github.com/acme/repo/pull/1".to_string()),
                    },
                    RefPeer {
                        label: "PR #2".to_string(),
                        oid: peer_disjoint.clone(),
                        base_oid: None,
                        number: Some(2),
                        title: Some("Edit beta".to_string()),
                        url: None,
                    },
                    RefPeer {
                        label: "PR #3".to_string(),
                        oid: peer_markdown.clone(),
                        base_oid: None,
                        number: Some(3),
                        title: Some("Edit notes".to_string()),
                        url: None,
                    },
                ],
            );

            let report = check_ref_collisions(&req);
            assert!(report.ok, "report failed: {}", report.error);
            assert!(report.has_collisions);
            assert_eq!(report.peers.len(), 3);

            // PR #1: SharedSymbol on alpha
            let p1 = &report.peers[0];
            assert_eq!(p1.label, "PR #1");
            assert!(p1.has_collision);
            assert_eq!(p1.files.len(), 1);
            assert_eq!(p1.files[0].kind, EntityCollisionKind::SharedSymbol);
            assert_eq!(p1.files[0].symbol_source, SymbolSource::BaseBlobExtract);
            assert!(p1.files[0]
                .shared_symbols
                .iter()
                .any(|s| s.contains("alpha")));

            // PR #2: DisjointSymbols, Clean merge -> no collision!
            let p2 = &report.peers[1];
            assert_eq!(p2.label, "PR #2");
            assert!(!p2.has_collision);
            assert!(matches!(p2.merge, MergeCandidate::Clean { .. }));
            assert_eq!(p2.files.len(), 1);
            assert_eq!(p2.files[0].kind, EntityCollisionKind::DisjointSymbols);

            // PR #3: Markdown FileLevel fallback + merge conflict on notes.md
            let p3 = &report.peers[2];
            assert_eq!(p3.label, "PR #3");
            assert!(p3.has_collision);
            match &p3.merge {
                MergeCandidate::Conflict { paths, paths_total } => {
                    assert_eq!(paths, &vec!["notes.md".to_string()]);
                    assert_eq!(*paths_total, 1);
                }
                other => panic!("expected merge conflict on notes.md, got {other:?}"),
            }
            assert_eq!(p3.files[0].kind, EntityCollisionKind::FileLevel);
            assert_eq!(p3.files[0].symbol_source, SymbolSource::Fallback);
        }
    }

    #[test]
    fn does_not_mutate_object_database_during_merge_tree_checks() {
        let (dir, base_oid) = init_repo_with_base();
        let root = dir.path();

        let head_oid = commit_branch(
            root,
            &base_oid,
            "head-conflict",
            "src/lib.rs",
            "pub fn alpha(x: i32) -> i32 {\n    let a = x + 500;\n    let b = a * 2;\n    b\n}\n\npub fn beta(y: i32) -> i32 {\n    let c = y + 10;\n    let d = c * 3;\n    d\n}\n",
        );
        let peer_oid = commit_branch(
            root,
            &base_oid,
            "peer-conflict",
            "src/lib.rs",
            "pub fn alpha(x: i32) -> i32 {\n    let a = x + 900;\n    let b = a * 2;\n    b\n}\n\npub fn beta(y: i32) -> i32 {\n    let c = y + 10;\n    let d = c * 3;\n    d\n}\n",
        );

        let before = run_git(root, &["count-objects", "-v"]);
        let req = RefCollisionRequest::new(
            root.to_str().unwrap(),
            &base_oid,
            &head_oid,
            vec![RefPeer {
                label: "peer-conflict".to_string(),
                oid: peer_oid,
                base_oid: None,
                number: None,
                title: None,
                url: None,
            }],
        );
        let report = check_ref_collisions(&req);
        let after = run_git(root, &["count-objects", "-v"]);

        assert!(report.ok);
        assert!(report.has_collisions);
        assert_eq!(before, after, "quarantined merge-tree must not mutate object DB");
    }

    #[test]
    fn redacts_secrets_and_renders_deterministic_bounded_markdown() {
        let (dir, base_oid) = init_repo_with_base();
        let root = dir.path();
        let head_oid = commit_branch(
            root,
            &base_oid,
            "head-clean",
            "src/lib.rs",
            "pub fn alpha(x: i32) -> i32 {\n    let a = x + 2;\n    let b = a * 2;\n    b\n}\n\npub fn beta(y: i32) -> i32 {\n    let c = y + 10;\n    let d = c * 3;\n    d\n}\n",
        );
        let peer_oid = commit_branch(
            root,
            &base_oid,
            "peer-secret",
            "src/lib.rs",
            "pub fn alpha(x: i32) -> i32 {\n    let a = x + 3;\n    let b = a * 2;\n    b\n}\n\npub fn beta(y: i32) -> i32 {\n    let c = y + 10;\n    let d = c * 3;\n    d\n}\n",
        );

        let fake_token = "ghp_1234567890abcdef1234567890abcdef1234";
        let req = RefCollisionRequest::new(
            root.to_str().unwrap(),
            &base_oid,
            &head_oid,
            vec![RefPeer {
                label: format!("PR #9 {fake_token} -->"),
                oid: peer_oid,
                base_oid: None,
                number: Some(9),
                title: Some(format!("Leak {fake_token}")),
                url: None,
            }],
        );

        let report = check_ref_collisions(&req);
        let json = serde_json::to_string(&report).unwrap();
        let md = render_markdown(&report, true);

        assert!(!json.contains(fake_token), "JSON must redact credentials");
        assert!(!md.contains(fake_token), "Markdown must redact credentials");
        assert!(md.starts_with(STICKY_COMMENT_MARKER));
        assert!(!report.peers[0].label.contains("-->"));
    }

    #[test]
    fn python_indentation_symbol_spans_classify_body_edits() {
        let py = "def foo(x):\n    y = x + 1\n    return y\n\ndef bar(z):\n    return z * 2\n";
        let syms = extract_symbols_from_source("app.py", py).unwrap();
        assert_eq!(syms.len(), 2);
        assert_eq!(syms[0].symbol_name, "foo");
        assert_eq!((syms[0].span_start_line, syms[0].span_end_line), (1, 3));
        assert_eq!(syms[1].symbol_name, "bar");
        assert_eq!((syms[1].span_start_line, syms[1].span_end_line), (5, 6));
    }

    #[test]
    fn unbalanced_braces_fail_closed_to_file_level() {
        let broken = "pub fn broken() {\n    let x = 1;\n";
        let err = extract_symbols_from_source("broken.rs", broken).unwrap_err();
        assert!(err.contains("unbalanced braces"), "got: {err}");
    }
}
