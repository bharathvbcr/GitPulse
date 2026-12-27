// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which uncommitted lines the coverage reports on disk say were run.
//!
//! The added and modified lines of `git diff HEAD` are looked up in the parsed
//! hit maps. A file edited after its report was written is `stale`: its counts
//! describe the old text, so it is never `verified`, and what that report had
//! measured is carried only as a baseline to compare with.
//!
//! Only tracked files are read. An untracked file is in no `git diff`, so it
//! has no row here, and callers must not read "no rows" as "nothing was
//! edited".

use crate::analyzer::coverage::{CoverageTotals, FileHitMaps, STALE_TOLERANCE};
use crate::analyzer::language::LanguageDetector;
use crate::deadline::ScanDeadline;
use crate::engine::git_cli::{git_with_timeout, sandbox_join_canonical};
use dc_regress::change::{ChangeStatus, ChangedRange};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Line numbers sent for one file. The counts always cover every changed line.
const MAX_CHANGED_LINES_PER_FILE: usize = 4_000;
/// The longest `git diff` may take when the scan's own deadline allows more.
const DIFF_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffCoverageVerdict {
    /// Every changed line a report measured was run.
    Verified,
    /// At least one changed line a report measured was not run.
    Partial,
    /// Edited after the report that measured it was written.
    Stale,
    /// No report measured any of its changed lines.
    Unmeasured,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangedFileCoverage {
    pub path: String,
    pub language: String,
    pub color_hex: String,
    pub verdict: DiffCoverageVerdict,
    /// Added and modified lines, instrumented or not.
    pub changed_lines_total: usize,
    /// Those a report measured.
    pub changed_lines_found: usize,
    pub changed_lines_hit: usize,
    pub changed_percentage: f64,
    /// The first [`MAX_CHANGED_LINES_PER_FILE`] changed line numbers.
    #[serde(default)]
    pub changed_lines: Vec<usize>,
    /// Whole-file totals of the report a `stale` file has outlived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<CoverageTotals>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DiffCoverageSummary {
    /// Stale first, then partial, unmeasured and verified.
    pub files: Vec<ChangedFileCoverage>,
    pub changed_lines_found: usize,
    pub changed_lines_hit: usize,
    pub percentage: f64,
    pub verified_files: usize,
    pub partial_files: usize,
    pub stale_files: usize,
    pub unmeasured_files: usize,
    /// The diff, a file's line numbers or the coverage scan itself was cut
    /// short, so a missing or `unmeasured` file may have been measured.
    pub truncated: bool,
}

/// When the reports behind a scan were written, per source file.
#[derive(Debug, Default)]
pub(crate) struct ReportTimes {
    /// The newest report whose lines for this file were kept.
    fresh: HashMap<String, SystemTime>,
    /// The newest report dropped because the file was edited after it, with
    /// what it had measured.
    stale: HashMap<String, (SystemTime, CoverageTotals)>,
}

impl ReportTimes {
    pub(crate) fn note_fresh(&mut self, path: &str, report: SystemTime) {
        let at = self.fresh.entry(path.to_string()).or_insert(report);
        *at = (*at).max(report);
    }

    pub(crate) fn note_stale(
        &mut self,
        path: String,
        report: SystemTime,
        lines: &BTreeMap<usize, u64>,
    ) {
        if self.stale.get(&path).is_none_or(|(at, _)| *at < report) {
            self.stale
                .insert(path, (report, CoverageTotals::from_map(lines)));
        }
    }
}

/// The added and modified lines of each tracked file that differs from `HEAD`.
type ChangedLines = BTreeMap<String, Vec<ChangedRange>>;

/// The changed lines, and whether the list of files was cut. `None` when they
/// cannot be read: no `HEAD` yet, an expired deadline, a diff too large to
/// keep, or one naming a path git had to quote.
fn working_tree_changes(
    repo: &Path,
    deadline: Option<ScanDeadline>,
) -> Option<(ChangedLines, bool)> {
    let timeout = deadline.map_or(DIFF_TIMEOUT, |at| at.remaining().min(DIFF_TIMEOUT));
    if timeout.is_zero() {
        return None;
    }
    // `--no-textconv`: a textconv filter would number lines of its own output.
    // The prefixes and the hunk merging are pinned against `diff.*` settings
    // the parser does not expect.
    let args = [
        "diff",
        "--unified=0",
        "--inter-hunk-context=0",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules",
        "HEAD",
        "--",
    ];
    let diff = git_with_timeout(repo, &args, timeout)
        .map_err(|e| log::debug!(target: "coverage", "changed lines not read: {}", e.message()))
        .ok()?;
    parse_changes(&String::from_utf8_lossy(&diff))
}

/// `diff` without the hunks that only remove lines.
///
/// The parser turns such a hunk into the two unchanged lines around it, and
/// joins those to a real change they touch, after which nothing says that they
/// were never edited. With no context lines the hunk's body is all `-` lines,
/// so everything up to the next header goes with it.
fn without_pure_deletions(diff: &str) -> String {
    let mut kept = String::with_capacity(diff.len());
    let mut dropping = false;
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("@@ ") {
            dropping = rest
                .split(" @@")
                .next()
                .and_then(|ranges| ranges.split_whitespace().find(|r| r.starts_with('+')))
                .is_some_and(|post| post.ends_with(",0"));
        } else if line.starts_with("diff --git ") {
            dropping = false;
        }
        if !dropping {
            kept.push_str(line);
        }
    }
    kept
}

fn parse_changes(diff: &str) -> Option<(ChangedLines, bool)> {
    let set = dc_regress::change::parse_diff(&without_pure_deletions(diff))
        .map_err(|e| log::debug!(target: "coverage", "changed lines not read: {}", e.describe()))
        .ok()?;
    let files = set
        .files
        .into_iter()
        .filter(|file| matches!(file.status, ChangeStatus::Modified | ChangeStatus::Added))
        .filter_map(|file| {
            (!file.ranges.is_empty()).then(|| {
                let path = LanguageDetector::normalize_rel_path(&file.path);
                (path, file.ranges)
            })
        })
        .collect();
    Some((files, set.capped))
}

/// Exact first. Where the filesystem folds case, a report may spell a path
/// differently from git.
fn lookup<'a, V>(map: &'a HashMap<String, V>, path: &str) -> Option<&'a V> {
    map.get(path).or_else(|| {
        cfg!(any(target_os = "macos", windows))
            .then(|| map.iter().find(|(key, _)| key.eq_ignore_ascii_case(path)))
            .flatten()
            .map(|(_, value)| value)
    })
}

fn edited_after(repo: &Path, path: &str, report: SystemTime) -> bool {
    sandbox_join_canonical(repo, path)
        .ok()
        .and_then(|source| std::fs::metadata(source).ok()?.modified().ok())
        .is_some_and(|edited| edited > report + STALE_TOLERANCE)
}

/// Matches the uncommitted edits to `hit_maps`. `None` when the edits cannot
/// be read, which is not "no edits".
pub(crate) fn compute_diff_coverage(
    repo: &Path,
    hit_maps: &FileHitMaps,
    times: &ReportTimes,
    scan_truncated: bool,
    deadline: Option<ScanDeadline>,
) -> Option<DiffCoverageSummary> {
    let (changes, files_cut) = working_tree_changes(repo, deadline)?;
    Some(summarize(
        repo,
        changes,
        scan_truncated || files_cut,
        hit_maps,
        times,
    ))
}

fn summarize(
    repo: &Path,
    changes: ChangedLines,
    truncated: bool,
    hit_maps: &FileHitMaps,
    times: &ReportTimes,
) -> DiffCoverageSummary {
    let mut summary = DiffCoverageSummary {
        truncated,
        ..DiffCoverageSummary::default()
    };
    for (path, ranges) in changes {
        let lang = LanguageDetector::detect_from_path(&path);
        let hits = lookup(hit_maps, &path);
        let stale = lookup(&times.stale, &path);
        // No coverage tool measures a README or a lockfile, so an edit to one
        // is not an unmeasured edit.
        if hits.is_none()
            && stale.is_none()
            && LanguageDetector::coverage_family(lang.name).is_none()
        {
            continue;
        }

        let changed_lines_total = ranges
            .iter()
            .map(|range| (range.end_line as usize + 1).saturating_sub(range.start_line as usize))
            .sum::<usize>();
        if changed_lines_total > MAX_CHANGED_LINES_PER_FILE {
            summary.truncated = true;
        }

        // The cached hit maps outlive an edit made after they were parsed.
        let outlived = hits.filter(|_| {
            lookup(&times.fresh, &path).is_some_and(|report| edited_after(repo, &path, *report))
        });
        let baseline = match (hits, outlived) {
            (_, Some(old)) => Some(CoverageTotals::from_map(old)),
            (None, None) => stale.map(|(_, totals)| *totals),
            (Some(_), None) => None,
        };
        let (mut found, mut hit) = (0usize, 0usize);
        if let (Some(hits), None) = (hits, baseline) {
            for range in &ranges {
                for (_, count) in hits.range(range.start_line as usize..=range.end_line as usize) {
                    found += 1;
                    hit += usize::from(*count > 0);
                }
            }
        }
        let verdict = if baseline.is_some() {
            summary.stale_files += 1;
            DiffCoverageVerdict::Stale
        } else if found == 0 {
            summary.unmeasured_files += 1;
            DiffCoverageVerdict::Unmeasured
        } else if hit < found {
            summary.partial_files += 1;
            DiffCoverageVerdict::Partial
        } else {
            summary.verified_files += 1;
            DiffCoverageVerdict::Verified
        };
        summary.changed_lines_found += found;
        summary.changed_lines_hit += hit;
        summary.files.push(ChangedFileCoverage {
            language: lang.name.to_string(),
            color_hex: lang.color_hex.to_string(),
            verdict,
            changed_lines_total,
            changed_lines_found: found,
            changed_lines_hit: hit,
            changed_percentage: CoverageTotals::from_counts(found, hit).percentage,
            changed_lines: ranges
                .iter()
                .flat_map(|range| range.start_line as usize..=range.end_line as usize)
                .take(MAX_CHANGED_LINES_PER_FILE)
                .collect(),
            baseline,
            path,
        });
    }
    summary.percentage =
        CoverageTotals::from_counts(summary.changed_lines_found, summary.changed_lines_hit)
            .percentage;
    // Already in path order; the sort is stable.
    summary.files.sort_by_key(|file| {
        let rank = match file.verdict {
            DiffCoverageVerdict::Stale => 0,
            DiffCoverageVerdict::Partial => 1,
            DiffCoverageVerdict::Unmeasured => 2,
            DiffCoverageVerdict::Verified => 3,
        };
        let missed = file.changed_lines_found - file.changed_lines_hit;
        (rank, std::cmp::Reverse(missed))
    });
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::CoverageScanner;
    use crate::test_support::git_in;
    use tempfile::TempDir;

    fn range(start_line: u32, end_line: u32) -> ChangedRange {
        ChangedRange {
            start_line,
            end_line,
            deletion_only: false,
        }
    }

    fn one_file(path: &str, ranges: Vec<ChangedRange>) -> ChangedLines {
        BTreeMap::from([(path.to_string(), ranges)])
    }

    /// A repository with one committed source file.
    fn repo_with(rel: &str, content: &str) -> TempDir {
        let dir = TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        write(dir.path(), rel, content);
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-q", "-m", "init"]);
        dir
    }

    fn write(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn set_modified(root: &Path, rel: &str, at: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(root.join(rel))
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test]
    fn deletions_and_removed_files_are_not_changed_lines() {
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -5,0 +6,3 @@ fn a() {}
+line 6
+line 7
+++ b/evil.rs
@@ -12,2 +15,0 @@ fn b() {}
-removed 1
-removed 2
@@ -20 +21 @@ fn c() {}
-old
+new
@@ -23,2 +23,0 @@ fn d() {}
--- removed beside the edit above
-removed too
diff --git a/src/deleted.rs b/src/deleted.rs
--- a/src/deleted.rs
+++ /dev/null
@@ -1,3 +0,0 @@
-gone
";
        let (files, cut) = parse_changes(diff).expect("readable");
        assert!(!cut);
        // The added line reading `++ b/evil.rs` prints like a file header, and
        // lines 22 to 24 around the last removal were not edited.
        assert_eq!(
            files,
            one_file("src/lib.rs", vec![range(6, 8), range(21, 21)])
        );
    }

    #[test]
    fn uncovered_edits_to_a_well_covered_file_are_partial() {
        let dir = TempDir::new().unwrap();
        let hits: BTreeMap<usize, u64> = (1..=20).map(|n| (n, u64::from(n <= 18))).collect();
        let maps = FileHitMaps::from([("src/app.ts".to_string(), hits)]);
        let summary = summarize(
            dir.path(),
            one_file("src/app.ts", vec![range(17, 22)]),
            false,
            &maps,
            &ReportTimes::default(),
        );
        let file = &summary.files[0];
        assert_eq!(file.verdict, DiffCoverageVerdict::Partial);
        assert_eq!(file.changed_lines_total, 6);
        assert_eq!((file.changed_lines_found, file.changed_lines_hit), (4, 2));
        assert_eq!(file.changed_lines, vec![17, 18, 19, 20, 21, 22]);
        assert_eq!((summary.percentage, summary.partial_files), (50.0, 1));
    }

    #[test]
    fn files_no_tool_measures_are_left_out_and_source_is_unmeasured() {
        let dir = TempDir::new().unwrap();
        let changes = BTreeMap::from([
            ("README.md".to_string(), vec![range(1, 2)]),
            ("src/new.rs".to_string(), vec![range(1, 5_000)]),
        ]);
        let summary = summarize(
            dir.path(),
            changes,
            false,
            &FileHitMaps::new(),
            &ReportTimes::default(),
        );
        assert_eq!(summary.files.len(), 1);
        assert_eq!(summary.files[0].verdict, DiffCoverageVerdict::Unmeasured);
        assert_eq!(summary.files[0].changed_lines_total, 5_000);
        assert_eq!(
            summary.files[0].changed_lines.len(),
            MAX_CHANGED_LINES_PER_FILE
        );
        assert!(summary.truncated, "a cut line list is disclosed");
    }

    #[test]
    fn scan_verifies_edited_lines_then_reports_them_stale_after_a_later_edit() {
        let dir = repo_with("src/lib.rs", "pub fn a() {}\npub fn b() {}\n");
        let root = dir.path();
        write(root, ".gitignore", "lcov.info\n");
        write(root, "src/lib.rs", "pub fn a() {}\npub fn b() { a() }\n");
        write(
            root,
            "lcov.info",
            "SF:src/lib.rs\nDA:1,0\nDA:2,4\nend_of_record\n",
        );
        let scan = || CoverageScanner::scan(root.to_str().unwrap()).expect("scan");
        let report = scan();
        assert!(report.artifacts[0].modified_at_ms.is_some());
        let diff = report.diff_coverage.expect("changed lines are readable");
        assert_eq!(diff.files.len(), 1, "{diff:?}");
        assert_eq!(diff.files[0].verdict, DiffCoverageVerdict::Verified);
        assert_eq!(diff.files[0].changed_lines, vec![2]);

        // The report is untouched, so this scan is served from the cache.
        let later = SystemTime::now() + Duration::from_secs(60);
        set_modified(root, "src/lib.rs", later);
        let diff = scan().diff_coverage.expect("readable");
        assert_eq!(diff.files[0].verdict, DiffCoverageVerdict::Stale);
        assert_eq!((diff.stale_files, diff.verified_files), (1, 0));
        assert_eq!(diff.changed_lines_found, 0);
        assert_eq!(
            diff.files[0].baseline,
            Some(CoverageTotals::from_counts(2, 1))
        );

        // A rewritten report parses again and drops the file up front; the
        // verdict and its baseline are the same.
        write(
            root,
            "lcov.info",
            "SF:src/lib.rs\nDA:1,1\nDA:2,1\nend_of_record\n",
        );
        let diff = scan().diff_coverage.expect("readable");
        assert_eq!(diff.files[0].verdict, DiffCoverageVerdict::Stale);
        assert_eq!(
            diff.files[0].baseline,
            Some(CoverageTotals::from_counts(2, 2))
        );
    }

    #[test]
    fn an_unreadable_diff_is_not_an_empty_one() {
        let dir = TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        assert_eq!(working_tree_changes(dir.path(), None), None, "no HEAD yet");
        let dir = repo_with("src/lib.rs", "pub fn a() {}\n");
        assert_eq!(
            working_tree_changes(dir.path(), None),
            Some((ChangedLines::new(), false))
        );
        let expired = ScanDeadline::after(Duration::ZERO);
        assert_eq!(working_tree_changes(dir.path(), Some(expired)), None);
    }
}
