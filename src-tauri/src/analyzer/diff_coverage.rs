//! Working-tree git-diff coverage verification with line-level patch mapping.
//!
//! Computes exact covered and missed counts for lines added or modified in the
//! working tree by parsing unified-0 git diff hunks and mapping those line
//! numbers onto the parsed coverage hit maps. Files edited after their
//! coverage artifact was written are marked `stale` with their prior baseline
//! counts preserved for comparison, and are never reported as `verified`.

use crate::analyzer::coverage::{CoverageTotals, FileHitMaps, STALE_TOLERANCE};
use crate::analyzer::language::LanguageDetector;
use crate::deadline::ScanDeadline;
use crate::engine::git_cli::{git_text_with_timeout, sandbox_join_canonical};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Cap on raw `git diff` output inspected per scan so giant diffs cannot stall
/// coverage refreshes.
const MAX_DIFF_BYTES: usize = 4 * 1024 * 1024;
/// Cap on changed files tracked in one diff-coverage pass.
const MAX_DIFF_FILES: usize = 512;
/// Cap on changed line numbers retained per file for wire serialization and
/// gutter highlighting.
const MAX_CHANGED_LINES_PER_FILE: usize = 4_000;
/// Cap on total changed lines parsed across all files in one diff pass.
const MAX_TOTAL_DIFF_LINES: usize = 250_000;
/// Maximum wall-clock budget for the `git diff` subprocess when no tighter
/// scan deadline applies.
const DIFF_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffCoverageVerdict {
    Verified,
    Partial,
    Stale,
    Unmeasured,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangedFileCoverage {
    pub path: String,
    pub language: String,
    pub color_hex: String,
    pub verdict: DiffCoverageVerdict,
    pub changed_lines_total: usize,
    pub changed_lines_found: usize,
    pub changed_lines_hit: usize,
    pub changed_percentage: f64,
    #[serde(default)]
    pub changed_lines: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_lines_found: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_lines_hit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_percentage: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DiffCoverageSummary {
    pub files: Vec<ChangedFileCoverage>,
    pub changed_lines_found: usize,
    pub changed_lines_hit: usize,
    pub percentage: f64,
    pub verified_files: usize,
    pub partial_files: usize,
    pub stale_files: usize,
    pub unmeasured_files: usize,
    pub truncated: bool,
}

/// Parses `git diff --unified=0` output into a map from normalized repo-relative
/// path to the set of 1-indexed added or modified line numbers in the working
/// tree. Pure-deletion hunks (`+start,0`) contribute no new line numbers.
///
/// Returns `(changed_lines_by_file, truncated)`.
pub fn parse_unified_diff_hunks(diff: &str) -> (BTreeMap<String, BTreeSet<usize>>, bool) {
    let mut truncated = false;
    let slice = if diff.len() > MAX_DIFF_BYTES {
        truncated = true;
        let mut end = MAX_DIFF_BYTES;
        while end > 0 && !diff.is_char_boundary(end) {
            end -= 1;
        }
        &diff[..end]
    } else {
        diff
    };

    let mut out: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut current_file: Option<String> = None;
    let mut total_lines: usize = 0;

    for raw_line in slice.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(rest) = line.strip_prefix("+++ ") {
            let trimmed = rest.trim();
            if trimmed == "/dev/null" {
                current_file = None;
                continue;
            }
            let unquoted = unquote_diff_path(trimmed);
            let stripped = unquoted
                .strip_prefix("b/")
                .unwrap_or(unquoted.as_str())
                .replace('\\', "/");
            let normalized = LanguageDetector::normalize_rel_path(&stripped);
            if normalized.is_empty() {
                current_file = None;
                continue;
            }
            if !out.contains_key(&normalized) && out.len() >= MAX_DIFF_FILES {
                truncated = true;
                current_file = None;
                continue;
            }
            current_file = Some(normalized);
            continue;
        }

        if line.starts_with("--- ") || line.starts_with("diff --git ") {
            if line.starts_with("diff --git ") {
                current_file = None;
            }
            continue;
        }

        if line.starts_with("@@ ") {
            let Some(ref path) = current_file else {
                continue;
            };
            if let Some((start, count)) = parse_new_hunk_range(line) {
                if count == 0 || start == 0 {
                    continue;
                }
                let entry = out.entry(path.clone()).or_default();
                for offset in 0..count {
                    if total_lines >= MAX_TOTAL_DIFF_LINES {
                        truncated = true;
                        break;
                    }
                    let Some(line_no) = start.checked_add(offset) else {
                        truncated = true;
                        break;
                    };
                    if entry.insert(line_no) {
                        total_lines += 1;
                    }
                }
                if total_lines >= MAX_TOTAL_DIFF_LINES {
                    break;
                }
            }
        }
    }

    (out, truncated)
}

/// Extracts `(start, count)` from the `+start[,count]` portion of a unified
/// diff hunk header `@@ -a[,b] +c[,d] @@`.
fn parse_new_hunk_range(header: &str) -> Option<(usize, usize)> {
    let body = header.strip_prefix("@@ ")?;
    let end = body.find(" @@")?;
    let ranges = &body[..end];
    let plus_part = ranges
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix('+'))?;
    match plus_part.split_once(',') {
        Some((start_str, count_str)) => {
            let start = start_str.parse::<usize>().ok()?;
            let count = count_str.parse::<usize>().ok()?;
            Some((start, count))
        }
        None => {
            let start = plus_part.parse::<usize>().ok()?;
            Some((start, 1))
        }
    }
}

fn unquote_diff_path(raw: &str) -> String {
    let s = raw.split('\t').next().unwrap_or(raw).trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1]
            .replace("\\\\", "\\")
            .replace("\\\"", "\"")
    } else {
        s.to_string()
    }
}

/// Runs `git diff --unified=0` for working-tree changes respecting process-gate
/// and scan-deadline budgets. Falls back to `--cached` + unstaged diff on
/// unborn repositories without `HEAD`.
pub(crate) fn collect_working_tree_changed_lines(
    repo: &Path,
    deadline: Option<ScanDeadline>,
) -> (BTreeMap<String, BTreeSet<usize>>, bool) {
    if deadline.is_some_and(|d| d.expired()) {
        return (BTreeMap::new(), true);
    }
    let timeout = match deadline {
        Some(d) => {
            let rem = d.remaining();
            if rem.is_zero() {
                return (BTreeMap::new(), true);
            }
            rem.min(DIFF_TIMEOUT)
        }
        None => DIFF_TIMEOUT,
    };

    let head_args = [
        "-c",
        "core.quotepath=false",
        "diff",
        "--unified=0",
        "--no-color",
        "--no-ext-diff",
        "HEAD",
    ];
    match git_text_with_timeout(repo, &head_args, timeout) {
        Ok(text) => parse_unified_diff_hunks(&text),
        Err(_) => {
            // Unborn repository (no HEAD yet) or git failure: try staged +
            // unstaged diffs if budget remains.
            let mut merged: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
            let mut truncated = false;
            for extra_args in [
                &[
                    "-c",
                    "core.quotepath=false",
                    "diff",
                    "--unified=0",
                    "--no-color",
                    "--no-ext-diff",
                    "--cached",
                ][..],
                &[
                    "-c",
                    "core.quotepath=false",
                    "diff",
                    "--unified=0",
                    "--no-color",
                    "--no-ext-diff",
                ][..],
            ] {
                if deadline.is_some_and(|d| d.expired()) {
                    truncated = true;
                    break;
                }
                let rem = match deadline {
                    Some(d) => {
                        let r = d.remaining();
                        if r.is_zero() {
                            truncated = true;
                            break;
                        }
                        r.min(DIFF_TIMEOUT)
                    }
                    None => DIFF_TIMEOUT,
                };
                if let Ok(text) = git_text_with_timeout(repo, extra_args, rem) {
                    let (parsed, part_trunc) = parse_unified_diff_hunks(&text);
                    if part_trunc {
                        truncated = true;
                    }
                    for (path, lines) in parsed {
                        if !merged.contains_key(&path) && merged.len() >= MAX_DIFF_FILES {
                            truncated = true;
                            continue;
                        }
                        merged.entry(path).or_default().extend(lines);
                    }
                }
            }
            (merged, truncated)
        }
    }
}

fn lookup_hit_map<'a>(maps: &'a FileHitMaps, path: &str) -> Option<&'a BTreeMap<usize, u64>> {
    maps.get(path).or_else(|| {
        maps.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(path))
            .map(|(_, v)| v)
    })
}

fn lookup_mtime(mtimes: &HashMap<String, SystemTime>, path: &str) -> Option<SystemTime> {
    mtimes.get(path).copied().or_else(|| {
        mtimes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(path))
            .map(|(_, v)| *v)
    })
}

fn is_file_newer_than_report(repo: &Path, rel_path: &str, report_mtime: SystemTime) -> bool {
    let Ok(source) = sandbox_join_canonical(repo, rel_path) else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(&source) else {
        return false;
    };
    let Ok(edited) = meta.modified() else {
        return false;
    };
    edited > report_mtime + STALE_TOLERANCE
}

/// Computes per-changed-file and aggregate diff-coverage verification summaries.
///
/// A file flagged as stale by `drop_stale_and_out_of_range` (present in
/// `stale_baselines` without a fresh entry in `fresh_maps`) or edited on disk
/// after `file_report_mtimes` (e.g. on a cache hit after a subsequent edit) is
/// always assigned [`DiffCoverageVerdict::Stale`] with its prior baseline
/// counts preserved and is never reported as [`DiffCoverageVerdict::Verified`].
pub(crate) fn compute_diff_coverage(
    repo: &Path,
    fresh_maps: &FileHitMaps,
    stale_baselines: &FileHitMaps,
    file_report_mtimes: &HashMap<String, SystemTime>,
    deadline: Option<ScanDeadline>,
) -> DiffCoverageSummary {
    let (changed_by_file, diff_truncated) = collect_working_tree_changed_lines(repo, deadline);
    build_diff_coverage_summary(
        repo,
        changed_by_file,
        diff_truncated,
        fresh_maps,
        stale_baselines,
        file_report_mtimes,
    )
}

pub(crate) fn build_diff_coverage_summary(
    repo: &Path,
    changed_by_file: BTreeMap<String, BTreeSet<usize>>,
    mut truncated: bool,
    fresh_maps: &FileHitMaps,
    stale_baselines: &FileHitMaps,
    file_report_mtimes: &HashMap<String, SystemTime>,
) -> DiffCoverageSummary {
    let mut files = Vec::with_capacity(changed_by_file.len());
    let mut total_found = 0usize;
    let mut total_hit = 0usize;
    let mut verified_files = 0usize;
    let mut partial_files = 0usize;
    let mut stale_files = 0usize;
    let mut unmeasured_files = 0usize;

    for (path, changed_set) in changed_by_file {
        let lang = LanguageDetector::detect_from_path(&path);
        let changed_lines_total = changed_set.len();
        let mut changed_lines: Vec<usize> = changed_set.iter().copied().collect();
        if changed_lines.len() > MAX_CHANGED_LINES_PER_FILE {
            changed_lines.truncate(MAX_CHANGED_LINES_PER_FILE);
            truncated = true;
        }

        let fresh_map = lookup_hit_map(fresh_maps, &path);
        let stale_map = lookup_hit_map(stale_baselines, &path);
        let report_mtime = lookup_mtime(file_report_mtimes, &path);

        // Determine staleness: either `drop_stale_and_out_of_range` already
        // dropped this file as stale (no fresh map, has stale baseline), OR
        // the file on disk was edited after its cached report's mtime.
        let became_stale_since_cache = fresh_map.is_some()
            && report_mtime.is_some_and(|mtime| is_file_newer_than_report(repo, &path, mtime));
        let is_stale = (fresh_map.is_none() && stale_map.is_some()) || became_stale_since_cache;

        let entry = if is_stale {
            stale_files += 1;
            let baseline = fresh_map.or(stale_map).map(CoverageTotals::from_map);
            ChangedFileCoverage {
                path,
                language: lang.name.to_string(),
                color_hex: lang.color_hex.to_string(),
                verdict: DiffCoverageVerdict::Stale,
                changed_lines_total,
                changed_lines_found: 0,
                changed_lines_hit: 0,
                changed_percentage: 0.0,
                changed_lines,
                baseline_lines_found: baseline.map(|b| b.lines_found),
                baseline_lines_hit: baseline.map(|b| b.lines_hit),
                baseline_percentage: baseline.map(|b| b.percentage),
            }
        } else if let Some(hit_map) = fresh_map {
            let mut found = 0usize;
            let mut hit = 0usize;
            for &line_no in &changed_set {
                if let Some(&count) = hit_map.get(&line_no) {
                    found += 1;
                    if count > 0 {
                        hit += 1;
                    }
                }
            }
            let totals = CoverageTotals::from_counts(found, hit);
            let verdict = if found == 0 {
                unmeasured_files += 1;
                DiffCoverageVerdict::Unmeasured
            } else if hit == found {
                verified_files += 1;
                DiffCoverageVerdict::Verified
            } else {
                partial_files += 1;
                DiffCoverageVerdict::Partial
            };
            total_found += found;
            total_hit += hit;
            ChangedFileCoverage {
                path,
                language: lang.name.to_string(),
                color_hex: lang.color_hex.to_string(),
                verdict,
                changed_lines_total,
                changed_lines_found: found,
                changed_lines_hit: hit,
                changed_percentage: totals.percentage,
                changed_lines,
                baseline_lines_found: None,
                baseline_lines_hit: None,
                baseline_percentage: None,
            }
        } else {
            unmeasured_files += 1;
            ChangedFileCoverage {
                path,
                language: lang.name.to_string(),
                color_hex: lang.color_hex.to_string(),
                verdict: DiffCoverageVerdict::Unmeasured,
                changed_lines_total,
                changed_lines_found: 0,
                changed_lines_hit: 0,
                changed_percentage: 0.0,
                changed_lines,
                baseline_lines_found: None,
                baseline_lines_hit: None,
                baseline_percentage: None,
            }
        };

        files.push(entry);
    }

    // Surface actionable verdicts first: stale, then partial (most missed
    // changed lines first), then unmeasured, then verified.
    files.sort_by(|a, b| {
        verdict_rank(a.verdict)
            .cmp(&verdict_rank(b.verdict))
            .then_with(|| {
                let a_missed = a.changed_lines_found.saturating_sub(a.changed_lines_hit);
                let b_missed = b.changed_lines_found.saturating_sub(b.changed_lines_hit);
                b_missed.cmp(&a_missed)
            })
            .then_with(|| a.path.cmp(&b.path))
    });

    let overall = CoverageTotals::from_counts(total_found, total_hit);
    DiffCoverageSummary {
        files,
        changed_lines_found: total_found,
        changed_lines_hit: total_hit,
        percentage: overall.percentage,
        verified_files,
        partial_files,
        stale_files,
        unmeasured_files,
        truncated,
    }
}

fn verdict_rank(verdict: DiffCoverageVerdict) -> u8 {
    match verdict {
        DiffCoverageVerdict::Stale => 0,
        DiffCoverageVerdict::Partial => 1,
        DiffCoverageVerdict::Unmeasured => 2,
        DiffCoverageVerdict::Verified => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_added_modified_and_pure_deletion_hunks() {
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -5,0 +6,3 @@ fn a() {}
+line 6
+line 7
+line 8
@@ -12,2 +15,0 @@ fn b() {}
-removed 1
-removed 2
@@ -20 +21 @@ fn c() {}
-old
+new
diff --git a/src/deleted.rs b/src/deleted.rs
--- a/src/deleted.rs
+++ /dev/null
@@ -1,3 +0,0 @@
-gone
";
        let (parsed, truncated) = parse_unified_diff_hunks(diff);
        assert!(!truncated);
        assert_eq!(parsed.len(), 1);
        let lines: Vec<usize> = parsed["src/lib.rs"].iter().copied().collect();
        assert_eq!(lines, vec![6, 7, 8, 21]);
    }

    #[test]
    fn adding_uncovered_lines_to_well_covered_file_yields_partial_verdict() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/app.ts"), "export const x = 1;\n").unwrap();

        // File has 90% overall coverage (18 of 20 lines hit), but 2 of 4 edited lines are missed.
        let mut hit_map = BTreeMap::new();
        for ln in 1..=18 {
            hit_map.insert(ln, 3);
        }
        hit_map.insert(19, 0);
        hit_map.insert(20, 0);

        let mut fresh_maps = FileHitMaps::new();
        fresh_maps.insert("src/app.ts".to_string(), hit_map);

        let mut changed = BTreeMap::new();
        changed.insert("src/app.ts".to_string(), BTreeSet::from([17, 18, 19, 20]));

        let summary = build_diff_coverage_summary(
            &repo,
            changed,
            false,
            &fresh_maps,
            &FileHitMaps::new(),
            &HashMap::new(),
        );

        assert_eq!(summary.files.len(), 1);
        let file = &summary.files[0];
        assert_eq!(file.verdict, DiffCoverageVerdict::Partial);
        assert_eq!(file.changed_lines_found, 4);
        assert_eq!(file.changed_lines_hit, 2);
        assert_eq!(file.changed_percentage, 50.0);
        assert_eq!(summary.partial_files, 1);
        assert_eq!(summary.verified_files, 0);
        assert_eq!(summary.changed_lines_found, 4);
        assert_eq!(summary.changed_lines_hit, 2);
    }

    #[test]
    fn stale_file_is_never_verified_and_preserves_prior_baseline() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/core.rs"), "pub fn f() {}\n").unwrap();

        // Prior baseline had 100% coverage (5/5 lines hit), but the file was dropped as stale.
        let mut baseline_map = BTreeMap::new();
        for ln in 1..=5 {
            baseline_map.insert(ln, 1);
        }
        let mut stale_baselines = FileHitMaps::new();
        stale_baselines.insert("src/core.rs".to_string(), baseline_map);

        let mut changed = BTreeMap::new();
        changed.insert("src/core.rs".to_string(), BTreeSet::from([2, 3]));

        let summary = build_diff_coverage_summary(
            &repo,
            changed,
            false,
            &FileHitMaps::new(),
            &stale_baselines,
            &HashMap::new(),
        );

        assert_eq!(summary.files.len(), 1);
        let file = &summary.files[0];
        assert_eq!(file.verdict, DiffCoverageVerdict::Stale);
        assert_eq!(file.changed_lines_found, 0);
        assert_eq!(file.changed_lines_hit, 0);
        assert_eq!(file.baseline_lines_found, Some(5));
        assert_eq!(file.baseline_lines_hit, Some(5));
        assert_eq!(file.baseline_percentage, Some(100.0));
        assert_eq!(summary.stale_files, 1);
        assert_eq!(summary.verified_files, 0);
    }

    #[test]
    fn cached_fresh_file_transitions_to_stale_when_edited_after_report_mtime() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/edited.rs"), "pub fn g() {}\n").unwrap();

        let mut fresh_maps = FileHitMaps::new();
        fresh_maps.insert(
            "src/edited.rs".to_string(),
            BTreeMap::from([(1, 1), (2, 1)]),
        );
        // Report mtime is 60 seconds in the past, well older than STALE_TOLERANCE.
        let old_report = SystemTime::now() - Duration::from_secs(60);
        let mut mtimes = HashMap::new();
        mtimes.insert("src/edited.rs".to_string(), old_report);

        let mut changed = BTreeMap::new();
        changed.insert("src/edited.rs".to_string(), BTreeSet::from([1]));

        let summary = build_diff_coverage_summary(
            &repo,
            changed,
            false,
            &fresh_maps,
            &FileHitMaps::new(),
            &mtimes,
        );

        assert_eq!(summary.files.len(), 1);
        assert_eq!(summary.files[0].verdict, DiffCoverageVerdict::Stale);
        assert_eq!(summary.files[0].baseline_lines_found, Some(2));
        assert_eq!(summary.files[0].baseline_lines_hit, Some(2));
        assert_eq!(summary.stale_files, 1);
        assert_eq!(summary.verified_files, 0);
    }

    #[test]
    fn all_changed_lines_hit_yields_verified_verdict() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/ok.ts"), "export const ok = true;\n").unwrap();

        let mut fresh_maps = FileHitMaps::new();
        fresh_maps.insert(
            "src/ok.ts".to_string(),
            BTreeMap::from([(1, 4), (2, 2), (3, 0)]),
        );
        let mut changed = BTreeMap::new();
        changed.insert("src/ok.ts".to_string(), BTreeSet::from([1, 2]));

        let summary = build_diff_coverage_summary(
            &repo,
            changed,
            false,
            &fresh_maps,
            &FileHitMaps::new(),
            &HashMap::new(),
        );
        assert_eq!(summary.files[0].verdict, DiffCoverageVerdict::Verified);
        assert_eq!(summary.files[0].changed_lines_found, 2);
        assert_eq!(summary.files[0].changed_lines_hit, 2);
        assert_eq!(summary.files[0].changed_percentage, 100.0);
        assert_eq!(summary.verified_files, 1);
    }

    #[test]
    fn expired_deadline_returns_truncated_without_running_git() {
        let dir = TempDir::new().unwrap();
        let deadline = ScanDeadline::after(Duration::ZERO);
        let (changed, truncated) = collect_working_tree_changed_lines(dir.path(), Some(deadline));
        assert!(changed.is_empty());
        assert!(truncated);
    }
}
