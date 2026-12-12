//! Ref-based symbol collision and merge-conflict analysis over commit OIDs.
//!
//! Unlike [`super::entity_collision::classify_overlapping_path`], which reads
//! local dirty worktrees, this engine operates strictly on commit OIDs inside
//! any repository — including shallow bare mirrors — without checking out a
//! working tree. It combines:
//!
//! 1. Pairwise committed merge conflict checks through
//!    [`ObjectQuarantine::open_stream`] (`git merge-tree --stdin`), writing
//!    scratch objects into an ephemeral quarantine deleted on drop.
//! 2. Old-side unified diff hunk parsing via
//!    [`super::entity_collision::parse_old_side_ranges`] against each branch's
//!    base commit OID.
//! 3. Symbol span resolution at the base OID (preferring a matching DevMap
//!    index when present, otherwise extracting symbol spans in-memory from
//!    `git show <base>:<path>` without persisting plaintext files).
//! 4. Classification through [`super::entity_collision::party_edits`] and
//!    [`super::entity_collision::classify_parties`], explicitly degrading to
//!    [`EntityCollisionKind::FileLevel`] whenever symbol extraction is
//!    unavailable or a hunk cannot be placed.

use crate::codeintel::{self, CodeintelFileSymbol};
use crate::engine::git_cli::{git_captured_with_stdin_timeout, git_text_with_timeout};
use crate::engine::git_writer::is_full_oid;
use crate::engine::object_quarantine::{refuse_partial_clone, MergeCandidate, ObjectQuarantine};
use crate::engine::validate_repo_git_safe;
use crate::insights::entity_collision::{
    classify_parties, parse_old_side_ranges, party_edits, EntityCollisionKind,
    EntityCollisionVerdict, LineRange, OldSideHunk, PartyEdits, PartyFailure,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

/// Upper bound on blob bytes read in-memory from `git show <oid>:<path>` for
/// structural symbol extraction.
const MAX_BLOB_BYTES: usize = 2 * 1024 * 1024;

/// Maximum number of changed files analyzed per pull request / ref branch.
const MAX_CHANGED_FILES_PER_REF: usize = 512;

/// Maximum number of peer branches evaluated against a target ref in one pass.
pub const MAX_REF_PEERS: usize = 64;

/// Default wall-clock budget for a single ref collision analysis pass.
pub const DEFAULT_REF_ANALYSIS_BUDGET: Duration = Duration::from_secs(30);

/// Per-pair budget inside [`ObjectQuarantine::open_stream`].
const PAIR_MERGE_BUDGET: Duration = Duration::from_secs(5);

/// Per-command git timeout for diff / show / merge-base reads.
const GIT_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// One ref-backed branch or pull request identified solely by commit OIDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefBranch {
    /// Stable identifier (e.g. `"pr-42"` or `"42"`).
    pub id: String,
    /// Human-readable label (e.g. `"PR #42 (feat/auth)"`).
    pub label: String,
    /// Base commit OID (e.g. PR base SHA).
    pub base_oid: String,
    /// Head commit OID (e.g. PR head SHA).
    pub head_oid: String,
}

/// How symbol spans were obtained for a file during ref-based analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolExtractionSource {
    /// Resolved from an existing DevMap index matching the base OID.
    DevMap,
    /// Extracted in-memory from the base commit blob (`git show`).
    InMemoryAst,
    /// Symbol extraction was unavailable; degraded explicitly to file-level.
    Unavailable,
}

/// One overlapping file verdict between the target ref and a peer ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefPathCollision {
    pub path: String,
    pub verdict: EntityCollisionVerdict,
    /// Primary 1-based line range on the target PR's diff for inline annotations.
    pub target_line_start: u32,
    pub target_line_end: u32,
    pub extraction_source: SymbolExtractionSource,
}

/// Collision report between the target ref and one competing peer ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefPeerCollision {
    pub peer_id: String,
    pub peer_label: String,
    pub peer_head_oid: String,
    pub merge_verdict: MergeCandidate,
    pub path_collisions: Vec<RefPathCollision>,
}

impl RefPeerCollision {
    /// True when this peer has a confirmed symbol collision, contended lines,
    /// or a committed git merge-tree conflict.
    pub fn has_blocking_conflict(&self) -> bool {
        matches!(self.merge_verdict, MergeCandidate::Conflict { .. })
            || self.path_collisions.iter().any(|c| {
                matches!(
                    c.verdict.kind,
                    EntityCollisionKind::SharedSymbol | EntityCollisionKind::ContendedLine
                )
            })
    }

    /// True when this peer has any non-blocking file-level degradation warning.
    pub fn has_degraded_warning(&self) -> bool {
        self.path_collisions
            .iter()
            .any(|c| c.verdict.kind == EntityCollisionKind::FileLevel)
            || matches!(self.merge_verdict, MergeCandidate::Unknown { .. })
    }
}

/// Complete ref-based collision analysis result for a target branch/PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefCollisionReport {
    pub ok: bool,
    pub error: Option<String>,
    pub target: RefBranch,
    /// Resolved merge-base OID for the target branch.
    pub target_merge_base: Option<String>,
    /// Touched files and symbols extracted for the target branch (used for
    /// zero-knowledge relay presence joining).
    pub target_touched: RefTouchedSymbols,
    pub peers_checked: usize,
    pub peers_truncated: bool,
    pub peer_collisions: Vec<RefPeerCollision>,
}

impl RefCollisionReport {
    /// True when any peer has a confirmed symbol collision, contended line, or
    /// committed merge-tree conflict.
    pub fn has_blocking_conflicts(&self) -> bool {
        self.peer_collisions
            .iter()
            .any(RefPeerCollision::has_blocking_conflict)
    }

    /// True when any path degraded to file-level warnings or a merge check was
    /// inconclusive.
    pub fn has_degraded_warnings(&self) -> bool {
        self.peer_collisions
            .iter()
            .any(RefPeerCollision::has_degraded_warning)
            || !self.target_touched.file_only_paths.is_empty()
    }
}

/// Touched files and symbol join keys for one ref branch, plus primary diff
/// line spans for Check Run annotations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefTouchedSymbols {
    pub base_oid: String,
    pub head_oid: String,
    /// Repo-relative paths changed by this ref.
    pub changed_paths: Vec<String>,
    /// Per-path symbol join keys (when symbol extraction succeeded).
    pub symbols_by_path: BTreeMap<String, Vec<String>>,
    /// Paths where symbol extraction could not run or hunks could not be
    /// placed, mapped to the explicit degradation reason.
    pub file_only_paths: BTreeMap<String, String>,
    /// Primary 1-based `(start_line, end_line)` on the new/target side for
    /// each changed path, used to place inline Check Run annotations.
    pub annotation_lines_by_path: BTreeMap<String, (u32, u32)>,
}

/// Internal per-file diff + hunk extraction for a ref branch.
struct RefFileDiff {
    old_hunks: Vec<OldSideHunk>,
    annotation_range: (u32, u32),
    diff_error: Option<String>,
}

/// Analyzes `target` against `peers` inside `repo_path` (bare or non-bare)
/// using commit OIDs only. Never checks out a working tree and never mutates
/// the repository's object database.
pub fn analyze_ref_collisions(
    repo_path: &Path,
    target: &RefBranch,
    peers: &[RefBranch],
    budget: Duration,
) -> RefCollisionReport {
    let started = Instant::now();
    let deadline = started.checked_add(budget).unwrap_or(started);

    let repo_str = repo_path.to_string_lossy();
    let repo = match validate_repo_git_safe(&repo_str) {
        Ok(r) => r,
        Err(err) => {
            return RefCollisionReport {
                ok: false,
                error: Some(err.into_message()),
                target: target.clone(),
                target_merge_base: None,
                target_touched: RefTouchedSymbols::default(),
                peers_checked: 0,
                peers_truncated: false,
                peer_collisions: Vec::new(),
            };
        }
    };

    if let Err(err) = refuse_partial_clone(&repo) {
        return RefCollisionReport {
            ok: false,
            error: Some(err.into_message()),
            target: target.clone(),
            target_merge_base: None,
            target_touched: RefTouchedSymbols::default(),
            peers_checked: 0,
            peers_truncated: false,
            peer_collisions: Vec::new(),
        };
    }

    if !is_full_oid(&target.base_oid) || !is_full_oid(&target.head_oid) {
        return RefCollisionReport {
            ok: false,
            error: Some("target branch base_oid and head_oid must be full hex commit OIDs".into()),
            target: target.clone(),
            target_merge_base: None,
            target_touched: RefTouchedSymbols::default(),
            peers_checked: 0,
            peers_truncated: false,
            peer_collisions: Vec::new(),
        };
    }

    let target_merge_base = resolve_merge_base(&repo, &target.base_oid, &target.head_oid, deadline)
        .unwrap_or_else(|_| target.base_oid.clone());

    let (target_touched, target_diffs) =
        collect_ref_touched(&repo, &target_merge_base, &target.head_oid, deadline);
    let target_path_set: BTreeSet<&str> = target_touched
        .changed_paths
        .iter()
        .map(String::as_str)
        .collect();

    let peers_truncated = peers.len() > MAX_REF_PEERS;
    let active_peers: Vec<&RefBranch> = peers
        .iter()
        .filter(|p| p.id != target.id && is_full_oid(&p.base_oid) && is_full_oid(&p.head_oid))
        .take(MAX_REF_PEERS)
        .collect();

    // Step 1: Run batched merge-tree checks over one ObjectQuarantine::open_stream.
    let mut merge_verdicts: Vec<MergeCandidate> = Vec::with_capacity(active_peers.len());
    if !active_peers.is_empty() {
        match ObjectQuarantine::open_stream(&repo, deadline) {
            Ok(mut stream) => {
                for peer in &active_peers {
                    if target.head_oid == peer.head_oid {
                        merge_verdicts.push(MergeCandidate::Unknown {
                            reason: "target and peer share identical head OID".into(),
                        });
                        continue;
                    }
                    let pair_deadline = Instant::now()
                        .checked_add(PAIR_MERGE_BUDGET)
                        .unwrap_or(deadline)
                        .min(deadline);
                    merge_verdicts.push(stream.merge_candidate_until(
                        &target.head_oid,
                        &peer.head_oid,
                        pair_deadline,
                    ));
                }
            }
            Err(err) => {
                let reason = err.to_string();
                for _ in &active_peers {
                    merge_verdicts.push(MergeCandidate::Unknown {
                        reason: reason.clone(),
                    });
                }
            }
        }
    }

    // Step 2: For each peer, find overlapping changed files and classify at symbol level.
    let mut peer_collisions = Vec::new();
    for (peer, merge_verdict) in active_peers.iter().zip(merge_verdicts) {
        if Instant::now() >= deadline {
            break;
        }
        let peer_base = resolve_merge_base(&repo, &peer.base_oid, &peer.head_oid, deadline)
            .unwrap_or_else(|_| peer.base_oid.clone());
        let peer_paths =
            changed_paths_between(&repo, &peer_base, &peer.head_oid, deadline).unwrap_or_default();

        // Include both diff-overlapping paths and merge-tree conflicted paths.
        let mut overlapping: BTreeSet<String> = peer_paths
            .iter()
            .filter(|p| target_path_set.contains(p.as_str()))
            .cloned()
            .collect();
        if let MergeCandidate::Conflict { ref paths, .. } = merge_verdict {
            for p in paths {
                overlapping.insert(p.clone());
            }
        }

        let mut path_collisions = Vec::new();
        for path in overlapping {
            if Instant::now() >= deadline {
                break;
            }
            let collision = classify_ref_pair_path(
                &repo,
                &path,
                &target_merge_base,
                target,
                target_diffs.get(&path),
                &peer_base,
                peer,
                deadline,
            );
            path_collisions.push(collision);
        }

        let has_signal = !path_collisions.is_empty()
            || matches!(
                merge_verdict,
                MergeCandidate::Conflict { .. } | MergeCandidate::Unknown { .. }
            );
        if has_signal {
            peer_collisions.push(RefPeerCollision {
                peer_id: peer.id.clone(),
                peer_label: peer.label.clone(),
                peer_head_oid: peer.head_oid.clone(),
                merge_verdict,
                path_collisions,
            });
        }
    }

    RefCollisionReport {
        ok: true,
        error: None,
        target: target.clone(),
        target_merge_base: Some(target_merge_base),
        target_touched,
        peers_checked: active_peers.len(),
        peers_truncated,
        peer_collisions,
    }
}

/// Extracts touched files and symbol join keys for a single commit range
/// (`base_oid..head_oid`) without checking out a working tree.
pub fn extract_touched_symbols_for_ref(
    repo_path: &Path,
    base_oid: &str,
    head_oid: &str,
    budget: Duration,
) -> Result<RefTouchedSymbols, CommandError> {
    let deadline = Instant::now()
        .checked_add(budget)
        .unwrap_or_else(Instant::now);
    let repo_str = repo_path.to_string_lossy();
    let repo = validate_repo_git_safe(&repo_str)?;
    if !is_full_oid(base_oid) || !is_full_oid(head_oid) {
        return Err("base_oid and head_oid must be full hex commit OIDs".into());
    }
    let merge_base = resolve_merge_base(&repo, base_oid, head_oid, deadline)
        .unwrap_or_else(|_| base_oid.to_string());
    let (touched, _) = collect_ref_touched(&repo, &merge_base, head_oid, deadline);
    Ok(touched)
}

fn collect_ref_touched(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    deadline: Instant,
) -> (RefTouchedSymbols, BTreeMap<String, RefFileDiff>) {
    let mut touched = RefTouchedSymbols {
        base_oid: base_oid.to_string(),
        head_oid: head_oid.to_string(),
        changed_paths: Vec::new(),
        symbols_by_path: BTreeMap::new(),
        file_only_paths: BTreeMap::new(),
        annotation_lines_by_path: BTreeMap::new(),
    };
    let mut diffs = BTreeMap::new();

    let paths = match changed_paths_between(repo, base_oid, head_oid, deadline) {
        Ok(p) => p,
        Err(_) => return (touched, diffs),
    };

    for path in paths.into_iter().take(MAX_CHANGED_FILES_PER_REF) {
        if Instant::now() >= deadline {
            break;
        }
        touched.changed_paths.push(path.clone());
        let diff_info = diff_ref_file(repo, base_oid, head_oid, &path, deadline);
        touched
            .annotation_lines_by_path
            .insert(path.clone(), diff_info.annotation_range);

        if let Some(ref err) = diff_info.diff_error {
            touched.file_only_paths.insert(path.clone(), err.clone());
        } else if diff_info.old_hunks.is_empty() {
            touched.file_only_paths.insert(
                path.clone(),
                "no text hunks in diff (binary, mode-only, or empty)".into(),
            );
        } else {
            match resolve_symbols_at_oid(repo, base_oid, &path, deadline) {
                Ok((symbols, _source)) => {
                    match party_edits(&path, &symbols, &diff_info.old_hunks) {
                        Ok(edits) => {
                            touched
                                .symbols_by_path
                                .insert(path.clone(), edits.keys.into_iter().collect());
                        }
                        Err(reason) => {
                            touched.file_only_paths.insert(path.clone(), reason);
                        }
                    }
                }
                Err(reason) => {
                    touched.file_only_paths.insert(path.clone(), reason);
                }
            }
        }

        diffs.insert(path, diff_info);
    }

    (touched, diffs)
}

#[allow(clippy::too_many_arguments)]
fn classify_ref_pair_path(
    repo: &Path,
    path: &str,
    target_base: &str,
    target: &RefBranch,
    cached_target_diff: Option<&RefFileDiff>,
    peer_base: &str,
    peer: &RefBranch,
    deadline: Instant,
) -> RefPathCollision {
    // Compare both branches against their shared base when possible so old-side
    // line numbers align for adjacency / ContendedLine detection.
    let shared_base = resolve_merge_base(repo, &target.head_oid, &peer.head_oid, deadline)
        .ok()
        .filter(|oid| is_full_oid(oid));
    let eval_target_base = shared_base.as_deref().unwrap_or(target_base);
    let eval_peer_base = shared_base.as_deref().unwrap_or(peer_base);

    let owned_target_diff;
    let target_diff = if shared_base.as_deref() == Some(target_base) {
        match cached_target_diff {
            Some(d) => d,
            None => {
                owned_target_diff =
                    diff_ref_file(repo, eval_target_base, &target.head_oid, path, deadline);
                &owned_target_diff
            }
        }
    } else {
        owned_target_diff = diff_ref_file(repo, eval_target_base, &target.head_oid, path, deadline);
        &owned_target_diff
    };

    let peer_diff = diff_ref_file(repo, eval_peer_base, &peer.head_oid, path, deadline);

    let (target_line_start, target_line_end) = target_diff.annotation_range;

    let mut parties: Vec<PartyEdits> = Vec::new();
    let mut failures: Vec<PartyFailure> = Vec::new();
    let mut extraction_source = SymbolExtractionSource::Unavailable;

    let sym_target = resolve_symbols_at_oid(repo, eval_target_base, path, deadline);
    let sym_peer = if eval_peer_base == eval_target_base {
        sym_target.clone()
    } else {
        resolve_symbols_at_oid(repo, eval_peer_base, path, deadline)
    };

    for (label, diff_info, sym_res) in [
        (&target.label, target_diff, sym_target),
        (&peer.label, &peer_diff, sym_peer),
    ] {
        if let Some(ref err) = diff_info.diff_error {
            failures.push(PartyFailure::other(format!("{label}: {err}")));
            continue;
        }
        if diff_info.old_hunks.is_empty() {
            failures.push(PartyFailure::other(format!(
                "{label}: no hunks in diff (binary, mode-only, or empty)"
            )));
            continue;
        }
        match sym_res {
            Ok((symbols, source)) => {
                if extraction_source == SymbolExtractionSource::Unavailable {
                    extraction_source = source;
                }
                match party_edits(path, &symbols, &diff_info.old_hunks) {
                    Ok(edits) => parties.push(edits),
                    Err(reason) => {
                        failures.push(PartyFailure::other(format!("{label}: {reason}")));
                    }
                }
            }
            Err(reason) => {
                failures.push(PartyFailure::other(format!("{label}: {reason}")));
            }
        }
    }

    let verdict = classify_parties(path, &parties, &failures);
    if verdict.kind == EntityCollisionKind::FileLevel {
        extraction_source = SymbolExtractionSource::Unavailable;
    }

    RefPathCollision {
        path: path.to_string(),
        verdict,
        target_line_start,
        target_line_end,
        extraction_source,
    }
}

fn remaining_timeout(deadline: Instant) -> Duration {
    deadline
        .saturating_duration_since(Instant::now())
        .min(GIT_READ_TIMEOUT)
        .max(Duration::from_millis(250))
}

fn resolve_merge_base(
    repo: &Path,
    a: &str,
    b: &str,
    deadline: Instant,
) -> Result<String, CommandError> {
    let out = git_text_with_timeout(repo, &["merge-base", a, b], remaining_timeout(deadline))?;
    let oid = out.trim();
    if is_full_oid(oid) {
        Ok(oid.to_string())
    } else {
        Err(format!("git merge-base returned invalid OID: {oid:?}").into())
    }
}

fn changed_paths_between(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    deadline: Instant,
) -> Result<Vec<String>, CommandError> {
    let run = git_captured_with_stdin_timeout(
        repo,
        &[
            "-c",
            "core.quotepath=off",
            "diff",
            "--name-only",
            "-z",
            base_oid,
            head_oid,
        ],
        b"",
        remaining_timeout(deadline),
    )?;
    if run.status_code != 0 {
        return Err(format!(
            "git diff --name-only failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    let mut paths = Vec::new();
    for raw in run.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        if let Ok(s) = std::str::from_utf8(raw) {
            if !s.is_empty() {
                paths.push(s.to_string());
            }
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn diff_ref_file(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    file_path: &str,
    deadline: Instant,
) -> RefFileDiff {
    let spec = format!(":(literal){file_path}");
    let args = [
        "-c",
        "core.quotepath=off",
        "diff",
        "--no-textconv",
        "--unified=0",
        base_oid,
        head_oid,
        "--",
        spec.as_str(),
    ];
    let text = match git_text_with_timeout(repo, &args, remaining_timeout(deadline)) {
        Ok(t) => t,
        Err(err) => {
            return RefFileDiff {
                old_hunks: Vec::new(),
                annotation_range: (1, 1),
                diff_error: Some(format!("git diff failed: {}", err.into_message())),
            };
        }
    };

    if !text.trim().is_empty() && !text.lines().any(|line| line.starts_with("@@")) {
        return RefFileDiff {
            old_hunks: Vec::new(),
            annotation_range: (1, 1),
            diff_error: Some("diff has no text hunks (binary or unparsed)".into()),
        };
    }

    let old_hunks = parse_old_side_ranges(&text);
    let annotation_range = first_new_side_line_range(&text)
        .or_else(|| first_old_side_line_range(&old_hunks))
        .unwrap_or((1, 1));

    RefFileDiff {
        old_hunks,
        annotation_range,
        diff_error: None,
    }
}

/// Extracts the first 1-based new-side `(start, end)` line range from a
/// `--unified=0` diff so GitHub Check Run annotations highlight the PR's line.
fn first_new_side_line_range(diff: &str) -> Option<(u32, u32)> {
    for line in diff.lines() {
        let Some(rest) = line.strip_prefix("@@ ") else {
            continue;
        };
        let mut tokens = rest.split_whitespace();
        let _old = tokens.next()?;
        let new_tok = tokens.next()?.strip_prefix('+')?;
        let (start, count) = match new_tok.split_once(',') {
            Some((s, c)) => (s.parse::<u32>().ok()?, c.parse::<u32>().ok()?),
            None => (new_tok.parse::<u32>().ok()?, 1),
        };
        let start = start.max(1);
        let end = if count == 0 {
            start
        } else {
            start.saturating_add(count - 1)
        };
        return Some((start, end));
    }
    None
}

fn first_old_side_line_range(hunks: &[OldSideHunk]) -> Option<(u32, u32)> {
    for hunk in hunks {
        match *hunk {
            OldSideHunk::Modified(LineRange { start, end }) => {
                return Some((start.max(1), end.max(1)))
            }
            OldSideHunk::Insertion { after } => {
                let line = after.max(1);
                return Some((line, line));
            }
            OldSideHunk::Unparsed => continue,
        }
    }
    None
}

/// Resolves symbol spans for `file_path` at `base_oid`.
///
/// 1. Prefers an existing DevMap index if available and matching `base_oid`.
/// 2. Otherwise reads the blob in-memory via `git show <base_oid>:<file_path>`
///    and runs the built-in structural/tree-sitter extractor.
fn resolve_symbols_at_oid(
    repo: &Path,
    base_oid: &str,
    file_path: &str,
    deadline: Instant,
) -> Result<(Vec<CodeintelFileSymbol>, SymbolExtractionSource), String> {
    let repo_str = repo.to_string_lossy();
    let indexed = codeintel::symbols_for_file(&repo_str, file_path, base_oid);
    if indexed.available
        && indexed.head_matches
        && !indexed.truncated
        && !indexed.items.is_empty()
        && !indexed.items.iter().any(|s| s.span_start_line == 0)
        && indexed.items.iter().any(|s| s.kind != "File")
    {
        return Ok((indexed.items, SymbolExtractionSource::DevMap));
    }

    let spec = format!("{base_oid}:{file_path}");
    let run =
        git_captured_with_stdin_timeout(repo, &["show", &spec], b"", remaining_timeout(deadline))
            .map_err(|e| format!("could not read base blob {spec}: {}", e.into_message()))?;
    if run.status_code != 0 {
        return Err(format!(
            "base blob {file_path} not present at {base_oid} (newly added file)"
        ));
    }
    if run.stdout.len() > MAX_BLOB_BYTES {
        return Err(format!(
            "base blob exceeds {MAX_BLOB_BYTES}-byte extraction limit"
        ));
    }
    let source = std::str::from_utf8(&run.stdout)
        .map_err(|_| "base blob is not valid UTF-8 (binary file)".to_string())?;

    let symbols = extract_symbols_from_source(file_path, source);
    if symbols.is_empty() {
        return Err(format!(
            "symbol extraction unavailable for {file_path} at {base_oid}"
        ));
    }
    Ok((symbols, SymbolExtractionSource::InMemoryAst))
}

/// In-memory symbol extractor producing [`CodeintelFileSymbol`] spans for
/// common languages so bare-mirror PR analysis works without a prebuilt DevMap
/// database. Falls back gracefully (empty Vec -> explicit `FileLevel` verdict)
/// for unsupported formats.
pub fn extract_symbols_from_source(file_path: &str, source: &str) -> Vec<CodeintelFileSymbol> {
    let ext = Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    match ext.as_str() {
        "js" | "mjs" | "cjs" | "jsx" => extract_js_tree_sitter(file_path, source),
        "rs" => extract_brace_language(file_path, source, BraceLang::Rust),
        "ts" | "tsx" | "mts" | "cts" => {
            extract_brace_language(file_path, source, BraceLang::TypeScript)
        }
        "go" => extract_brace_language(file_path, source, BraceLang::Go),
        "py" => extract_python_symbols(file_path, source),
        _ => Vec::new(),
    }
}

fn extract_js_tree_sitter(file_path: &str, source: &str) -> Vec<CodeintelFileSymbol> {
    let mut parser = tree_sitter::Parser::new();
    let lang = tree_sitter_javascript::LANGUAGE.into();
    if parser.set_language(&lang).is_err() {
        return extract_brace_language(file_path, source, BraceLang::TypeScript);
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_js_nodes(
        file_path,
        source.as_bytes(),
        tree.root_node(),
        None,
        &mut out,
    );
    out
}

fn collect_js_nodes(
    file_path: &str,
    src: &[u8],
    node: tree_sitter::Node<'_>,
    enclosing: Option<&str>,
    out: &mut Vec<CodeintelFileSymbol>,
) {
    let kind = node.kind();
    let mut next_enclosing = enclosing.map(str::to_string);

    let extracted = match kind {
        "function_declaration" | "generator_function_declaration" => node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(src).ok())
            .map(|name| ("Function", name.to_string())),
        "class_declaration" => node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(src).ok())
            .map(|name| ("Class", name.to_string())),
        "method_definition" => node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(src).ok())
            .map(|name| ("Method", name.to_string())),
        "variable_declarator" => {
            let is_fn_val = node.child_by_field_name("value").is_some_and(|v| {
                matches!(
                    v.kind(),
                    "arrow_function" | "function_expression" | "function"
                )
            });
            if is_fn_val {
                node.child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src).ok())
                    .map(|name| ("Function", name.to_string()))
            } else {
                None
            }
        }
        _ => None,
    };

    if let Some((sym_kind, name)) = extracted {
        let start_line = (node.start_position().row as u32).saturating_add(1);
        let end_line = (node.end_position().row as u32).saturating_add(1);
        let qualified = match enclosing {
            Some(parent) => format!("{file_path}::{parent}::{name}"),
            None => format!("{file_path}::{name}"),
        };
        if sym_kind == "Class" {
            next_enclosing = Some(match enclosing {
                Some(parent) => format!("{parent}::{name}"),
                None => name.clone(),
            });
        }
        out.push(CodeintelFileSymbol {
            symbol_name: name,
            qualified_name: qualified,
            kind: sym_kind.into(),
            span_start_line: start_line,
            span_end_line: end_line.max(start_line),
        });
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_js_nodes(file_path, src, child, next_enclosing.as_deref(), out);
    }
}

#[derive(Clone, Copy)]
enum BraceLang {
    Rust,
    TypeScript,
    Go,
}

fn extract_brace_language(
    file_path: &str,
    source: &str,
    lang: BraceLang,
) -> Vec<CodeintelFileSymbol> {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    // Track active brace-delimited items: (kind, name, qualified, start_line, open_depth, has_opened)
    let mut stack: Vec<(String, String, String, u32, i32, bool)> = Vec::new();
    let mut depth: i32 = 0;

    for (idx, raw_line) in lines.iter().enumerate() {
        let line_no = (idx as u32) + 1;
        let trimmed = raw_line.trim();
        let code = strip_line_comment(trimmed);

        if let Some((kind, name)) = detect_brace_decl(code, lang) {
            let parent = stack
                .iter()
                .rev()
                .find(|(k, _, _, _, _, _)| {
                    matches!(k.as_str(), "Impl" | "Class" | "Trait" | "Struct")
                })
                .map(|(_, _, q, _, _, _)| q.as_str());
            let qualified = match parent {
                Some(p) => format!("{p}::{name}"),
                None => format!("{file_path}::{name}"),
            };
            stack.push((kind.into(), name, qualified, line_no, depth, false));
        }

        let (opens, closes) = count_braces(code);
        for _ in 0..opens {
            depth += 1;
            for item in &mut stack {
                if !item.5 && depth > item.4 {
                    item.5 = true;
                }
            }
        }
        for _ in 0..closes {
            depth = (depth - 1).max(0);
            while let Some(top) = stack.last() {
                if top.5 && depth <= top.4 {
                    let (kind, name, qualified, start_line, _, _) = stack.pop().unwrap();
                    out.push(CodeintelFileSymbol {
                        symbol_name: name,
                        qualified_name: qualified,
                        kind,
                        span_start_line: start_line,
                        span_end_line: line_no.max(start_line),
                    });
                } else {
                    break;
                }
            }
        }

        // Single-line item terminated with ';' without braces (e.g. `struct Foo;`, `type X = Y;`).
        if code.ends_with(';') {
            while let Some(top) = stack.last() {
                if !top.5 {
                    let (kind, name, qualified, start_line, _, _) = stack.pop().unwrap();
                    out.push(CodeintelFileSymbol {
                        symbol_name: name,
                        qualified_name: qualified,
                        kind,
                        span_start_line: start_line,
                        span_end_line: line_no.max(start_line),
                    });
                } else {
                    break;
                }
            }
        }
    }

    // Close any unclosed items at EOF.
    let eof_line = (lines.len() as u32).max(1);
    while let Some((kind, name, qualified, start_line, _, _)) = stack.pop() {
        out.push(CodeintelFileSymbol {
            symbol_name: name,
            qualified_name: qualified,
            kind,
            span_start_line: start_line,
            span_end_line: eof_line.max(start_line),
        });
    }

    out.sort_by_key(|s| (s.span_start_line, std::cmp::Reverse(s.span_end_line)));
    out
}

fn strip_line_comment(line: &str) -> &str {
    if let Some(pos) = line.find("//") {
        line[..pos].trim()
    } else {
        line
    }
}

fn count_braces(code: &str) -> (usize, usize) {
    let mut opens = 0usize;
    let mut closes = 0usize;
    let mut in_string: Option<char> = None;
    let mut escaped = false;
    for ch in code.chars() {
        if let Some(quote) = in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == quote {
                in_string = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => in_string = Some(ch),
            '{' => opens += 1,
            '}' => closes += 1,
            _ => {}
        }
    }
    (opens, closes)
}

fn take_ident(s: &str) -> Option<String> {
    let trimmed = s.trim_start();
    let ident: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if ident.is_empty() {
        None
    } else {
        Some(ident)
    }
}

fn detect_brace_decl(code: &str, lang: BraceLang) -> Option<(&'static str, String)> {
    match lang {
        BraceLang::Rust => {
            let mut rest = code;
            for prefix in [
                "pub(crate) ",
                "pub(super) ",
                "pub ",
                "async ",
                "unsafe ",
                "const ",
                "extern \"C\" ",
            ] {
                while let Some(next) = rest.strip_prefix(prefix) {
                    rest = next.trim_start();
                }
            }
            if let Some(after) = rest.strip_prefix("fn ") {
                return take_ident(after).map(|n| ("Function", n));
            }
            if let Some(after) = rest.strip_prefix("struct ") {
                return take_ident(after).map(|n| ("Struct", n));
            }
            if let Some(after) = rest.strip_prefix("enum ") {
                return take_ident(after).map(|n| ("Enum", n));
            }
            if let Some(after) = rest.strip_prefix("trait ") {
                return take_ident(after).map(|n| ("Trait", n));
            }
            if let Some(after) = rest.strip_prefix("impl") {
                if after.starts_with(' ') || after.starts_with('<') {
                    // Extract target type name (last identifier before '{' or 'where').
                    let header = after
                        .split('{')
                        .next()
                        .unwrap_or(after)
                        .split("where")
                        .next()
                        .unwrap_or(after)
                        .trim();
                    let name = header
                        .split_whitespace()
                        .last()
                        .and_then(|tok| take_ident(tok.trim_start_matches('&')))
                        .unwrap_or_else(|| "impl".into());
                    return Some(("Impl", name));
                }
            }
            None
        }
        BraceLang::TypeScript => {
            let mut rest = code;
            for prefix in [
                "export ",
                "default ",
                "declare ",
                "abstract ",
                "public ",
                "private ",
                "protected ",
                "static ",
                "async ",
            ] {
                while let Some(next) = rest.strip_prefix(prefix) {
                    rest = next.trim_start();
                }
            }
            if let Some(after) = rest.strip_prefix("function ") {
                return take_ident(after).map(|n| ("Function", n));
            }
            if let Some(after) = rest.strip_prefix("class ") {
                return take_ident(after).map(|n| ("Class", n));
            }
            if let Some(after) = rest.strip_prefix("interface ") {
                return take_ident(after).map(|n| ("Interface", n));
            }
            if let Some(after) = rest
                .strip_prefix("const ")
                .or_else(|| rest.strip_prefix("let "))
            {
                if code.contains("=>") {
                    return take_ident(after).map(|n| ("Function", n));
                }
            }
            None
        }
        BraceLang::Go => {
            if let Some(after) = code.strip_prefix("func ") {
                let after_recv = if let Some(rest) = after.trim_start().strip_prefix('(') {
                    rest.split_once(')').map(|(_, r)| r.trim_start())?
                } else {
                    after
                };
                return take_ident(after_recv).map(|n| ("Function", n));
            }
            if let Some(after) = code.strip_prefix("type ") {
                return take_ident(after).map(|n| ("Type", n));
            }
            None
        }
    }
}

fn extract_python_symbols(file_path: &str, source: &str) -> Vec<CodeintelFileSymbol> {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    // (indent, kind, name, qualified, start_line)
    let mut stack: Vec<(usize, String, String, String, u32)> = Vec::new();

    for (idx, raw) in lines.iter().enumerate() {
        let line_no = (idx as u32) + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        while let Some(top) = stack.last() {
            if indent <= top.0 {
                let (_, kind, name, qualified, start_line) = stack.pop().unwrap();
                let end_line = line_no.saturating_sub(1).max(start_line);
                out.push(CodeintelFileSymbol {
                    symbol_name: name,
                    qualified_name: qualified,
                    kind,
                    span_start_line: start_line,
                    span_end_line: end_line,
                });
            } else {
                break;
            }
        }

        let decl = if let Some(after) = trimmed
            .strip_prefix("async def ")
            .or_else(|| trimmed.strip_prefix("def "))
        {
            take_ident(after).map(|n| ("Function", n))
        } else if let Some(after) = trimmed.strip_prefix("class ") {
            take_ident(after).map(|n| ("Class", n))
        } else {
            None
        };

        if let Some((kind, name)) = decl {
            let parent = stack
                .iter()
                .rev()
                .find(|(_, k, _, _, _)| k == "Class")
                .map(|(_, _, _, q, _)| q.as_str());
            let qualified = match parent {
                Some(p) => format!("{p}::{name}"),
                None => format!("{file_path}::{name}"),
            };
            stack.push((indent, kind.into(), name, qualified, line_no));
        }
    }

    let eof_line = (lines.len() as u32).max(1);
    while let Some((_, kind, name, qualified, start_line)) = stack.pop() {
        out.push(CodeintelFileSymbol {
            symbol_name: name,
            qualified_name: qualified,
            kind,
            span_start_line: start_line,
            span_end_line: eof_line.max(start_line),
        });
    }

    out.sort_by_key(|s| (s.span_start_line, std::cmp::Reverse(s.span_end_line)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::process::Command;
    use tempfile::TempDir;

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        crate::test_support::pin_git(&mut command);
        let out = command
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn setup_bare_mirror_with_prs() -> (TempDir, std::path::PathBuf, String, String, String, String)
    {
        let tmp = TempDir::new().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-b", "main"]);
        std::fs::create_dir_all(origin.join("src")).unwrap();
        std::fs::write(
            origin.join("src/lib.rs"),
            "pub fn alpha() -> i32 {\n    let a = 1;\n    let b = 2;\n    a + b\n}\n\npub fn beta() -> i32 {\n    let x = 10;\n    let y = 20;\n    x + y\n}\n",
        )
        .unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-m", "base"]);
        let base_oid = git(&origin, &["rev-parse", "HEAD"]);

        // PR 1: edits alpha()
        git(&origin, &["checkout", "-b", "pr-1", &base_oid]);
        std::fs::write(
            origin.join("src/lib.rs"),
            "pub fn alpha() -> i32 {\n    let a = 100;\n    let b = 2;\n    a + b\n}\n\npub fn beta() -> i32 {\n    let x = 10;\n    let y = 20;\n    x + y\n}\n",
        )
        .unwrap();
        git(&origin, &["commit", "-am", "pr1 alpha"]);
        let pr1_oid = git(&origin, &["rev-parse", "HEAD"]);

        // PR 2: also edits alpha() (shared symbol + merge conflict)
        git(&origin, &["checkout", "-b", "pr-2", &base_oid]);
        std::fs::write(
            origin.join("src/lib.rs"),
            "pub fn alpha() -> i32 {\n    let a = 999;\n    let b = 2;\n    a + b\n}\n\npub fn beta() -> i32 {\n    let x = 10;\n    let y = 20;\n    x + y\n}\n",
        )
        .unwrap();
        git(&origin, &["commit", "-am", "pr2 alpha"]);
        let pr2_oid = git(&origin, &["rev-parse", "HEAD"]);

        // PR 3: edits beta() (disjoint symbol, clean merge)
        git(&origin, &["checkout", "-b", "pr-3", &base_oid]);
        std::fs::write(
            origin.join("src/lib.rs"),
            "pub fn alpha() -> i32 {\n    let a = 1;\n    let b = 2;\n    a + b\n}\n\npub fn beta() -> i32 {\n    let x = 10;\n    let y = 99;\n    x + y\n}\n",
        )
        .unwrap();
        git(&origin, &["commit", "-am", "pr3 beta"]);
        let pr3_oid = git(&origin, &["rev-parse", "HEAD"]);

        // Clone as a bare mirror (no working tree!)
        let bare = tmp.path().join("mirror.git");
        git(
            tmp.path(),
            &[
                "clone",
                "--bare",
                origin.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );

        (tmp, bare, base_oid, pr1_oid, pr2_oid, pr3_oid)
    }

    #[test]
    fn ref_collision_detects_shared_symbol_and_disjoint_symbols_on_bare_mirror() {
        let (_tmp, bare, base_oid, pr1_oid, pr2_oid, pr3_oid) = setup_bare_mirror_with_prs();
        let target = RefBranch {
            id: "1".into(),
            label: "PR #1".into(),
            base_oid: base_oid.clone(),
            head_oid: pr1_oid,
        };
        let peers = vec![
            RefBranch {
                id: "2".into(),
                label: "PR #2".into(),
                base_oid: base_oid.clone(),
                head_oid: pr2_oid,
            },
            RefBranch {
                id: "3".into(),
                label: "PR #3".into(),
                base_oid,
                head_oid: pr3_oid,
            },
        ];

        let report = analyze_ref_collisions(&bare, &target, &peers, Duration::from_secs(20));
        assert!(report.ok, "unexpected error: {:?}", report.error);
        assert!(report.has_blocking_conflicts());
        assert_eq!(
            report.target_touched.symbols_by_path.get("src/lib.rs"),
            Some(&vec!["alpha".to_string()])
        );

        let pr2 = report
            .peer_collisions
            .iter()
            .find(|p| p.peer_id == "2")
            .expect("PR #2 collision reported");
        assert!(matches!(pr2.merge_verdict, MergeCandidate::Conflict { .. }));
        assert_eq!(pr2.path_collisions.len(), 1);
        assert_eq!(
            pr2.path_collisions[0].verdict.kind,
            EntityCollisionKind::SharedSymbol
        );
        assert_eq!(
            pr2.path_collisions[0].verdict.shared_symbols,
            vec!["alpha".to_string()]
        );
        assert!(pr2.has_blocking_conflict());

        let pr3 = report
            .peer_collisions
            .iter()
            .find(|p| p.peer_id == "3")
            .expect("PR #3 overlap reported");
        assert!(matches!(pr3.merge_verdict, MergeCandidate::Clean { .. }));
        assert_eq!(
            pr3.path_collisions[0].verdict.kind,
            EntityCollisionKind::DisjointSymbols
        );
        assert!(!pr3.has_blocking_conflict());
    }

    #[test]
    fn ref_collision_degrades_explicitly_to_file_level_for_unsupported_files() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("config.toml"), "a = 1\nb = 2\nc = 3\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "base"]);
        let base_oid = git(&repo, &["rev-parse", "HEAD"]);

        git(&repo, &["checkout", "-b", "pr-1", &base_oid]);
        std::fs::write(repo.join("config.toml"), "a = 10\nb = 2\nc = 3\n").unwrap();
        git(&repo, &["commit", "-am", "pr1"]);
        let pr1_oid = git(&repo, &["rev-parse", "HEAD"]);

        git(&repo, &["checkout", "-b", "pr-2", &base_oid]);
        std::fs::write(repo.join("config.toml"), "a = 1\nb = 2\nc = 30\n").unwrap();
        git(&repo, &["commit", "-am", "pr2"]);
        let pr2_oid = git(&repo, &["rev-parse", "HEAD"]);

        let report = analyze_ref_collisions(
            &repo,
            &RefBranch {
                id: "1".into(),
                label: "PR #1".into(),
                base_oid: base_oid.clone(),
                head_oid: pr1_oid,
            },
            &[RefBranch {
                id: "2".into(),
                label: "PR #2".into(),
                base_oid,
                head_oid: pr2_oid,
            }],
            Duration::from_secs(20),
        );
        assert!(report.ok);
        assert!(!report.has_blocking_conflicts());
        assert!(report.has_degraded_warnings());
        assert_eq!(
            report.peer_collisions[0].path_collisions[0].verdict.kind,
            EntityCollisionKind::FileLevel
        );
        assert_eq!(
            report.peer_collisions[0].path_collisions[0].extraction_source,
            SymbolExtractionSource::Unavailable
        );
    }

    #[test]
    fn js_tree_sitter_extractor_finds_functions_and_class_methods() {
        let src = "class Auth {\n  login(user) {\n    return user;\n  }\n}\nfunction logout() {\n  return true;\n}\n";
        let syms = extract_symbols_from_source("src/auth.js", src);
        let names: Vec<&str> = syms.iter().map(|s| s.qualified_name.as_str()).collect();
        assert!(names.contains(&"src/auth.js::Auth"));
        assert!(names.contains(&"src/auth.js::Auth::login"));
        assert!(names.contains(&"src/auth.js::logout"));
    }
}
