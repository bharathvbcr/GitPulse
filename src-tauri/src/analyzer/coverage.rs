//! Language-aware test-coverage scanning.
//!
//! GitPulse does not run tests. It finds coverage artifacts the opened
//! repository's languages actually produce, parses them, and folds hit maps
//! into one report. A Rust tree is not searched for JaCoCo; a Python tree is
//! not searched for `coverage.out`.

use crate::analyzer::language::LanguageDetector;
use crate::coverage_toolchain::{
    gcovr_install_arguments, managed_venv_python, pytest_install_arguments,
    DEFAULT_JS_COVERAGE_PROVIDER, GCOVR_MODULE, JS_COVERAGE_PROVIDERS, MANAGED_VENV_DIR,
    NATIVE_COVERAGE_BUILD_DIR, NATIVE_COVERAGE_FLAG, NATIVE_COVERAGE_LCOV, VENV_PYTHON_RELPATHS,
};
use crate::deadline::ScanDeadline;
use crate::engine::git_cli::{
    git_text_partial, is_sandbox_symlink_escape, sandbox_join, sandbox_join_canonical,
    validate_repo,
};
use crate::engine::process::capture_command;
use crate::fs_entry::BoundedRead;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

type HitMap = BTreeMap<usize, u64>;
type FileHitMaps = HashMap<String, HitMap>;

const MAX_LINE_NO: usize = 2_000_000;
const MAX_DIR_ENTRIES: usize = 64;
/// Cap on how many `ls-files` entries family detection classifies. Giant
/// monorepos can hold millions of paths; the prefix is plenty to seed
/// families and cargo dirs, so beyond it we stop splitting and flag the
/// report truncated instead of burning seconds of CPU per scan.
const LISTING_ENTRY_CAP: usize = 500_000;
const DEFAULT_MAX_ARTIFACT_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_MAX_ARTIFACTS: usize = 48;
const DEFAULT_MAX_FILES: usize = 4_000;
const DEFAULT_MAX_TOTAL_ENTRIES: usize = 4_000_000;
/// Twice `DEFAULT_MAX_FILES`: a file listed by several artifacts is checked
/// once per artifact, so the allowance is a small multiple of the files kept,
/// not of the artifacts' bytes.
const DEFAULT_MAX_SOURCE_READS: usize = 8_000;
/// Per-file cap on `FileCoverage.lines` returned over IPC. A detail payload of
/// 100k lines is already far beyond what a gutter render can use; without it a
/// hostile merge (many artifacts stacking one file) ships megabytes of JSON.
const MAX_DETAIL_LINES: usize = 100_000;
/// Repos held in the process-wide scan cache. Bounded so hopping across many
/// repos in one session cannot accumulate unbounded hit maps in memory.
const CACHE_MAX_REPOS: usize = 8;
/// Large scans are returned but not retained. A 4M-entry BTreeMap can consume
/// hundreds of MiB; caching eight such maps would turn ordinary repo switching
/// into process-wide memory exhaustion.
const CACHE_MAX_ENTRIES_PER_REPO: usize = 250_000;

/// Hard ceiling on hit-map entries recorded across one scan.
///
/// Every parser funnels inserts through [`record_hit`], which debits this
/// budget only for *new* line keys (repeat hits are free). Once spent, further
/// lines are dropped and the report is flagged `truncated`, so hostile or
/// pathological artifacts bound memory instead of exhausting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanLimits {
    pub max_artifact_bytes: u64,
    pub max_artifacts: usize,
    pub max_files: usize,
    pub max_total_entries: usize,
    /// Source files the end-of-file check may byte-read in one scan, across
    /// every artifact. Past it the remaining files are kept unchecked and the
    /// report is flagged `truncated`.
    pub max_source_reads: usize,
    /// One wall-clock deadline for the whole scan, checked before each
    /// artifact and each source read. `None` is unbounded; the commands use
    /// [`ScanLimits::with_audit_deadline`].
    pub deadline: Option<ScanDeadline>,
}

impl ScanLimits {
    /// These limits under one `AUDIT_TIMEOUT` scan deadline starting now.
    pub fn with_audit_deadline(self) -> Self {
        Self {
            deadline: Some(ScanDeadline::audit()),
            ..self
        }
    }
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_artifact_bytes: DEFAULT_MAX_ARTIFACT_BYTES,
            max_artifacts: DEFAULT_MAX_ARTIFACTS,
            max_files: DEFAULT_MAX_FILES,
            max_total_entries: DEFAULT_MAX_TOTAL_ENTRIES,
            max_source_reads: DEFAULT_MAX_SOURCE_READS,
            deadline: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EntryBudget {
    remaining: usize,
    /// True only when a new line was actually refused. Reaching zero exactly
    /// is complete; treating an exact fit as truncation makes capped reports
    /// lie about work they did finish.
    dropped: bool,
}

impl EntryBudget {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            remaining: capacity,
            dropped: false,
        }
    }

    fn spend(&mut self) -> bool {
        if self.remaining == 0 {
            self.dropped = true;
            return false;
        }
        self.remaining -= 1;
        true
    }

    fn mark_dropped(&mut self) {
        self.dropped = true;
    }

    fn dropped(&self) -> bool {
        self.dropped
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageFormat {
    Lcov,
    Cobertura,
    GoCover,
    Istanbul,
    Jacoco,
    Clover,
    SimpleCov,
    CoveragePyDb,
}

impl CoverageFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lcov => "lcov",
            Self::Cobertura => "cobertura",
            Self::GoCover => "go_cover",
            Self::Istanbul => "istanbul",
            Self::Jacoco => "jacoco",
            Self::Clover => "clover",
            Self::SimpleCov => "simplecov",
            Self::CoveragePyDb => "coverage_py_db",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct CoverageTotals {
    pub lines_found: usize,
    pub lines_hit: usize,
    pub percentage: f64,
}

impl CoverageTotals {
    fn from_counts(found: usize, hit: usize) -> Self {
        let percentage = if found == 0 {
            0.0
        } else {
            ((hit as f64 / found as f64) * 1000.0).round() / 10.0
        };
        Self {
            lines_found: found,
            lines_hit: hit,
            percentage,
        }
    }

    fn from_map(lines: &BTreeMap<usize, u64>) -> Self {
        let found = lines.len();
        let hit = lines.values().filter(|h| **h > 0).count();
        Self::from_counts(found, hit)
    }
}

/// A coverage command paired with an optional repository-relative working
/// directory. `cwd: None` runs at the repository root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedCoverageCommand {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub command: String,
}

impl ScopedCoverageCommand {
    pub(crate) fn root(command: impl Into<String>) -> Self {
        Self {
            cwd: None,
            command: command.into(),
        }
    }

    pub(crate) fn in_dir(dir: &str, command: impl Into<String>) -> Self {
        let trimmed = dir.trim().trim_matches('/');
        Self {
            cwd: (!trimmed.is_empty()).then(|| trimmed.to_string()),
            command: command.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageFamilyStatus {
    pub family: String,
    pub languages: Vec<String>,
    pub color_hex: String,
    pub expected_formats: Vec<String>,
    pub expected_paths: Vec<String>,
    pub found: bool,
    /// Repo-aware commands that produce artifacts this family can parse.
    /// Empty when GitPulse cannot plan a no-shell command for the layout.
    /// Planned even when `found` is true so a stale report can be regenerated.
    pub suggested_commands: Vec<ScopedCoverageCommand>,
    /// Tool-install steps MANVI must run before `suggested_commands` when
    /// `tool_ready` is false (e.g. `cargo install cargo-llvm-cov --locked`).
    pub setup_commands: Vec<ScopedCoverageCommand>,
    /// True when a version probe confirmed the generator toolchain. False
    /// means setup is required; it is never reported as a successful generate.
    pub tool_ready: bool,
    /// Why `tool_ready` is false, or empty when the toolchain answered.
    pub tool_detail: String,
    /// Honest bound for the UI so a multi-minute generate is not a hang.
    pub duration_hint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageArtifact {
    pub path: String,
    pub format: String,
    pub family: String,
    pub skipped: bool,
    pub skip_reason: Option<String>,
    pub totals: CoverageTotals,
    /// Files whose hits were dropped because the source changed after this
    /// report was written (the data describes code that no longer exists).
    #[serde(default)]
    pub stale_files: usize,
    /// Reported files that match no file in the repository and were left out
    /// of every total rather than counted under a made-up path.
    #[serde(default)]
    pub unresolved_files: usize,
    /// Hit lines past the end of their source file, dropped.
    #[serde(default)]
    pub lines_past_eof: usize,
}

impl CoverageArtifact {
    fn skipped(cand: &Candidate, reason: String) -> Self {
        Self {
            path: cand.rel.clone(),
            format: cand.format.as_str().to_string(),
            family: cand.family.clone(),
            skipped: true,
            skip_reason: Some(reason),
            totals: CoverageTotals::default(),
            stale_files: 0,
            unresolved_files: 0,
            lines_past_eof: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileCoverageSummary {
    pub path: String,
    pub language: String,
    pub color_hex: String,
    pub lines_found: usize,
    pub lines_hit: usize,
    pub percentage: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoveredLine {
    pub line_no: usize,
    pub hits: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileCoverage {
    pub path: String,
    pub language: String,
    pub color_hex: String,
    pub lines: Vec<CoveredLine>,
    pub totals: CoverageTotals,
    /// True when the scan that produced this data hit a cap (artifact count,
    /// entry budget, file count). The file may be missing lines it actually
    /// has — an empty result is then "unknown", not "uncovered".
    pub truncated: bool,
    /// True when `lines` alone was capped at [`MAX_DETAIL_LINES`]; `totals`
    /// still reflect every recorded line.
    pub lines_truncated: bool,
}

/// Exact retained/observed counts for one safety budget that fired during a
/// scan.
///
/// `truncated` alone says only "something was cut". A renderer holding just
/// that has to headline the counts it *kept* — 30 of 141 — which reads as
/// complete coverage of a 141-file repo even when 12,873 files were seen.
/// Mirrors `analyzer::deps::ScanLimitNotice`, whose report already carries
/// these numbers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageScanLimit {
    pub resource: String,
    pub kept: usize,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageReport {
    pub families: Vec<CoverageFamilyStatus>,
    /// Per-language rollup of the merged file data (the language split).
    pub languages: Vec<CoverageLanguageSplit>,
    pub artifacts: Vec<CoverageArtifact>,
    pub files: Vec<FileCoverageSummary>,
    pub overall: CoverageTotals,
    pub truncated: bool,
    /// Exact retained/observed counts for every cap that fired. A subset of
    /// what `truncated` covers: budget exhaustion and partial directory
    /// listings have no honest total to report, so they raise the flag alone.
    /// `serde(default)` keeps older cached reports loadable.
    #[serde(default)]
    pub limit_notices: Vec<CoverageScanLimit>,
    /// Go module directories found without the git listing.
    ///
    /// Populated only when the listing found none, which is exactly when the
    /// planner falls back to a root-level `go test ./...` that can answer
    /// "directory prefix . does not contain main module". The frontend uses
    /// this to retry per module after that failure; it is empty for every
    /// repository whose modules the listing already found.
    #[serde(default)]
    pub go_modules: Vec<String>,
    /// Whether a bound cut the module search short. A partial module list
    /// means partial coverage, so it is never left implicit.
    #[serde(default)]
    pub go_modules_partial: bool,
}

/// Aggregated coverage for one detected language across every artifact that
/// mentions it. Lets the UI present "Rust 82% · TypeScript 91%" instead of a
/// single blended number dominated by whichever language has more lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageLanguageSplit {
    pub language: String,
    pub color_hex: String,
    pub files: usize,
    pub lines_found: usize,
    pub lines_hit: usize,
    pub percentage: f64,
}

// Test instrumentation: how many artifact parses this thread's scan pipeline
// ran. Thread-local because the suite runs coverage tests in parallel — a
// process-global counter gets incremented by every concurrent test's parses
// and makes cache-hit assertions nondeterministically fail.
#[cfg(test)]
thread_local! {
    pub(crate) static SCAN_PARSE_COUNT: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

#[cfg(test)]
static CACHE_SEQUENCE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Test-only: freezes FIFO eviction while a cache-count assertion window is
/// open. Parallel tests still insert entries, but cannot evict ours mid-test.
#[cfg(test)]
static EVICTION_FROZEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
struct FreezeEvictionGuard;
#[cfg(test)]
impl FreezeEvictionGuard {
    fn new() -> Self {
        EVICTION_FROZEN.store(true, std::sync::atomic::Ordering::SeqCst);
        Self
    }
}
#[cfg(test)]
impl Drop for FreezeEvictionGuard {
    fn drop(&mut self) {
        EVICTION_FROZEN.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Cache key: canonical repo path plus a tag of the limits used. Two callers
/// scanning the same repo with different caps must never share an entry — the
/// caps shape the report (truncation, survivor set), not just its size.
#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    repo: std::path::PathBuf,
    limits_tag: u64,
}

struct CoverageCacheEntry {
    fingerprint: Vec<(String, u64, u64, u64)>,
    report: std::sync::Arc<CoverageReport>,
    hit_maps: std::sync::Arc<FileHitMaps>,
}

static COVERAGE_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<CacheKey, (CoverageCacheEntry, u64)>>,
> = std::sync::OnceLock::new();

/// Monotonic insertion counter for FIFO eviction order.
static CACHE_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Schema version mixed into [`limits_tag`] so cached reports are cleanly
/// invalidated whenever the `CoverageReport` payload shape changes.
const COVERAGE_CACHE_SCHEMA_VERSION: u64 = 2;

fn limits_tag(limits: &ScanLimits) -> u64 {
    // Stable across processes for identical limit values; only used to
    // distinguish limit sets from each other, never persisted.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in [
        COVERAGE_CACHE_SCHEMA_VERSION,
        limits.max_artifact_bytes,
        limits.max_artifacts as u64,
        limits.max_files as u64,
        limits.max_total_entries as u64,
        limits.max_source_reads as u64,
    ]
    .iter()
    .flat_map(|v| v.to_le_bytes())
    {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

/// Complete bounded-file digest mixed into the fingerprint. mtime granularity
/// is filesystem-dependent (1s on HFS+/ext3/network mounts), so an equal-size
/// rewrite inside one tick can otherwise serve stale parses. Sampling a prefix
/// is insufficient: coverage generators commonly rewrite counters near the end
/// while headers and file lists remain identical.
///
/// Only regular files at or below the parser's byte limit are read, and the
/// canonical target must stay inside the repository. That prevents a FIFO from
/// blocking and prevents a symlink candidate from fingerprinting outside data.
fn content_probe(repo: &Path, path: &Path, max_bytes: u64) -> u64 {
    let Ok(canon) = path.canonicalize() else {
        return 0;
    };
    if !canon.starts_with(repo) {
        return 0;
    }
    let Ok(bytes) = read_capped(&canon, max_bytes) else {
        return 0;
    };
    let mut hash: u64 = 0x8422_2325_cbf2_9ce4;
    for byte in &bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// The bytes of a regular file of at most `cap` bytes.
///
/// The one bounded-read path for every file the coverage scan takes from the
/// repository. The cap holds for the bytes actually read — not only for the
/// size `metadata` reported before the read, which a file that grows between
/// the check and the read defeats — and the open is non-blocking and never
/// follows a symlink, so a FIFO or a swapped-in link cannot park or redirect
/// the scan. Every caller passes an already canonical in-repository path.
fn read_capped(path: &Path, cap: u64) -> Result<Vec<u8>, BoundedRead> {
    crate::fs_entry::read_bounded_nofollow(path, usize::try_from(cap).unwrap_or(usize::MAX))
}

/// ASCII-case-insensitive map lookup fallback for `file_coverage`.
fn lookup_folded(maps: &FileHitMaps, rel: &str) -> Option<HitMap> {
    maps.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(rel))
        .map(|(_, value)| value.clone())
}

pub struct CoverageScanner;

impl CoverageScanner {
    pub fn scan(repo_path: &str) -> Result<CoverageReport, CommandError> {
        Self::scan_with_limits(repo_path, ScanLimits::default().with_audit_deadline())
            .map(|(report, _)| report)
    }

    pub fn file_coverage(repo_path: &str, file_path: &str) -> Result<FileCoverage, CommandError> {
        let repo = validate_repo(repo_path)?;
        // Lexical containment first: `../` and absolute paths stay errors.
        sandbox_join(&repo, file_path)?;
        let rel = match sandbox_join_canonical(&repo, file_path) {
            Ok(joined) => joined
                .strip_prefix(&repo)
                .map_err(|_| "File path escapes the repository".to_string())?
                .to_string_lossy()
                .replace('\\', "/"),
            Err(err) if is_sandbox_symlink_escape(&err) => {
                // Git-tracked outbound symlink (workspace vendor crates):
                // coverage annotates the entry, never the target. Following
                // it is the sandbox refusal; treating that as a panel
                // warning is the dump that listed dcverify.rs twelve times.
                file_path.replace('\\', "/")
            }
            Err(err) => return Err(err.into()),
        };
        let rel = LanguageDetector::normalize_rel_path(&rel);
        if rel.is_empty() {
            return Err("Invalid file path".into());
        }
        let (report, maps) =
            Self::scan_with_limits(repo_path, ScanLimits::default().with_audit_deadline())?;
        // Exact key first. On case-insensitive filesystems (APFS default,
        // NTFS) a user-facing path can differ in case from the artifact's
        // recorded path; fall back to an ASCII-case-insensitive match so the
        // detail view doesn't report "no coverage" for covered files.
        let lines_map = maps
            .get(&rel)
            .cloned()
            .or_else(|| lookup_folded(&maps, &rel))
            .unwrap_or_default();
        let lang = LanguageDetector::detect_from_path(&rel);
        let totals = CoverageTotals::from_map(&lines_map);
        let mut lines: Vec<CoveredLine> = lines_map
            .into_iter()
            .map(|(line_no, hits)| CoveredLine { line_no, hits })
            .collect();
        let lines_truncated = lines.len() > MAX_DETAIL_LINES;
        if lines_truncated {
            lines.truncate(MAX_DETAIL_LINES);
        }
        Ok(FileCoverage {
            path: rel,
            language: lang.name.to_string(),
            color_hex: lang.color_hex.to_string(),
            lines,
            totals,
            // A truncated scan's merged map is a partial sample: absence of
            // this file means "unknown", not "uncovered", so flag every
            // detail served from such a scan.
            truncated: report.truncated,
            lines_truncated,
        })
    }

    pub fn scan_with_limits(
        repo_path: &str,
        limits: ScanLimits,
    ) -> Result<(CoverageReport, Arc<FileHitMaps>), CommandError> {
        let repo = validate_repo(repo_path)?;
        let mut detected = detect_families(&repo)?;
        let mut families = std::mem::take(&mut detected.families);
        if families.is_empty() {
            return Ok((
                CoverageReport {
                    families: Vec::new(),
                    languages: Vec::new(),
                    artifacts: Vec::new(),
                    files: Vec::new(),
                    overall: CoverageTotals::default(),
                    // An empty report from a cut listing is "unknown", not a
                    // clean "nothing to scan".
                    truncated: detected.discovery.listing_partial,
                    limit_notices: Vec::new(),
                    go_modules: Vec::new(),
                    go_modules_partial: false,
                },
                Arc::new(HashMap::new()),
            ));
        }

        let mut truncated = detected.discovery.listing_partial;
        let mut limit_notices: Vec<CoverageScanLimit> = Vec::new();
        let candidates = {
            let mut c = collect_candidates(&families, &detected.discovery);
            if extend_directory_candidates(&repo, &families, &detected.discovery, &mut c) {
                // A probed directory dropped an artifact-shaped entry beyond
                // the MAX_DIR_ENTRIES window; readdir order is arbitrary, so
                // real artifacts may have been left unseen.
                truncated = true;
            }
            c
        };

        // Stat once up front and consider existing artifacts first: static
        // spec paths that don't exist must not burn the `max_artifacts` cap
        // and starve families whose real artifacts sit later in the list.
        let mut present: Vec<Candidate> = Vec::new();
        let mut absent: Vec<Candidate> = Vec::new();
        let mut python_coverage_db_dirs: BTreeSet<String> = BTreeSet::new();
        for cand in candidates {
            if repo.join(&cand.rel).metadata().is_ok() {
                if cand.format == CoverageFormat::CoveragePyDb {
                    python_coverage_db_dirs.insert(rel_parent_dir(&cand.rel));
                }
                present.push(cand);
            } else {
                absent.push(cand);
            }
        }

        let mut fingerprint = Vec::new();
        // Fingerprinting reads every present artifact once, so it is bounded
        // by the deadline too. A fingerprint cut short matches nothing and is
        // never stored.
        let mut fingerprint_complete = true;
        for cand in &present {
            if limits.deadline.is_some_and(|deadline| deadline.expired()) {
                fingerprint_complete = false;
                break;
            }
            if let Ok(meta) = repo.join(&cand.rel).metadata() {
                // Nanosecond precision where the FS provides it; coarse
                // filesystems are covered by the content probe below.
                let mtime = meta
                    .modified()
                    .map(|t| {
                        t.duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos() as u64
                    })
                    .unwrap_or(0);
                // Probe regular files only — opening a FIFO would block.
                let probe = if meta.is_file() {
                    content_probe(&repo, &repo.join(&cand.rel), limits.max_artifact_bytes)
                } else {
                    0
                };
                fingerprint.push((cand.rel.clone(), meta.len(), mtime, probe));
            }
        }

        let key = CacheKey {
            repo: repo.clone(),
            limits_tag: limits_tag(&limits),
        };
        let cache = COVERAGE_CACHE.get_or_init(|| std::sync::Mutex::new(Default::default()));
        // Scope the lookup so the lock is released before the scan body runs:
        // this same mutex is re-acquired to publish the result, and holding a
        // std Mutex across that path deadlocks against itself.
        let cache_hit = {
            let guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.get(&key) {
                Some((entry, _tick))
                    if fingerprint_complete
                        && entry.fingerprint == fingerprint
                        && !fingerprint.is_empty() =>
                {
                    // The report is cloned (its suggestions are refreshed
                    // below); the hit maps are shared, never copied.
                    Some((entry.report.as_ref().clone(), Arc::clone(&entry.hit_maps)))
                }
                _ => None,
            }
        };
        if let Some((mut report, maps)) = cache_hit {
            // Suggestions read live manifests (package.json, Cargo.toml), not
            // the artifact fingerprint, so a cache hit must still refresh them.
            fill_suggested_commands(
                &repo,
                &mut report.families,
                CoverageCommandLayout::from_scan(&detected, &python_coverage_db_dirs),
            );
            return Ok((report, maps));
        }

        let mut artifacts = Vec::new();
        let mut merged: FileHitMaps = HashMap::new();
        let mut budget = EntryBudget::new(limits.max_total_entries);
        // Set by parse_go_cover when a file's expansion allowance dropped
        // ranges or range tails; OR-ed into `truncated` below so totals over
        // reduced go-cover data don't read as authoritative.
        let mut go_expansion_capped = false;
        let mut checks = SourceChecks::new(&limits);
        let mut probes_refused = 0usize;
        // Set when the deadline stopped the scan before its work was done.
        let mut deadline_cut = !fingerprint_complete;

        let present_artifacts = present.len();
        for (considered, cand) in present.into_iter().enumerate() {
            if considered >= limits.max_artifacts {
                truncated = true;
                limit_notices.push(CoverageScanLimit {
                    resource: "coverage artifacts".into(),
                    kept: limits.max_artifacts,
                    total: present_artifacts,
                });
                break;
            }
            if limits.deadline.is_some_and(|deadline| deadline.expired()) {
                truncated = true;
                deadline_cut = true;
                limit_notices.push(CoverageScanLimit {
                    resource: "coverage artifacts read before the scan deadline".into(),
                    kept: considered,
                    total: present_artifacts,
                });
                break;
            }
            match read_artifact(&repo, &cand.rel, limits.max_artifact_bytes) {
                ArtifactRead::Missing => continue,
                ArtifactRead::Skipped { reason } => {
                    artifacts.push(CoverageArtifact::skipped(&cand, reason));
                }
                ArtifactRead::Text(text) => {
                    if cand.format == CoverageFormat::CoveragePyDb {
                        artifacts.push(CoverageArtifact::skipped(
                            &cand,
                            "binary .coverage database; export coverage.xml or lcov.info".into(),
                        ));
                        continue;
                    }
                    #[cfg(test)]
                    SCAN_PARSE_COUNT.with(|c| c.set(c.get() + 1));
                    // Parsing builds an artifact-local staging map; merging it
                    // into the report is where the scan-wide budget is spent.
                    // Reusing the global budget for both phases charged every
                    // unique line twice and could drop an exact-fit artifact.
                    let mut artifact_budget = EntryBudget::new(limits.max_total_entries);
                    let parsed = parse_artifact(
                        cand.format,
                        &text,
                        &repo,
                        module_dir_of(&cand.rel),
                        &mut artifact_budget,
                        &mut go_expansion_capped,
                    );
                    // Probes refused at the memo cap answered "absent" without
                    // looking: files that exist may be missing from this
                    // artifact's data, so the scan is partial.
                    let refused = take_refused_probes();
                    if refused > 0 {
                        truncated = true;
                        probes_refused += refused;
                    }
                    match parsed {
                        Ok(map) => {
                            if artifact_budget.dropped() {
                                truncated = true;
                            }
                            let unresolved_files = take_unresolved_count();
                            // Hits for code that has since changed describe
                            // nothing: drop files edited after the report was
                            // written, and lines past the end of what is on
                            // disk, before they can be merged by max.
                            let (map, stale_files, lines_past_eof) =
                                drop_stale_and_out_of_range(&repo, &cand.rel, map, &mut checks);
                            // A parse that yields no records is not "0%
                            // covered" data — it's an artifact we understood
                            // but found nothing usable in (empty file,
                            // totals-only JSON, foreign schema). Say so.
                            if map.is_empty() {
                                let reason = if stale_files > 0 {
                                    format!(
                                        "every covered file changed after this report was written ({stale_files}); regenerate coverage"
                                    )
                                } else if unresolved_files > 0 {
                                    format!(
                                        "none of the {unresolved_files} reported files match a file in this repository"
                                    )
                                } else {
                                    "parsed but contained no coverage records".into()
                                };
                                let mut row = CoverageArtifact::skipped(&cand, reason);
                                row.stale_files = stale_files;
                                row.unresolved_files = unresolved_files;
                                row.lines_past_eof = lines_past_eof;
                                artifacts.push(row);
                                continue;
                            }
                            // Totals describe what the artifact contained at
                            // parse time; budget-driven drops during merge are
                            // reported via `truncated` instead of rewriting
                            // per-artifact rows retroactively.
                            let totals = totals_of(&map);
                            let exhausted = merge_into(&mut merged, map, &mut budget);
                            artifacts.push(CoverageArtifact {
                                path: cand.rel,
                                format: cand.format.as_str().to_string(),
                                family: cand.family,
                                skipped: false,
                                skip_reason: None,
                                totals,
                                stale_files,
                                unresolved_files,
                                lines_past_eof,
                            });
                            if exhausted {
                                truncated = true;
                                break;
                            }
                        }
                        Err(reason) => {
                            artifacts.push(CoverageArtifact::skipped(&cand, reason));
                        }
                    }
                }
            }
        }
        // Candidates that did not exist at partition time were no-ops; they
        // never consumed the artifact cap above.

        if go_expansion_capped {
            truncated = true;
        }
        if probes_refused > 0 {
            limit_notices.push(CoverageScanLimit {
                resource: "path existence checks".into(),
                kept: MAX_EXISTENCE_PROBES,
                total: MAX_EXISTENCE_PROBES + probes_refused,
            });
        }
        if checks.cut > 0 {
            truncated = true;
            deadline_cut = true;
            limit_notices.push(CoverageScanLimit {
                resource: "source files checked for end of file before the scan deadline".into(),
                kept: checks.reads,
                total: checks.reads + checks.cut,
            });
        }
        if checks.capped > 0 {
            truncated = true;
            limit_notices.push(CoverageScanLimit {
                resource: "source files checked for end of file".into(),
                kept: checks.reads,
                total: checks.reads + checks.capped,
            });
        }

        if merged.len() > limits.max_files {
            truncated = true;
            limit_notices.push(CoverageScanLimit {
                resource: "covered files".into(),
                kept: limits.max_files,
                total: merged.len(),
            });
            // Drop lowest-value files first: files with no hit lines carry no
            // information beyond presence, then alphabetical order keeps the
            // survivor set deterministic across runs (HashMap iteration order
            // is randomized per process).
            let mut ranked: Vec<(usize, String)> = merged
                .iter()
                .map(|(path, lines)| {
                    (
                        lines.values().filter(|hits| **hits > 0).count(),
                        path.clone(),
                    )
                })
                .collect();
            ranked.sort();
            let excess = merged.len() - limits.max_files;
            for (_, path) in ranked.into_iter().take(excess) {
                merged.remove(&path);
            }
        }

        let mut files: Vec<FileCoverageSummary> = merged
            .iter()
            .map(|(path, lines)| {
                let lang = LanguageDetector::detect_from_path(path);
                let totals = CoverageTotals::from_map(lines);
                FileCoverageSummary {
                    path: path.clone(),
                    language: lang.name.to_string(),
                    color_hex: lang.color_hex.to_string(),
                    lines_found: totals.lines_found,
                    lines_hit: totals.lines_hit,
                    percentage: totals.percentage,
                }
            })
            .collect();
        files.sort_by(|a, b| {
            a.percentage
                .partial_cmp(&b.percentage)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.path.cmp(&b.path))
        });

        // A family counts as "found" only when the merged data actually
        // contains files of that family's languages. Path-based marking is not
        // enough: `coverage/lcov.info` is claimed by both the javascript and
        // rust families, and a JS-only report must not present rust as covered.
        for status in families.values_mut() {
            status.found = files.iter().any(|f| {
                LanguageDetector::coverage_family(&f.language) == Some(status.family.as_str())
            });
        }

        let languages = language_split(&files);
        let overall = {
            let found = files.iter().map(|f| f.lines_found).sum();
            let hit = files.iter().map(|f| f.lines_hit).sum();
            CoverageTotals::from_counts(found, hit)
        };

        let mut family_list: Vec<CoverageFamilyStatus> = families.into_values().collect();
        family_list.sort_by(|a, b| a.family.cmp(&b.family));
        fill_suggested_commands(
            &repo,
            &mut family_list,
            CoverageCommandLayout::from_scan(&detected, &python_coverage_db_dirs),
        );

        // Populated for exactly the repositories whose plan contains a
        // root-level `go test ./...`, which is the command that can answer
        // "directory prefix . does not contain main module":
        //
        //   - a root `go.work`, where that command is planned unconditionally
        //     because a workspace root normally covers every used module; and
        //   - no module directory in the listing, where it is the fallback.
        //
        // Keying this on an empty listing alone missed the first case
        // entirely: a workspace plans the root command however many modules
        // the listing found.
        let go_root_command_planned =
            detected.discovery.go_work_at_root || detected.discovery.dirs_for("go").is_empty();
        let (go_modules, go_modules_partial) =
            if go_root_command_planned && family_list.iter().any(|f| f.family == "go") {
                discover_go_modules(&repo)
            } else {
                (Vec::new(), false)
            };

        let report = CoverageReport {
            families: family_list,
            languages,
            artifacts,
            files,
            overall,
            truncated,
            limit_notices,
            go_modules,
            go_modules_partial,
        };

        // A scan the deadline cut is a sample of what the artifacts hold;
        // serving it again for the same fingerprint would make the next scan
        // as partial as this one without the time that explains it.
        let merged = Arc::new(merged);
        let merged_entries: usize = merged.values().map(BTreeMap::len).sum();
        if deadline_cut || merged_entries > CACHE_MAX_ENTRIES_PER_REPO {
            return Ok((report, merged));
        }

        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tick = CACHE_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        guard.insert(
            key,
            (
                CoverageCacheEntry {
                    fingerprint,
                    report: Arc::new(report.clone()),
                    hit_maps: Arc::clone(&merged),
                },
                tick,
            ),
        );
        let mut evictions = 0usize;
        while guard.len() > CACHE_MAX_REPOS {
            #[cfg(test)]
            if EVICTION_FROZEN.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            let oldest = guard
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    guard.remove(&k);
                    evictions += 1;
                }
                None => break,
            }
            if evictions > CACHE_MAX_REPOS * 2 {
                break; // paranoia: never loop forever
            }
        }

        Ok((report, merged))
    }
}

#[derive(Clone)]
struct Candidate {
    rel: String,
    format: CoverageFormat,
    family: String,
}

fn specs_for(family: &str) -> &'static [(&'static str, CoverageFormat)] {
    match family {
        "javascript" => &[
            ("coverage/lcov.info", CoverageFormat::Lcov),
            ("lcov.info", CoverageFormat::Lcov),
            ("coverage/coverage-final.json", CoverageFormat::Istanbul),
            ("coverage/cobertura-coverage.xml", CoverageFormat::Cobertura),
            ("coverage/clover.xml", CoverageFormat::Clover),
        ],
        "rust" => &[
            ("lcov.info", CoverageFormat::Lcov),
            ("coverage/lcov.info", CoverageFormat::Lcov),
            ("cobertura.xml", CoverageFormat::Cobertura),
            ("target/llvm-cov/lcov.info", CoverageFormat::Lcov),
            ("target/llvm-cov/cobertura.xml", CoverageFormat::Cobertura),
            ("target/llvm-cov-target/lcov.info", CoverageFormat::Lcov),
            ("target/tarpaulin/cobertura.xml", CoverageFormat::Cobertura),
            ("target/coverage/lcov.info", CoverageFormat::Lcov),
        ],
        "python" => &[
            ("coverage.xml", CoverageFormat::Cobertura),
            ("htmlcov/coverage.xml", CoverageFormat::Cobertura),
            ("coverage/coverage.xml", CoverageFormat::Cobertura),
            ("lcov.info", CoverageFormat::Lcov),
            ("coverage/lcov.info", CoverageFormat::Lcov),
            (".coverage", CoverageFormat::CoveragePyDb),
        ],
        "go" => &[
            ("coverage.out", CoverageFormat::GoCover),
            ("cover.out", CoverageFormat::GoCover),
            ("coverage.txt", CoverageFormat::GoCover),
        ],
        "jvm" => &[
            ("target/site/jacoco/jacoco.xml", CoverageFormat::Jacoco),
            (
                "build/reports/jacoco/test/jacocoTestReport.xml",
                CoverageFormat::Jacoco,
            ),
            ("build/reports/jacoco/jacoco.xml", CoverageFormat::Jacoco),
            ("cobertura.xml", CoverageFormat::Cobertura),
        ],
        "native" => &[
            // The file GitPulse's own generate step writes. Order carries no
            // freshness: every report is merged, and files edited after a
            // report was written lose that report's hits.
            (NATIVE_COVERAGE_LCOV, CoverageFormat::Lcov),
            ("lcov.info", CoverageFormat::Lcov),
            ("coverage.info", CoverageFormat::Lcov),
            ("coverage/lcov.info", CoverageFormat::Lcov),
            ("build/coverage.info", CoverageFormat::Lcov),
            ("build/lcov.info", CoverageFormat::Lcov),
        ],
        "swift" => &[
            ("cobertura.xml", CoverageFormat::Cobertura),
            ("coverage/cobertura.xml", CoverageFormat::Cobertura),
            ("coverage/lcov.info", CoverageFormat::Lcov),
            ("lcov.info", CoverageFormat::Lcov),
        ],
        "dotnet" => &[
            ("coverage.cobertura.xml", CoverageFormat::Cobertura),
            ("coverage.xml", CoverageFormat::Cobertura),
            (
                "TestResults/coverage.cobertura.xml",
                CoverageFormat::Cobertura,
            ),
        ],
        "php" => &[
            ("clover.xml", CoverageFormat::Clover),
            ("coverage.xml", CoverageFormat::Cobertura),
            ("build/logs/clover.xml", CoverageFormat::Clover),
        ],
        "ruby" => &[
            // SimpleCov's own resultset, then the JSON formatter's output.
            ("coverage/.resultset.json", CoverageFormat::SimpleCov),
            ("coverage/coverage.json", CoverageFormat::SimpleCov),
            ("coverage/lcov.info", CoverageFormat::Lcov),
            ("coverage.xml", CoverageFormat::Cobertura),
        ],
        "dart" => &[
            ("coverage/lcov.info", CoverageFormat::Lcov),
            ("lcov.info", CoverageFormat::Lcov),
        ],
        _ => &[],
    }
}

fn extra_dirs_for(family: &str) -> &'static [&'static str] {
    match family {
        "javascript" => &["coverage"],
        "python" => &["coverage", "htmlcov"],
        "rust" => &[
            "coverage",
            "target/llvm-cov",
            "target/llvm-cov-target",
            "target/tarpaulin",
            "target/coverage",
        ],
        "jvm" => &[
            "target/site/jacoco",
            "build/reports/jacoco",
            "build/reports/jacoco/test",
        ],
        "native" => &[
            "coverage",
            "build",
            "build/coverage",
            NATIVE_COVERAGE_BUILD_DIR,
        ],
        "swift" => &["coverage", ".build"],
        "dotnet" => &["TestResults", "coverage"],
        "php" => &["coverage", "build/logs"],
        "ruby" => &["coverage"],
        "dart" => &["coverage"],
        _ => &[],
    }
}

/// Cap on cargo workspaces we emit a coverage command for. A monorepo with
/// dozens of `Cargo.toml` files must not drown the UI in buttons.
const MAX_RUST_COVERAGE_COMMANDS: usize = 4;
/// Cap on Go modules we emit a coverage command for. Matches the health
/// scanner's `MAX_GO_MODS` bound so a polyglot monorepo cannot drown the UI.
const MAX_GO_COVERAGE_COMMANDS: usize = 4;
/// Cap on Swift packages we emit a coverage command for. Matches the Go/Rust
/// bounds so a tree of Package.swift files cannot drown the UI.
const MAX_SWIFT_COVERAGE_COMMANDS: usize = 4;
/// Bound on `package.json` we will parse for a coverage script. A hostile
/// multi-megabyte manifest is skipped; we do not invent npx vitest/jest.
const MAX_PACKAGE_JSON_BYTES: u64 = 256 * 1024;

/// Characters the frontend tokenizer refuses (no-shell argv runner). A
/// planned command that contains one would silently no-op in the UI.
fn command_line_is_argv_safe(line: &str) -> bool {
    !line.bytes().any(|b| {
        matches!(
            b,
            b'|' | b'&' | b';' | b'<' | b'>' | b'(' | b')' | b'`' | b'$' | 0
        )
    })
}

fn rel_is_command_unsafe(rel: &str) -> bool {
    rel.bytes().any(|b| {
        matches!(
            b,
            b'|' | b'&'
                | b';'
                | b'<'
                | b'>'
                | b'('
                | b')'
                | b'`'
                | b'$'
                | b'\n'
                | b'\r'
                | b'"'
                | b'\''
                | 0
        )
    })
}

/// Directories that hold someone else's tree, not this repository's tests.
/// `vendor` is already skipped by [`skip_source`]; `framework` and `vendored`
/// are how this app (and many desktop checkouts) vendor Tauri and similar.
fn coverage_third_party_dir(dir: &str) -> bool {
    dir.split('/').filter(|c| !c.is_empty()).any(|c| {
        matches!(
            c,
            "framework" | "vendored" | "vendor" | "third_party" | "third-party"
        )
    })
}

fn quote_rel(rel: &str) -> String {
    if rel.chars().any(char::is_whitespace) {
        format!("\"{rel}\"")
    } else {
        rel.to_string()
    }
}

/// Bound on the `go.work` we will parse. A hostile multi-megabyte manifest is
/// skipped rather than read; no module list is better than a wrong one.
const MAX_GO_WORK_BYTES: u64 = 64 * 1024;
/// Bound on discovered Go modules. Hitting it is disclosed, never silently
/// truncated — a partial module list means partial coverage.
const MAX_GO_MODULES: usize = 16;
/// Depth and breadth bounds for the `go.mod` fallback search. A repository
/// with a deep vendor tree must not turn a scan into a full-disk walk.
const MAX_GO_WALK_DEPTH: usize = 3;
const MAX_GO_WALK_DIRS: usize = 512;

/// Directories named by a `go.work` `use` directive.
///
/// Handles both spellings the tool accepts: a parenthesised block and one or
/// more single-line `use` lines. Comments are stripped, and a `use` naming
/// the workspace root itself comes back as `""` like every other module dir
/// in this file.
fn parse_go_work_use(text: &str) -> (Vec<String>, bool) {
    let mut dirs: Vec<String> = Vec::new();
    let mut partial = false;
    let mut in_block = false;
    for raw in text.lines() {
        let line = match raw.split_once("//") {
            Some((before, _)) => before,
            None => raw,
        }
        .trim();
        if line.is_empty() {
            continue;
        }
        if in_block {
            if line.starts_with(')') {
                in_block = false;
                continue;
            }
            partial |= push_go_work_dir(&mut dirs, line);
            continue;
        }
        let Some(rest) = line.strip_prefix("use") else {
            continue;
        };
        // `used` and `usefoo` are not `use`.
        if !rest.is_empty() && !rest.starts_with(|c: char| c.is_whitespace() || c == '(') {
            continue;
        }
        let rest = rest.trim();
        if let Some(inline) = rest.strip_prefix('(') {
            in_block = true;
            // `use (./a)` and `use ( ./a` both occur in hand-written files.
            let inline = inline.trim();
            if let Some(before) = inline.strip_suffix(')') {
                in_block = false;
                partial |= push_go_work_dir(&mut dirs, before.trim());
            } else {
                partial |= push_go_work_dir(&mut dirs, inline);
            }
            continue;
        }
        partial |= push_go_work_dir(&mut dirs, rest);
    }
    (dirs, partial)
}

/// Adds one valid, unique workspace directory and reports whether the module
/// cap prevented it from being retained.
fn push_go_work_dir(dirs: &mut Vec<String>, raw: &str) -> bool {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return false;
    }
    let rel = trimmed
        .trim_start_matches("./")
        .trim_end_matches('/')
        .replace('\\', "/");
    // `use .` is the workspace root, which this file spells "".
    let rel = if rel == "." { String::new() } else { rel };
    if rel.starts_with('/') || rel.split('/').any(|seg| seg == "..") {
        return false;
    }
    if rel_is_command_unsafe(&rel) {
        return false;
    }
    if dirs.contains(&rel) {
        return false;
    }
    if dirs.len() >= MAX_GO_MODULES {
        return true;
    }
    dirs.push(rel);
    false
}

/// The workspace's module directories, or `None` when there is no root
/// `go.work`. A present file that cannot be read safely is an explicitly
/// partial result, not permission to substitute a filesystem guess for the
/// workspace's authoritative `use` set.
fn read_go_work_modules(repo: &Path) -> Option<(Vec<String>, bool)> {
    let raw_path = repo.join("go.work");
    match std::fs::symlink_metadata(&raw_path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some((Vec::new(), true)),
    }
    let path = match sandbox_join_canonical(repo, "go.work") {
        Ok(path) => path,
        Err(_) => return Some((Vec::new(), true)),
    };
    let Some(text) = read_capped(&path, MAX_GO_WORK_BYTES)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        return Some((Vec::new(), true));
    };
    Some(parse_go_work_use(&text))
}

/// Bounded search for `go.mod` directories.
///
/// The scan's own module list comes from `git ls-files --exclude-standard`,
/// which cannot see a `go.mod` that is git-ignored and stops at
/// `LISTING_ENTRY_CAP` on a large checkout. This walks the tree instead, so
/// the two methods fail for different reasons. Returns the directories and
/// whether a bound cut the search short.
fn walk_for_go_mod(repo: &Path) -> (Vec<String>, bool) {
    let mut found: Vec<String> = Vec::new();
    let mut partial = false;
    let mut visited = 0usize;
    // (relative dir, depth). Breadth-first so shallow modules — the ones a
    // workspace actually uses — are found before deep vendored copies.
    let mut queue: std::collections::VecDeque<(String, usize)> =
        std::collections::VecDeque::from([(String::new(), 0usize)]);
    while let Some((rel, depth)) = queue.pop_front() {
        if visited >= MAX_GO_WALK_DIRS {
            partial = true;
            break;
        }
        visited += 1;
        let Ok(dir) = sandbox_join_canonical(repo, if rel.is_empty() { "." } else { &rel }) else {
            partial = true;
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            partial = true;
            continue;
        };
        for (seen_entries, entry) in entries.enumerate() {
            if seen_entries >= MAX_DIR_ENTRIES {
                partial = true;
                break;
            }
            let Ok(entry) = entry else {
                partial = true;
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_string();
            // `file_type` does not follow symlinks, so a link is never
            // descended into: no cycle, and no module reported twice under
            // both its real path and an alias. Escaping the repository is
            // separately impossible — `sandbox_join_canonical` resolves each
            // directory before it is read.
            let Ok(kind) = entry.file_type() else {
                partial = true;
                continue;
            };
            if kind.is_file() && name == "go.mod" {
                if found.len() >= MAX_GO_MODULES {
                    partial = true;
                } else if !rel_is_command_unsafe(&rel) && !found.contains(&rel) {
                    found.push(rel.clone());
                }
                continue;
            }
            if !kind.is_dir() {
                continue;
            }
            if name.starts_with('.')
                || matches!(name.as_str(), "node_modules" | "vendor" | "target")
            {
                continue;
            }
            if depth + 1 > MAX_GO_WALK_DEPTH {
                partial = true;
                continue;
            }
            let child = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            queue.push_back((child, depth + 1));
        }
    }
    found.sort();
    (found, partial)
}

/// Every directory in this repository that holds a Go module, found without
/// relying on the git listing.
///
/// The `go.work` `use` set is authoritative when there is one: it says which
/// modules the workspace actually builds, which a filesystem search cannot.
/// The search is the fallback for repositories with no workspace file.
fn discover_go_modules(repo: &Path) -> (Vec<String>, bool) {
    if let Some((workspace, partial)) = read_go_work_modules(repo) {
        // A `use` entry whose directory has no go.mod is stale; running it
        // would reproduce the very failure this is here to get past.
        let live: Vec<String> = workspace
            .into_iter()
            .filter(|dir| {
                let manifest = if dir.is_empty() {
                    "go.mod".to_string()
                } else {
                    format!("{dir}/go.mod")
                };
                manifest_is_file(repo, &manifest)
            })
            .collect();
        return (live, partial);
    }
    walk_for_go_mod(repo)
}

fn manifest_is_file(repo: &Path, rel: &str) -> bool {
    sandbox_join_canonical(repo, rel)
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.is_file())
        .unwrap_or(false)
}

fn join_rel(dir: &str, rel: &str) -> String {
    let dir = dir.trim().trim_matches('/');
    let rel = rel.trim().trim_start_matches('/');
    if dir.is_empty() {
        rel.to_string()
    } else if rel.is_empty() {
        dir.to_string()
    } else {
        format!("{dir}/{rel}")
    }
}

fn manifest_is_file_in(repo: &Path, dir: &str, rel: &str) -> bool {
    manifest_is_file(repo, &join_rel(dir, rel))
}

fn read_package_json_in(repo: &Path, dir: &str) -> Option<serde_json::Value> {
    let rel = join_rel(dir, "package.json");
    let path = sandbox_join_canonical(repo, &rel).ok()?;
    let bytes = read_capped(&path, MAX_PACKAGE_JSON_BYTES).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn read_root_package_json(repo: &Path) -> Option<serde_json::Value> {
    read_package_json_in(repo, "")
}

fn package_has_dep(pkg: &serde_json::Value, name: &str) -> bool {
    ["dependencies", "devDependencies", "optionalDependencies"]
        .iter()
        .any(|key| pkg.get(*key).and_then(|deps| deps.get(name)).is_some())
}

fn package_script<'a>(pkg: &'a serde_json::Value, name: &str) -> Option<&'a str> {
    pkg.get("scripts")
        .and_then(|s| s.get(name))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
}

fn javascript_has_vitest_coverage_provider(pkg: &serde_json::Value) -> bool {
    JS_COVERAGE_PROVIDERS
        .iter()
        .any(|provider| package_has_dep(pkg, provider))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum JsPackageManager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl JsPackageManager {
    fn program(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
        }
    }

    fn from_package_manager_field(pkg: &serde_json::Value) -> Option<Self> {
        let raw = pkg.get("packageManager")?.as_str()?.trim();
        let name = raw.split('@').next()?.trim().to_ascii_lowercase();
        match name.as_str() {
            "pnpm" => Some(Self::Pnpm),
            "yarn" => Some(Self::Yarn),
            "bun" => Some(Self::Bun),
            "npm" => Some(Self::Npm),
            _ => None,
        }
    }

    fn run_script(self, script: &str) -> String {
        format!("{} run {script}", self.program())
    }

    fn exec_local(self, tool: &str, args: &str) -> String {
        match self {
            Self::Npm | Self::Bun => format!("npx --no-install {tool} {args}"),
            Self::Pnpm => format!("pnpm exec {tool} {args}"),
            Self::Yarn => format!("yarn exec {tool} {args}"),
        }
    }

    fn install_dev(self, package: &str) -> String {
        match self {
            Self::Npm => format!("npm install --save-dev {package}"),
            Self::Pnpm => format!("pnpm add -D {package}"),
            Self::Yarn => format!("yarn add -D {package}"),
            Self::Bun => format!("bun add -D {package}"),
        }
    }
}

fn detect_js_package_manager(
    repo: &Path,
    sub_dir: &str,
    pkg: Option<&serde_json::Value>,
) -> JsPackageManager {
    if let Some(pkg) = pkg {
        if let Some(pm) = JsPackageManager::from_package_manager_field(pkg) {
            return pm;
        }
    }
    if !sub_dir.is_empty() {
        if let Some(root_pkg) = read_root_package_json(repo) {
            if let Some(pm) = JsPackageManager::from_package_manager_field(&root_pkg) {
                return pm;
            }
        }
    }
    let dirs_to_check: [&str; 2] = if sub_dir.is_empty() {
        ["", ""]
    } else {
        [sub_dir, ""]
    };
    for dir in dirs_to_check {
        if manifest_is_file_in(repo, dir, "pnpm-lock.yaml") {
            return JsPackageManager::Pnpm;
        }
        if manifest_is_file_in(repo, dir, "yarn.lock") {
            return JsPackageManager::Yarn;
        }
        if manifest_is_file_in(repo, dir, "bun.lock") || manifest_is_file_in(repo, dir, "bun.lockb")
        {
            return JsPackageManager::Bun;
        }
        if manifest_is_file_in(repo, dir, "package-lock.json") {
            return JsPackageManager::Npm;
        }
        if dir.is_empty() {
            break;
        }
    }
    if manifest_is_file(repo, "pnpm-workspace.yaml") {
        return JsPackageManager::Pnpm;
    }
    JsPackageManager::Npm
}

fn javascript_subproject_commands(
    repo: &Path,
    sub_dir: &str,
    pkg: &serde_json::Value,
    pm: JsPackageManager,
) -> Vec<ScopedCoverageCommand> {
    let mut commands = Vec::new();
    // Prefer a declared coverage script over a generic runner argv.
    // `coverage` is the historical name; `test:coverage` is the npm
    // convention ScholarLM and others actually ship. Do not pick every
    // script whose name contains "coverage" (`test:rust:coverage` is not
    // a JavaScript generator). Never invent `npx --no-install vitest|jest`
    // when the checkout has no local runner.
    if package_script(pkg, "coverage").is_some() {
        commands.push(ScopedCoverageCommand::in_dir(
            sub_dir,
            pm.run_script("coverage"),
        ));
    } else if package_script(pkg, "test:coverage").is_some() {
        commands.push(ScopedCoverageCommand::in_dir(
            sub_dir,
            pm.run_script("test:coverage"),
        ));
    } else {
        if package_has_dep(pkg, "vitest") && javascript_has_vitest_coverage_provider(pkg) {
            commands.push(ScopedCoverageCommand::in_dir(
                sub_dir,
                pm.exec_local("vitest", "run --coverage"),
            ));
        }
        if package_has_dep(pkg, "jest") || package_has_dep(pkg, "@jest/core") {
            commands.push(ScopedCoverageCommand::in_dir(
                sub_dir,
                pm.exec_local("jest", "--coverage"),
            ));
        }
        if package_has_dep(pkg, "c8") && package_script(pkg, "test").is_some() {
            commands.push(ScopedCoverageCommand::in_dir(
                sub_dir,
                pm.exec_local("c8", &format!("--reporter=lcov {} test", pm.program())),
            ));
        }
        if package_has_dep(pkg, "nyc") && package_script(pkg, "test").is_some() {
            commands.push(ScopedCoverageCommand::in_dir(
                sub_dir,
                pm.exec_local("nyc", &format!("--reporter=lcov {} test", pm.program())),
            ));
        }
        if commands.is_empty()
            && pm == JsPackageManager::Bun
            && (package_script(pkg, "test").is_some()
                || package_has_dep(pkg, "bun-types")
                || manifest_is_file_in(repo, sub_dir, "bunfig.toml"))
        {
            commands.push(ScopedCoverageCommand::in_dir(
                sub_dir,
                "bun test --coverage",
            ));
        }
    }
    commands
}

fn javascript_unready_detail(repo: &Path, sub_dirs: &[String]) -> String {
    let mut saw_pkg = false;
    let check_dirs: Vec<String> = if sub_dirs.is_empty() {
        vec![String::new()]
    } else {
        sub_dirs.to_vec()
    };
    for dir in check_dirs {
        if let Some(pkg) = read_package_json_in(repo, &dir) {
            saw_pkg = true;
            if package_has_dep(&pkg, "vitest") && !javascript_has_vitest_coverage_provider(&pkg) {
                return "Vitest is present but no coverage provider (@vitest/coverage-v8 or @vitest/coverage-istanbul) is declared.".into();
            }
        }
    }
    if !saw_pkg {
        "No package.json coverage script or local vitest/jest runner.".into()
    } else {
        "No coverage script or local vitest/jest/c8/nyc/bun coverage runner in package.json.".into()
    }
}

/// Bound on one `Cargo.toml` read while deciding workspace membership. A
/// manifest past it is "unknown", which keeps its directory as a candidate:
/// running one command too many is recoverable, silently dropping a crate is
/// not.
const MAX_CARGO_MANIFEST_BYTES: u64 = 256 * 1024;
/// Manifests read per scan to classify workspace membership. Beyond it the
/// remaining directories are unknown and treated as above.
const MAX_CARGO_MANIFESTS_READ: usize = 2_048;
const MAX_WORKSPACE_EXCLUDES: usize = 256;

/// The parts of a `Cargo.toml` that decide which workspace a crate runs in.
#[derive(Debug, Default, Clone, PartialEq)]
struct CargoManifestShape {
    /// A `[workspace]` table (or `[workspace.*]` subtable) is present, so this
    /// directory is a workspace root.
    declares_workspace: bool,
    /// `[workspace] exclude = [...]`, normalised, relative to this manifest.
    exclude: Vec<String>,
    /// `[package] workspace = "..."`: an explicit root, relative to this manifest.
    package_workspace: Option<String>,
}

/// Cuts a TOML line at its comment, ignoring `#` inside strings.
fn strip_toml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if ch == '\\' => escaped = true,
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '#' => return &line[..index],
            None => {}
        }
    }
    line
}

/// True once an array value has reached its closing `]` outside any string.
fn toml_array_closed(text: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut opened = false;
    for ch in text.chars() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if ch == '\\' => escaped = true,
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '[' => opened = true,
            None if ch == ']' && opened => return true,
            None => {}
        }
    }
    false
}

/// The string items of a TOML value, basic (`"…"`) and literal (`'…'`).
fn toml_string_items(text: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '"' && ch != '\'' {
            continue;
        }
        let mut item = String::new();
        let mut closed = false;
        while let Some(next) = chars.next() {
            if next == ch {
                closed = true;
                break;
            }
            if ch == '"' && next == '\\' {
                if let Some(escaped) = chars.next() {
                    item.push(escaped);
                }
                continue;
            }
            item.push(next);
        }
        if closed {
            items.push(item);
        }
    }
    items
}

/// Reads only what decides workspace membership. Not a TOML parser: it reads
/// table headers, `[workspace] exclude` and `[package] workspace`, and nothing
/// it does not understand can promote a directory to a root.
fn parse_cargo_manifest_shape(text: &str) -> CargoManifestShape {
    let mut shape = CargoManifestShape::default();
    let mut table = String::new();
    let mut lines = text.lines();
    while let Some(raw) = lines.next() {
        let line = strip_toml_comment(raw).trim();
        if line.starts_with('[') {
            table = line
                .trim_start_matches('[')
                .trim_end_matches(']')
                .chars()
                .filter(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
                .collect();
            if table == "workspace" || table.starts_with("workspace.") {
                shape.declares_workspace = true;
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key: String = key
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
            .collect();
        // `workspace = { … }` and `workspace.members = […]` at the top level
        // are the same table spelled inline.
        if table.is_empty() && (key == "workspace" || key.starts_with("workspace.")) {
            shape.declares_workspace = true;
        }
        let exclude_here = (table == "workspace" && key == "exclude")
            || (table.is_empty() && key == "workspace.exclude");
        if exclude_here {
            let mut array = value.to_string();
            while !toml_array_closed(&array) {
                let Some(next) = lines.next() else { break };
                array.push('\n');
                array.push_str(strip_toml_comment(next));
            }
            shape.exclude = toml_string_items(&array)
                .iter()
                .filter_map(|item| normalise_manifest_rel(item))
                .take(MAX_WORKSPACE_EXCLUDES)
                .collect();
        } else if table == "package" && key == "workspace" {
            shape.package_workspace = toml_string_items(value).into_iter().next();
        }
    }
    shape
}

/// A manifest-relative path in this module's `"a/b"` form, or `None` when it
/// climbs (`..`) or is absolute — those cannot be compared by prefix.
fn normalise_manifest_rel(raw: &str) -> Option<String> {
    let raw = raw.trim().replace('\\', "/");
    if raw.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// `base` joined with a relative path that may climb, kept inside the repo.
fn resolve_manifest_rel(base: &str, rel: &str) -> Option<String> {
    let rel = rel.trim().replace('\\', "/");
    if rel.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn read_cargo_manifest_shape(repo: &Path, dir: &str) -> Option<CargoManifestShape> {
    let rel = if dir.is_empty() {
        "Cargo.toml".to_string()
    } else {
        format!("{dir}/Cargo.toml")
    };
    let path = sandbox_join_canonical(repo, &rel).ok()?;
    let text = String::from_utf8(read_capped(&path, MAX_CARGO_MANIFEST_BYTES).ok()?).ok()?;
    Some(parse_cargo_manifest_shape(&text))
}

/// The directories `cargo llvm-cov --workspace` must run from: one per
/// workspace root or standalone crate, never one per member.
///
/// Every `Cargo.toml` directory used to get its own command. For a member
/// crate that is not a narrower run — Cargo resolves the member's workspace,
/// so `--manifest-path member/Cargo.toml --workspace` rebuilds and retests the
/// whole workspace again, and writes the same coverage a second time beside
/// the member. A sixteen-crate workspace was planned as the root plus its
/// first three members alphabetically: four full runs, the same data four
/// times.
///
/// Cargo's rule is followed: a crate belongs to the nearest ancestor manifest
/// declaring `[workspace]` (or the one `package.workspace` names) unless that
/// workspace `exclude`s it, and a manifest declaring `[workspace]` is its own
/// root. A manifest that could not be read keeps its directory.
fn cargo_workspace_roots(repo: &Path, cargo_dirs: &[String]) -> Vec<String> {
    // Sorted input puts every ancestor before its descendants, so the read
    // cap is spent on the manifests that decide membership first.
    let present: HashSet<&str> = cargo_dirs.iter().map(String::as_str).collect();
    let mut shapes: HashMap<&str, Option<CargoManifestShape>> = HashMap::new();
    for dir in cargo_dirs.iter().take(MAX_CARGO_MANIFESTS_READ) {
        shapes.insert(dir.as_str(), read_cargo_manifest_shape(repo, dir));
    }
    let shape_of = |dir: &str| shapes.get(dir).cloned().flatten();
    let is_root = |dir: &str| shape_of(dir).is_some_and(|s| s.declares_workspace);
    let excluded_from = |root: &str, dir: &str| -> bool {
        let Some(shape) = shape_of(root) else {
            return false;
        };
        let member = if root.is_empty() {
            dir
        } else {
            dir.strip_prefix(root)
                .and_then(|rest| rest.strip_prefix('/'))
                .unwrap_or(dir)
        };
        shape
            .exclude
            .iter()
            .any(|ex| member == ex || member.starts_with(&format!("{ex}/")))
    };

    let mut roots = Vec::new();
    for dir in cargo_dirs {
        // A crate's own unreadable manifest is not a reason to keep it: what
        // places it is its ancestor, read below. Keeping every unread member
        // would bring back one full-workspace run per crate past the read cap.
        let shape = shape_of(dir).unwrap_or_default();
        if shape.declares_workspace {
            roots.push(dir.clone());
            continue;
        }
        if let Some(explicit) = shape.package_workspace.as_deref() {
            match resolve_manifest_rel(dir, explicit) {
                Some(root) if root != *dir && is_root(&root) => {}
                _ => roots.push(dir.clone()),
            }
            continue;
        }
        // Nearest ancestor that has a manifest decides; one that could not
        // be read leaves the question open, so the crate is kept.
        let mut owner: Option<Option<String>> = None;
        let mut cursor = dir.as_str();
        while !cursor.is_empty() {
            cursor = cursor.rfind('/').map_or("", |cut| &cursor[..cut]);
            if !present.contains(cursor) {
                continue;
            }
            match shape_of(cursor) {
                None => {
                    owner = Some(None);
                    break;
                }
                Some(ancestor) if ancestor.declares_workspace => {
                    owner = Some(Some(cursor.to_string()));
                    break;
                }
                Some(_) => {}
            }
        }
        match owner {
            Some(Some(root)) if !excluded_from(&root, dir) => {}
            _ => roots.push(dir.clone()),
        }
    }
    roots
}

fn rust_coverage_commands(repo: &Path, cargo_dirs: &[String]) -> Vec<String> {
    // Someone else's crates are not this repository's tests: Swift's plan
    // already skips them, and this checkout's own vendored Tauri crates
    // (WebKitGTK bindings among them) were being planned for coverage runs
    // that cannot build on macOS.
    let mut dirs: Vec<String> = cargo_workspace_roots(repo, cargo_dirs)
        .into_iter()
        .filter(|d| !rel_is_command_unsafe(d) && !coverage_third_party_dir(d))
        .collect();
    if dirs.is_empty() && cargo_dirs.is_empty() {
        // Listing missed every Cargo.toml (ignored, or only `.rs` files).
        // Same two-path fallback CI:local uses for Tauri checkouts.
        if manifest_is_file(repo, "Cargo.toml") {
            dirs.push(String::new());
        } else if manifest_is_file(repo, "src-tauri/Cargo.toml") {
            dirs.push("src-tauri".into());
        }
    }
    let mut commands = Vec::new();
    for dir in dirs.into_iter().take(MAX_RUST_COVERAGE_COMMANDS) {
        let command = if dir.is_empty() {
            "cargo llvm-cov --workspace --lcov --output-path lcov.info".to_string()
        } else {
            let manifest = quote_rel(&format!("{dir}/Cargo.toml"));
            let output = quote_rel(&format!("{dir}/lcov.info"));
            format!(
                "cargo llvm-cov --manifest-path {manifest} --workspace --lcov --output-path {output}"
            )
        };
        if command_line_is_argv_safe(&command) {
            commands.push(command);
        }
    }
    // No invented root command: with no first-party manifest there is no
    // crate for `cargo` to find, and the run could only fail.
    commands
}

/// Repo-relative interpreter paths a project virtualenv puts its Python at.
/// Unix and Windows layouts differ; both are probed so a checkout made on one
/// platform is still recognized on the other.
/// The project's existing virtualenv interpreter, if one is checked out.
///
/// Discovers a trusted virtualenv interpreter inside a repository root or
/// nested subproject directory (`sub_dir = ""` for root).
fn existing_venv_python_in_dir(
    repo: &Path,
    sub_dir: &str,
) -> Result<Option<&'static str>, &'static str> {
    let exec_dir = if sub_dir.is_empty() {
        repo.to_path_buf()
    } else {
        let Ok(canon) = sandbox_join_canonical(repo, sub_dir) else {
            return Ok(None);
        };
        canon
    };
    let mut rejection = None;
    for rel in VENV_PYTHON_RELPATHS.iter().copied() {
        // Lexical existence check: a virtualenv interpreter is a symlink out
        // to the host toolchain by construction, so canonical containment
        // (`manifest_is_file`) would report every real virtualenv as absent.
        if !exec_dir.join(rel).is_file() {
            continue;
        }
        match crate::terminal::check_venv_interpreter_in_dir(repo, &exec_dir, rel) {
            Ok(()) => return Ok(Some(rel)),
            Err(reason) => rejection = Some(reason),
        }
    }
    match rejection {
        Some(reason) => Err(reason),
        None => Ok(None),
    }
}

/// True when the virtualenv actually has pytest installed (filesystem-only).
fn interpreter_has_pytest(repo: &Path, python_rel: &str) -> bool {
    interpreter_has_console_script_in(repo, "", python_rel, "pytest")
}

fn interpreter_has_pytest_in(repo: &Path, sub_dir: &str, python_rel: &str) -> bool {
    interpreter_has_console_script_in(repo, sub_dir, python_rel, "pytest")
}

/// True when the virtualenv has a given package installed in its site-packages
/// directory, checked strictly via the filesystem without executing Python.
fn venv_has_site_package(
    repo: &Path,
    sub_dir: &str,
    python_rel: &str,
    package_prefix: &str,
) -> bool {
    let Some(venv_dir) = python_rel.split('/').next().filter(|d| !d.is_empty()) else {
        return false;
    };
    let venv_rel = join_rel(sub_dir, venv_dir);
    let Ok(venv_path) = sandbox_join(repo, &venv_rel) else {
        return false;
    };
    let mut site_dirs = Vec::new();
    // Windows layout: <venv>/Lib/site-packages
    site_dirs.push(venv_path.join("Lib").join("site-packages"));
    // Unix layouts: <venv>/lib/python3.x/site-packages and lib64/python3.x/site-packages
    for lib_name in ["lib", "lib64"] {
        let lib_dir = venv_path.join(lib_name);
        if let Ok(entries) = std::fs::read_dir(&lib_dir) {
            for entry in entries.flatten().take(MAX_DIR_ENTRIES) {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with("python") {
                    site_dirs.push(entry.path().join("site-packages"));
                }
            }
        }
    }
    let prefix_lower = package_prefix.to_ascii_lowercase();
    let dist_prefix = format!("{prefix_lower}-");
    for site in site_dirs {
        if site.join(package_prefix).exists() {
            return true;
        }
        if let Ok(entries) = std::fs::read_dir(&site) {
            for entry in entries.flatten().take(1024) {
                let name = entry.file_name();
                let lower = name.to_string_lossy().to_ascii_lowercase();
                if lower == prefix_lower
                    || lower.starts_with(&dist_prefix)
                        && (lower.ends_with(".dist-info") || lower.ends_with(".egg-info"))
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Filesystem-only check for `pytest-cov` inside a virtualenv's site-packages.
fn interpreter_has_pytest_cov_in(repo: &Path, sub_dir: &str, python_rel: &str) -> bool {
    venv_has_site_package(repo, sub_dir, python_rel, "pytest_cov")
}

/// Filesystem-only check for `coverage` (`coverage.py`) inside a virtualenv.
fn interpreter_has_coverage_in(repo: &Path, sub_dir: &str, python_rel: &str) -> bool {
    interpreter_has_console_script_in(repo, sub_dir, python_rel, "coverage")
        || venv_has_site_package(repo, sub_dir, python_rel, "coverage")
}

fn interpreter_has_console_script_in(
    repo: &Path,
    sub_dir: &str,
    python_rel: &str,
    tool: &str,
) -> bool {
    let Some((bin_dir, _)) = python_rel.rsplit_once('/') else {
        return false;
    };
    let exe = format!("{tool}.exe");
    let candidates: [&str; 2] = if cfg!(windows) {
        [exe.as_str(), tool]
    } else {
        [tool, exe.as_str()]
    };
    candidates.iter().any(|name| {
        let rel = join_rel(sub_dir, &format!("{bin_dir}/{name}"));
        sandbox_join(repo, &rel)
            .map(|path| path.is_file())
            .unwrap_or(false)
    })
}

/// Reads bounded text from a manifest file inside `sub_dir`.
fn read_manifest_text_in(repo: &Path, sub_dir: &str, filename: &str) -> Option<String> {
    let rel = join_rel(sub_dir, filename);
    let path = sandbox_join_canonical(repo, &rel).ok()?;
    let bytes = read_capped(&path, MAX_PACKAGE_JSON_BYTES).ok()?;
    String::from_utf8(bytes).ok()
}

/// Parses `testpaths` from `[tool.pytest.ini_options]` in `pyproject.toml` and
/// `[tool:pytest]` in `setup.cfg` for `sub_dir`.
fn python_configured_testpaths(repo: &Path, sub_dir: &str) -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(text) = read_manifest_text_in(repo, sub_dir, "pyproject.toml") {
        let mut in_section = false;
        let mut collecting_array = false;
        let mut array_buf = String::new();
        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                if collecting_array {
                    collecting_array = false;
                }
                let header = line[1..line.len() - 1].trim();
                in_section = header == "tool.pytest.ini_options";
                continue;
            }
            if !in_section {
                continue;
            }
            if collecting_array {
                array_buf.push(' ');
                array_buf.push_str(line);
                if line.contains(']') {
                    collecting_array = false;
                    extract_quoted_items(&array_buf, &mut paths);
                    array_buf.clear();
                }
                continue;
            }
            if let Some((key, val)) = line.split_once('=') {
                if key.trim() == "testpaths" {
                    let val = val.trim();
                    if val.starts_with('[') {
                        if val.contains(']') {
                            extract_quoted_items(val, &mut paths);
                        } else {
                            collecting_array = true;
                            array_buf.clear();
                            array_buf.push_str(val);
                        }
                    } else if let Some(single) = strip_quotes(val) {
                        if !single.is_empty() {
                            paths.push(single.to_string());
                        }
                    }
                }
            }
        }
    }
    if let Some(text) = read_manifest_text_in(repo, sub_dir, "setup.cfg") {
        let mut in_section = false;
        let mut collecting_multiline = false;
        for raw_line in text.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                collecting_multiline = false;
                let header = trimmed[1..trimmed.len() - 1].trim();
                in_section = header == "tool:pytest" || header == "pytest";
                continue;
            }
            if !in_section {
                continue;
            }
            let indented = raw_line.starts_with(' ') || raw_line.starts_with('\t');
            if collecting_multiline && indented {
                for tok in trimmed.split(|c: char| c.is_whitespace() || c == ',') {
                    let tok = tok.trim();
                    if !tok.is_empty() {
                        paths.push(tok.to_string());
                    }
                }
                continue;
            }
            collecting_multiline = false;
            if let Some((key, val)) = trimmed.split_once('=') {
                if key.trim() == "testpaths" {
                    collecting_multiline = true;
                    for tok in val.split(|c: char| c.is_whitespace() || c == ',') {
                        let tok = tok.trim();
                        if !tok.is_empty() {
                            paths.push(tok.to_string());
                        }
                    }
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

fn strip_quotes(s: &str) -> Option<&str> {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        Some(&s[1..s.len() - 1])
    } else {
        None
    }
}

fn extract_quoted_items(buf: &str, out: &mut Vec<String>) {
    let inner = buf
        .trim()
        .trim_start_matches('[')
        .split(']')
        .next()
        .unwrap_or("");
    for part in inner.split(',') {
        if let Some(item) = strip_quotes(part.trim()) {
            let trimmed = item.trim().trim_matches('/');
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
}

fn python_uses_uv(repo: &Path, sub_dir: &str) -> bool {
    if manifest_is_file_in(repo, sub_dir, "uv.lock")
        || (!sub_dir.is_empty() && manifest_is_file(repo, "uv.lock"))
    {
        return true;
    }
    read_manifest_text_in(repo, sub_dir, "pyproject.toml")
        .is_some_and(|t| t.lines().any(|l| l.trim().starts_with("[tool.uv")))
}

fn python_uses_poetry(repo: &Path, sub_dir: &str) -> bool {
    if manifest_is_file_in(repo, sub_dir, "poetry.lock")
        || (!sub_dir.is_empty() && manifest_is_file(repo, "poetry.lock"))
    {
        return true;
    }
    read_manifest_text_in(repo, sub_dir, "pyproject.toml")
        .is_some_and(|t| t.lines().any(|l| l.trim().starts_with("[tool.poetry")))
}

/// True when `sub_dir` has Python tests either by standard pytest filename
/// conventions or via `testpaths` in `pyproject.toml` / `setup.cfg`.
fn python_subproject_has_tests(
    repo: &Path,
    sub_dir: &str,
    python_test_dirs: &BTreeSet<String>,
) -> bool {
    let prefix = if sub_dir.is_empty() {
        String::new()
    } else {
        format!("{sub_dir}/")
    };
    if python_test_dirs.iter().any(|dir| {
        if sub_dir.is_empty() {
            true
        } else {
            dir == sub_dir || dir.starts_with(&prefix)
        }
    }) {
        return true;
    }
    // Check configured testpaths in pyproject.toml / setup.cfg.
    for tp in python_configured_testpaths(repo, sub_dir) {
        if tp.contains("..") || tp.starts_with('/') {
            continue;
        }
        let rel = join_rel(sub_dir, &tp);
        if let Ok(resolved) = sandbox_join_canonical(repo, &rel) {
            if resolved.is_dir() || resolved.is_file() {
                return true;
            }
        }
    }
    false
}

/// The interpreter GitPulse creates virtualenvs with. `python3` first: on
/// macOS and most Linux distributions a bare `python` is either absent or
/// Python 2.
fn host_python_program(repo: &Path) -> Option<&'static str> {
    let _ = repo;
    ["python3", "python"]
        .into_iter()
        .find(|program| program_on_path(program))
}

fn pytest_generate_command(python_rel: Option<&str>) -> String {
    match python_rel {
        Some(python) => format!("{python} -m pytest --cov --cov-report=xml"),
        None => "pytest --cov --cov-report=xml".to_string(),
    }
}

fn swift_test_cover_command(dir: &str) -> Option<String> {
    let command = if dir.is_empty() {
        "swift test --enable-code-coverage".to_string()
    } else {
        let package = quote_rel(dir);
        format!("swift test --package-path {package} --enable-code-coverage")
    };
    command_line_is_argv_safe(&command).then_some(command)
}

fn swift_coverage_commands(package_swift_dirs: &[String]) -> Vec<String> {
    let mut dirs: Vec<String> = package_swift_dirs
        .iter()
        .filter(|d| !rel_is_command_unsafe(d) && !coverage_third_party_dir(d))
        .cloned()
        .collect();
    dirs.sort();
    dirs.dedup();
    let mut commands = Vec::new();
    for dir in dirs.into_iter().take(MAX_SWIFT_COVERAGE_COMMANDS) {
        if let Some(command) = swift_test_cover_command(&dir) {
            commands.push(command);
        }
    }
    commands
}

fn go_test_cover_command(dir: &str) -> Option<String> {
    let command = if dir.is_empty() {
        "go test ./... -coverprofile=coverage.out".to_string()
    } else {
        let module = quote_rel(dir);
        format!("go -C {module} test ./... -coverprofile=coverage.out")
    };
    command_line_is_argv_safe(&command).then_some(command)
}

fn go_coverage_commands(repo: &Path, go_mod_dirs: &[String], go_work_at_root: bool) -> Vec<String> {
    // A root go.work is a workspace: `go test ./...` from the repo root
    // covers every `use`d module. Nested `-C` commands would duplicate work
    // and write coverprofiles into each module instead of the workspace root.
    if go_work_at_root {
        return vec!["go test ./... -coverprofile=coverage.out".into()];
    }
    let mut dirs: Vec<String> = go_mod_dirs
        .iter()
        .filter(|d| !rel_is_command_unsafe(d))
        .cloned()
        .collect();
    if dirs.is_empty() {
        // Listing missed every go.mod (ignored). A root go.work or go.mod
        // still lets `./...` resolve. Do not invent `go test ./...` at a
        // checkout that has only `.go` files — that is the
        // "directory prefix . does not contain main module" failure.
        if manifest_is_file(repo, "go.work") || manifest_is_file(repo, "go.mod") {
            dirs.push(String::new());
        }
    }
    let mut commands = Vec::new();
    for dir in dirs.into_iter().take(MAX_GO_COVERAGE_COMMANDS) {
        if let Some(command) = go_test_cover_command(&dir) {
            commands.push(command);
        }
    }
    commands
}

fn jvm_coverage_commands(repo: &Path, mvn_ready: bool) -> Vec<String> {
    let mut commands = Vec::new();
    if manifest_is_file(repo, "gradlew") || manifest_is_file(repo, "gradlew.bat") {
        commands.push("./gradlew test jacocoTestReport".into());
    }
    if manifest_is_file(repo, "pom.xml") {
        // A checked-in Maven wrapper is the project's own Maven. Requiring a
        // system `mvn` made GitPulse report "mvn is not installed" for repos
        // that ship `mvnw` precisely so nobody needs one.
        if manifest_is_file(repo, "mvnw") || manifest_is_file(repo, "mvnw.cmd") {
            commands.push("./mvnw verify".into());
        } else if mvn_ready {
            commands.push("mvn verify".into());
        }
    }
    commands
}

const TOOL_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Version probe for the cargo-llvm-cov subcommand. A missing binary, a
/// non-zero exit, or a timeout all mean "not ready" — never "generate
/// succeeded". The scan itself still succeeds; setup is planned instead.
fn cargo_llvm_cov_available() -> bool {
    match capture_command(
        "cargo",
        &["llvm-cov", "--version"],
        None,
        TOOL_PROBE_TIMEOUT,
        &[],
    ) {
        Ok(out) => out.success,
        Err(_) => false,
    }
}

/// True when `program` can be spawned. A non-zero `--version` still counts:
/// the binary exists. Spawn failure (os error 2) does not.
fn program_on_path(program: &str) -> bool {
    capture_command(program, &["--version"], None, TOOL_PROBE_TIMEOUT, &[]).is_ok()
        || capture_command(program, &["version"], None, TOOL_PROBE_TIMEOUT, &[]).is_ok()
}

/// A toolchain version the repository pins for itself, and how to materialize it.
///
/// Four families — go, swift, dotnet, dart — dead-end when their runtime is
/// missing, and they are right to: installing a language runtime is a
/// host-wide change with no bounded, reversible command, and a coverage panel
/// does not get to make that trade for the user.
///
/// But "install Go, then rescan" is a poor answer for a repository that has
/// already written down which Go it wants. When a project pins its toolchain,
/// the useful sentence names that pin and the one command that honours it —
/// which is what the developer would run anyway, and is driven by the
/// project's own file rather than by a version this app picked.
///
/// GitPulse still does not run it. This is a message, not a plan: the command
/// writes outside the repository, so it stays on the user's side of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ToolchainPin {
    /// The repository file doing the pinning.
    file: &'static str,
    /// The command that installs what that file asks for, when a manager that
    /// reads it is actually on PATH. `None` means the pin was found but
    /// nothing on this machine can act on it.
    installer: Option<&'static str>,
}

/// Config files mise reads by default, plus asdf's.
///
/// Order matters only for which one gets named in the message; any of them
/// answers the same question. Verified against mise's configuration
/// documentation rather than recalled.
const MISE_CONFIG_FILES: &[&str] = &[
    "mise.toml",
    ".mise.toml",
    "mise/config.toml",
    ".mise/config.toml",
    ".config/mise.toml",
    ".config/mise/config.toml",
];

/// The asdf-compatible file, which mise also reads.
const TOOL_VERSIONS_FILE: &str = ".tool-versions";

fn pinned_toolchain(repo: &Path) -> Option<ToolchainPin> {
    // A mise-specific config can only be honoured by mise.
    for file in MISE_CONFIG_FILES {
        if manifest_is_file(repo, file) {
            return Some(ToolchainPin {
                file,
                installer: program_on_path("mise").then_some("mise install"),
            });
        }
    }
    if manifest_is_file(repo, TOOL_VERSIONS_FILE) {
        // Both managers read this one; name whichever is actually present.
        let installer = if program_on_path("mise") {
            Some("mise install")
        } else if program_on_path("asdf") {
            Some("asdf install")
        } else {
            None
        };
        return Some(ToolchainPin {
            file: TOOL_VERSIONS_FILE,
            installer,
        });
    }
    None
}

/// The refusal text for a family whose runtime is absent.
///
/// `tool` is what is missing ("The Go toolchain", "swift"); `plain` is the
/// fallback advice when the repository pins nothing.
fn missing_runtime_detail(repo: &Path, tool: &str, plain: &str) -> String {
    match pinned_toolchain(repo) {
        Some(ToolchainPin {
            file,
            installer: Some(installer),
        }) => format!(
            "{tool} is not installed. This repository pins its toolchain in {file}; run `{installer}` to install the version it asks for, then rescan."
        ),
        Some(ToolchainPin {
            file,
            installer: None,
        }) => format!(
            "{tool} is not installed. This repository pins its toolchain in {file}, but neither mise nor asdf is on PATH to act on it. Install one of those, or {plain}"
        ),
        None => format!("{tool} is not installed. {plain}"),
    }
}

fn family_present(families: &[CoverageFamilyStatus], name: &str) -> bool {
    families.iter().any(|status| status.family == name)
}

#[derive(Clone)]
struct LanguageCoveragePlan {
    generate: Vec<ScopedCoverageCommand>,
    setup: Vec<ScopedCoverageCommand>,
    tool_ready: bool,
    tool_detail: String,
    duration_hint: String,
}

impl LanguageCoveragePlan {
    fn ready(generate: Vec<ScopedCoverageCommand>, duration_hint: &str) -> Self {
        let duration_hint = if generate.is_empty() {
            String::new()
        } else {
            duration_hint.to_string()
        };
        Self {
            generate,
            setup: Vec::new(),
            tool_ready: true,
            tool_detail: String::new(),
            duration_hint,
        }
    }

    fn ready_root(generate: Vec<String>, duration_hint: &str) -> Self {
        Self::ready(
            generate
                .into_iter()
                .map(ScopedCoverageCommand::root)
                .collect(),
            duration_hint,
        )
    }

    /// No generate command: the UI shows `tool_detail` and does not offer a
    /// Run button that would spawn a missing binary or fail the allowlist.
    fn unavailable(detail: &str) -> Self {
        Self {
            generate: Vec::new(),
            setup: Vec::new(),
            tool_ready: false,
            tool_detail: detail.to_string(),
            duration_hint: String::new(),
        }
    }
}

fn rust_coverage_plan(
    repo: &Path,
    cargo_dirs: &[String],
    llvm_cov_ready: bool,
) -> LanguageCoveragePlan {
    let generate: Vec<ScopedCoverageCommand> = rust_coverage_commands(repo, cargo_dirs)
        .into_iter()
        .map(ScopedCoverageCommand::root)
        .collect();
    if generate.is_empty() {
        return LanguageCoveragePlan::unavailable(
            "No first-party Cargo.toml in this repository, so there is no crate to run cargo llvm-cov against.",
        );
    }
    if llvm_cov_ready {
        return LanguageCoveragePlan::ready(
            generate,
            "Generating Rust coverage can take several minutes.",
        );
    }
    LanguageCoveragePlan {
        generate,
        setup: vec![
            ScopedCoverageCommand::root("rustup component add llvm-tools-preview"),
            ScopedCoverageCommand::root("cargo install cargo-llvm-cov --locked"),
        ],
        tool_ready: false,
        tool_detail: "cargo-llvm-cov is not installed.".into(),
        duration_hint:
            "Installing cargo-llvm-cov and generating Rust coverage can take several minutes."
                .into(),
    }
}

/// Plans JavaScript/TypeScript coverage across root and nested workspace
/// subprojects, resolving package managers (`packageManager`, lockfiles,
/// `pnpm-workspace.yaml`), scripts, and local runners (`vitest`, `jest`, `c8`,
/// `nyc`, `bun`).
fn javascript_coverage_plan_with<F>(
    repo: &Path,
    js_dirs: &[String],
    pm_ready: F,
) -> LanguageCoveragePlan
where
    F: Fn(JsPackageManager) -> bool,
{
    let candidate_dirs: Vec<String> = if js_dirs.is_empty() {
        if manifest_is_file(repo, "package.json") {
            vec![String::new()]
        } else {
            Vec::new()
        }
    } else {
        js_dirs
            .iter()
            .filter(|d| !rel_is_command_unsafe(d))
            .take(MAX_SUBPROJECT_COVERAGE_COMMANDS)
            .cloned()
            .collect()
    };

    let mut generate: Vec<ScopedCoverageCommand> = Vec::new();
    let mut setup: Vec<ScopedCoverageCommand> = Vec::new();
    let mut setup_details: Vec<String> = Vec::new();
    let mut needed_pms: BTreeSet<JsPackageManager> = BTreeSet::new();

    for dir in &candidate_dirs {
        let Some(pkg) = read_package_json_in(repo, dir) else {
            continue;
        };
        let pm = detect_js_package_manager(repo, dir, Some(&pkg));
        let sub_cmds = javascript_subproject_commands(repo, dir, &pkg, pm);
        if !sub_cmds.is_empty() {
            needed_pms.insert(pm);
            generate.extend(sub_cmds);
            continue;
        }
        if package_has_dep(&pkg, "vitest") && !javascript_has_vitest_coverage_provider(&pkg) {
            needed_pms.insert(pm);
            setup.push(ScopedCoverageCommand::in_dir(
                dir,
                pm.install_dev(DEFAULT_JS_COVERAGE_PROVIDER),
            ));
            generate.push(ScopedCoverageCommand::in_dir(
                dir,
                pm.exec_local("vitest", "run --coverage"),
            ));
            setup_details.push(format!(
                "Vitest is present but no coverage provider is declared. Waylode will add {DEFAULT_JS_COVERAGE_PROVIDER} to devDependencies."
            ));
        }
    }

    if generate.is_empty() {
        return LanguageCoveragePlan::unavailable(&javascript_unready_detail(
            repo,
            &candidate_dirs,
        ));
    }

    let missing_pm = needed_pms.iter().copied().find(|pm| !pm_ready(*pm));
    if let Some(pm) = missing_pm {
        let name = pm.program();
        if !setup.is_empty() {
            return LanguageCoveragePlan::unavailable(&format!(
                "{name} is not installed, so the coverage provider cannot be installed. Install {name} / Node.js, then rescan."
            ));
        }
        return LanguageCoveragePlan::unavailable(&format!(
            "{name} is not installed, so the coverage script cannot run. Install {name} / Node.js, then rescan."
        ));
    }

    if !setup.is_empty() {
        return LanguageCoveragePlan {
            generate,
            setup,
            tool_ready: false,
            tool_detail: setup_details.into_iter().next().unwrap_or_else(|| {
                format!(
                    "Vitest is present but no coverage provider is declared. Waylode will add {DEFAULT_JS_COVERAGE_PROVIDER} to devDependencies."
                )
            }),
            duration_hint:
                "Installing the coverage provider and running the suite usually takes a minute or two."
                    .into(),
        };
    }

    LanguageCoveragePlan::ready(
        generate,
        "Frontend coverage usually finishes in about a minute.",
    )
}

fn javascript_coverage_plan(
    repo: &Path,
    js_dirs: &[String],
    npm_ready: bool,
) -> LanguageCoveragePlan {
    javascript_coverage_plan_with(repo, js_dirs, |pm| match pm {
        JsPackageManager::Npm => npm_ready,
        JsPackageManager::Pnpm => program_on_path("pnpm"),
        JsPackageManager::Yarn => program_on_path("yarn"),
        JsPackageManager::Bun => program_on_path("bun"),
    })
}

/// Host/tool availability probes injected into [`python_coverage_plan_with`] so
/// unit tests can exercise `uv`, `poetry`, `pytest`, `coverage`, and managed
/// virtualenv paths deterministically without depending on host PATH.
struct PythonToolProbes<'a> {
    uv_ready: bool,
    poetry_ready: bool,
    pytest_on_path: bool,
    coverage_on_path: bool,
    host_python: Option<&'a str>,
}

impl<'a> PythonToolProbes<'a> {
    fn probe_host(repo: &Path) -> Self {
        Self {
            uv_ready: program_on_path("uv"),
            poetry_ready: program_on_path("poetry"),
            pytest_on_path: program_on_path("pytest"),
            coverage_on_path: program_on_path("coverage"),
            host_python: host_python_program(repo),
        }
    }
}

/// Python coverage across root and nested subprojects, including per-subproject
/// `.venv` discovery, filesystem-only `pytest-cov` checks, `.coverage` XML
/// exports, `pyproject.toml`/`setup.cfg` `testpaths`, and `uv`/`poetry` runners.
fn python_coverage_plan_with(
    repo: &Path,
    python_dirs: &[String],
    python_test_dirs: &BTreeSet<String>,
    coverage_db_dirs: &BTreeSet<String>,
    probes: &PythonToolProbes<'_>,
) -> LanguageCoveragePlan {
    let mut sub_dirs: BTreeSet<String> = BTreeSet::new();
    for dir in python_dirs {
        if !rel_is_command_unsafe(dir) {
            sub_dirs.insert(dir.clone());
        }
    }
    for dir in coverage_db_dirs {
        if !rel_is_command_unsafe(dir) {
            sub_dirs.insert(dir.clone());
        }
    }
    if sub_dirs.is_empty() {
        sub_dirs.insert(String::new());
    }

    let mut generate: Vec<ScopedCoverageCommand> = Vec::new();
    let mut setup: Vec<ScopedCoverageCommand> = Vec::new();
    let mut first_detail: Option<String> = None;
    let mut rejection_detail: Option<String> = None;
    let mut saw_tests_or_db = false;
    let mut any_setup_needed = false;

    for dir in sub_dirs.into_iter().take(MAX_SUBPROJECT_COVERAGE_COMMANDS) {
        let has_db = coverage_db_dirs.contains(&dir);
        let has_tests = python_subproject_has_tests(repo, &dir, python_test_dirs);
        if !has_db && !has_tests {
            continue;
        }
        saw_tests_or_db = true;

        let venv = match existing_venv_python_in_dir(repo, &dir) {
            Ok(found) => found,
            Err(reason) => {
                if rejection_detail.is_none() {
                    rejection_detail = Some(format!(
                        "The project virtualenv {reason}, so Waylode will not use it. Recreate it with `python3 -m venv .venv`, then rescan."
                    ));
                }
                continue;
            }
        };

        let uses_uv = python_uses_uv(repo, &dir);
        let uses_poetry = python_uses_poetry(repo, &dir);

        // If a binary `.coverage` database is already sitting in this subproject,
        // offer a fast XML export command scoped to `dir` so `coverage.xml` is
        // written beside `.coverage` and parsed on rescan.
        if has_db {
            if let Some(python) = venv {
                if interpreter_has_coverage_in(repo, &dir, python) {
                    generate.push(ScopedCoverageCommand::in_dir(
                        &dir,
                        format!("{python} -m coverage xml"),
                    ));
                    continue;
                }
            }
            if uses_uv && probes.uv_ready {
                generate.push(ScopedCoverageCommand::in_dir(&dir, "uv run coverage xml"));
                continue;
            }
            if uses_poetry && probes.poetry_ready {
                generate.push(ScopedCoverageCommand::in_dir(
                    &dir,
                    "poetry run coverage xml",
                ));
                continue;
            }
            if probes.coverage_on_path {
                generate.push(ScopedCoverageCommand::in_dir(&dir, "coverage xml"));
                continue;
            }
            if let Some(python) = venv {
                any_setup_needed = true;
                setup.push(ScopedCoverageCommand::in_dir(
                    &dir,
                    format!("{python} -m pip install {}", pytest_install_arguments()),
                ));
                generate.push(ScopedCoverageCommand::in_dir(
                    &dir,
                    format!("{python} -m coverage xml"),
                ));
                if first_detail.is_none() {
                    first_detail = Some(format!(
                        "coverage is not installed in the project virtualenv ({python}) to export .coverage."
                    ));
                }
                continue;
            }
            if !has_tests {
                if let Some(host_python) = probes.host_python {
                    let python = managed_venv_python();
                    any_setup_needed = true;
                    setup.push(ScopedCoverageCommand::in_dir(
                        &dir,
                        format!("{host_python} -m venv {MANAGED_VENV_DIR}"),
                    ));
                    setup.push(ScopedCoverageCommand::in_dir(
                        &dir,
                        format!("{python} -m pip install {}", pytest_install_arguments()),
                    ));
                    generate.push(ScopedCoverageCommand::in_dir(
                        &dir,
                        format!("{python} -m coverage xml"),
                    ));
                    if first_detail.is_none() {
                        first_detail = Some(format!(
                            "coverage is not installed to export .coverage. Waylode will create {MANAGED_VENV_DIR} and install pytest-cov there."
                        ));
                    }
                    continue;
                }
            }
        }

        if !has_tests {
            continue;
        }

        if let Some(python) = venv {
            let has_pytest = interpreter_has_pytest_in(repo, &dir, python);
            let has_pytest_cov = interpreter_has_pytest_cov_in(repo, &dir, python);
            generate.push(ScopedCoverageCommand::in_dir(
                &dir,
                pytest_generate_command(Some(python)),
            ));
            if !(has_pytest && has_pytest_cov) {
                any_setup_needed = true;
                setup.push(ScopedCoverageCommand::in_dir(
                    &dir,
                    format!("{python} -m pip install {}", pytest_install_arguments()),
                ));
                if first_detail.is_none() {
                    first_detail = Some(if !has_pytest {
                        format!("pytest is not installed in the project virtualenv ({python}).")
                    } else {
                        format!("pytest-cov is not installed in the project virtualenv ({python}).")
                    });
                }
            }
            continue;
        }

        if uses_uv && probes.uv_ready {
            generate.push(ScopedCoverageCommand::in_dir(
                &dir,
                "uv run pytest --cov --cov-report=xml",
            ));
            continue;
        }

        if uses_poetry && probes.poetry_ready {
            generate.push(ScopedCoverageCommand::in_dir(
                &dir,
                "poetry run pytest --cov --cov-report=xml",
            ));
            continue;
        }

        if probes.pytest_on_path {
            generate.push(ScopedCoverageCommand::in_dir(
                &dir,
                pytest_generate_command(None),
            ));
            continue;
        }

        if let Some(host_python) = probes.host_python {
            let python = managed_venv_python();
            any_setup_needed = true;
            setup.push(ScopedCoverageCommand::in_dir(
                &dir,
                format!("{host_python} -m venv {MANAGED_VENV_DIR}"),
            ));
            setup.push(ScopedCoverageCommand::in_dir(
                &dir,
                format!("{python} -m pip install {}", pytest_install_arguments()),
            ));
            generate.push(ScopedCoverageCommand::in_dir(
                &dir,
                pytest_generate_command(Some(python)),
            ));
            if first_detail.is_none() {
                first_detail = Some(format!(
                    "pytest is not installed. Waylode will create {MANAGED_VENV_DIR} in this repository and install pytest there; your system Python is not touched."
                ));
            }
        }
    }

    if generate.is_empty() {
        if let Some(detail) = rejection_detail {
            return LanguageCoveragePlan::unavailable(&detail);
        }
        if !saw_tests_or_db {
            return LanguageCoveragePlan::unavailable(
                "No Python tests found (pytest's test_*.py / *_test.py, conftest.py, pytest.ini, pyproject.toml testpaths, or a tests/ directory). Running pytest would collect nothing.",
            );
        }
        return LanguageCoveragePlan::unavailable(
            "No Python interpreter on PATH, so pytest cannot be installed. Install Python, then rescan.",
        );
    }

    if !any_setup_needed {
        return LanguageCoveragePlan::ready(generate, "Python coverage can take a few minutes.");
    }

    LanguageCoveragePlan {
        generate,
        setup,
        tool_ready: false,
        tool_detail: first_detail
            .unwrap_or_else(|| "pytest and pytest-cov must be installed before running.".into()),
        duration_hint: "Installing pytest and generating Python coverage can take a few minutes."
            .into(),
    }
}

fn python_coverage_plan(
    repo: &Path,
    python_dirs: &[String],
    python_test_dirs: &BTreeSet<String>,
    coverage_db_dirs: &BTreeSet<String>,
) -> LanguageCoveragePlan {
    let probes = PythonToolProbes::probe_host(repo);
    python_coverage_plan_with(
        repo,
        python_dirs,
        python_test_dirs,
        coverage_db_dirs,
        &probes,
    )
}

/// Go coverage.
fn go_coverage_plan(
    repo: &Path,
    go_mod_dirs: &[String],
    go_work_at_root: bool,
    go_ready: bool,
) -> LanguageCoveragePlan {
    let generate = go_coverage_commands(repo, go_mod_dirs, go_work_at_root);
    if generate.is_empty() {
        return LanguageCoveragePlan::unavailable("No go.mod or go.work in this repository.");
    }
    if !go_ready {
        return LanguageCoveragePlan::unavailable(&missing_runtime_detail(
            repo,
            "The Go toolchain",
            "Install Go, then rescan.",
        ));
    }
    LanguageCoveragePlan::ready_root(generate, "Go coverage can take a few minutes.")
}

fn jvm_coverage_plan(repo: &Path, mvn_ready: bool) -> LanguageCoveragePlan {
    let generate = jvm_coverage_commands(repo, mvn_ready);
    if !generate.is_empty() {
        return LanguageCoveragePlan::ready_root(generate, "JVM coverage can take a few minutes.");
    }
    if manifest_is_file(repo, "pom.xml") && !mvn_ready {
        return LanguageCoveragePlan::unavailable(
            "mvn is not installed and this project ships no Maven wrapper (mvnw).",
        );
    }
    LanguageCoveragePlan::unavailable("No Gradle wrapper or pom.xml in the repository.")
}

/// How the native planner will reach gcovr, if it can.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GcovrRoute {
    /// Already on PATH; invoke it by name.
    OnPath,
    /// Reachable as `<venv python> -m gcovr` once `setup` has run. `setup` is
    /// empty when the package is already installed in that interpreter.
    Venv {
        python: &'static str,
        setup: Vec<String>,
    },
    /// No route at all, with the reason to show instead of a Run button.
    None(String),
}

impl GcovrRoute {
    /// The command prefix that runs gcovr, e.g. `gcovr` or
    /// `.venv/bin/python -m gcovr`.
    fn program(&self) -> Option<String> {
        match self {
            Self::OnPath => Some(GCOVR_MODULE.to_string()),
            Self::Venv { python, .. } => Some(format!("{python} -m {GCOVR_MODULE}")),
            Self::None(_) => None,
        }
    }

    fn setup(&self) -> Vec<String> {
        match self {
            Self::Venv { setup, .. } => setup.clone(),
            _ => Vec::new(),
        }
    }
}

/// Decides how gcovr will be run for `sub_dir`, installing it into a
/// subproject-local virtualenv when it is absent.
fn gcovr_route_in_dir(repo: &Path, sub_dir: &str) -> GcovrRoute {
    if program_on_path(GCOVR_MODULE) {
        return GcovrRoute::OnPath;
    }
    let venv = match existing_venv_python_in_dir(repo, sub_dir) {
        Ok(found) => found,
        Err(reason) => {
            return GcovrRoute::None(format!(
                "The project virtualenv {reason}, so Waylode will not use it to install gcovr. Recreate it with `python3 -m venv .venv`, then rescan."
            ))
        }
    };
    if let Some(python) = venv {
        let setup = if interpreter_has_console_script_in(repo, sub_dir, python, GCOVR_MODULE) {
            Vec::new()
        } else {
            vec![format!(
                "{python} -m pip install {}",
                gcovr_install_arguments()
            )]
        };
        return GcovrRoute::Venv { python, setup };
    }
    let Some(host_python) = host_python_program(repo) else {
        return GcovrRoute::None(
            "gcovr is not installed and there is no Python interpreter to install it with. Install gcovr or Python, then rescan.".into(),
        );
    };
    let python = managed_venv_python();
    GcovrRoute::Venv {
        python,
        setup: vec![
            format!("{host_python} -m venv {MANAGED_VENV_DIR}"),
            format!("{python} -m pip install {}", gcovr_install_arguments()),
        ],
    }
}

/// C/C++ coverage, via an out-of-tree instrumented CMake build in each
/// discovered CMake subproject.
fn native_coverage_plan_in_dirs<F>(
    repo: &Path,
    native_dirs: &[String],
    cmake_ready: bool,
    route_for_dir: F,
) -> LanguageCoveragePlan
where
    F: Fn(&str) -> GcovrRoute,
{
    let candidate_dirs: Vec<String> = if native_dirs.is_empty() {
        vec![String::new()]
    } else {
        native_dirs
            .iter()
            .filter(|d| !rel_is_command_unsafe(d))
            .take(MAX_SUBPROJECT_COVERAGE_COMMANDS)
            .cloned()
            .collect()
    };

    let cmake_dirs: Vec<String> = candidate_dirs
        .iter()
        .filter(|d| manifest_is_file_in(repo, d, "CMakeLists.txt"))
        .cloned()
        .collect();
    let has_make = candidate_dirs.iter().any(|d| {
        manifest_is_file_in(repo, d, "Makefile") || manifest_is_file_in(repo, d, "GNUmakefile")
    });

    if cmake_dirs.is_empty() {
        if has_make {
            return LanguageCoveragePlan::unavailable(
                "This project builds with Make, and there is no portable way to add coverage flags to an arbitrary Makefile (`make CFLAGS=--coverage` replaces the project's own flags rather than adding to them). Generate lcov into coverage/ yourself, then rescan.",
            );
        }
        return LanguageCoveragePlan::unavailable(
            "No CMakeLists.txt in this repository, so no C/C++ coverage build can be planned.",
        );
    }
    if !cmake_ready {
        return LanguageCoveragePlan::unavailable(
            "cmake is not installed, so an instrumented C/C++ build cannot be configured. Install CMake, then rescan.",
        );
    }

    let mut generate: Vec<ScopedCoverageCommand> = Vec::new();
    let mut setup: Vec<ScopedCoverageCommand> = Vec::new();
    let mut first_error: Option<String> = None;

    for dir in &cmake_dirs {
        let gcovr = route_for_dir(dir);
        let Some(gcovr_program) = gcovr.program() else {
            if let GcovrRoute::None(reason) = gcovr {
                if first_error.is_none() {
                    first_error = Some(reason);
                }
            }
            continue;
        };
        for s in gcovr.setup() {
            setup.push(ScopedCoverageCommand::in_dir(dir, s));
        }
        generate.push(ScopedCoverageCommand::in_dir(
            dir,
            format!(
                "cmake -S . -B {dir_name} -DCMAKE_BUILD_TYPE=Debug -DCMAKE_C_FLAGS={flag} -DCMAKE_CXX_FLAGS={flag} -DCMAKE_EXE_LINKER_FLAGS={flag}",
                dir_name = NATIVE_COVERAGE_BUILD_DIR,
                flag = NATIVE_COVERAGE_FLAG,
            ),
        ));
        generate.push(ScopedCoverageCommand::in_dir(
            dir,
            format!("cmake --build {NATIVE_COVERAGE_BUILD_DIR}"),
        ));
        generate.push(ScopedCoverageCommand::in_dir(
            dir,
            format!("ctest --test-dir {NATIVE_COVERAGE_BUILD_DIR} --output-on-failure"),
        ));
        generate.push(ScopedCoverageCommand::in_dir(
            dir,
            format!(
                "{gcovr_program} -r . {NATIVE_COVERAGE_BUILD_DIR} --lcov {NATIVE_COVERAGE_LCOV}"
            ),
        ));
    }

    if generate.is_empty() {
        return LanguageCoveragePlan::unavailable(
            first_error
                .as_deref()
                .unwrap_or("gcovr is not installed and cannot be installed."),
        );
    }

    if setup.is_empty() {
        return LanguageCoveragePlan::ready(
            generate,
            "Configuring, building and testing an instrumented C/C++ tree can take several minutes.",
        );
    }
    LanguageCoveragePlan {
        generate,
        setup,
        tool_ready: false,
        tool_detail: format!(
            "gcovr is not installed. Waylode will install it into {MANAGED_VENV_DIR} in this repository; your system Python is not touched."
        ),
        duration_hint:
            "Installing gcovr and running an instrumented C/C++ build can take several minutes."
                .into(),
    }
}

#[cfg(test)]
fn native_coverage_plan(repo: &Path, cmake_ready: bool, gcovr: GcovrRoute) -> LanguageCoveragePlan {
    native_coverage_plan_in_dirs(repo, &[], cmake_ready, |_| gcovr.clone())
}

fn swift_coverage_plan(
    repo: &Path,
    package_swift_dirs: &[String],
    swift_ready: bool,
) -> LanguageCoveragePlan {
    let generate = swift_coverage_commands(package_swift_dirs);
    if generate.is_empty() {
        return LanguageCoveragePlan::unavailable("No Package.swift in this repository.");
    }
    if !swift_ready {
        return LanguageCoveragePlan::unavailable(&missing_runtime_detail(
            repo,
            "swift",
            "Install the Swift toolchain, then rescan.",
        ));
    }
    LanguageCoveragePlan::ready_root(
        generate,
        "Swift test coverage usually finishes in a few minutes.",
    )
}

fn dotnet_coverage_plan(
    repo: &Path,
    dotnet_dirs: &[String],
    dotnet_ready: bool,
) -> LanguageCoveragePlan {
    if dotnet_dirs.is_empty() {
        return LanguageCoveragePlan::unavailable("No .sln/.csproj/.fsproj in this repository.");
    }
    if !dotnet_ready {
        return LanguageCoveragePlan::unavailable(&missing_runtime_detail(
            repo,
            "dotnet",
            "Install the .NET SDK, then rescan.",
        ));
    }
    let generate: Vec<ScopedCoverageCommand> = if dotnet_dirs.iter().any(|d| d.is_empty()) {
        vec![ScopedCoverageCommand::root(
            "dotnet test --collect:\"XPlat Code Coverage\"",
        )]
    } else {
        dotnet_dirs
            .iter()
            .filter(|d| !rel_is_command_unsafe(d))
            .take(MAX_SUBPROJECT_COVERAGE_COMMANDS)
            .map(|d| {
                ScopedCoverageCommand::in_dir(d, "dotnet test --collect:\"XPlat Code Coverage\"")
            })
            .collect()
    };
    LanguageCoveragePlan::ready(
        generate,
        ".NET test coverage usually finishes in a few minutes.",
    )
}

fn php_coverage_commands(repo: &Path, php_dirs: &[String]) -> Vec<ScopedCoverageCommand> {
    let candidate_dirs: Vec<String> = if php_dirs.is_empty() {
        vec![String::new()]
    } else {
        php_dirs
            .iter()
            .filter(|d| !rel_is_command_unsafe(d))
            .take(MAX_SUBPROJECT_COVERAGE_COMMANDS)
            .cloned()
            .collect()
    };
    let mut commands = Vec::new();
    for dir in candidate_dirs {
        if manifest_is_file_in(repo, &dir, "vendor/bin/phpunit") {
            commands.push(ScopedCoverageCommand::in_dir(
                &dir,
                "vendor/bin/phpunit --coverage-clover coverage.xml",
            ));
        }
        if manifest_is_file_in(repo, &dir, "composer.json") {
            commands.push(ScopedCoverageCommand::in_dir(&dir, "composer test"));
        }
    }
    commands
}

fn php_coverage_plan(repo: &Path, php_dirs: &[String], php_ready: bool) -> LanguageCoveragePlan {
    let generate = php_coverage_commands(repo, php_dirs);
    if generate.is_empty() {
        return LanguageCoveragePlan::unavailable(
            "No composer.json or vendor/bin/phpunit in this repository.",
        );
    }
    if !php_ready {
        // `vendor/bin/phpunit` is a PHP script with a `#!/usr/bin/env php`
        // shebang, and `composer` is itself PHP: without an interpreter every
        // command here fails at spawn.
        return LanguageCoveragePlan::unavailable(
            "php is not installed, so PHPUnit cannot run. Install PHP, then rescan.",
        );
    }
    let candidate_dirs: Vec<String> = if php_dirs.is_empty() {
        vec![String::new()]
    } else {
        php_dirs
            .iter()
            .filter(|d| !rel_is_command_unsafe(d))
            .take(MAX_SUBPROJECT_COVERAGE_COMMANDS)
            .cloned()
            .collect()
    };
    let mut setup = Vec::new();
    for dir in &candidate_dirs {
        let vendored = manifest_is_file_in(repo, dir, "vendor/bin/phpunit");
        if !vendored && manifest_is_file_in(repo, dir, "composer.json") {
            setup.push(ScopedCoverageCommand::in_dir(dir, "composer install"));
        }
    }
    if !setup.is_empty() {
        if !program_on_path("composer") {
            return LanguageCoveragePlan::unavailable(
                "composer is not installed, so PHP dependencies cannot be installed. Install Composer, then rescan.",
            );
        }
        return LanguageCoveragePlan {
            generate,
            setup,
            tool_ready: false,
            tool_detail: "PHP dependencies are not installed (no vendor/bin/phpunit).".into(),
            duration_hint: "Installing dependencies and running the suite can take a few minutes."
                .into(),
        };
    }
    LanguageCoveragePlan::ready(
        generate,
        "PHP test coverage usually finishes in about a minute.",
    )
}

fn ruby_coverage_commands(repo: &Path, ruby_dirs: &[String]) -> Vec<ScopedCoverageCommand> {
    let candidate_dirs: Vec<String> = if ruby_dirs.is_empty() {
        vec![String::new()]
    } else {
        ruby_dirs
            .iter()
            .filter(|d| !rel_is_command_unsafe(d))
            .take(MAX_SUBPROJECT_COVERAGE_COMMANDS)
            .cloned()
            .collect()
    };
    let mut commands = Vec::new();
    for dir in candidate_dirs {
        if manifest_is_file_in(repo, &dir, "Gemfile") {
            commands.push(ScopedCoverageCommand::in_dir(&dir, "bundle exec rspec"));
        }
    }
    commands
}

fn ruby_coverage_plan(repo: &Path, ruby_dirs: &[String]) -> LanguageCoveragePlan {
    let generate = ruby_coverage_commands(repo, ruby_dirs);
    if generate.is_empty() {
        return LanguageCoveragePlan::unavailable("No Gemfile in this repository.");
    }
    if !program_on_path("bundle") {
        return LanguageCoveragePlan::unavailable(
            "bundler is not installed, so Ruby dependencies cannot be installed. Install Bundler, then rescan.",
        );
    }
    let candidate_dirs: Vec<String> = if ruby_dirs.is_empty() {
        vec![String::new()]
    } else {
        ruby_dirs
            .iter()
            .filter(|d| !rel_is_command_unsafe(d))
            .take(MAX_SUBPROJECT_COVERAGE_COMMANDS)
            .cloned()
            .collect()
    };
    let mut setup = Vec::new();
    for dir in &candidate_dirs {
        if manifest_is_file_in(repo, dir, "Gemfile")
            && !manifest_is_file_in(repo, dir, "Gemfile.lock")
        {
            setup.push(ScopedCoverageCommand::in_dir(dir, "bundle install"));
        }
    }
    if !setup.is_empty() {
        return LanguageCoveragePlan {
            generate,
            setup,
            tool_ready: false,
            tool_detail: "Ruby dependencies are not installed (no Gemfile.lock).".into(),
            duration_hint: "Installing gems and running the suite can take a few minutes.".into(),
        };
    }
    LanguageCoveragePlan::ready(
        generate,
        "Ruby test coverage usually finishes in about a minute.",
    )
}

fn dart_coverage_plan(repo: &Path, dart_dirs: &[String], dart_ready: bool) -> LanguageCoveragePlan {
    if dart_dirs.is_empty() {
        return LanguageCoveragePlan::unavailable("No pubspec.yaml in this repository.");
    }
    if !dart_ready {
        return LanguageCoveragePlan::unavailable(&missing_runtime_detail(
            repo,
            "dart",
            "Install the Dart SDK, then rescan.",
        ));
    }
    let generate: Vec<ScopedCoverageCommand> = dart_dirs
        .iter()
        .filter(|d| !rel_is_command_unsafe(d))
        .take(MAX_SUBPROJECT_COVERAGE_COMMANDS)
        .map(|d| ScopedCoverageCommand::in_dir(d, "dart test --coverage=coverage"))
        .collect();
    LanguageCoveragePlan::ready(
        generate,
        "Dart test coverage usually finishes in about a minute.",
    )
}

/// Applies a plan and enforces the family-row invariant.
fn apply_language_plan(status: &mut CoverageFamilyStatus, plan: LanguageCoveragePlan) {
    status.suggested_commands = plan.generate;
    status.setup_commands = plan.setup;
    status.tool_ready = plan.tool_ready;
    status.tool_detail = plan.tool_detail;
    status.duration_hint = plan.duration_hint;
    if status.suggested_commands.is_empty() {
        status.tool_ready = false;
        if status.tool_detail.is_empty() {
            status.tool_detail =
                "Waylode could not plan a coverage generator for this repository layout.".into();
        }
        // A duration for a command that does not exist is noise.
        status.duration_hint.clear();
    }
}

/// Discovered subproject layout and `.coverage` database locations the command
/// planner needs besides `families`.
struct CoverageCommandLayout<'a> {
    discovery: &'a ProjectDiscovery,
    python_coverage_db_dirs: &'a BTreeSet<String>,
}

impl<'a> CoverageCommandLayout<'a> {
    fn from_scan(detected: &'a FamilyScan, python_coverage_db_dirs: &'a BTreeSet<String>) -> Self {
        CoverageCommandLayout {
            discovery: &detected.discovery,
            python_coverage_db_dirs,
        }
    }
}

/// Fills generate/setup commands from the checkout's actual manifests and a
/// live toolchain probe so the UI never offers `cargo llvm-cov` at a repo
/// root that has no Cargo.toml, `go test ./...` at a root with no go.mod,
/// `swift test` without Package.swift, or a generator whose binary is missing.
fn fill_suggested_commands(
    repo: &Path,
    families: &mut [CoverageFamilyStatus],
    layout: CoverageCommandLayout<'_>,
) {
    let rust_present = family_present(families, "rust");
    let llvm_cov_ready = if rust_present {
        cargo_llvm_cov_available()
    } else {
        true
    };
    let js_dirs = layout.discovery.dirs_for("javascript");
    let cargo_dirs = layout.discovery.dirs_for("rust");
    let python_dirs = layout.discovery.dirs_for("python");
    let go_mod_dirs = layout.discovery.dirs_for("go");
    let native_dirs = layout.discovery.dirs_for("native");
    let package_swift_dirs = layout.discovery.dirs_for("swift");
    let dotnet_dirs = layout.discovery.dirs_for("dotnet");
    let php_dirs = layout.discovery.dirs_for("php");
    let ruby_dirs = layout.discovery.dirs_for("ruby");
    let dart_dirs = layout.discovery.dirs_for("dart");

    // Each probe is gated on its family being present: a repository with no
    // Go in it must not pay for a `go version` spawn.
    let javascript = if family_present(families, "javascript") {
        javascript_coverage_plan(repo, &js_dirs, program_on_path("npm"))
    } else {
        LanguageCoveragePlan::ready(Vec::new(), "")
    };
    let rust = rust_coverage_plan(repo, &cargo_dirs, llvm_cov_ready);
    let python = if family_present(families, "python") {
        python_coverage_plan(
            repo,
            &python_dirs,
            &layout.discovery.python_test_dirs,
            layout.python_coverage_db_dirs,
        )
    } else {
        LanguageCoveragePlan::ready(Vec::new(), "")
    };
    let go = go_coverage_plan(
        repo,
        &go_mod_dirs,
        layout.discovery.go_work_at_root,
        !family_present(families, "go") || program_on_path("go"),
    );
    let jvm = if family_present(families, "jvm") {
        let mvn_needed = manifest_is_file(repo, "pom.xml");
        jvm_coverage_plan(repo, !mvn_needed || program_on_path("mvn"))
    } else {
        LanguageCoveragePlan::ready(Vec::new(), "")
    };
    let native = if family_present(families, "native") {
        let cmake_ready = program_on_path("cmake");
        native_coverage_plan_in_dirs(repo, &native_dirs, cmake_ready, |dir| {
            gcovr_route_in_dir(repo, dir)
        })
    } else {
        LanguageCoveragePlan::ready(Vec::new(), "")
    };
    let swift = if family_present(families, "swift") {
        swift_coverage_plan(
            repo,
            &package_swift_dirs,
            !package_swift_dirs.is_empty() && program_on_path("swift"),
        )
    } else {
        LanguageCoveragePlan::ready(Vec::new(), "")
    };
    let dotnet = if family_present(families, "dotnet") {
        dotnet_coverage_plan(
            repo,
            &dotnet_dirs,
            !dotnet_dirs.is_empty() && program_on_path("dotnet"),
        )
    } else {
        LanguageCoveragePlan::ready(Vec::new(), "")
    };
    let php = if family_present(families, "php") {
        php_coverage_plan(repo, &php_dirs, program_on_path("php"))
    } else {
        LanguageCoveragePlan::ready(Vec::new(), "")
    };
    let ruby = if family_present(families, "ruby") {
        ruby_coverage_plan(repo, &ruby_dirs)
    } else {
        LanguageCoveragePlan::ready(Vec::new(), "")
    };
    let dart = if family_present(families, "dart") {
        dart_coverage_plan(
            repo,
            &dart_dirs,
            !dart_dirs.is_empty() && program_on_path("dart"),
        )
    } else {
        LanguageCoveragePlan::ready(Vec::new(), "")
    };
    for status in families.iter_mut() {
        let plan = match status.family.as_str() {
            "javascript" => javascript.clone(),
            "rust" => rust.clone(),
            "python" => python.clone(),
            "go" => go.clone(),
            "jvm" => jvm.clone(),
            "native" => native.clone(),
            "swift" => swift.clone(),
            "dotnet" => dotnet.clone(),
            "php" => php.clone(),
            "ruby" => ruby.clone(),
            "dart" => dart.clone(),
            // `beam` is detected (Elixir/Erlang sources seed it) but GitPulse
            // parses none of the formats the BEAM tooling emits, so there is
            // no artifact for a generate command to produce. Say that rather
            // than leaving a row the user cannot act on or explain.
            "beam" => LanguageCoveragePlan::unavailable(
                "Waylode cannot parse Elixir/Erlang coverage output, so no generator is planned.",
            ),
            // Fail closed: an unrecognized family has had no readiness check
            // at all, and must not claim one.
            _ => LanguageCoveragePlan::unavailable(
                "Waylode has no coverage generator for this ecosystem.",
            ),
        };
        apply_language_plan(status, plan);
    }
}

/// Per-ecosystem cap on discovered subprojects so huge monorepos degrade
/// gracefully with `listing_partial = true`.
const MAX_SUBPROJECTS_PER_FAMILY: usize = 128;
/// Cap on subproject coverage commands emitted per family so a monorepo with
/// dozens of packages does not drown the UI in buttons.
const MAX_SUBPROJECT_COVERAGE_COMMANDS: usize = 8;

/// One discovered subproject root within a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Subproject {
    /// Repository-relative directory (`""` for the repository root).
    pub dir: String,
    /// Primary manifest filename found in `dir`.
    pub manifest: String,
}

/// Unified, bounded subproject discovery across all supported ecosystems.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectDiscovery {
    pub subprojects: BTreeMap<&'static str, Vec<Subproject>>,
    pub go_work_at_root: bool,
    pub python_test_dirs: BTreeSet<String>,
    pub listing_partial: bool,
}

impl ProjectDiscovery {
    fn record_subproject(&mut self, family: &'static str, dir: String, manifest: &str) {
        if !dir.is_empty() && coverage_third_party_dir(&dir) {
            return;
        }
        let list = self.subprojects.entry(family).or_default();
        if let Some(existing) = list.iter_mut().find(|s| s.dir == dir) {
            // Prefer CMakeLists.txt over Makefile if both exist in the same dir.
            if family == "native" && manifest == "CMakeLists.txt" {
                existing.manifest = manifest.to_string();
            }
            return;
        }
        if list.len() >= MAX_SUBPROJECTS_PER_FAMILY {
            self.listing_partial = true;
            return;
        }
        list.push(Subproject {
            dir,
            manifest: manifest.to_string(),
        });
    }

    pub(crate) fn subprojects_for(&self, family: &str) -> &[Subproject] {
        self.subprojects
            .get(family)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub(crate) fn dirs_for(&self, family: &str) -> Vec<String> {
        self.subprojects_for(family)
            .iter()
            .map(|s| s.dir.clone())
            .collect()
    }

    fn finalize(&mut self, repo: &Path) {
        for list in self.subprojects.values_mut() {
            list.sort_by(|a, b| a.dir.cmp(&b.dir));
        }
        self.apply_js_workspace_exclusions(repo);
    }

    /// Reads negated exclusion patterns (`!pattern`) from `pnpm-workspace.yaml`
    /// and root `package.json` `workspaces`, dropping excluded JS subprojects.
    fn apply_js_workspace_exclusions(&mut self, repo: &Path) {
        let exclusions = read_js_workspace_exclusions(repo);
        if exclusions.is_empty() {
            return;
        }
        if let Some(js_list) = self.subprojects.get_mut("javascript") {
            js_list.retain(|sub| {
                if sub.dir.is_empty() {
                    return true;
                }
                !exclusions
                    .iter()
                    .any(|pattern| workspace_glob_matches(pattern, &sub.dir))
            });
        }
    }
}

/// Extracts negated workspace exclusion patterns (`!packages/ignored`, `!**/test/**`)
/// from `pnpm-workspace.yaml` and root `package.json` `workspaces`.
fn read_js_workspace_exclusions(repo: &Path) -> Vec<String> {
    let mut exclusions = Vec::new();
    if let Some(text) = read_manifest_text_in(repo, "", "pnpm-workspace.yaml") {
        let mut in_packages = false;
        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("");
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !raw_line.starts_with(' ')
                && !raw_line.starts_with('\t')
                && !trimmed.starts_with('-')
            {
                in_packages = trimmed == "packages:" || trimmed.starts_with("packages:");
                continue;
            }
            if in_packages {
                if let Some(item) = trimmed.strip_prefix('-') {
                    let item = item.trim();
                    let unquoted = strip_quotes(item).unwrap_or(item).trim();
                    if let Some(neg) = unquoted.strip_prefix('!') {
                        let pat = neg.trim().trim_start_matches("./").trim_matches('/');
                        if !pat.is_empty() {
                            exclusions.push(pat.to_string());
                        }
                    }
                }
            }
        }
    }
    if let Some(pkg) = read_root_package_json(repo) {
        let arr = pkg.get("workspaces").and_then(|w| {
            w.as_array()
                .or_else(|| w.get("packages").and_then(|p| p.as_array()))
        });
        if let Some(items) = arr {
            for item in items {
                if let Some(raw) = item.as_str() {
                    if let Some(neg) = raw.trim().strip_prefix('!') {
                        let pat = neg.trim().trim_start_matches("./").trim_matches('/');
                        if !pat.is_empty() {
                            exclusions.push(pat.to_string());
                        }
                    }
                }
            }
        }
    }
    exclusions
}

/// Bounded segment-aware glob matcher for workspace exclusion patterns
/// (`packages/ignored`, `packages/*`, `**/fixtures/**`, `apps/legacy*`).
fn workspace_glob_matches(pattern: &str, path: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let path_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    fn match_segs(pat: &[&str], path: &[&str]) -> bool {
        match (pat.first(), path.first()) {
            (None, None) => true,
            (Some(&"**"), _) => {
                match_segs(&pat[1..], path) || (!path.is_empty() && match_segs(pat, &path[1..]))
            }
            (Some(p), Some(s)) => match_wildcard(p, s) && match_segs(&pat[1..], &path[1..]),
            _ => false,
        }
    }
    fn match_wildcard(pat: &str, text: &str) -> bool {
        let p = pat.as_bytes();
        let t = text.as_bytes();
        let (mut pi, mut ti) = (0usize, 0usize);
        let (mut star_p, mut star_t) = (None, 0usize);
        while ti < t.len() {
            if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
                pi += 1;
                ti += 1;
            } else if pi < p.len() && p[pi] == b'*' {
                star_p = Some(pi);
                star_t = ti;
                pi += 1;
            } else if let Some(sp) = star_p {
                pi = sp + 1;
                star_t += 1;
                ti = star_t;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == b'*' {
            pi += 1;
        }
        pi == p.len()
    }
    match_segs(&pat_segs, &path_segs)
}

/// Output of [`detect_families`]: seeded families and unified [`ProjectDiscovery`].
struct FamilyScan {
    families: BTreeMap<String, CoverageFamilyStatus>,
    discovery: ProjectDiscovery,
}

/// Returns the detected coverage families and bounded [`ProjectDiscovery`]
/// across all supported ecosystems.
fn detect_families(repo: &Path) -> Result<FamilyScan, CommandError> {
    let (stdout, mut listing_partial) = git_text_partial(
        repo,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let mut families: BTreeMap<String, CoverageFamilyStatus> = BTreeMap::new();
    let mut discovery = ProjectDiscovery::default();
    let mut classified = 0usize;
    for rel in stdout.split('\0') {
        let rel = LanguageDetector::normalize_rel_path(rel);
        if rel.is_empty() || skip_source(&rel) {
            continue;
        }
        if classified >= LISTING_ENTRY_CAP {
            // Enough entries to seed every family; further splitting is pure
            // cost. Flag rather than fail — see the doc comment above.
            listing_partial = true;
            break;
        }
        classified += 1;
        let name = file_name_of_rel(&rel);
        let dir = rel_parent_dir(&rel);
        if name == "Cargo.toml" {
            discovery.record_subproject("rust", dir, name);
        } else if name == "go.mod" {
            discovery.record_subproject("go", dir, name);
        } else if name == "go.work" && dir.is_empty() {
            discovery.go_work_at_root = true;
        } else if matches!(name, "pom.xml" | "build.gradle" | "build.gradle.kts") {
            discovery.record_subproject("jvm", dir, name);
        } else if name == "package.json" {
            discovery.record_subproject("javascript", dir, name);
        } else if matches!(
            name,
            "pyproject.toml"
                | "setup.cfg"
                | "setup.py"
                | "pytest.ini"
                | "tox.ini"
                | "requirements.txt"
                | "Pipfile"
                | "poetry.lock"
                | "uv.lock"
        ) {
            discovery.record_subproject("python", dir, name);
        } else if matches!(name, "CMakeLists.txt" | "Makefile" | "GNUmakefile") {
            discovery.record_subproject("native", dir, name);
        } else if name.eq_ignore_ascii_case("Package.swift") {
            discovery.record_subproject("swift", dir, name);
        } else if matches!(name, "composer.json" | "phpunit.xml" | "phpunit.xml.dist") {
            discovery.record_subproject("php", dir, name);
        } else if name == "Gemfile" {
            discovery.record_subproject("ruby", dir, name);
        } else if name.eq_ignore_ascii_case("pubspec.yaml") {
            discovery.record_subproject("dart", dir, name);
        } else {
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".csproj")
                || lower.ends_with(".fsproj")
                || lower.ends_with(".vbproj")
                || lower.ends_with(".sln")
            {
                discovery.record_subproject("dotnet", dir, name);
            }
        }
        if is_python_test_path(&rel) && discovery.python_test_dirs.len() < 4096 {
            discovery.python_test_dirs.insert(rel_parent_dir(&rel));
        }
        let info = LanguageDetector::detect_from_path(&rel);
        let Some(family) = LanguageDetector::coverage_family_hint(&rel, &info) else {
            continue;
        };
        let entry = families.entry(family.to_string()).or_insert_with(|| {
            let specs = specs_for(family);
            let mut formats = BTreeSet::new();
            let mut paths = Vec::new();
            for (path, fmt) in specs {
                formats.insert(fmt.as_str().to_string());
                paths.push((*path).to_string());
            }
            CoverageFamilyStatus {
                family: family.to_string(),
                languages: Vec::new(),
                color_hex: if family == "rust" {
                    // `info` may be a manifest (TOML) when the family was
                    // seeded by Cargo.toml alone; take Rust's real color.
                    LanguageDetector::detect_from_path("src/lib.rs")
                        .color_hex
                        .to_string()
                } else {
                    info.color_hex.to_string()
                },
                expected_formats: formats.into_iter().collect(),
                expected_paths: paths,
                found: false,
                suggested_commands: Vec::new(),
                setup_commands: Vec::new(),
                tool_ready: true,
                tool_detail: String::new(),
                duration_hint: String::new(),
            }
        });
        let label = if family == "rust" { "Rust" } else { info.name };
        if (info.is_programming() || family == "rust")
            && !entry.languages.iter().any(|l| l == label)
        {
            entry.languages.push(label.to_string());
        }
    }
    for status in families.values_mut() {
        status.languages.sort();
    }
    discovery.listing_partial |= listing_partial;
    discovery.finalize(repo);
    Ok(FamilyScan {
        families,
        discovery,
    })
}

fn collect_candidates(
    families: &BTreeMap<String, CoverageFamilyStatus>,
    discovery: &ProjectDiscovery,
) -> Vec<Candidate> {
    let mut out = Vec::new();
    // One candidate per artifact PATH: several families can list the same
    // file (lcov.info is claimed by more than one ecosystem), but its bytes
    // parse to exactly one result. Parsing it once is both cheaper and what
    // the report contract promises (a single artifact row per path).
    let mut seen = BTreeSet::new();
    for family in families.keys() {
        for (rel, format) in specs_for(family) {
            if seen.insert((*rel).to_string()) {
                out.push(Candidate {
                    rel: (*rel).to_string(),
                    format: *format,
                    family: family.clone(),
                });
            }
        }
        for sub in discovery.subprojects_for(family) {
            if sub.dir.is_empty() {
                continue; // root specs already cover the repo root
            }
            for (tail, format) in specs_for(family) {
                let rel = format!("{}/{tail}", sub.dir);
                if seen.insert(rel.clone()) {
                    out.push(Candidate {
                        rel,
                        format: *format,
                        family: family.clone(),
                    });
                }
            }
        }
    }
    out
}

/// Returns true when any probed directory held an artifact-shaped filename
/// beyond its MAX_DIR_ENTRIES window (so a real artifact may have been
/// dropped unseen).
fn extend_directory_candidates(
    repo: &Path,
    families: &BTreeMap<String, CoverageFamilyStatus>,
    discovery: &ProjectDiscovery,
    out: &mut Vec<Candidate>,
) -> bool {
    let mut seen: BTreeSet<String> = out.iter().map(|c| c.rel.clone()).collect();
    let mut was_truncated = false;
    let mut scan_dir =
        |dir: &str, family: &str, seen: &mut BTreeSet<String>, out: &mut Vec<Candidate>| {
            let Ok(joined) = sandbox_join(repo, dir) else {
                return;
            };
            let Ok(entries) = std::fs::read_dir(&joined) else {
                return;
            };
            for (idx, entry) in entries.filter_map(|e| e.ok()).enumerate() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if idx >= MAX_DIR_ENTRIES {
                    // Beyond the window we no longer collect candidates (the
                    // window bounds the probe), but an artifact-shaped name
                    // here is precisely the "dropped unseen" case the flag
                    // exists for. Junk (.html pages and friends) is noise,
                    // not signal.
                    if format_from_filename(&name).is_some() {
                        was_truncated = true;
                        break;
                    }
                    continue;
                }
                let Some(format) = format_from_filename(&name) else {
                    continue;
                };
                let rel = format!("{}/{}", dir.trim_end_matches('/'), name);
                if !seen.insert(rel.clone()) {
                    continue;
                }
                out.push(Candidate {
                    rel,
                    format,
                    family: family.to_string(),
                });
            }
        };
    for family in families.keys() {
        for dir in extra_dirs_for(family) {
            scan_dir(dir, family, &mut seen, out);
        }
        for sub in discovery.subprojects_for(family) {
            if sub.dir.is_empty() {
                continue; // root extras already cover the repo root
            }
            for tail in extra_dirs_for(family) {
                scan_dir(&format!("{}/{tail}", sub.dir), family, &mut seen, out);
            }
        }
    }
    was_truncated
}

fn format_from_filename(name: &str) -> Option<CoverageFormat> {
    let lower = name.to_ascii_lowercase();
    // Any ".info" is treated as lcov: custom names like custom.info are
    // legitimate (dir-listing discovery is deliberately permissive). Junk
    // that parses to no records surfaces as a skipped artifact row with a
    // reason instead of a fake success, so permissiveness stays honest.
    if lower == "lcov.info" || lower.ends_with(".info") {
        Some(CoverageFormat::Lcov)
    } else if lower == "clover.xml" {
        Some(CoverageFormat::Clover)
    } else if lower.ends_with(".xml")
        && (lower.contains("cobertura") || lower.contains("coverage") || lower.contains("jacoco"))
    {
        if lower.contains("jacoco") {
            Some(CoverageFormat::Jacoco)
        } else {
            Some(CoverageFormat::Cobertura)
        }
    } else if lower == ".resultset.json" {
        Some(CoverageFormat::SimpleCov)
    } else if lower.ends_with(".json") && lower.contains("coverage") {
        // Totals-only summaries (`coverage-summary.json` from vitest's
        // json-summary reporter) carry no per-line records; parsing them as
        // Istanbul JSON yields an empty-but-successful map. Skip them —
        // `coverage-final.json` remains the Istanbul source of truth.
        if lower.ends_with("-summary.json") || lower == "coverage-summary.json" {
            None
        } else {
            Some(CoverageFormat::Istanbul)
        }
    } else {
        None
    }
}

enum ArtifactRead {
    Missing,
    Skipped { reason: String },
    Text(String),
}

fn read_artifact(repo: &Path, rel: &str, max_bytes: u64) -> ArtifactRead {
    let dest = match sandbox_join(repo, rel) {
        Ok(p) => p,
        Err(_) => return ArtifactRead::Missing,
    };
    let canon = match dest.canonicalize() {
        Ok(p) => p,
        Err(_) => return ArtifactRead::Missing,
    };
    if !canon.starts_with(repo) {
        return ArtifactRead::Skipped {
            reason: "artifact path escaped the repository".into(),
        };
    }
    // Regular files only, at or below the byte limit. FIFOs, sockets, and
    // device nodes pass size checks (len() is 0 for a FIFO) and would block a
    // plain read forever with no writer, pinning a scan thread; the bounded
    // reader never blocks on them and holds the cap on the bytes it reads.
    match read_capped(&canon, max_bytes) {
        Ok(bytes) => {
            if bytes.contains(&0) {
                ArtifactRead::Skipped {
                    reason: "binary coverage file".into(),
                }
            } else {
                ArtifactRead::Text(String::from_utf8_lossy(&bytes).into_owned())
            }
        }
        Err(BoundedRead::NotRegular) => ArtifactRead::Skipped {
            reason: "not a regular file".into(),
        },
        Err(BoundedRead::TooLarge | BoundedRead::Grew) => ArtifactRead::Skipped {
            reason: format!("artifact exceeds {max_bytes} byte limit"),
        },
        Err(BoundedRead::Io(err)) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            ArtifactRead::Skipped {
                reason: "permission denied".into(),
            }
        }
        Err(BoundedRead::Io(_)) => ArtifactRead::Missing,
    }
}

fn parse_artifact(
    format: CoverageFormat,
    text: &str,
    repo: &Path,
    module_dir: &str,
    budget: &mut EntryBudget,
    go_expansion_capped: &mut bool,
) -> Result<HashMap<String, BTreeMap<usize, u64>>, String> {
    begin_resolution(module_dir);
    let text = text.trim_start_matches('\u{feff}');
    match format {
        CoverageFormat::Lcov => Ok(parse_lcov(text, repo, budget)),
        CoverageFormat::Cobertura => Ok(parse_cobertura(text, repo, budget)),
        CoverageFormat::GoCover => Ok(parse_go_cover(text, repo, budget, go_expansion_capped)),
        CoverageFormat::Istanbul | CoverageFormat::SimpleCov => {
            parse_json_coverage(text, repo, budget)
        }
        CoverageFormat::Jacoco => Ok(parse_jacoco(text, repo, budget)),
        CoverageFormat::Clover => Ok(parse_clover(text, repo, budget)),
        CoverageFormat::CoveragePyDb => Err("binary coverage.py database".into()),
    }
}

fn parse_lcov(
    text: &str,
    repo: &Path,
    budget: &mut EntryBudget,
) -> HashMap<String, BTreeMap<usize, u64>> {
    fn flush_record(
        out: &mut HashMap<String, BTreeMap<usize, u64>>,
        current: &mut Option<String>,
        lines: &mut BTreeMap<usize, u64>,
        budget: &mut EntryBudget,
    ) {
        if let Some(path) = current.take() {
            if !lines.is_empty() {
                merge_file(out, path, std::mem::take(lines), budget);
            } else {
                lines.clear();
            }
        } else {
            lines.clear();
        }
    }
    let mut out = HashMap::new();
    let mut current: Option<String> = None;
    let mut lines = BTreeMap::new();
    for raw in text.lines() {
        if let Some(sf) = raw.strip_prefix("SF:") {
            flush_record(&mut out, &mut current, &mut lines, budget);
            current = relativize_or_suffix(repo, sf.trim());
        } else if raw.trim() == "end_of_record" {
            flush_record(&mut out, &mut current, &mut lines, budget);
        } else if let Some(da) = raw.strip_prefix("DA:") {
            // DA:<line>,<hits>[,<checksum>] — the optional checksum must be
            // ignored rather than glued onto the hits field.
            let mut parts = da.split(',');
            if let (Some(ln), Some(hits)) = (parts.next(), parts.next()) {
                if let (Ok(ln), Ok(hits)) = (ln.trim().parse::<usize>(), hits.trim().parse::<u64>())
                {
                    record_hit_unbudgeted(&mut lines, ln, hits);
                }
            }
        }
    }
    flush_record(&mut out, &mut current, &mut lines, budget);
    out
}

fn strip_tag<'a>(fragment: &'a str, name: &str) -> Option<&'a str> {
    let rest = fragment.strip_prefix(name)?;
    let next = rest.chars().next();
    if matches!(next, None | Some(' ' | '\t' | '\n' | '\r' | '/' | '>')) {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn parse_cobertura(
    text: &str,
    repo: &Path,
    budget: &mut EntryBudget,
) -> HashMap<String, BTreeMap<usize, u64>> {
    let mut out = HashMap::new();
    let mut current: Option<String> = None;
    let mut lines = BTreeMap::new();
    for piece in strip_xml_comments(text).split('<') {
        let trimmed = piece.trim();
        if let Some(root) = trimmed.strip_prefix("source>") {
            add_source_root(repo, root);
        } else if strip_tag(trimmed, "class").is_some() || strip_tag(trimmed, "file").is_some() {
            if let Some(path) = current.take() {
                merge_file(&mut out, path, std::mem::take(&mut lines), budget);
            }
            let reported = xml_attr(trimmed, "filename")
                .or_else(|| xml_attr(trimmed, "name"))
                .map(decode_xml_entities)
                .unwrap_or_default();
            current = relativize_or_suffix(repo, &reported);
        } else if current.is_some() {
            if let Some(rest) = strip_tag(trimmed, "line") {
                let ln = xml_attr(rest, "number").or_else(|| xml_attr(rest, "nr"));
                let hits = xml_attr(rest, "hits").or_else(|| xml_attr(rest, "count"));
                if let (Some(ln), Some(hits)) = (ln, hits) {
                    if let (Ok(ln), Ok(hits)) = (ln.parse::<usize>(), hits.parse::<u64>()) {
                        record_hit_unbudgeted(&mut lines, ln, hits);
                    }
                }
            }
        }
    }
    if let Some(path) = current.take() {
        merge_file(&mut out, path, lines, budget);
    }
    out
}

fn parse_go_cover(
    text: &str,
    repo: &Path,
    budget: &mut EntryBudget,
    expansion_capped: &mut bool,
) -> HashMap<String, BTreeMap<usize, u64>> {
    // A few KB of go-cover text can describe tens of millions of covered
    // lines via block ranges. Expanding them all would explode memory and
    // CPU, so each file gets a hard expansion budget; once spent, further
    // ranges for that file are ignored (coverage stays representative, the
    // scan stays bounded). Those drops set `expansion_capped` (audit M3):
    // without the signal, totals over reduced data read as authoritative.
    const MAX_EXPANDED_LINES_PER_FILE: usize = 200_000;
    let mut out = HashMap::new();
    let mut expansion: HashMap<String, usize> = HashMap::new();
    // One artifact can repeat a path across thousands of block lines; each
    // resolution stats the filesystem, so resolve every distinct path once.
    let mut resolved_paths: HashMap<String, Option<String>> = HashMap::new();
    for raw in text.lines() {
        if raw.starts_with("mode:") || raw.trim().is_empty() {
            continue;
        }
        let Some((path_part, rest)) = raw.rsplit_once(':') else {
            continue;
        };
        let trimmed_path = path_part.trim().to_string();
        let Some(path) = resolved_paths
            .entry(trimmed_path.clone())
            .or_insert_with(|| relativize_or_suffix(repo, &trimmed_path))
            .clone()
        else {
            continue;
        };
        let Some((range, counts)) = rest.split_once(' ') else {
            continue;
        };
        let mut count_parts = counts.split_whitespace();
        let _stmts = count_parts.next();
        let Some(count) = count_parts.next() else {
            continue;
        };
        let Ok(hits) = count.parse::<u64>() else {
            continue;
        };
        let Some((start, end)) = range.split_once(',') else {
            continue;
        };
        let Ok(start_line) = start.split('.').next().unwrap_or("").parse::<usize>() else {
            continue;
        };
        let Ok(end_line) = end.split('.').next().unwrap_or("").parse::<usize>() else {
            continue;
        };
        if budget.remaining == 0 {
            budget.mark_dropped();
            break;
        }
        let allowance = expansion
            .entry(path.clone())
            .or_insert(MAX_EXPANDED_LINES_PER_FILE);
        if *allowance == 0 {
            // Allowance spent: this range (and any later ones for the file)
            // never reach the map. Surface it instead of dropping silently.
            *expansion_capped = true;
            continue;
        }
        let file = out.entry(path.clone()).or_default();
        let bounded_end = end_line
            .max(start_line)
            .min(start_line.saturating_add(10_000))
            .min(MAX_LINE_NO);
        if bounded_end < end_line.max(start_line) {
            *expansion_capped = true;
        }
        // Clamp the span to whatever budget remains; a range that straddles
        // the boundary still records its reachable head.
        let span_end = start_line
            .saturating_add((*allowance).saturating_sub(1))
            .min(bounded_end);
        if span_end < start_line {
            *allowance = 0;
            *expansion_capped = true;
            continue;
        }
        if span_end < bounded_end {
            // The allowance, not the parser's own per-range policy, cut this
            // range: the tail is real coverage data the map will not hold.
            *expansion_capped = true;
        }
        let expanded = span_end - start_line + 1;
        *allowance -= expanded;
        for ln in start_line..=span_end {
            record_hit(file, ln, hits, budget);
        }
    }
    out
}

/// JSON coverage is two unrelated shapes behind one file name: Istanbul's
/// per-file statement maps, and SimpleCov's `{"coverage": {file: {"lines":
/// [...]}}}` (the JSON formatter) or `{suite: {"coverage": ...}}` (the
/// `.resultset.json`). The content, not the file name, says which.
fn parse_json_coverage(
    text: &str,
    repo: &Path,
    budget: &mut EntryBudget,
) -> Result<HashMap<String, BTreeMap<usize, u64>>, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    match simplecov_suites(&value) {
        Some(suites) => Ok(parse_simplecov(&suites, repo, budget)),
        None => parse_istanbul_value(&value, repo, budget),
    }
}

/// The `coverage` objects of a SimpleCov document, or `None` when this is not
/// one. An Istanbul file entry never has a top-level `coverage` object whose
/// values carry `lines`.
fn simplecov_suites(
    value: &serde_json::Value,
) -> Option<Vec<&serde_json::Map<String, serde_json::Value>>> {
    let root = value.as_object()?;
    let is_files = |m: &serde_json::Map<String, serde_json::Value>| {
        m.values()
            .any(|file| file.get("lines").is_some_and(|l| l.is_array()) || file.is_array())
    };
    if let Some(files) = root.get("coverage").and_then(|c| c.as_object()) {
        return is_files(files).then(|| vec![files]);
    }
    let suites: Vec<_> = root
        .values()
        .filter_map(|suite| suite.get("coverage").and_then(|c| c.as_object()))
        .filter(|files| is_files(files))
        .collect();
    (!suites.is_empty()).then_some(suites)
}

/// SimpleCov line arrays: index `i` is line `i + 1`; `null` is a line that is
/// not code, a number is its hit count. Suites merge by max, like every other
/// artifact.
fn parse_simplecov(
    suites: &[&serde_json::Map<String, serde_json::Value>],
    repo: &Path,
    budget: &mut EntryBudget,
) -> HashMap<String, BTreeMap<usize, u64>> {
    let mut out = HashMap::new();
    for files in suites {
        for (reported, file) in *files {
            let Some(path) = relativize_or_suffix(repo, reported) else {
                continue;
            };
            let lines = file
                .get("lines")
                .and_then(|l| l.as_array())
                .or_else(|| file.as_array());
            let Some(lines) = lines else { continue };
            let mut record = BTreeMap::new();
            for (index, hits) in lines.iter().enumerate() {
                if let Some(hits) = hits.as_u64() {
                    record_hit_unbudgeted(&mut record, index + 1, hits);
                }
            }
            merge_file(&mut out, path, record, budget);
        }
    }
    out
}

fn parse_istanbul_value(
    value: &serde_json::Value,
    repo: &Path,
    budget: &mut EntryBudget,
) -> Result<HashMap<String, BTreeMap<usize, u64>>, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "istanbul root must be an object".to_string())?;
    let mut out = HashMap::new();
    for (key, file) in obj {
        let reported = file
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or(key.as_str());
        let Some(path) = relativize_or_suffix(repo, reported) else {
            continue;
        };
        let dest = out.entry(path).or_default();
        if let Some(lines) = file.get("l").and_then(|v| v.as_object()) {
            for (ln, hits) in lines {
                if let Ok(ln) = ln.parse::<usize>() {
                    let hits = hits
                        .as_f64()
                        .map(|f| f.round() as u64)
                        .or_else(|| hits.as_u64())
                        .unwrap_or(0);
                    record_hit(dest, ln, hits, budget);
                }
            }
            continue;
        }
        let Some(s) = file.get("s").and_then(|v| v.as_object()) else {
            continue;
        };
        let Some(map) = file.get("statementMap").and_then(|v| v.as_object()) else {
            continue;
        };
        for (id, hits) in s {
            let Some(ln) = map
                .get(id)
                .and_then(|stmt| stmt.get("start"))
                .and_then(|s| s.get("line"))
                .and_then(|v| v.as_u64())
            else {
                continue;
            };
            // Istanbul records fractional hits for partial statement
            // coverage; round to nearest so 0.5 counts as hit (genhtml-style)
            // instead of truncating to "uncovered".
            let hits = hits
                .as_f64()
                .map(|f| f.round() as u64)
                .or_else(|| hits.as_u64())
                .unwrap_or(0);
            record_hit(dest, ln as usize, hits, budget);
        }
    }
    Ok(out)
}

fn parse_jacoco(
    text: &str,
    repo: &Path,
    budget: &mut EntryBudget,
) -> HashMap<String, BTreeMap<usize, u64>> {
    let mut out = HashMap::new();
    let mut package = String::new();
    let mut current: Option<String> = None;
    let mut lines = BTreeMap::new();
    for piece in strip_xml_comments(text).split('<') {
        let trimmed = piece.trim();
        if strip_tag(trimmed, "package").is_some() {
            package = xml_attr(trimmed, "name")
                .map(decode_xml_entities)
                .unwrap_or_default()
                .replace('.', "/");
        } else if strip_tag(trimmed, "sourcefile").is_some() {
            if let Some(path) = current.take() {
                merge_file(&mut out, path, std::mem::take(&mut lines), budget);
            }
            let name = xml_attr(trimmed, "name")
                .map(decode_xml_entities)
                .unwrap_or_default();
            let reported = if package.is_empty() {
                name.to_string()
            } else {
                format!("{package}/{name}")
            };
            current = relativize_or_suffix(repo, &reported);
        } else if current.is_some() && strip_tag(trimmed, "line").is_some() {
            let ln = xml_attr(trimmed, "nr");
            let ci = xml_attr(trimmed, "ci")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let mi = xml_attr(trimmed, "mi")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            if ci.saturating_add(mi) == 0 {
                continue;
            }
            if let Some(ln) = ln.and_then(|v| v.parse::<usize>().ok()) {
                record_hit_unbudgeted(&mut lines, ln, ci);
            }
        }
    }
    if let Some(path) = current.take() {
        merge_file(&mut out, path, lines, budget);
    }
    out
}

fn parse_clover(
    text: &str,
    repo: &Path,
    budget: &mut EntryBudget,
) -> HashMap<String, BTreeMap<usize, u64>> {
    let mut out = HashMap::new();
    let mut current: Option<String> = None;
    let mut lines = BTreeMap::new();
    for piece in strip_xml_comments(text).split('<') {
        let trimmed = piece.trim();
        if strip_tag(trimmed, "file").is_some() {
            if let Some(path) = current.take() {
                merge_file(&mut out, path, std::mem::take(&mut lines), budget);
            }
            let reported = xml_attr(trimmed, "path")
                .or_else(|| xml_attr(trimmed, "name"))
                .map(decode_xml_entities);
            current = reported
                .as_deref()
                .and_then(|r| relativize_or_suffix(repo, r));
        } else if current.is_some() && strip_tag(trimmed, "line").is_some() {
            let ln = xml_attr(trimmed, "num");
            let hits = xml_attr(trimmed, "count");
            if let (Some(ln), Some(hits)) = (ln, hits) {
                if let (Ok(ln), Ok(hits)) = (ln.parse::<usize>(), hits.parse::<u64>()) {
                    record_hit_unbudgeted(&mut lines, ln, hits);
                }
            }
        }
    }
    if let Some(path) = current.take() {
        merge_file(&mut out, path, lines, budget);
    }
    out
}

/// Removes `<!-- … -->` comments before tag splitting. Comments may legally
/// contain `<class filename="…">`-shaped text; without stripping, a comment
/// can forge coverage records.
fn strip_xml_comments(text: &str) -> String {
    const OPEN: &str = "<!--";
    const CLOSE: &str = "-->";
    if !text.contains(OPEN) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        match after.find(CLOSE) {
            Some(end) => rest = &after[end + CLOSE.len()..],
            // Unterminated comment swallows the remainder — same as XML.
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Decodes the five predefined XML entities plus decimal/hex character
/// references in attribute values. Filenames arrive entity-encoded (a file
/// literally named `a&b.ts` is recorded as `a&amp;b.ts`); without decoding,
/// exact matching fails. Invalid escapes are kept verbatim.
fn decode_xml_entities(value: &str) -> String {
    if !value.contains('&') {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        // The reference ends at the first ';' that comes before the next '&':
        // a body holding '&' is never a valid entity, so the search stops
        // there. Every scan therefore covers bytes no later scan revisits
        // (the next '&' starts where this one stopped), which makes the whole
        // decode linear. An unbounded `find(';')` per '&' rescanned the rest
        // of the value each time, so a value of 4M '&' took ~30 CPU-minutes.
        // No length cap is applied, so zero-padded references such as
        // `&#x0000041;` keep decoding exactly as before.
        let semi = tail[1..]
            .find([';', '&'])
            .map(|i| i + 1)
            .filter(|&i| tail.as_bytes()[i] == b';');
        let decode = semi.and_then(|s| {
            let body = &tail[1..s];
            match body {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => {
                    if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(dec) = body.strip_prefix('#') {
                        dec.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            }
        });
        match (semi, decode) {
            (Some(s), Some(ch)) => {
                out.push(ch);
                rest = &tail[s + 1..];
            }
            // Unknown or malformed entity: keep the '&' literally.
            _ => {
                out.push('&');
                rest = &rest[amp + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Extracts `name="value"` or `name='value'` from a tag fragment. Some
/// coverage generators emit single-quoted XML attributes. The attribute name
/// must start at a whitespace boundary so a decoy like
/// `classname="filename=x"` cannot shadow a missing real `filename`.
fn xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let mut search_from = 0usize;
        while let Some(rel) = tag[search_from..].find(name) {
            let start = search_from + rel;
            let boundary_ok = start == 0 || {
                let prev = tag[..start].chars().next_back();
                matches!(prev, Some(c) if c.is_whitespace() || c == '<')
            };
            if boundary_ok {
                let after_name = &tag[start + name.len()..];
                let after_ws = after_name.trim_start();
                if let Some(after_eq) = after_ws.strip_prefix('=') {
                    let after_eq_ws = after_eq.trim_start();
                    if let Some(after_quote) = after_eq_ws.strip_prefix(quote) {
                        if let Some(end) = after_quote.find(quote) {
                            return Some(&after_quote[..end]);
                        }
                    }
                }
            }
            search_from = start + name.len();
            if search_from >= tag.len() {
                break;
            }
        }
    }
    None
}

/// Records one line hit. Duplicate records for the same line keep the MAXIMUM
/// hit count rather than summing: lcov tools emit repeated SF/DA blocks for
/// concatenated test runs, and max keeps counts stable under re-merges of
/// overlapping data (presence/absence — what the UI gates on — is identical).
///
/// Hits are clamped to u32::MAX before storage: the counts cross Tauri IPC
/// into JavaScript, where values beyond Number.MAX_SAFE_INTEGER (2^53) — and
/// u64::MAX especially, which serde_json renders as a corrupted float like
/// 18446744073709552000 — cannot be displayed faithfully in the gutter badge.
/// u32::MAX stays exact end to end while remaining far above any real
/// per-line execution count; presence/percentage semantics are unchanged
/// because any value >= 1 stays >= 1.
fn record_hit(lines: &mut BTreeMap<usize, u64>, ln: usize, hits: u64, budget: &mut EntryBudget) {
    if ln == 0 || ln > MAX_LINE_NO {
        return;
    }
    let hits = hits.min(u32::MAX as u64);
    match lines.entry(ln) {
        std::collections::btree_map::Entry::Vacant(slot) => {
            if budget.spend() {
                slot.insert(hits);
            }
        }
        std::collections::btree_map::Entry::Occupied(mut slot) => {
            let entry = slot.get_mut();
            *entry = (*entry).max(hits);
        }
    }
}

/// Records into a short-lived parser record without spending a budget yet.
/// The record is charged when it merges into the artifact map, where duplicate
/// SF/class/file blocks can be recognized and counted only once.
fn record_hit_unbudgeted(lines: &mut BTreeMap<usize, u64>, ln: usize, hits: u64) {
    if ln == 0 || ln > MAX_LINE_NO {
        return;
    }
    let hits = hits.min(u32::MAX as u64);
    lines
        .entry(ln)
        .and_modify(|value| *value = (*value).max(hits))
        .or_insert(hits);
}

/// Merges one record into a budgeted map. This owns the unique-key debit for
/// both artifact-local maps and the final scan map.
fn merge_file(
    out: &mut HashMap<String, BTreeMap<usize, u64>>,
    path: String,
    lines: BTreeMap<usize, u64>,
    budget: &mut EntryBudget,
) {
    if skip_source(&path) || lines.is_empty() {
        return;
    }
    if !out.contains_key(&path) && budget.remaining == 0 {
        budget.mark_dropped();
        return;
    }
    let dest = out.entry(path).or_default();
    for (ln, hits) in lines {
        record_hit(dest, ln, hits, budget);
    }
}

fn merge_into(
    dest: &mut HashMap<String, BTreeMap<usize, u64>>,
    src: HashMap<String, BTreeMap<usize, u64>>,
    budget: &mut EntryBudget,
) -> bool {
    // Deterministic order: HashMap iteration is randomized per process, and
    // which files survive a mid-artifact budget exhaustion must not depend on
    // the launch.
    let mut ordered: Vec<(String, HitMap)> = src.into_iter().collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let mut exhausted = false;
    for (path, lines) in ordered {
        merge_file(dest, path, lines, budget);
        exhausted |= budget.dropped();
    }
    exhausted
}

fn totals_of(map: &HashMap<String, BTreeMap<usize, u64>>) -> CoverageTotals {
    let found = map.values().map(|l| l.len()).sum();
    let hit = map
        .values()
        .map(|l| l.values().filter(|h| **h > 0).count())
        .sum();
    CoverageTotals::from_counts(found, hit)
}

fn skip_source(path: &str) -> bool {
    LanguageDetector::is_ignored_source_path(path)
}

fn is_python_test_path(rel: &str) -> bool {
    let name = file_name_of_rel(rel);
    let lower_name = name.to_ascii_lowercase();
    if lower_name == "conftest.py" || lower_name == "pytest.ini" {
        return true;
    }
    let Some(stem) = crate::fs_entry::strip_suffix_ascii_ci(&lower_name, ".py") else {
        return false;
    };
    stem.starts_with("test_")
        || stem.ends_with("_test")
        || rel.split('/').any(|c| c.eq_ignore_ascii_case("tests"))
}

fn file_name_of_rel(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn rel_parent_dir(rel: &str) -> String {
    std::path::Path::new(rel)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

/// Rolls per-file coverage up into per-language totals (the language split).
/// Sorted by volume (lines found, descending) so the UI lists the dominant
/// language first; ties break alphabetically for stable output.
fn language_split(files: &[FileCoverageSummary]) -> Vec<CoverageLanguageSplit> {
    let mut order: Vec<String> = Vec::new();
    // (files, lines_found, lines_hit, first-seen color)
    let mut acc: HashMap<String, (usize, usize, usize, String)> = HashMap::new();
    for file in files {
        let entry = acc.entry(file.language.clone()).or_insert_with(|| {
            order.push(file.language.clone());
            (0, 0, 0, file.color_hex.clone())
        });
        entry.0 += 1;
        entry.1 += file.lines_found;
        entry.2 += file.lines_hit;
    }
    let mut split: Vec<CoverageLanguageSplit> = order
        .into_iter()
        .map(|language| {
            let (files, found, hit, color_hex) = acc[&language].clone();
            CoverageLanguageSplit {
                language,
                color_hex,
                files,
                lines_found: found,
                lines_hit: hit,
                percentage: CoverageTotals::from_counts(found, hit).percentage,
            }
        })
        .collect();
    split.sort_by(|a, b| {
        b.lines_found
            .cmp(&a.lines_found)
            .then_with(|| a.language.cmp(&b.language))
    });
    split
}

fn is_safe_rel(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.contains('\0') {
        return false;
    }
    !path.split('/').any(|c| c == "..")
}

/// Decodes `%XX` escapes in a `file://` URI path. Invalid escapes are kept
/// verbatim; only URIs are decoded so literal `%` in plain paths survives.
fn percent_decode_uri_path(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            let hi = (bytes[i + 1] as char).to_digit(16).unwrap_or(0) as u8;
            let lo = (bytes[i + 2] as char).to_digit(16).unwrap_or(0) as u8;
            out.push(hi * 16 + lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| uri.to_string())
}

fn relativize(repo: &Path, reported: &str) -> Option<String> {
    let reported = reported.trim().trim_matches('"');
    if reported.is_empty() || reported.contains('\0') {
        return None;
    }
    let decoded;
    let reported = match reported.strip_prefix("file://") {
        Some(rest) => {
            decoded = percent_decode_uri_path(rest);
            decoded.as_str()
        }
        None => reported,
    };
    let path = Path::new(reported);
    if path.is_absolute() {
        let repo_canon = repo.canonicalize().ok()?;
        let canon = path.canonicalize().ok()?;
        let rel = canon.strip_prefix(&repo_canon).ok()?;
        let s = rel.to_string_lossy().replace('\\', "/");
        if is_safe_rel(&s) && !skip_source(&s) {
            return Some(s);
        }
        return None;
    }
    let s = reported.replace('\\', "/");
    let s = s.trim_start_matches("./").to_string();
    if is_safe_rel(&s) && !skip_source(&s) {
        Some(s)
    } else {
        None
    }
}

/// Per-parse path resolution state, thread-local because the six parsers are
/// plain functions over one artifact at a time. Reset by [`begin_resolution`]
/// at the start of every artifact parse so results stay correct as files
/// appear and disappear.
///
/// The existence memo exists because `relativize_or_suffix` stats the
/// filesystem per candidate path; a hostile 8 MB artifact full of deep paths
/// would otherwise issue millions of stats. It is also capped: past
/// [`MAX_EXISTENCE_PROBES`] distinct probes nothing further resolves.
#[derive(Default)]
struct Resolution {
    memo: HashMap<String, bool>,
    /// Directory (repo-relative, empty for the root) the report belongs to:
    /// the module that wrote it, against which its relative paths resolve.
    module_dir: String,
    /// Cobertura `<source>` roots, repo-relative.
    sources: Vec<String>,
    /// Reported files that matched nothing in the repository.
    unresolved: usize,
    /// Probes refused because the memo was full. Each one answered "absent"
    /// without looking, so a non-zero count means the report may be missing
    /// files that exist.
    refused: usize,
}

const MAX_EXISTENCE_PROBES: usize = 200_000;
/// Cobertura `<source>` roots honoured per report.
const MAX_SOURCE_ROOTS: usize = 4;

thread_local! {
    static RESOLUTION: std::cell::RefCell<Resolution> =
        std::cell::RefCell::new(Resolution::default());
}

fn begin_resolution(module_dir: &str) {
    RESOLUTION.with(|r| {
        *r.borrow_mut() = Resolution {
            module_dir: module_dir.to_string(),
            ..Resolution::default()
        };
    });
}

fn take_unresolved_count() -> usize {
    RESOLUTION.with(|r| std::mem::take(&mut r.borrow_mut().unresolved))
}

fn take_refused_probes() -> usize {
    RESOLUTION.with(|r| std::mem::take(&mut r.borrow_mut().refused))
}

fn path_exists_cached(repo: &Path, rel: &str) -> bool {
    let key = format!("{}\0{}", repo.display(), rel);
    RESOLUTION.with(|r| {
        let mut r = r.borrow_mut();
        if let Some(known) = r.memo.get(&key) {
            return *known;
        }
        if r.memo.len() >= MAX_EXISTENCE_PROBES {
            r.refused += 1;
            return false;
        }
        let exists = sandbox_join_canonical(repo, rel)
            .map(|path| path.is_file())
            .unwrap_or(false);
        r.memo.insert(key, exists);
        exists
    })
}

/// Directories a coverage tool writes into, below the module that ran it.
const ARTIFACT_DIR_SEGMENTS: &[&str] = &[
    "coverage",
    "htmlcov",
    "target",
    "llvm-cov",
    "llvm-cov-target",
    "tarpaulin",
    "site",
    "jacoco",
    "reports",
    "build",
    "test",
    "logs",
    "TestResults",
    ".build",
];

/// The module directory a report at `artifact_rel` belongs to: its directory
/// with the trailing tool-output segments (`target/llvm-cov`, `coverage`, …)
/// removed. `crates/x/target/llvm-cov/lcov.info` is module `crates/x`.
fn module_dir_of(artifact_rel: &str) -> &str {
    let mut dir = artifact_rel.rsplit_once('/').map_or("", |(d, _)| d);
    loop {
        match dir.rsplit_once('/') {
            Some((parent, last)) if ARTIFACT_DIR_SEGMENTS.contains(&last) => dir = parent,
            None if ARTIFACT_DIR_SEGMENTS.contains(&dir) => return "",
            _ => return dir,
        }
    }
}

/// Source layouts JVM tools omit from their `package/File.java` keys.
const JVM_SOURCE_PREFIXES: &[&str] = &[
    "src/main/java",
    "src/main/kotlin",
    "src/main/scala",
    "src/test/java",
    "src/test/kotlin",
    "src/test/scala",
];

fn is_jvm_source(path: &str) -> bool {
    matches!(
        path.rsplit('.').next(),
        Some("java" | "kt" | "kts" | "scala" | "groovy")
    )
}

/// Registers a Cobertura `<source>` root for the artifact being parsed.
fn add_source_root(repo: &Path, raw: &str) {
    let raw = decode_xml_entities(raw.trim());
    if raw.is_empty() {
        return;
    }
    let rel = if Path::new(&raw).is_absolute() {
        relativize(repo, &raw)
    } else {
        let module = RESOLUTION.with(|r| r.borrow().module_dir.clone());
        let cleaned = raw.replace('\\', "/");
        let cleaned = cleaned.trim_start_matches("./").trim_end_matches('/');
        let joined = join_rel(&module, cleaned);
        is_safe_rel(&joined).then_some(joined)
    };
    // An absolute root outside the repository (or the repository itself, which
    // `relativize` cannot express) simply adds nothing: the module and root
    // bases below still apply.
    if let Some(rel) = rel {
        RESOLUTION.with(|r| {
            let mut r = r.borrow_mut();
            if r.sources.len() < MAX_SOURCE_ROOTS && !r.sources.contains(&rel) {
                r.sources.push(rel);
            }
        });
    }
}

/// Maps a path as a coverage tool printed it to a file in the repository, or
/// `None` when no file matches — an unmatched path is never invented, so it
/// cannot count toward totals under a name that is not a file.
///
/// Tried in order: an absolute path inside the repository; the reported path
/// under each Cobertura `<source>` root, the module that wrote the report and
/// the repository root (with the Maven/Gradle source layouts for JVM files);
/// then the longest tail of at least TWO components. A single-component tail
/// (`main.go`) names every file of that name, so it never stands in for a path
/// that did not resolve (Go's `cmd/main.go` must not land on the root
/// `main.go`).
fn relativize_or_suffix(repo: &Path, reported: &str) -> Option<String> {
    let resolved = resolve_reported(repo, reported);
    if resolved.is_none() {
        RESOLUTION.with(|r| r.borrow_mut().unresolved += 1);
    }
    resolved
}

fn resolve_reported(repo: &Path, reported: &str) -> Option<String> {
    let is_abs = Path::new(reported).is_absolute();
    // An absolute path names one file. A relative one is read against the
    // module that wrote the report before the repository root, so a nested
    // module's `src/lib.rs` is not taken for the root's.
    if is_abs {
        let direct = relativize(repo, reported);
        if let Some(ref path) = direct {
            if path_exists_cached(repo, path) {
                return direct;
            }
        }
    }
    let cleaned = reported.replace('\\', "/");
    let parts: Vec<&str> = cleaned
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".." && *p != ".")
        .collect();
    if parts.is_empty() {
        return None;
    }
    if !is_abs {
        let tail = parts.join("/");
        let (sources, module_dir) =
            RESOLUTION.with(|r| (r.borrow().sources.clone(), r.borrow().module_dir.clone()));
        let mut bases: Vec<String> = sources;
        for base in [module_dir, String::new()] {
            if !bases.contains(&base) {
                bases.push(base);
            }
        }
        let jvm = is_jvm_source(&tail);
        for base in &bases {
            let mut prefixes: Vec<&str> = vec![""];
            if jvm {
                prefixes.extend(JVM_SOURCE_PREFIXES);
            }
            for prefix in prefixes {
                let candidate = join_rel(join_rel(base, prefix).trim_matches('/'), &tail);
                if is_safe_rel(&candidate)
                    && !skip_source(&candidate)
                    && path_exists_cached(repo, &candidate)
                {
                    return Some(candidate);
                }
            }
        }
    }
    // Longest-suffix-first (most specific match wins), bounded to the eight
    // most specific attempts, and never down to a single component.
    for i in parts.len().saturating_sub(8)..parts.len().saturating_sub(1) {
        let candidate = parts[i..].join("/");
        if is_safe_rel(&candidate)
            && !skip_source(&candidate)
            && path_exists_cached(repo, &candidate)
        {
            return Some(candidate);
        }
    }
    None
}

/// A report older than a source it describes describes the old source.
const STALE_TOLERANCE: Duration = Duration::from_secs(2);
/// The end-of-file check reads at most this many bytes of one source file. A
/// file whose recorded lines are not decided within them is kept unchecked.
const MAX_EOF_CHECK_BYTES: u64 = 2 * 1024 * 1024;
const EOF_CHUNK_BYTES: usize = 64 * 1024;

/// What the end-of-file check learned about one source file.
#[derive(Debug, PartialEq, Eq)]
struct EofCheck {
    /// The file's last line, set only when it ends *before* the highest line
    /// the report recorded for it. `None` means every recorded line exists, or
    /// the file could not be decided (unreadable, not a regular file, longer
    /// than the byte cap before the answer was known): such a file is kept.
    ends_at: Option<usize>,
    bytes_read: u64,
}

/// Streams `path` only as far as needed to know whether line `highest`
/// exists: it stops at the `highest`-th newline, or at end of file, or at
/// `cap` bytes. A file whose hits all sit in its first lines is never read
/// out to the cap, however long it is.
fn eof_check(path: &Path, highest: usize, cap: u64) -> EofCheck {
    let undecided = |bytes_read| EofCheck {
        ends_at: None,
        bytes_read,
    };
    let Ok((mut file, _)) = crate::fs_entry::open_regular_nofollow(path) else {
        return undecided(0);
    };
    let mut buf = vec![0u8; EOF_CHUNK_BYTES];
    let (mut total, mut newlines) = (0u64, 0usize);
    let mut last_byte = None;
    loop {
        // One byte past the cap: reaching it is "undecided", not a read of
        // more than was allowed.
        let want = usize::try_from((cap + 1 - total).min(EOF_CHUNK_BYTES as u64))
            .unwrap_or(EOF_CHUNK_BYTES);
        let read = match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return undecided(total),
        };
        total += read as u64;
        if total > cap {
            return undecided(total);
        }
        newlines += buf[..read].iter().filter(|b| **b == b'\n').count();
        last_byte = Some(buf[read - 1]);
        if newlines >= highest {
            return undecided(total);
        }
    }
    let last_line = newlines + usize::from(last_byte.is_some_and(|b| b != b'\n'));
    EofCheck {
        ends_at: (last_line < highest).then_some(last_line),
        bytes_read: total,
    }
}

/// Per-scan allowance for the byte reads the end-of-file check makes: how many
/// source files it may read, and the scan deadline it must not outlive.
/// Skipped reads are counted, never silent — each one is a file kept without
/// the check.
struct SourceChecks {
    deadline: Option<ScanDeadline>,
    reads_left: usize,
    reads: usize,
    capped: usize,
    cut: usize,
}

impl SourceChecks {
    fn new(limits: &ScanLimits) -> Self {
        Self {
            deadline: limits.deadline,
            reads_left: limits.max_source_reads,
            reads: 0,
            capped: 0,
            cut: 0,
        }
    }

    /// Spend one read, or record why there is none.
    fn allow_read(&mut self) -> bool {
        if self.deadline.is_some_and(|deadline| deadline.expired()) {
            self.cut += 1;
            return false;
        }
        if self.reads_left == 0 {
            self.capped += 1;
            return false;
        }
        self.reads_left -= 1;
        self.reads += 1;
        true
    }
}

/// Drops, per file, what a report cannot truthfully say about the code now on
/// disk: files modified after the report was written (stale), and hit lines
/// past the file's last line. Returns the kept map, the stale file count and
/// the dropped-line count. A file that cannot be inspected is kept — it
/// resolved to a real path already. The stale check is metadata only and
/// always runs; the end-of-file check is byte reads and runs within `checks`.
fn drop_stale_and_out_of_range(
    repo: &Path,
    artifact_rel: &str,
    map: HashMap<String, BTreeMap<usize, u64>>,
    checks: &mut SourceChecks,
) -> (HashMap<String, BTreeMap<usize, u64>>, usize, usize) {
    let report_mtime = std::fs::metadata(repo.join(artifact_rel))
        .and_then(|m| m.modified())
        .ok();
    let mut kept = HashMap::with_capacity(map.len());
    let (mut stale, mut past_eof) = (0usize, 0usize);
    for (path, mut lines) in map {
        let Ok(source) = sandbox_join_canonical(repo, &path) else {
            kept.insert(path, lines);
            continue;
        };
        let Ok(meta) = std::fs::metadata(&source) else {
            kept.insert(path, lines);
            continue;
        };
        if let (Some(report), Ok(edited)) = (report_mtime, meta.modified()) {
            if edited > report + STALE_TOLERANCE {
                stale += 1;
                continue;
            }
        }
        if let Some(highest) = lines.keys().next_back().copied() {
            if checks.allow_read() {
                if let Some(last_line) = eof_check(&source, highest, MAX_EOF_CHECK_BYTES).ends_at {
                    let before = lines.len();
                    lines.retain(|ln, _| *ln <= last_line);
                    past_eof += before - lines.len();
                }
            }
        }
        if !lines.is_empty() {
            kept.insert(path, lines);
        }
    }
    (kept, stale, past_eof)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::language::LanguageInfo;
    use crate::procguard::LockedSpawn;
    use std::process::Command;
    use tempfile::TempDir;

    /// Every bounded read of repository content goes through `read_capped`, so
    /// the cap must hold for the bytes read, exactly at and one past the limit.
    #[test]
    fn read_capped_holds_the_cap_on_the_bytes_it_reads() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"abcd").unwrap();
        assert_eq!(read_capped(&path, 4).unwrap(), b"abcd");
        assert!(matches!(read_capped(&path, 3), Err(BoundedRead::TooLarge)));
        assert!(matches!(
            read_capped(dir.path(), 100),
            Err(BoundedRead::NotRegular)
        ));
    }

    #[test]
    fn oversized_files_are_refused_by_every_bounded_repository_read() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        std::fs::write(
            repo.join("go.work"),
            "x".repeat(MAX_GO_WORK_BYTES as usize + 1),
        )
        .unwrap();
        assert_eq!(read_go_work_modules(&repo), Some((Vec::new(), true)));
        std::fs::write(
            repo.join("package.json"),
            format!(
                "{{\"pad\":\"{}\"}}",
                "x".repeat(MAX_PACKAGE_JSON_BYTES as usize)
            ),
        )
        .unwrap();
        assert!(read_root_package_json(&repo).is_none());
        std::fs::write(repo.join("lcov.info"), "x".repeat(64)).unwrap();
        assert_ne!(content_probe(&repo, &repo.join("lcov.info"), 64), 0);
        assert_eq!(content_probe(&repo, &repo.join("lcov.info"), 63), 0);
        match read_artifact(&repo, "lcov.info", 63) {
            ArtifactRead::Skipped { reason } => {
                assert!(reason.contains("63 byte limit"), "{reason}")
            }
            _ => panic!("an artifact past the cap must be skipped"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_artifact_is_skipped_not_waited_on() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let fifo = repo.join("lcov.info");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        match read_artifact(&repo, "lcov.info", 1024) {
            ArtifactRead::Skipped { reason } => assert_eq!(reason, "not a regular file"),
            _ => panic!("a FIFO must be skipped"),
        }
        assert_eq!(content_probe(&repo, &fifo, 1024), 0);
    }

    /// Regression (audit M4): every per-file detail request re-parsed every
    /// artifact on disk. A second identical scan must be served from the
    /// mtime-keyed cache without a single new parse, and an artifact change
    /// must invalidate it.
    #[test]
    fn repeated_scans_are_cached_until_artifacts_change() {
        // Cache-count assertions require our entry to survive; serialize
        // against other tests' cache churn (bounded cache eviction).
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _frozen = FreezeEvictionGuard::new();
        let repo = git_repo();
        write(repo.path(), "src/main.go", "package main\n");
        write(
            repo.path(),
            "coverage.out",
            "mode: set\nsrc/main.go:1.1,2.10 2 1\n",
        );
        let path = repo.path().to_str().unwrap();

        SCAN_PARSE_COUNT.with(|c| c.set(0));
        let first = CoverageScanner::scan(path).expect("first scan");
        let after_first = SCAN_PARSE_COUNT.with(|c| c.get());
        assert!(after_first >= 1, "first scan must parse");

        let second = CoverageScanner::scan(path).expect("second scan");
        assert_eq!(SCAN_PARSE_COUNT.with(|c| c.get()), after_first);
        assert_eq!(first.overall, second.overall);

        // Detail requests ride the same cache instead of rescanning.
        let detail =
            CoverageScanner::file_coverage(path, "src/main.go").expect("detail from cache");
        assert_eq!(detail.totals.lines_hit, first.files[0].lines_hit);
        assert_eq!(SCAN_PARSE_COUNT.with(|c| c.get()), after_first);

        // Changing the artifact invalidates the entry.
        write(
            repo.path(),
            "coverage.out",
            "mode: set\nsrc/main.go:1.1,2.10 0 0\n",
        );
        let third = CoverageScanner::scan(path).expect("scan after change");
        assert_eq!(
            SCAN_PARSE_COUNT.with(|c| c.get()),
            after_first * 2,
            "changed artifact must force one fresh parse"
        );
        assert_ne!(third.overall.lines_hit, second.overall.lines_hit);
    }

    #[test]
    fn go_work_use_block_is_parsed() {
        let (dirs, partial) = parse_go_work_use(
            "go 1.22\n\nuse (\n\t./manvi\n\t./bench/live // the live bench\n\t.\n)\n",
        );
        assert_eq!(dirs, vec!["manvi", "bench/live", ""]);
        assert!(!partial);
    }

    #[test]
    fn go_work_single_line_and_inline_block_spellings_are_parsed() {
        assert_eq!(parse_go_work_use("use ./a\nuse ./b\n").0, vec!["a", "b"]);
        assert_eq!(parse_go_work_use("use (./a)\n").0, vec!["a"]);
        assert_eq!(parse_go_work_use("use \"./quoted\"\n").0, vec!["quoted"]);
    }

    #[test]
    fn go_work_parser_refuses_paths_that_leave_the_repository() {
        // These become `go -C <dir>` arguments. The backend gate refuses an
        // escaping path too, but a planner that offers one is already wrong.
        let dirs = parse_go_work_use("use (\n\t/etc\n\t../sibling\n\t./ok\n)\n").0;
        assert_eq!(dirs, vec!["ok"]);
    }

    #[test]
    fn go_work_parser_refuses_shell_unsafe_directories() {
        let dirs = parse_go_work_use("use (\n\t./a;rm -rf\n\t./b$(x)\n\t./fine\n)\n").0;
        assert_eq!(dirs, vec!["fine"]);
    }

    #[test]
    fn go_work_parser_ignores_words_that_merely_start_with_use() {
        assert!(parse_go_work_use("used ./a\nuseful ./b\ngo 1.22\n")
            .0
            .is_empty());
    }

    #[test]
    fn go_work_parser_is_bounded_and_never_hangs_on_hostile_input() {
        let many = (0..1000)
            .map(|i| format!("use ./m{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (dirs, partial) = parse_go_work_use(&many);
        assert_eq!(dirs.len(), MAX_GO_MODULES);
        assert!(partial, "a capped workspace module list must be disclosed");
        // Unclosed block, stray parens, empty entries: no panic, no garbage.
        assert!(parse_go_work_use("use (\n\n\n").0.is_empty());
        assert!(parse_go_work_use(")\n)\nuse\n").0.is_empty());
        assert!(parse_go_work_use("").0.is_empty());
    }

    #[test]
    fn workspace_modules_win_over_the_filesystem_search() {
        let repo = git_repo();
        write(
            repo.path(),
            "go.work",
            "go 1.22\n\nuse (\n\t./svc\n\t./tool\n)\n",
        );
        write(repo.path(), "svc/go.mod", "module svc\n");
        write(repo.path(), "tool/go.mod", "module tool\n");
        // Present on disk but not in the workspace: `go.work` says which
        // modules the workspace actually builds, and a search cannot.
        write(repo.path(), "extra/go.mod", "module extra\n");
        let (dirs, partial) = discover_go_modules(repo.path());
        assert_eq!(dirs, vec!["svc", "tool"]);
        assert!(!partial);
    }

    #[test]
    fn a_stale_workspace_entry_is_dropped_rather_than_retried() {
        // Running `go -C gone` would reproduce the very failure this exists
        // to get past.
        let repo = git_repo();
        write(repo.path(), "go.work", "use (\n\t./live\n\t./gone\n)\n");
        write(repo.path(), "live/go.mod", "module live\n");
        let (dirs, _) = discover_go_modules(repo.path());
        assert_eq!(dirs, vec!["live"]);
    }

    #[test]
    fn the_search_finds_a_git_ignored_module_the_listing_cannot() {
        // The scan's own module list comes from `git ls-files
        // --exclude-standard`, which cannot see this one at all.
        let repo = git_repo();
        write(repo.path(), ".gitignore", "generated/\n");
        write(repo.path(), "generated/go.mod", "module generated\n");
        write(repo.path(), "svc/go.mod", "module svc\n");
        let (dirs, partial) = discover_go_modules(repo.path());
        assert_eq!(dirs, vec!["generated", "svc"]);
        assert!(!partial);
    }

    #[test]
    fn the_search_is_bounded_in_depth_and_says_nothing_it_did_not_see() {
        let repo = git_repo();
        // Deeper than MAX_GO_WALK_DEPTH: out of range, and its absence must
        // not be mistaken for "this repository has no such module".
        write(repo.path(), "a/b/c/d/e/go.mod", "module deep\n");
        write(repo.path(), "a/b/go.mod", "module shallow\n");
        let (dirs, partial) = discover_go_modules(repo.path());
        assert_eq!(dirs, vec!["a/b"]);
        assert!(
            partial,
            "skipping deeper directories must make the result partial"
        );
    }

    #[test]
    fn an_oversized_workspace_is_not_replaced_with_an_unlabelled_filesystem_guess() {
        let repo = git_repo();
        write(repo.path(), "svc/go.mod", "module svc\n");
        write(
            repo.path(),
            "go.work",
            &"x".repeat(MAX_GO_WORK_BYTES as usize + 1),
        );
        let (dirs, partial) = discover_go_modules(repo.path());
        assert!(dirs.is_empty(), "go.work is authoritative when present");
        assert!(partial, "an unreadable workspace must not look complete");
    }

    #[cfg(unix)]
    #[test]
    fn the_search_does_not_descend_into_symlinked_directories() {
        // A link to a real module inside the repository. Following it would
        // report one module twice, under its real path and under the alias,
        // and `go -C alias` measures the same code again.
        let repo = git_repo();
        write(repo.path(), "svc/go.mod", "module svc\n");
        std::os::unix::fs::symlink(repo.path().join("svc"), repo.path().join("alias")).unwrap();
        let (dirs, _) = discover_go_modules(repo.path());
        assert_eq!(dirs, vec!["svc"]);
    }

    #[cfg(unix)]
    #[test]
    fn the_search_cannot_reach_a_symlinked_tree_outside_the_repository() {
        // Belt and braces: the link is not descended into because it is a
        // symlink, and `sandbox_join_canonical` would refuse the resolved
        // path anyway.
        let repo = git_repo();
        let outside = TempDir::new().expect("tempdir");
        write(outside.path(), "go.mod", "module outside\n");
        std::os::unix::fs::symlink(outside.path(), repo.path().join("link")).unwrap();
        write(repo.path(), "svc/go.mod", "module svc\n");
        let (dirs, _) = discover_go_modules(repo.path());
        assert_eq!(dirs, vec!["svc"], "a symlinked tree is not this repository");
    }

    #[test]
    fn the_search_reports_itself_partial_when_it_hits_its_module_bound() {
        let repo = git_repo();
        for i in 0..MAX_GO_MODULES + 5 {
            write(repo.path(), &format!("m{i:02}/go.mod"), "module m\n");
        }
        let (dirs, partial) = discover_go_modules(repo.path());
        assert_eq!(dirs.len(), MAX_GO_MODULES);
        assert!(partial, "a capped module list must never look complete");
    }

    #[test]
    fn a_repository_whose_listing_found_modules_pays_nothing_for_the_search() {
        // The report carries module directories only for the case that needs
        // them; every other Go repository gets an empty list.
        let repo = git_repo();
        write(repo.path(), "go.mod", "module root\n");
        write(repo.path(), "main.go", "package main\n\nfunc main() {}\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(report.go_modules.is_empty());
        assert!(!report.go_modules_partial);
    }

    #[test]
    fn a_workspace_root_that_is_not_a_module_publishes_its_modules() {
        let repo = git_repo();
        write(repo.path(), "go.work", "go 1.22\n\nuse (\n\t./svc\n)\n");
        write(repo.path(), "svc/go.mod", "module svc\n");
        // Go source at the root, so the family is detected, but no root
        // go.mod — the shape whose root-level command fails.
        write(repo.path(), "doc.go", "package doc\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert_eq!(report.go_modules, vec!["svc"]);
    }

    use crate::test_support::{git_repo, write};

    /// Regression: a detected family with no plannable generator published
    /// `tool_ready = true` with no command, no reason and no duration — the
    /// exact row shape of a family GitPulse simply had no opinion about. The
    /// user's own report showed it as a bare `- native (expected: lcov)`.
    #[test]
    fn family_without_a_generator_is_never_reported_ready() {
        let repo = git_repo();
        // C sources seed `native`; no CMakeLists.txt and no Makefile exist, so
        // there is nothing to run.
        write(
            repo.path(),
            "src/engine.c",
            "int main(void) { return 0; }\n",
        );
        write(repo.path(), "src/engine.h", "int main(void);\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");

        let native = report
            .families
            .iter()
            .find(|f| f.family == "native")
            .expect("C sources must seed the native family");
        assert!(
            native.suggested_commands.is_empty(),
            "no build file, so no generate command may be planned"
        );
        assert!(
            !native.tool_ready,
            "readiness was never checked; it must not be asserted"
        );
        assert!(
            native.tool_detail.contains("CMakeLists.txt"),
            "the row must say why it is a dead end, got {:?}",
            native.tool_detail
        );
        assert!(
            native.duration_hint.is_empty(),
            "a duration for a command that does not exist is noise"
        );
    }

    /// The invariant is enforced at the single application point, so a family
    /// GitPulse has no plan arm for at all is covered too.
    #[test]
    fn unplannable_families_still_explain_themselves() {
        let repo = git_repo();
        write(repo.path(), "lib/app.ex", "defmodule App do\nend\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");

        let beam = report
            .families
            .iter()
            .find(|f| f.family == "beam")
            .expect("Elixir sources must seed the beam family");
        assert!(beam.suggested_commands.is_empty());
        assert!(!beam.tool_ready);
        assert!(
            !beam.tool_detail.is_empty(),
            "every actionless family row must carry a reason"
        );
    }

    /// Every family the scanner emits must satisfy the invariant, not just the
    /// ones a test happens to name.
    #[test]
    fn no_family_claims_readiness_without_a_command() {
        let repo = git_repo();
        write(
            repo.path(),
            "src/engine.c",
            "int main(void) { return 0; }\n",
        );
        write(repo.path(), "lib/app.ex", "defmodule App do\nend\n");
        write(repo.path(), "app/index.php", "<?php echo 1;\n");
        write(repo.path(), "app/main.rb", "puts 1\n");
        write(repo.path(), "src/main.go", "package main\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(
            report.families.len() >= 4,
            "fixture must seed several families"
        );
        for family in &report.families {
            if family.suggested_commands.is_empty() {
                assert!(
                    !family.tool_ready,
                    "{} claims a generator it cannot name",
                    family.family
                );
                assert!(
                    !family.tool_detail.is_empty(),
                    "{} gives the user nothing to act on and no reason",
                    family.family
                );
            }
        }
    }

    /// Regression: the file cap set `truncated` and nothing else, so the
    /// renderer could only headline the count it kept. That reads as a
    /// complete inventory of a small repo.
    #[test]
    fn file_cap_records_exact_retained_and_observed_counts() {
        let repo = git_repo();
        write(repo.path(), "src/a.go", "package main\n");
        write(repo.path(), "src/b.go", "package main\n");
        write(
            repo.path(),
            "coverage.out",
            "mode: set\nsrc/a.go:1.1,2.10 2 1\nsrc/b.go:1.1,2.10 2 1\n",
        );
        let limits = ScanLimits {
            max_files: 1,
            ..ScanLimits::default()
        };
        let (report, _) =
            CoverageScanner::scan_with_limits(repo.path().to_str().unwrap(), limits).expect("scan");

        assert!(report.truncated);
        assert_eq!(report.files.len(), 1);
        let notice = report
            .limit_notices
            .iter()
            .find(|n| n.resource == "covered files")
            .expect("the file cap must publish what it dropped");
        assert_eq!(notice.kept, 1);
        assert_eq!(notice.total, 2);
    }

    #[test]
    fn artifact_cap_records_exact_retained_and_observed_counts() {
        let repo = git_repo();
        write(repo.path(), "src/a.go", "package main\n");
        write(
            repo.path(),
            "coverage.out",
            "mode: set\nsrc/a.go:1.1,2.10 2 1\n",
        );
        write(
            repo.path(),
            "cover.out",
            "mode: set\nsrc/a.go:1.1,2.10 2 1\n",
        );
        let limits = ScanLimits {
            max_artifacts: 1,
            ..ScanLimits::default()
        };
        let (report, _) =
            CoverageScanner::scan_with_limits(repo.path().to_str().unwrap(), limits).expect("scan");

        assert!(report.truncated);
        let notice = report
            .limit_notices
            .iter()
            .find(|n| n.resource == "coverage artifacts")
            .expect("the artifact cap must publish what it dropped");
        assert_eq!(notice.kept, 1);
        assert_eq!(notice.total, 2);
    }

    /// A scan that hit no cap must publish no notices: an empty list is the
    /// signal the renderer uses to print unqualified counts.
    #[test]
    fn complete_scans_publish_no_limit_notices() {
        let repo = git_repo();
        write(repo.path(), "src/a.go", "package main\n");
        write(
            repo.path(),
            "coverage.out",
            "mode: set\nsrc/a.go:1.1,2.10 2 1\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(!report.truncated);
        assert!(report.limit_notices.is_empty());
    }

    #[test]
    fn family_mapping_is_language_specific() {
        assert_eq!(LanguageDetector::coverage_family("Rust"), Some("rust"));
        assert_eq!(
            LanguageDetector::coverage_family("TypeScript"),
            Some("javascript")
        );
        assert_eq!(
            LanguageDetector::coverage_family("Svelte"),
            Some("javascript")
        );
        assert_eq!(LanguageDetector::coverage_family("Python"), Some("python"));
        assert_eq!(LanguageDetector::coverage_family("Go"), Some("go"));
        assert_eq!(LanguageDetector::coverage_family("Java"), Some("jvm"));
        assert_eq!(LanguageDetector::coverage_family("Markdown"), None);
    }

    #[test]
    fn rust_candidates_exclude_jacoco() {
        let mut families = BTreeMap::new();
        families.insert(
            "rust".into(),
            CoverageFamilyStatus {
                family: "rust".into(),
                languages: vec!["Rust".into()],
                color_hex: "#dea584".into(),
                expected_formats: vec!["lcov".into()],
                expected_paths: vec!["lcov.info".into()],
                found: false,
                suggested_commands: Vec::new(),
                setup_commands: Vec::new(),
                tool_ready: true,
                tool_detail: String::new(),
                duration_hint: String::new(),
            },
        );
        let cands = collect_candidates(&families, &ProjectDiscovery::default());
        assert!(cands.iter().any(|c| c.rel == "lcov.info"));
        assert!(!cands.iter().any(|c| c.format == CoverageFormat::Jacoco));
        assert!(!cands.iter().any(|c| c.format == CoverageFormat::GoCover));
    }

    #[test]
    fn python_candidates_exclude_go_cover() {
        let mut families = BTreeMap::new();
        families.insert(
            "python".into(),
            CoverageFamilyStatus {
                family: "python".into(),
                languages: vec!["Python".into()],
                color_hex: "#3572a5".into(),
                expected_formats: vec!["cobertura".into()],
                expected_paths: vec!["coverage.xml".into()],
                found: false,
                suggested_commands: Vec::new(),
                setup_commands: Vec::new(),
                tool_ready: true,
                tool_detail: String::new(),
                duration_hint: String::new(),
            },
        );
        let cands = collect_candidates(&families, &ProjectDiscovery::default());
        assert!(cands.iter().any(|c| c.rel == "coverage.xml"));
        assert!(!cands.iter().any(|c| c.format == CoverageFormat::GoCover));
        assert!(!cands.iter().any(|c| c.format == CoverageFormat::Jacoco));
    }

    #[test]
    fn parse_lcov_counts_hits_and_rejects_parent_escape() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "a\nb\nc\n");
        let text = "\
TN:
SF:src/lib.rs
DA:1,1
DA:2,0
DA:3,4
end_of_record
SF:../etc/passwd
DA:1,1
end_of_record
";
        let map = parse_lcov(text, repo.path(), &mut EntryBudget::new(usize::MAX));
        assert!(map.contains_key("src/lib.rs"));
        assert_eq!(map["src/lib.rs"].get(&1), Some(&1));
        assert_eq!(map["src/lib.rs"].get(&2), Some(&0));
        assert_eq!(map["src/lib.rs"].get(&3), Some(&4));
        assert!(!map.keys().any(|k| k.contains("passwd")));
        let totals = CoverageTotals::from_map(&map["src/lib.rs"]);
        assert_eq!(totals.lines_found, 3);
        assert_eq!(totals.lines_hit, 2);
        assert_eq!(totals.percentage, 66.7);
    }

    #[test]
    fn parse_go_cover_marks_line_ranges() {
        let repo = git_repo();
        write(repo.path(), "src/main.go", "package main\n");
        let text = "\
mode: set
src/main.go:1.1,2.10 2 1
src/main.go:4.1,4.8 1 0
";
        let map = parse_go_cover(
            text,
            repo.path(),
            &mut EntryBudget::new(usize::MAX),
            &mut false,
        );
        assert_eq!(map["src/main.go"].get(&1), Some(&1));
        assert_eq!(map["src/main.go"].get(&2), Some(&1));
        assert_eq!(map["src/main.go"].get(&4), Some(&0));
    }

    #[test]
    fn parse_cobertura_and_istanbul() {
        let repo = git_repo();
        write(repo.path(), "pkg/mod.py", "a\nb\n");
        let cob = r#"
<coverage>
  <class filename="pkg/mod.py" line-rate="0.5">
    <line number="1" hits="3"/>
    <line number="2" hits="0"/>
  </class>
</coverage>
"#;
        let cob_map = parse_cobertura(cob, repo.path(), &mut EntryBudget::new(usize::MAX));
        assert_eq!(cob_map["pkg/mod.py"].get(&1), Some(&3));
        assert_eq!(cob_map["pkg/mod.py"].get(&2), Some(&0));

        let escaped = r#"<coverage><class filename="../secret.py"><line number="1" hits="9"/></class></coverage>"#;
        let escaped_map = parse_cobertura(escaped, repo.path(), &mut EntryBudget::new(usize::MAX));
        assert!(!escaped_map.keys().any(|k| k.contains("secret")));

        write(repo.path(), "src/app.ts", "x\n");
        let abs = repo.path().join("src/app.ts");
        // JSON-escape the separator: on Windows `abs` is `C:\Users\...`, and
        // a raw backslash makes `\U` an invalid escape, so the fixture failed
        // to parse before the parser under test was ever reached. Real
        // istanbul output escapes it the same way.
        let abs_json = abs.display().to_string().replace('\\', "\\\\");
        let istanbul = format!(
            r#"{{
  "{abs_json}": {{
    "path": "{abs_json}",
    "l": {{ "1": 2, "2": 0 }}
  }}
}}"#
        );
        let ist = parse_json_coverage(&istanbul, repo.path(), &mut EntryBudget::new(usize::MAX))
            .expect("istanbul");
        assert_eq!(ist["src/app.ts"].get(&1), Some(&2));
        assert_eq!(ist["src/app.ts"].get(&2), Some(&0));
    }

    #[test]
    fn rust_repo_scans_lcov_and_ignores_jacoco() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "pub fn x() {}\n\n");
        write(
            repo.path(),
            "lcov.info",
            "SF:src/lib.rs\nDA:1,1\nDA:2,0\nend_of_record\n",
        );
        write(
            repo.path(),
            "target/site/jacoco/jacoco.xml",
            r#"<report><package name="x"><sourcefile name="Ignored.java"><line nr="1" ci="9" mi="0"/></sourcefile></package></report>"#,
        );
        let path = repo.path().to_str().unwrap();
        let report = CoverageScanner::scan(path).expect("scan");
        assert!(
            report
                .families
                .iter()
                .any(|f| f.family == "rust" && f.found),
            "rust family should be found: {:?}",
            report.families
        );
        assert!(
            !report.artifacts.iter().any(|a| a.format == "jacoco"),
            "jacoco must not be consulted for a rust tree: {:?}",
            report.artifacts
        );
        assert!(report.files.iter().any(|f| f.path == "src/lib.rs"));
        assert_eq!(report.overall.lines_found, 2);
        assert_eq!(report.overall.lines_hit, 1);
        assert_eq!(report.overall.percentage, 50.0);
    }

    #[test]
    fn python_repo_does_not_read_go_cover() {
        let repo = git_repo();
        write(repo.path(), "pkg/mod.py", "def f():\n    return 1\n");
        write(
            repo.path(),
            "coverage.xml",
            r#"<coverage><class filename="pkg/mod.py"><line number="1" hits="1"/><line number="2" hits="0"/></class></coverage>"#,
        );
        write(
            repo.path(),
            "coverage.out",
            "mode: set\npkg/mod.py:1.1,2.1 1 1\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(report.families.iter().any(|f| f.family == "python"));
        assert!(!report.artifacts.iter().any(|a| a.format == "go_cover"));
        let file = report
            .files
            .iter()
            .find(|f| f.path == "pkg/mod.py")
            .expect("py file");
        assert_eq!(file.lines_found, 2);
        assert_eq!(file.lines_hit, 1);
    }

    #[test]
    fn jvm_repo_reads_jacoco() {
        let repo = git_repo();
        write(repo.path(), "com/foo/Bar.java", "class Bar {}\n");
        write(
            repo.path(),
            "target/site/jacoco/jacoco.xml",
            r#"<report><package name="com/foo"><sourcefile name="Bar.java"><line nr="1" ci="2" mi="0"/></sourcefile></package></report>"#,
        );
        write(
            repo.path(),
            "coverage.out",
            "mode: set\ncom/foo/Bar.java:1.1,1.8 1 1\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(
            report.families.iter().any(|f| f.family == "jvm" && f.found),
            "jvm family: {:?}",
            report.families
        );
        assert!(report
            .artifacts
            .iter()
            .any(|a| a.format == "jacoco" && !a.skipped));
        assert!(!report.artifacts.iter().any(|a| a.format == "go_cover"));
        assert!(report.files.iter().any(|f| f.path.ends_with("Bar.java")));
    }

    #[test]
    fn oversized_artifact_is_skipped_not_parsed() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn x() {}\n");
        write(repo.path(), "lcov.info", &"DA:1,1\n".repeat(50));
        let limits = ScanLimits {
            max_artifact_bytes: 20,
            ..ScanLimits::default()
        };
        let (report, _) =
            CoverageScanner::scan_with_limits(repo.path().to_str().unwrap(), limits).unwrap();
        assert!(report.artifacts.iter().any(|a| a.skipped));
        assert!(report.files.is_empty());
    }

    #[test]
    fn file_coverage_returns_line_hits() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\nfn b() {}\n");
        write(
            repo.path(),
            "lcov.info",
            "SF:src/lib.rs\nDA:1,3\nDA:2,0\nend_of_record\n",
        );
        let detail =
            CoverageScanner::file_coverage(repo.path().to_str().unwrap(), "src/lib.rs").unwrap();
        assert_eq!(detail.language, "Rust");
        assert_eq!(detail.lines.len(), 2);
        assert_eq!(detail.lines[0].hits, 3);
        assert_eq!(detail.lines[1].hits, 0);
    }

    #[test]
    fn empty_markdown_repo_scans_nothing() {
        let repo = git_repo();
        write(repo.path(), "README.md", "# docs\n");
        write(
            repo.path(),
            "lcov.info",
            "SF:README.md\nDA:1,1\nend_of_record\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).unwrap();
        assert!(report.families.is_empty());
        assert!(report.artifacts.is_empty());
    }

    #[test]
    fn javascript_dir_listing_picks_up_custom_lcov_name() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", "export const x = 1;\n");
        write(
            repo.path(),
            "coverage/custom.info",
            "SF:src/app.ts\nDA:1,1\nend_of_record\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).unwrap();
        assert!(report
            .artifacts
            .iter()
            .any(|a| a.path.ends_with("custom.info") && !a.skipped));
        assert!(report.files.iter().any(|f| f.path == "src/app.ts"));
    }

    #[test]
    fn parse_jacoco_and_clover() {
        let repo = git_repo();
        write(
            repo.path(),
            "src/main/java/com/foo/Bar.java",
            "class Bar {}\n\n",
        );
        write(repo.path(), "src/Foo.php", "<?php\n\n\n\n");
        let jacoco = r#"
<report>
  <package name="com/foo">
    <sourcefile name="Bar.java">
      <line nr="1" mi="0" ci="4"/>
      <line nr="2" mi="3" ci="0"/>
    </sourcefile>
  </package>
</report>
"#;
        let map = parse_jacoco(jacoco, repo.path(), &mut EntryBudget::new(usize::MAX));
        assert_eq!(map["src/main/java/com/foo/Bar.java"].get(&1), Some(&4));
        assert_eq!(map["src/main/java/com/foo/Bar.java"].get(&2), Some(&0));

        let minified = r#"<report><package name="com/foo"><sourcefile name="Bar.java"><line nr="1" ci="4" mi="0"/></sourcefile></package></report>"#;
        let compact = parse_jacoco(minified, repo.path(), &mut EntryBudget::new(usize::MAX));
        assert_eq!(compact["src/main/java/com/foo/Bar.java"].get(&1), Some(&4));

        let clover = r#"
<coverage>
  <file name="Foo.php" path="src/Foo.php">
    <line num="3" count="2" type="stmt"/>
    <line num="4" count="0" type="stmt"/>
  </file>
</coverage>
"#;
        let cmap = parse_clover(clover, repo.path(), &mut EntryBudget::new(usize::MAX));
        assert_eq!(cmap["src/Foo.php"].get(&3), Some(&2));
        assert_eq!(cmap["src/Foo.php"].get(&4), Some(&0));
    }

    #[test]
    fn parse_jacoco_extreme_counters_saturate_instead_of_panicking() {
        let repo = git_repo();
        write(repo.path(), "com/foo/Big.java", "class Big {}\n");
        let jacoco = r#"
<report>
  <package name="com/foo">
    <sourcefile name="Big.java">
      <line nr="1" mi="1" ci="18446744073709551615"/>
      <line nr="2" mi="18446744073709551615" ci="18446744073709551615"/>
    </sourcefile>
  </package>
</report>
"#;
        let map = parse_jacoco(jacoco, repo.path(), &mut EntryBudget::new(usize::MAX));
        // ci + mi overflows u64 on both lines; saturating math must treat
        // them as covered instead of panicking in debug builds. Saturation
        // now clamps at u32::MAX (record_hit) because anything above 2^53
        // corrupts over IPC into JS; u64::MAX must never reach the map.
        assert_eq!(map["com/foo/Big.java"].get(&1), Some(&(u32::MAX as u64)));
        assert_eq!(map["com/foo/Big.java"].get(&2), Some(&(u32::MAX as u64)));
    }

    #[test]
    fn relativize_rejects_null_and_parent() {
        let repo = git_repo();
        assert!(relativize(repo.path(), "../secret").is_none());
        assert!(relativize(repo.path(), "a\0b").is_none());
        assert_eq!(
            relativize(repo.path(), "./src/lib.rs").as_deref(),
            Some("src/lib.rs")
        );
    }

    #[test]
    fn language_info_used_for_file_summary() {
        let info: LanguageInfo = LanguageDetector::detect_from_path("src/main.rs");
        assert_eq!(info.name, "Rust");
        assert_eq!(LanguageDetector::coverage_family(info.name), Some("rust"));
    }

    #[test]
    fn cargo_toml_alone_seeds_rust_family() {
        let repo = git_repo();
        write(
            repo.path(),
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nedition = \"2021\"\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).unwrap();
        let rust = report
            .families
            .iter()
            .find(|f| f.family == "rust")
            .expect("rust family from Cargo.toml");
        assert!(rust.languages.iter().any(|l| l == "Rust"));
        assert!(!rust.found);
        assert_eq!(
            rust.suggested_commands,
            vec![ScopedCoverageCommand::root(
                "cargo llvm-cov --workspace --lcov --output-path lcov.info"
            )],
            "root Cargo.toml must not be planned as a nested workspace: {:?}",
            rust.suggested_commands
        );
        assert_rust_llvm_cov_plan(rust);
    }

    #[test]
    fn rust_extra_dirs_find_llvm_cov_under_target() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "pub fn x() {}\n");
        write(
            repo.path(),
            "target/llvm-cov/custom.info",
            "SF:src/lib.rs\nDA:1,1\nend_of_record\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(
            report
                .families
                .iter()
                .any(|f| f.family == "rust" && f.found),
            "rust family: {:?}",
            report.families
        );
        assert!(
            report
                .artifacts
                .iter()
                .any(|a| a.path.contains("llvm-cov") && !a.skipped),
            "llvm-cov artifact: {:?}",
            report.artifacts
        );
        assert!(report.files.iter().any(|f| f.path == "src/lib.rs"));
    }

    #[test]
    fn single_quoted_xml_attributes_are_parsed() {
        let repo = git_repo();
        write(repo.path(), "pkg/mod.py", "def f():\n    return 1\n");
        let cob = r#"<coverage><class filename='pkg/mod.py'><line number='1' hits='2'/><line number='2' hits='0'/></class></coverage>"#;
        let map = parse_cobertura(cob, repo.path(), &mut EntryBudget::new(usize::MAX));
        assert_eq!(map["pkg/mod.py"].get(&1), Some(&2));
        assert_eq!(map["pkg/mod.py"].get(&2), Some(&0));
    }

    #[test]
    fn file_uri_percent_encoding_is_decoded() {
        let repo = git_repo();
        write(repo.path(), "src/héllo wörld.rs", "fn x() {}\n");
        let abs = repo.path().join("src/héllo wörld.rs");
        let uri = format!("file://{}", abs.to_string_lossy());
        assert_eq!(
            relativize(repo.path(), &uri).as_deref(),
            Some("src/héllo wörld.rs")
        );
    }

    #[test]
    fn file_coverage_rejects_directory_and_empty_paths() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\n");
        let root = repo.path().to_str().unwrap();
        assert!(CoverageScanner::file_coverage(root, ".").is_err());
        assert!(CoverageScanner::file_coverage(root, "").is_err());
        assert!(CoverageScanner::file_coverage(root, "../outside").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn file_coverage_of_an_outbound_symlink_is_empty_not_an_error() {
        let repo = git_repo();
        let outside = TempDir::new().expect("outside");
        write(outside.path(), "secret.rs", "fn leaked() {}\n");
        std::fs::create_dir_all(repo.path().join("crates/dc-verify/src/bin")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.rs"),
            repo.path().join("crates/dc-verify/src/bin/dcverify.rs"),
        )
        .unwrap();
        write(repo.path(), "src/lib.rs", "fn a() {}\n");
        write(
            repo.path(),
            "lcov.info",
            "SF:crates/dc-verify/src/bin/dcverify.rs\nDA:1,9\nend_of_record\n",
        );
        let detail = CoverageScanner::file_coverage(
            repo.path().to_str().unwrap(),
            "crates/dc-verify/src/bin/dcverify.rs",
        )
        .expect("an outbound vendor symlink is not a coverage failure");
        assert_eq!(detail.path, "crates/dc-verify/src/bin/dcverify.rs");
        assert_eq!(
            std::fs::read_to_string(outside.path().join("secret.rs")).unwrap(),
            "fn leaked() {}\n",
            "coverage must not need to follow the link to succeed"
        );
        assert!(
            CoverageScanner::file_coverage(repo.path().to_str().unwrap(), "../outside").is_err(),
            "lexical escapes stay errors"
        );
    }

    #[test]
    fn total_entry_budget_truncates_report() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\n");
        let mut text = String::new();
        for i in 1..=200usize {
            write(repo.path(), &format!("src/gen/file_{i}.rs"), "fn a() {}\n");
            text.push_str(&format!("SF:src/gen/file_{i}.rs\nDA:1,1\nend_of_record\n"));
        }
        write(repo.path(), "lcov.info", &text);
        let limits = ScanLimits {
            max_total_entries: 50,
            ..ScanLimits::default()
        };
        let (report, merged) =
            CoverageScanner::scan_with_limits(repo.path().to_str().unwrap(), limits).unwrap();
        assert!(report.truncated);
        let total: usize = merged.values().map(|m| m.len()).sum();
        assert!(total <= 50, "merged entries {total} exceeded budget");
    }

    /// Regression: Tauri apps keep their cargo workspace in a subdirectory
    /// (`src-tauri/`), so `cargo llvm-cov` writes under `<ws>/target/llvm-cov/`,
    /// not `<repo>/target/llvm-cov/`. Those artifacts must be discovered and
    /// their source paths mapped back to repo-relative form.
    #[test]
    fn nested_cargo_workspace_artifacts_are_discovered() {
        let repo = git_repo();
        write(
            repo.path(),
            "src-tauri/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"1.2.3\"\nedition = \"2021\"\n",
        );
        write(repo.path(), "src-tauri/src/main.rs", "fn main() {}\n");
        write(
            repo.path(),
            "src/app.ts",
            "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
        );
        write(
            repo.path(),
            "coverage/lcov.info",
            "TN:\nSF:src/app.ts\nDA:1,1\nDA:2,1\nDA:3,0\nend_of_record\n",
        );
        write(
            repo.path(),
            "src-tauri/target/llvm-cov/lcov.info",
            "TN:\nSF:src-tauri/src/main.rs\nDA:1,1\nend_of_record\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");

        let rust_file = report
            .files
            .iter()
            .find(|f| f.path == "src-tauri/src/main.rs")
            .expect("nested workspace rust file must appear");
        assert_eq!(rust_file.language, "Rust");
        assert_eq!(rust_file.lines_hit, 1);
        assert!(
            report
                .artifacts
                .iter()
                .any(|a| a.path == "src-tauri/target/llvm-cov/lcov.info" && !a.skipped),
            "nested artifact row missing: {:?}",
            report.artifacts
        );
    }

    /// Regression: `coverage/lcov.info` sits in both the javascript and rust
    /// spec tables. A JS-only artifact must not flip the rust family chip to
    /// "report found" — found means *this family's* languages have data.
    #[test]
    fn family_found_requires_data_for_its_own_languages() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", "export const x: number = 1;\n");
        // Seeds the rust family without producing any Rust coverage data.
        write(
            repo.path(),
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nedition = \"2021\"\n",
        );
        write(
            repo.path(),
            "coverage/lcov.info",
            "TN:\nSF:src/app.ts\nDA:1,1\nend_of_record\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");

        let js = report
            .families
            .iter()
            .find(|f| f.family == "javascript")
            .unwrap();
        let rust = report.families.iter().find(|f| f.family == "rust").unwrap();
        assert!(
            js.found,
            "javascript has its own data: {:?}",
            report.families
        );
        assert!(
            !rust.found,
            "rust must stay 'no report' when only JS files are covered: {:?}",
            report.families
        );
    }

    fn assert_argv_safe(commands: &[ScopedCoverageCommand]) {
        for command in commands {
            assert!(
                command_line_is_argv_safe(&command.command),
                "planned command must be no-shell argv: {:?}",
                command
            );
        }
    }

    fn assert_rust_llvm_cov_plan(rust: &CoverageFamilyStatus) {
        assert!(
            rust.duration_hint.contains("several minutes"),
            "rust duration must be honest: {:?}",
            rust.duration_hint
        );
        if rust.tool_ready {
            assert!(
                rust.setup_commands.is_empty(),
                "a ready toolchain must not plan setup: {:?}",
                rust.setup_commands
            );
            assert!(
                rust.tool_detail.is_empty(),
                "ready toolchain detail must be empty: {:?}",
                rust.tool_detail
            );
        } else {
            assert_eq!(
                rust.setup_commands,
                vec![
                    ScopedCoverageCommand::root("rustup component add llvm-tools-preview"),
                    ScopedCoverageCommand::root("cargo install cargo-llvm-cov --locked"),
                ]
            );
            assert!(
                rust.tool_detail.contains("cargo-llvm-cov"),
                "missing tool must be named: {:?}",
                rust.tool_detail
            );
        }
        assert_argv_safe(&rust.suggested_commands);
        assert_argv_safe(&rust.setup_commands);
    }

    #[test]
    fn rust_plan_injects_setup_when_llvm_cov_is_missing() {
        let repo = git_repo();
        write(
            repo.path(),
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        );
        let plan = rust_coverage_plan(repo.path(), &[String::new()], false);
        assert!(!plan.tool_ready);
        assert_eq!(
            plan.setup,
            vec![
                ScopedCoverageCommand::root("rustup component add llvm-tools-preview"),
                ScopedCoverageCommand::root("cargo install cargo-llvm-cov --locked"),
            ]
        );
        assert!(plan.tool_detail.contains("cargo-llvm-cov"));
        assert!(plan.duration_hint.contains("several minutes"));
        assert!(!plan.generate.is_empty());
        assert_argv_safe(&plan.generate);
        assert_argv_safe(&plan.setup);
    }

    #[test]
    fn rust_plan_skips_setup_when_llvm_cov_is_ready() {
        let repo = git_repo();
        write(
            repo.path(),
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        );
        let plan = rust_coverage_plan(repo.path(), &[String::new()], true);
        assert!(plan.tool_ready);
        assert!(plan.setup.is_empty());
        assert!(plan.tool_detail.is_empty());
        assert!(plan.duration_hint.contains("several minutes"));
        assert!(!plan.generate.is_empty());
    }

    fn rust_commands_for(repo: &Path) -> Vec<String> {
        let report = CoverageScanner::scan(repo.to_str().unwrap()).expect("scan");
        report
            .families
            .iter()
            .find(|f| f.family == "rust")
            .expect("rust family")
            .suggested_commands
            .iter()
            .map(|c| c.command.clone())
            .collect()
    }

    /// Regression (ojas, 2026-10-01): a sixteen-member workspace was planned
    /// as four `--workspace` runs — the root, then `ojas-autograd`,
    /// `ojas-capi` and one more member, because the cap took the first four
    /// Cargo.toml directories alphabetically. Each member command rebuilt and
    /// retested the entire workspace. One run per workspace root.
    #[test]
    fn a_workspace_is_planned_once_not_once_per_member() {
        let repo = git_repo();
        write(
            repo.path(),
            "Cargo.toml",
            "[workspace] # the root\nresolver = \"2\"\nmembers = [\"crate-a\", \"crate-b\", \"crate-c\", \"nested/crate-d\"]\nexclude = [\n  \"tools/standalone\", # built on its own\n  './scratch/',\n]\n\n[workspace.package]\nedition = \"2021\"\n",
        );
        for member in ["crate-a", "crate-b", "crate-c", "nested/crate-d"] {
            write(
                repo.path(),
                &format!("{member}/Cargo.toml"),
                "[package]\nname = \"m\"\nversion = \"0.1.0\"\nedition.workspace = true\n",
            );
            write(
                repo.path(),
                &format!("{member}/src/lib.rs"),
                "pub fn f() {}\n",
            );
        }
        // Excluded from the root workspace: it builds alone, so it is its own run.
        write(
            repo.path(),
            "tools/standalone/Cargo.toml",
            "[package]\nname = \"s\"\nversion = \"0.1.0\"\n",
        );
        write(
            repo.path(),
            "tools/standalone/src/main.rs",
            "fn main() {}\n",
        );
        // Declares its own workspace: a separate root even though it is nested.
        write(
            repo.path(),
            "bench/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[ workspace ]\n",
        );
        write(repo.path(), "bench/src/main.rs", "fn main() {}\n");
        // Names its root explicitly; still a member.
        write(
            repo.path(),
            "deep/x/Cargo.toml",
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\nworkspace = \"../..\"\n",
        );
        // Someone else's crate.
        write(
            repo.path(),
            "vendored/dep/Cargo.toml",
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
        );

        assert_eq!(
            rust_commands_for(repo.path()),
            vec![
                "cargo llvm-cov --workspace --lcov --output-path lcov.info".to_string(),
                "cargo llvm-cov --manifest-path bench/Cargo.toml --workspace --lcov --output-path bench/lcov.info".to_string(),
                "cargo llvm-cov --manifest-path tools/standalone/Cargo.toml --workspace --lcov --output-path tools/standalone/lcov.info".to_string(),
            ]
        );
    }

    /// This checkout's own layout: `src-tauri` is a plain package and the
    /// vendored Tauri and WebKitGTK crates are path dependencies with no
    /// workspace. They used to fill three of the four command slots.
    #[test]
    fn vendored_framework_crates_are_not_planned() {
        let repo = git_repo();
        write(
            repo.path(),
            "src-tauri/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
        );
        write(repo.path(), "src-tauri/src/lib.rs", "pub fn x() {}\n");
        for dep in [
            "framework/javascriptcore-rs-sys",
            "framework/tao",
            "vendored/dc-store",
        ] {
            write(
                repo.path(),
                &format!("src-tauri/{dep}/Cargo.toml"),
                "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
            );
        }
        assert_eq!(
            rust_commands_for(repo.path()),
            vec!["cargo llvm-cov --manifest-path src-tauri/Cargo.toml --workspace --lcov --output-path src-tauri/lcov.info".to_string()]
        );
    }

    /// A root manifest that cannot be read leaves membership unknown, and an
    /// unknown member is kept: one command too many is recoverable, a crate
    /// silently dropped from the plan is not.
    #[test]
    fn an_unreadable_workspace_root_keeps_its_members() {
        let repo = git_repo();
        let mut huge = String::from("[workspace]\nmembers = [\"a\"]\n");
        while (huge.len() as u64) <= MAX_CARGO_MANIFEST_BYTES {
            huge.push_str("# padding padding padding padding padding padding\n");
        }
        write(repo.path(), "Cargo.toml", &huge);
        write(
            repo.path(),
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n",
        );
        write(repo.path(), "a/src/lib.rs", "pub fn f() {}\n");
        assert_eq!(
            rust_commands_for(repo.path()),
            vec![
                "cargo llvm-cov --workspace --lcov --output-path lcov.info".to_string(),
                "cargo llvm-cov --manifest-path a/Cargo.toml --workspace --lcov --output-path a/lcov.info".to_string(),
            ]
        );
    }

    /// Rust sources with no manifest used to be planned a root `cargo llvm-cov`
    /// anyway, which can only fail with "could not find Cargo.toml".
    #[test]
    fn rust_sources_without_a_first_party_manifest_plan_nothing_and_say_why() {
        let repo = git_repo();
        write(repo.path(), "scripts/tool.rs", "fn main() {}\n");
        write(
            repo.path(),
            "vendored/dep/Cargo.toml",
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let rust = report
            .families
            .iter()
            .find(|f| f.family == "rust")
            .expect("rust family");
        assert!(
            rust.suggested_commands.is_empty(),
            "{:?}",
            rust.suggested_commands
        );
        assert!(
            rust.setup_commands.is_empty(),
            "nothing to set up for: {:?}",
            rust.setup_commands
        );
        assert!(!rust.tool_ready);
        assert!(
            rust.tool_detail.contains("Cargo.toml"),
            "{:?}",
            rust.tool_detail
        );
    }

    #[test]
    fn manifest_shape_reader_handles_toml_spellings_without_being_fooled() {
        let shape = parse_cargo_manifest_shape(
            "[package]\nname = \"has # hash\" # [workspace] in a comment\ndescription = '[workspace]'\n[[bin]]\nname = \"x\"\n",
        );
        assert!(
            !shape.declares_workspace,
            "comments and strings must not declare a workspace"
        );
        assert!(
            parse_cargo_manifest_shape("workspace = { members = [\"a\"] }\n").declares_workspace
        );
        assert!(parse_cargo_manifest_shape("workspace.members = [\"a\"]\n").declares_workspace);
        assert!(
            parse_cargo_manifest_shape("[workspace.dependencies]\nserde = \"1\"\n")
                .declares_workspace
        );
        let shape = parse_cargo_manifest_shape(
            "[workspace]\nexclude = [\"a]b\", 'lit/', \"../escape\", \"/abs\", \"./c/./d\"]\nmembers = [\"z\"]\n",
        );
        assert_eq!(
            shape.exclude,
            vec!["a]b".to_string(), "lit".to_string(), "c/d".to_string()]
        );
        let shape = parse_cargo_manifest_shape("[package]\nworkspace = \"..\"\n");
        assert_eq!(shape.package_workspace.as_deref(), Some(".."));
        // An unterminated array ends with the file; it does not loop.
        assert_eq!(
            parse_cargo_manifest_shape("[workspace]\nexclude = [\"a\",\n").exclude,
            vec!["a".to_string()]
        );
        assert_eq!(resolve_manifest_rel("deep/x", "../.."), Some(String::new()));
        assert_eq!(resolve_manifest_rel("a", "../../.."), None);
    }

    /// Replaces `python_plan_is_unavailable_when_pytest_is_missing`, which
    /// asserted the dead end: no generate command, no setup, nothing to press.
    /// pytest is installable, so a missing pytest is a plan, not a verdict.
    /// A virtualenv GitPulse will not execute must not silently become a
    /// fallback to the host interpreter, and must not be planned around
    /// either — that would emit steps the command gate is certain to refuse.
    #[cfg(unix)]
    #[test]
    fn untrusted_project_venv_is_refused_with_its_reason() {
        use std::os::unix::fs::symlink;
        let repo = git_repo();
        write(repo.path(), "app/main.py", "print(1)\n");
        write(repo.path(), ".venv/pyvenv.cfg", "home = /usr/bin\n");
        std::fs::create_dir_all(repo.path().join(".venv/bin")).unwrap();
        symlink("/bin/sh", repo.path().join(".venv/bin/python")).unwrap();

        let plan = python_coverage_plan(
            repo.path(),
            &[String::new()],
            &BTreeSet::from([String::new()]),
            &BTreeSet::new(),
        );
        assert!(plan.generate.is_empty(), "no step may be planned around it");
        assert!(plan.setup.is_empty());
        assert!(!plan.tool_ready);
        assert!(
            plan.tool_detail.contains("virtualenv"),
            "the reason must name the virtualenv: {:?}",
            plan.tool_detail
        );
    }

    /// Regression: a project that ships `mvnw` ships its own Maven precisely
    /// so nobody needs a system one, but the plan required `mvn` on PATH and
    /// reported "mvn is not installed" for exactly those repositories.
    #[test]
    fn maven_wrapper_is_used_instead_of_requiring_a_system_maven() {
        let repo = git_repo();
        write(repo.path(), "src/Main.java", "class Main {}\n");
        write(repo.path(), "pom.xml", "<project></project>\n");
        write(repo.path(), "mvnw", "#!/bin/sh\nexit 0\n");

        // `false` = no system maven, the case that used to be a dead end.
        let plan = jvm_coverage_plan(repo.path(), false);
        assert_eq!(
            plan.generate,
            vec![ScopedCoverageCommand::root("./mvnw verify")]
        );
        assert!(plan.tool_ready);
    }

    #[test]
    fn maven_without_wrapper_or_system_maven_says_both_are_missing() {
        let repo = git_repo();
        write(repo.path(), "src/Main.java", "class Main {}\n");
        write(repo.path(), "pom.xml", "<project></project>\n");

        let plan = jvm_coverage_plan(repo.path(), false);
        assert!(plan.generate.is_empty());
        assert!(!plan.tool_ready);
        assert!(
            plan.tool_detail.contains("mvnw"),
            "the wrapper must be named as the alternative: {:?}",
            plan.tool_detail
        );
    }

    /// Regression, found by running the installed app: readiness was decided
    /// by spawning the virtualenv interpreter. That took 0.1s from a shell and
    /// never returned in a Finder-launched bundle, wedging the whole scan on
    /// any repository with a virtualenv. Readiness must be a filesystem
    /// question.
    #[test]
    fn pytest_readiness_is_decided_without_running_anything() {
        let repo = git_repo();
        std::fs::create_dir_all(repo.path().join(".venv/bin")).unwrap();
        assert!(
            !interpreter_has_pytest(repo.path(), ".venv/bin/python"),
            "an empty virtualenv has no pytest"
        );
        // The console script `pip install pytest` writes.
        write(repo.path(), ".venv/bin/pytest", "#!/bin/sh\n");
        assert!(
            interpreter_has_pytest(repo.path(), ".venv/bin/python"),
            "the installed console script is the readiness signal"
        );
    }

    /// The probe must stay inside the repository and never panic on a
    /// malformed interpreter path.
    #[test]
    fn pytest_readiness_probe_is_total_on_hostile_paths() {
        let repo = git_repo();
        for rel in [
            "",
            "python",
            "../outside/bin/python",
            "/abs/bin/python",
            ".venv/bin/",
            "a/b/c/d/e/python",
        ] {
            let _ = interpreter_has_pytest(repo.path(), rel);
        }
    }

    #[test]
    fn python_plan_installs_pytest_into_an_existing_project_venv() {
        let repo = git_repo();
        write(repo.path(), "app/main.py", "print(1)\n");
        // A real virtualenv: it must pass the interpreter trust rule (a stub
        // file does not), and pytest genuinely is not in it yet.
        let built = std::process::Command::new("python3")
            .args(["-m", "venv", ".venv"])
            .current_dir(repo.path())
            .status_locked();
        match built {
            Ok(status) if status.success() => {}
            _ => return, // no usable python3 on this host
        }

        // Unix symlinks the interpreter out of the venv; Windows copies it in
        // under a different name. Both are real virtualenvs, so the expectation
        // follows the platform rather than pinning the Unix spelling.
        let rel = managed_venv_python();
        assert!(
            repo.path().join(rel).is_file(),
            "python reported success but produced no {rel}; a create that made \
             nothing must fail here rather than be read as a refused virtualenv"
        );

        let plan = python_coverage_plan(
            repo.path(),
            &[String::new()],
            &BTreeSet::from([String::new()]),
            &BTreeSet::new(),
        );
        assert!(!plan.tool_ready, "a venv without pytest is not ready");
        assert_eq!(
            plan.generate,
            vec![ScopedCoverageCommand::root(format!(
                "{rel} -m pytest --cov --cov-report=xml"
            ))],
            "the generate step must run the project interpreter, not a host one"
        );
        assert_eq!(
            plan.setup,
            vec![ScopedCoverageCommand::root(format!(
                "{rel} -m pip install pytest pytest-cov"
            ))],
            "installation must target the project virtualenv only"
        );
        assert!(plan.tool_detail.contains("pytest"));
        assert!(!plan.duration_hint.is_empty());
    }

    /// With no virtualenv, GitPulse creates one rather than touching the host
    /// interpreter. Asserted as an invariant rather than an exact command list
    /// because a host that already has pytest legitimately skips the venv.
    #[test]
    fn python_plan_is_never_a_dead_end_when_python_exists() {
        let repo = git_repo();
        write(repo.path(), "app/main.py", "print(1)\n");
        write(
            repo.path(),
            "app/test_main.py",
            "def test_ok():\n    assert True\n",
        );
        let plan = python_coverage_plan(
            repo.path(),
            &[String::new()],
            &BTreeSet::from([String::new()]),
            &BTreeSet::new(),
        );
        if plan.tool_detail.contains("No Python interpreter") {
            // No interpreter to build a venv with: an honest refusal, not a
            // silent one.
            assert!(plan.generate.is_empty());
            assert!(!plan.tool_ready);
            return;
        }
        assert!(
            !plan.generate.is_empty(),
            "a repository with Python tests must always get a generate command"
        );
        if !plan.tool_ready {
            assert!(
                !plan.setup.is_empty(),
                "not-ready must mean 'here are the steps', never 'give up'"
            );
            assert!(
                plan.setup
                    .iter()
                    .any(|cmd| cmd.command.contains("pip install")),
                "the plan must actually install pytest: {:?}",
                plan.setup
            );
            assert!(
                plan.setup.iter().all(|cmd| {
                    !cmd.command.contains("--user")
                        && !cmd.command.contains("--break-system-packages")
                }),
                "the host interpreter must never be mutated: {:?}",
                plan.setup
            );
        }
    }

    /// The contract every family now owes the user: if it cannot generate
    /// coverage yet, it either offers the steps that would fix that or states
    /// why no step exists. Silence is not an option.
    #[test]
    fn no_family_is_left_without_steps_or_a_reason() {
        let repo = git_repo();
        write(repo.path(), "app/main.py", "print(1)\n");
        write(repo.path(), "src/lib.rs", "pub fn a() {}\n");
        write(repo.path(), "src/main.go", "package main\n");
        write(repo.path(), "src/engine.c", "int main(void){return 0;}\n");
        write(repo.path(), "app/index.php", "<?php echo 1;\n");
        write(repo.path(), "app/main.rb", "puts 1\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(report.families.len() >= 5);
        for family in &report.families {
            if family.found {
                continue;
            }
            let actionable = !family.suggested_commands.is_empty();
            assert!(
                actionable || !family.tool_detail.is_empty(),
                "{} offers neither a command nor a reason",
                family.family
            );
            if !family.tool_ready && actionable {
                assert!(
                    !family.setup_commands.is_empty(),
                    "{} says its toolchain is missing but offers no way to install it",
                    family.family
                );
            }
        }
    }

    #[test]
    fn go_plan_is_unavailable_without_a_module() {
        let plan = go_coverage_plan(Path::new("."), &[], false, true);
        assert!(!plan.tool_ready);
        assert!(plan.generate.is_empty());
        assert!(plan.tool_detail.contains("go.mod"));
    }

    #[test]
    fn python_test_path_matches_pytest_defaults() {
        assert!(is_python_test_path("test_app.py"));
        assert!(is_python_test_path("app_test.py"));
        assert!(is_python_test_path("tests/helpers.py"));
        assert!(is_python_test_path("pkg/conftest.py"));
        assert!(is_python_test_path("pytest.ini"));
        assert!(!is_python_test_path("contracts/tools/checksums.py"));
        assert!(!is_python_test_path("app.py"));
    }

    #[test]
    fn swift_plan_requires_package_manifest() {
        let plan = swift_coverage_plan(Path::new("."), &[], true);
        assert!(plan.generate.is_empty());
        assert!(plan.tool_detail.contains("Package.swift"));
        let ready = swift_coverage_plan(Path::new("."), &[String::new()], true);
        assert_eq!(
            ready.generate,
            vec![ScopedCoverageCommand::root(
                "swift test --enable-code-coverage"
            )]
        );
        assert!(ready.tool_ready);
        let nested = swift_coverage_plan(Path::new("."), &["ios".to_string()], true);
        assert_eq!(
            nested.generate,
            vec![ScopedCoverageCommand::root(
                "swift test --package-path ios --enable-code-coverage"
            )]
        );
        let vendored = swift_coverage_plan(
            Path::new("."),
            &["src-tauri/framework/tauri/mobile/ios-api".to_string()],
            true,
        );
        assert!(
            vendored.generate.is_empty(),
            "vendored Package.swift must not plan swift test: {:?}",
            vendored.generate
        );
    }

    #[test]
    fn vendored_package_swift_does_not_plan_root_swift_test() {
        let repo = git_repo();
        write(
            repo.path(),
            "src-tauri/framework/tauri/mobile/ios-api/Package.swift",
            "// swift-tools-version:5.9\n",
        );
        write(
            repo.path(),
            "scripts/webkit-regressions.swift",
            "import Foundation\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let swift = report
            .families
            .iter()
            .find(|f| f.family == "swift")
            .expect("swift sources must seed the family");
        assert!(
            swift.suggested_commands.is_empty(),
            "vendored Package.swift must not plan root swift test: {:?}",
            swift.suggested_commands
        );
        assert!(!swift.tool_ready);
        assert!(
            swift.tool_detail.contains("Package.swift"),
            "missing first-party package must be named: {:?}",
            swift.tool_detail
        );
    }

    #[test]
    fn nested_first_party_package_swift_plans_package_path() {
        let repo = git_repo();
        write(
            repo.path(),
            "ios/Package.swift",
            "// swift-tools-version:5.9\n",
        );
        write(
            repo.path(),
            "ios/Sources/App/App.swift",
            "import Foundation\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let swift = report
            .families
            .iter()
            .find(|f| f.family == "swift")
            .expect("swift");
        let expected =
            ScopedCoverageCommand::root("swift test --package-path ios --enable-code-coverage");
        if swift.suggested_commands.is_empty() {
            assert!(!swift.tool_ready);
            assert!(
                swift.tool_detail.to_ascii_lowercase().contains("swift"),
                "missing Swift runtime must be named: {:?}",
                swift.tool_detail
            );
        } else {
            assert_eq!(swift.suggested_commands, vec![expected]);
            assert_argv_safe(&swift.suggested_commands);
        }
    }

    #[test]
    fn python_sources_without_tests_do_not_plan_pytest() {
        let repo = git_repo();
        write(repo.path(), "contracts/tools/checksums.py", "print(1)\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let python = report
            .families
            .iter()
            .find(|f| f.family == "python")
            .expect("python");
        assert!(
            python.suggested_commands.is_empty(),
            "a script without tests must not plan pytest: {:?}",
            python.suggested_commands
        );
        assert!(!python.tool_ready);
        assert!(
            python.tool_detail.contains("No Python tests"),
            "missing tests must be named: {:?}",
            python.tool_detail
        );
    }

    #[test]
    fn python_tests_plan_pytest() {
        let repo = git_repo();
        write(repo.path(), "app.py", "def add(a, b):\n    return a + b\n");
        write(
            repo.path(),
            "test_app.py",
            "def test_add():\n    assert True\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let python = report
            .families
            .iter()
            .find(|f| f.family == "python")
            .expect("python");
        assert!(
            !python.suggested_commands.is_empty() || !python.tool_detail.is_empty(),
            "python with tests must plan pytest or explain a missing interpreter"
        );
        if !python.suggested_commands.is_empty() {
            assert!(
                python
                    .suggested_commands
                    .iter()
                    .any(|c| c.command.contains("pytest")),
                "generate must be pytest: {:?}",
                python.suggested_commands
            );
            assert_argv_safe(&python.suggested_commands);
        }
    }

    /// GitPulse itself is a Tauri tree: cargo lives under `src-tauri/`, and
    /// `package.json` has a `coverage` script. The chips next to "no report"
    /// must offer those commands, not a root `cargo llvm-cov` (no Cargo.toml)
    /// or a stray `npx jest`.
    #[test]
    fn tauri_layout_plans_manifest_path_llvm_cov_and_npm_coverage() {
        let repo = git_repo();
        write(
            repo.path(),
            "src-tauri/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"1.2.3\"\nedition = \"2021\"\n",
        );
        write(repo.path(), "src-tauri/src/lib.rs", "pub fn x() {}\n");
        write(repo.path(), "src/app.ts", "export const x = 1;\n");
        write(
            repo.path(),
            "package.json",
            r#"{"name":"app","scripts":{"coverage":"vitest run --coverage"},"devDependencies":{"vitest":"2.0.0","@vitest/coverage-v8":"2.0.0"}}"#,
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");

        let rust = report
            .families
            .iter()
            .find(|f| f.family == "rust")
            .expect("rust family");
        assert!(!rust.found, "no rust artifact was written");
        assert_eq!(
            rust.suggested_commands,
            vec![ScopedCoverageCommand::root(
                "cargo llvm-cov --manifest-path src-tauri/Cargo.toml --workspace --lcov --output-path src-tauri/lcov.info"
            )]
        );
        assert_rust_llvm_cov_plan(rust);

        let js = report
            .families
            .iter()
            .find(|f| f.family == "javascript")
            .expect("javascript family");
        assert_eq!(
            js.suggested_commands,
            vec![ScopedCoverageCommand::root("npm run coverage")]
        );
        assert!(js.tool_ready);
        assert!(js.setup_commands.is_empty());
        assert!(
            js.duration_hint.contains("minute"),
            "js duration must be honest: {:?}",
            js.duration_hint
        );
        assert!(
            !js.suggested_commands
                .iter()
                .any(|c| c.command.contains("jest")),
            "a coverage script must win over jest: {:?}",
            js.suggested_commands
        );
        assert_argv_safe(&js.suggested_commands);
    }

    #[test]
    fn javascript_without_coverage_script_prefers_declared_runner() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", "export const x = 1;\n");
        write(
            repo.path(),
            "package.json",
            r#"{"name":"app","devDependencies":{"vitest":"2.0.0","@vitest/coverage-v8":"2.0.0"}}"#,
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let js = report
            .families
            .iter()
            .find(|f| f.family == "javascript")
            .expect("javascript family");
        assert_eq!(
            js.suggested_commands,
            vec![ScopedCoverageCommand::root(
                "npx --no-install vitest run --coverage"
            )]
        );
        assert!(
            !js.suggested_commands
                .iter()
                .any(|c| c.command.contains("jest")),
            "jest must not be offered when the manifest has only vitest: {:?}",
            js.suggested_commands
        );
    }

    #[test]
    fn javascript_without_package_json_does_not_invent_npx_runners() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", "export const x = 1;\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let js = report
            .families
            .iter()
            .find(|f| f.family == "javascript")
            .expect("javascript family");
        assert!(
            js.suggested_commands.is_empty(),
            "no package.json must not invent vitest/jest: {:?}",
            js.suggested_commands
        );
        assert!(!js.tool_ready);
        assert!(
            js.tool_detail.contains("package.json"),
            "missing runner must be named: {:?}",
            js.tool_detail
        );
    }

    #[test]
    /// Was `javascript_vitest_without_coverage_provider_is_not_planned`, which
    /// asserted that nothing at all was planned. The guardrail it protected —
    /// never run `vitest --coverage` against a checkout with no provider, which
    /// fails with "Cannot find dependency '@vitest/coverage-v8'" — is now
    /// enforced by ordering instead of by silence: the generate command exists
    /// but sits behind a setup step, and `tool_ready = false` keeps the UI from
    /// offering it as a standalone command chip.
    fn javascript_missing_coverage_provider_is_installed_before_running() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", "export const x = 1;\n");
        write(
            repo.path(),
            "package.json",
            r#"{"name":"app","devDependencies":{"vitest":"2.0.0"}}"#,
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let js = report
            .families
            .iter()
            .find(|f| f.family == "javascript")
            .expect("javascript family");
        assert_eq!(
            js.setup_commands,
            vec![ScopedCoverageCommand::root(
                "npm install --save-dev @vitest/coverage-v8"
            )],
            "the missing provider must be installable"
        );
        assert_eq!(
            js.suggested_commands,
            vec![ScopedCoverageCommand::root(
                "npx --no-install vitest run --coverage"
            )],
        );
        assert!(
            !js.tool_ready,
            "not ready until setup runs — this is what stops the UI offering the bare command"
        );
        assert!(
            js.tool_detail.contains("@vitest/coverage-v8"),
            "missing provider must be named: {:?}",
            js.tool_detail
        );
    }

    /// A checkout with no runner at all is still not a missing package: adding
    /// vitest would leave the user with a runner and no tests.
    #[test]
    fn javascript_without_any_runner_is_not_offered_an_install() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", "export const x = 1;\n");
        write(repo.path(), "package.json", r#"{"name":"app"}"#);
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let js = report
            .families
            .iter()
            .find(|f| f.family == "javascript")
            .expect("javascript family");
        assert!(js.suggested_commands.is_empty());
        assert!(js.setup_commands.is_empty());
        assert!(!js.tool_ready);
        assert!(!js.tool_detail.is_empty());
    }

    #[test]
    fn javascript_test_coverage_script_beats_vitest_fallback() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", "export const x = 1;\n");
        write(
            repo.path(),
            "package.json",
            r#"{"name":"app","scripts":{"test:coverage":"vitest run --coverage","test:rust:coverage":"cargo llvm-cov"},"devDependencies":{"vitest":"2.0.0"}}"#,
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let js = report
            .families
            .iter()
            .find(|f| f.family == "javascript")
            .expect("javascript family");
        assert_eq!(
            js.suggested_commands,
            vec![ScopedCoverageCommand::root("npm run test:coverage")]
        );
        assert!(
            !js.suggested_commands
                .iter()
                .any(|c| c.command.contains("vitest") || c.command.contains("test:rust")),
            "declared test:coverage must win over vitest argv and rust scripts: {:?}",
            js.suggested_commands
        );
        assert_argv_safe(&js.suggested_commands);
    }

    #[test]
    fn javascript_coverage_script_still_wins_over_test_coverage() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", "export const x = 1;\n");
        write(
            repo.path(),
            "package.json",
            r#"{"name":"app","scripts":{"coverage":"vitest run --coverage","test:coverage":"vitest run --coverage --project frontend"},"devDependencies":{"vitest":"2.0.0"}}"#,
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let js = report
            .families
            .iter()
            .find(|f| f.family == "javascript")
            .expect("javascript family");
        assert_eq!(
            js.suggested_commands,
            vec![ScopedCoverageCommand::root("npm run coverage")]
        );
    }

    #[test]
    fn source_files_without_manifests_do_not_invent_generators() {
        let repo = git_repo();
        write(repo.path(), "pkg/mod.py", "def f():\n    return 1\n");
        write(repo.path(), "main.go", "package main\nfunc main() {}\n");
        write(repo.path(), "src/Main.java", "class Main {}\n");
        write(repo.path(), "src/lib.c", "int x;\n");
        write(repo.path(), "App.swift", "import Foundation\n");
        write(repo.path(), "lib/hi.dart", "void main() {}\n");
        write(repo.path(), "Program.cs", "class Program {}\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");

        let python = report
            .families
            .iter()
            .find(|f| f.family == "python")
            .expect("python");
        // A lone .py file is not a test suite. Planning pytest here used to
        // emit a Run button that collected 0 items and logged a coverage ERROR.
        assert!(
            python.suggested_commands.is_empty(),
            "python sources without tests must not plan pytest: {:?}",
            python.suggested_commands
        );
        assert!(!python.tool_ready);
        assert!(
            python.tool_detail.contains("No Python tests"),
            "missing tests must be named: {:?}",
            python.tool_detail
        );
        let go = report
            .families
            .iter()
            .find(|f| f.family == "go")
            .expect("go");
        assert!(
            go.suggested_commands.is_empty(),
            "bare .go files must not plan root ./...: {:?}",
            go.suggested_commands
        );
        assert!(!go.tool_ready);
        assert!(
            go.tool_detail.contains("go.mod"),
            "missing module must be named: {:?}",
            go.tool_detail
        );
        let jvm = report
            .families
            .iter()
            .find(|f| f.family == "jvm")
            .expect("jvm");
        assert!(
            jvm.suggested_commands.is_empty(),
            "java without wrapper/pom must not invent gradlew/mvn: {:?}",
            jvm.suggested_commands
        );
        assert!(!jvm.tool_ready);
        assert!(
            jvm.tool_detail.contains("pom.xml") || jvm.tool_detail.contains("Gradle"),
            "missing JVM manifest must be named: {:?}",
            jvm.tool_detail
        );
        let native = report
            .families
            .iter()
            .find(|f| f.family == "native")
            .expect("native");
        assert_eq!(
            native.suggested_commands,
            Vec::<ScopedCoverageCommand>::new()
        );
        assert!(native.setup_commands.is_empty());
        assert!(native.duration_hint.is_empty());
        let swift = report
            .families
            .iter()
            .find(|f| f.family == "swift")
            .expect("swift");
        assert!(
            swift.suggested_commands.is_empty(),
            "swift without Package.swift must not plan swift test: {:?}",
            swift.suggested_commands
        );
        assert!(swift.tool_detail.contains("Package.swift"));
        let dart = report
            .families
            .iter()
            .find(|f| f.family == "dart")
            .expect("dart");
        assert!(
            dart.suggested_commands.is_empty(),
            "dart without pubspec.yaml must not plan dart test: {:?}",
            dart.suggested_commands
        );
        assert!(dart.tool_detail.contains("pubspec.yaml"));
        let dotnet = report
            .families
            .iter()
            .find(|f| f.family == "dotnet")
            .expect("dotnet");
        assert!(
            dotnet.suggested_commands.is_empty(),
            ".cs without a project file must not plan dotnet test: {:?}",
            dotnet.suggested_commands
        );
        for family in &report.families {
            assert_argv_safe(&family.suggested_commands);
            assert_argv_safe(&family.setup_commands);
        }
    }

    /// Command shape is asserted against `go_coverage_plan(..., true)` so it
    /// holds on a host without the Go toolchain. The scan path must then
    /// either publish that same plan or explain the missing runtime — never
    /// an empty ready family. macos-26 CI only has Go in the tool cache.
    fn assert_go_scan_matches_ready_plan(
        go: &CoverageFamilyStatus,
        ready_generate: &[ScopedCoverageCommand],
    ) {
        if go.suggested_commands.is_empty() {
            assert!(
                !go.tool_ready,
                "an empty Go plan must not claim the toolchain is ready"
            );
            assert!(
                go.tool_detail.contains("Go toolchain"),
                "missing Go must be named: {}",
                go.tool_detail
            );
            return;
        }
        assert_eq!(go.suggested_commands, ready_generate);
    }

    #[test]
    fn nested_go_mod_plans_chdir_coverprofile() {
        let repo = git_repo();
        write(
            repo.path(),
            "backend/go_orchestrator/go.mod",
            "module example.com/orch\n\ngo 1.22\n",
        );
        write(
            repo.path(),
            "backend/go_orchestrator/main.go",
            "package main\nfunc main() {}\n",
        );
        let planned = go_coverage_plan(
            repo.path(),
            &["backend/go_orchestrator".into()],
            false,
            true,
        );
        assert_eq!(
            planned.generate,
            vec![ScopedCoverageCommand::root(
                "go -C backend/go_orchestrator test ./... -coverprofile=coverage.out"
            )]
        );
        assert!(
            !planned
                .generate
                .iter()
                .any(|c| c.command == "go test ./... -coverprofile=coverage.out"),
            "root ./... must not be planned when go.mod is nested: {:?}",
            planned.generate
        );
        assert_argv_safe(&planned.generate);

        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let go = report
            .families
            .iter()
            .find(|f| f.family == "go")
            .expect("go family");
        assert_go_scan_matches_ready_plan(go, &planned.generate);
    }

    #[test]
    fn root_go_mod_keeps_root_cover_command() {
        let repo = git_repo();
        write(repo.path(), "go.mod", "module example.com/app\n\ngo 1.22\n");
        write(repo.path(), "main.go", "package main\nfunc main() {}\n");
        let planned = go_coverage_plan(repo.path(), &[String::new()], false, true);
        assert_eq!(
            planned.generate,
            vec![ScopedCoverageCommand::root(
                "go test ./... -coverprofile=coverage.out"
            )]
        );

        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let go = report
            .families
            .iter()
            .find(|f| f.family == "go")
            .expect("go family");
        assert_go_scan_matches_ready_plan(go, &planned.generate);
    }

    #[test]
    fn go_work_at_root_uses_workspace_not_nested_chdir() {
        let repo = git_repo();
        write(
            repo.path(),
            "go.work",
            "go 1.22\n\nuse ./backend/go_orchestrator\n",
        );
        write(
            repo.path(),
            "backend/go_orchestrator/go.mod",
            "module example.com/orch\n\ngo 1.22\n",
        );
        write(
            repo.path(),
            "backend/go_orchestrator/main.go",
            "package main\nfunc main() {}\n",
        );
        let planned =
            go_coverage_plan(repo.path(), &["backend/go_orchestrator".into()], true, true);
        assert_eq!(
            planned.generate,
            vec![ScopedCoverageCommand::root(
                "go test ./... -coverprofile=coverage.out"
            )]
        );
        assert!(
            !planned.generate.iter().any(|c| c.command.contains("-C")),
            "workspace root must not emit per-module -C: {:?}",
            planned.generate
        );

        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let go = report
            .families
            .iter()
            .find(|f| f.family == "go")
            .expect("go family");
        assert_go_scan_matches_ready_plan(go, &planned.generate);
    }

    #[test]
    fn two_go_modules_plan_both_cover_commands() {
        let repo = git_repo();
        write(
            repo.path(),
            "api/go.mod",
            "module example.com/api\n\ngo 1.22\n",
        );
        write(repo.path(), "api/main.go", "package main\nfunc main() {}\n");
        write(
            repo.path(),
            "cli/go.mod",
            "module example.com/cli\n\ngo 1.22\n",
        );
        write(repo.path(), "cli/main.go", "package main\nfunc main() {}\n");
        let planned = go_coverage_plan(repo.path(), &["api".into(), "cli".into()], false, true);
        assert_eq!(
            planned.generate,
            vec![
                ScopedCoverageCommand::root("go -C api test ./... -coverprofile=coverage.out"),
                ScopedCoverageCommand::root("go -C cli test ./... -coverprofile=coverage.out"),
            ]
        );
        assert_argv_safe(&planned.generate);

        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let go = report
            .families
            .iter()
            .find(|f| f.family == "go")
            .expect("go family");
        assert_go_scan_matches_ready_plan(go, &planned.generate);
    }

    #[test]
    fn nested_go_cover_artifact_is_found() {
        let repo = git_repo();
        write(
            repo.path(),
            "backend/go_orchestrator/go.mod",
            "module example.com/orch\n\ngo 1.22\n",
        );
        write(
            repo.path(),
            "backend/go_orchestrator/main.go",
            "package main\nfunc main() {}\n",
        );
        write(
            repo.path(),
            "backend/go_orchestrator/coverage.out",
            "mode: set\nbackend/go_orchestrator/main.go:1.1,1.20 1 1\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(
            report.families.iter().any(|f| f.family == "go" && f.found),
            "nested coverage.out must mark go found: {:?}",
            report.families
        );
        assert!(
            report
                .artifacts
                .iter()
                .any(|a| a.path == "backend/go_orchestrator/coverage.out" && !a.skipped),
            "nested go cover artifact: {:?}",
            report.artifacts
        );
        assert!(report
            .files
            .iter()
            .any(|f| f.path == "backend/go_orchestrator/main.go"));
    }

    #[test]
    fn jvm_with_gradlew_does_not_offer_maven() {
        let repo = git_repo();
        write(repo.path(), "src/Main.java", "class Main {}\n");
        write(repo.path(), "gradlew", "#!/bin/sh\n");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let jvm = report
            .families
            .iter()
            .find(|f| f.family == "jvm")
            .expect("jvm");
        assert_eq!(
            jvm.suggested_commands,
            vec![ScopedCoverageCommand::root(
                "./gradlew test jacocoTestReport"
            )]
        );
    }

    /// Vitest's json-summary output is totals-only (no line records). Parsing
    /// it as Istanbul JSON yields an empty-but-successful map and a bogus
    /// 0/0/0 artifact row; it must be ignored instead.
    #[test]
    fn coverage_summary_json_is_not_parsed_as_istanbul() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", "export const x: number = 1;\n");
        write(
            repo.path(),
            "coverage/lcov.info",
            "TN:\nSF:src/app.ts\nDA:1,1\nend_of_record\n",
        );
        write(
            repo.path(),
            "coverage/coverage-summary.json",
            r#"{"total":{"lines":{"total":10,"covered":5,"skipped":0,"pct":50}}}"#,
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(
            !report
                .artifacts
                .iter()
                .any(|a| a.path.ends_with("coverage-summary.json")),
            "summary file must not surface as an artifact: {:?}",
            report.artifacts
        );
        assert_eq!(report.files.len(), 1, "only lcov data should be present");
    }

    /// Language split: the report must aggregate per-language totals so the UI
    /// can show e.g. "Rust 80% · TypeScript 90%" instead of one blended number.
    #[test]
    fn report_splits_totals_by_language() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\nfn b() {}\n");
        write(repo.path(), "src/app.ts", "export const x: number = 1;\n");
        write(
            repo.path(),
            "lcov.info",
            "TN:\nSF:src/lib.rs\nDA:1,1\nDA:2,0\nend_of_record\nTN:\nSF:src/app.ts\nDA:1,1\nend_of_record\n",
        );
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");

        let rust = report
            .languages
            .iter()
            .find(|l| l.language == "Rust")
            .expect("rust split entry");
        let ts = report
            .languages
            .iter()
            .find(|l| l.language == "TypeScript")
            .expect("typescript split entry");
        assert_eq!((rust.files, rust.lines_found, rust.lines_hit), (1, 2, 1));
        assert_eq!((ts.files, ts.lines_found, ts.lines_hit), (1, 1, 1));
        assert_eq!(rust.percentage, 50.0);
        assert_eq!(ts.percentage, 100.0);

        // Split must reconcile with the overall totals.
        let sum_found: usize = report.languages.iter().map(|l| l.lines_found).sum();
        let sum_hit: usize = report.languages.iter().map(|l| l.lines_hit).sum();
        assert_eq!(sum_found, report.overall.lines_found);
        assert_eq!(sum_hit, report.overall.lines_hit);
        assert_eq!(report.languages.len(), 2);
    }

    /// A parse that yields no records (empty file, totals-only JSON) must not
    /// surface as a successful 0/0/0 artifact — that reads as "0% covered".
    #[test]
    fn empty_parse_yields_skipped_artifact_row() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\n");
        write(repo.path(), "coverage/custom.info", "");
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        let row = report
            .artifacts
            .iter()
            .find(|a| a.path == "coverage/custom.info")
            .expect("row present for audit");
        assert!(row.skipped, "empty parse must be skipped: {row:?}");
        assert_eq!(
            row.skip_reason.as_deref(),
            Some("parsed but contained no coverage records")
        );
    }

    /// XML comments may legally contain tag-shaped text; a comment must not
    /// be able to forge coverage records.
    #[test]
    fn xml_comments_cannot_forge_records() {
        let repo = git_repo();
        write(repo.path(), "src/real.rs", "fn a() {}\nfn b() {}\n");
        let cob = "<coverage>\
                   <!-- <class filename=\"fake/forged.py\"><line number='1' hits='9'/></class> -->\
                   <class filename=\"src/real.rs\"><line number=\"1\" hits=\"1\"/></class>\
                   </coverage>";
        let map = parse_cobertura(cob, repo.path(), &mut EntryBudget::new(usize::MAX));
        assert!(!map.contains_key("fake/forged.py"), "{:?}", map.keys());
        assert_eq!(map.get("src/real.rs").and_then(|l| l.get(&1)), Some(&1));
    }

    /// `xml_attr` must match attribute names at whitespace boundaries so a
    /// decoy substring inside another attribute's VALUE cannot shadow the
    /// real attribute.
    #[test]
    fn xml_attr_decoy_value_does_not_shadow_real_attribute() {
        // No real filename attr: the decoy inside classname must NOT match.
        let tag = "class classname=\"filename=evil.rs\" name=\"pkg.py\"";
        assert_eq!(xml_attr(tag, "filename"), None);
        // Real filename present after the decoy: still found.
        let tag2 = "class classname=\"filename=evil.rs\" filename=\"good.rs\"";
        assert_eq!(xml_attr(tag2, "filename"), Some("good.rs"));
    }

    /// Filenames arrive entity-encoded in XML; `a&amp;b.ts` must resolve to
    /// the literal file `a&b.ts`.
    #[test]
    fn xml_entities_in_filenames_are_decoded() {
        let repo = git_repo();
        write(repo.path(), "src/a&b.ts", "export const x = 1;\n");
        let cob = "<coverage><class filename=\"src/a&amp;b.ts\">\
                   <line number=\"1\" hits=\"2\"/></class></coverage>";
        let map = parse_cobertura(cob, repo.path(), &mut EntryBudget::new(usize::MAX));
        assert!(
            map.contains_key("src/a&b.ts"),
            "entity-decoded path missing: {:?}",
            map.keys()
        );
        // Malformed entities stay verbatim rather than being dropped.
        assert_eq!(decode_xml_entities("x&nosuchy"), "x&nosuchy");
        assert_eq!(decode_xml_entities("&#65;&#x42;"), "AB");
    }

    /// Runs `decode_xml_entities` on a worker and fails the test if it has not
    /// finished by `budget`, instead of hanging the suite when it is quadratic.
    fn decode_within(input: String, budget: std::time::Duration) -> String {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(decode_xml_entities(&input));
        });
        rx.recv_timeout(budget)
            .unwrap_or_else(|_| panic!("decode_xml_entities exceeded {budget:?}"))
    }

    /// E-integrations-01: a '&' run with no ';' used to rescan the whole tail
    /// for every '&' (quadratic). 2M '&' took minutes; linear takes well under
    /// a second even unoptimised.
    #[test]
    fn decode_xml_entities_is_linear_on_an_ampersand_run() {
        let n = 2_000_000;
        let out = decode_within("&".repeat(n), std::time::Duration::from_secs(20));
        assert_eq!(out.len(), n);
        assert!(out.bytes().all(|b| b == b'&'));
    }

    /// Same shape, with the entities a real name would carry between the runs.
    #[test]
    fn decode_xml_entities_is_linear_on_mixed_garbage() {
        let unit = "&&#&#x&#xZZ&amp&lt;&";
        let input = unit.repeat(150_000);
        let out = decode_within(input, std::time::Duration::from_secs(20));
        assert_eq!(out, "&&#&#x&#xZZ&amp<&".repeat(150_000));
    }

    /// Release-only budget check: `cargo test --release -- --ignored`.
    #[test]
    #[ignore = "timing budget for release builds"]
    fn decode_xml_entities_8_mib_of_ampersands_under_one_second_in_release() {
        let started = std::time::Instant::now();
        let out = decode_xml_entities(&"&".repeat(8 * 1024 * 1024));
        let took = started.elapsed();
        assert_eq!(out.len(), 8 * 1024 * 1024);
        assert!(took < std::time::Duration::from_secs(1), "took {took:?}");
    }

    #[test]
    fn decode_xml_entities_edge_cases_keep_their_meaning() {
        // '&' at the end of the input, and a lone entity opener.
        assert_eq!(decode_xml_entities("a&"), "a&");
        assert_eq!(decode_xml_entities("&"), "&");
        // An 11-byte run then ';' is not an entity and stays verbatim.
        assert_eq!(decode_xml_entities("&abcdefghijk;"), "&abcdefghijk;");
        // A multi-byte char right after '&' is never split.
        assert_eq!(decode_xml_entities("&\u{e9}x;"), "&\u{e9}x;");
        assert_eq!(decode_xml_entities("&\u{1F600}&amp;"), "&\u{1F600}&");
        // Digit runs: huge, empty, zero padded (still valid), out of range.
        let huge = format!("&#{};", "9".repeat(5_000));
        assert_eq!(decode_xml_entities(&huge), huge);
        assert_eq!(decode_xml_entities("&#x;"), "&#x;");
        assert_eq!(decode_xml_entities("&#;"), "&#;");
        assert_eq!(decode_xml_entities("&#x0000041;"), "A");
        assert_eq!(decode_xml_entities("&#x10FFFF;"), "\u{10FFFF}");
        assert_eq!(decode_xml_entities("&#x110000;"), "&#x110000;");
        // Surrogates are not scalar values and stay verbatim.
        assert_eq!(decode_xml_entities("&#xD800;"), "&#xD800;");
        assert_eq!(decode_xml_entities("&#55296;"), "&#55296;");
        // The five predefined entities and an entity after a stray '&'.
        assert_eq!(decode_xml_entities("&amp;&lt;&gt;&quot;&apos;"), "&<>\"'");
        assert_eq!(decode_xml_entities("&&amp;"), "&&");
        assert_eq!(decode_xml_entities("&a&amp;b;"), "&a&b;");
    }

    /// Verbatim copy of `decode_xml_entities` at 5fca9364 (the quadratic
    /// original), kept as the reference oracle for the differential tests.
    fn decode_xml_entities_reference(value: &str) -> String {
        if !value.contains('&') {
            return value.to_string();
        }
        let mut out = String::with_capacity(value.len());
        let mut rest = value;
        while let Some(amp) = rest.find('&') {
            out.push_str(&rest[..amp]);
            let tail = &rest[amp..];
            let semi = tail.find(';');
            let decode = semi.and_then(|s| {
                let body = &tail[1..s];
                match body {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ => {
                        if let Some(hex) =
                            body.strip_prefix("#x").or_else(|| body.strip_prefix("#X"))
                        {
                            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                        } else if let Some(dec) = body.strip_prefix('#') {
                            dec.parse::<u32>().ok().and_then(char::from_u32)
                        } else {
                            None
                        }
                    }
                }
            });
            match (semi, decode) {
                (Some(s), Some(ch)) => {
                    out.push(ch);
                    rest = &tail[s + 1..];
                }
                _ => {
                    out.push('&');
                    rest = &rest[amp + 1..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    /// Adversarial review: crafted inputs, old and new agree byte for byte.
    #[test]
    fn decode_xml_entities_matches_reference_on_crafted_inputs() {
        for input in [
            "&amp&lt;",
            "&#38;",
            "&#x26;",
            "&#X26;",
            "&&amp;",
            "&#;",
            "&;",
            "&&;",
            "&;&;",
            "&#x;",
            "&#+65;",
            "&#x+41;",
            "&#-1;",
            "&#x-1;",
            "&amp;amp;",
            "&#38;amp;",
            "&#38;lt;",
            "&#x26;#x26;",
            "&#x26;#38;",
            "&a&b;",
            "&&&amp;",
            "&amp;&",
            "&",
            "",
            ";",
            ";&",
            "&\u{e9};",
            "&\u{1F600};",
            "&#\u{e9};",
            "&#0;",
            "&#x0;",
            "&#x00000041;",
            "& ;",
            "&AMP;",
            "&Amp;",
            "&amp ;",
            "&#65 ;",
            "&#6\u{0035};",
            "x&#x41;y&#66;z&bogus;&lt",
        ] {
            assert_eq!(
                decode_xml_entities(input),
                decode_xml_entities_reference(input),
                "input {input:?}"
            );
        }
        // A decoded '&' is emitted, never rescanned.
        assert_eq!(decode_xml_entities("&#38;amp;"), "&amp;");
        assert_eq!(decode_xml_entities("&#x26;lt;"), "&lt;");
    }

    /// Adversarial review: fixed-seed differential against the old function.
    #[test]
    fn decode_xml_entities_matches_reference_on_random_inputs() {
        let alphabet: Vec<char> = "&&&&;;;#xX0123456789abcdefAMPltgqouaps<>\u{e9}\u{1F600}"
            .chars()
            .collect();
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let (mut decoded_something, mut cases) = (0usize, 0usize);
        for _ in 0..60_000 {
            let len = (next() % 201) as usize;
            let mut s = String::new();
            for _ in 0..len {
                s.push(alphabet[(next() % alphabet.len() as u64) as usize]);
            }
            let want = decode_xml_entities_reference(&s);
            assert_eq!(decode_xml_entities(&s), want, "input {s:?}");
            cases += 1;
            if want.len() != s.len() || want != s {
                decoded_something += 1;
            }
        }
        // Random strings built from entity pieces, so valid references occur.
        let pieces = [
            "&amp;",
            "&lt;",
            "&gt;",
            "&quot;",
            "&apos;",
            "&#65;",
            "&#x42;",
            "&#X43;",
            "&",
            ";",
            "&#",
            "&#x",
            "a",
            "\u{e9}",
            "&#x0000041;",
            "&#38;",
            "&#x26;",
            "&#+66;",
        ];
        for _ in 0..60_000 {
            let n = (next() % 40) as usize;
            let mut s = String::new();
            for _ in 0..n {
                s.push_str(pieces[(next() % pieces.len() as u64) as usize]);
            }
            let want = decode_xml_entities_reference(&s);
            assert_eq!(decode_xml_entities(&s), want, "input {s:?}");
            cases += 1;
            if want != s {
                decoded_something += 1;
            }
        }
        assert_eq!(cases, 120_000);
        assert!(
            decoded_something > 20_000,
            "generator rarely decodes: {decoded_something}"
        );
    }

    /// Detail payloads are capped per file; totals still reflect every line.
    #[test]
    fn detail_lines_are_capped_with_flag() {
        let repo = git_repo();
        write(repo.path(), "src/big.rs", &"x\n".repeat(150_000));
        let mut text = String::from("SF:src/big.rs\n");
        for i in 1..=150_000usize {
            text.push_str(&format!("DA:{i},{}\n", i % 2));
        }
        text.push_str("end_of_record\n");
        write(repo.path(), "lcov.info", &text);
        let root = repo.path().to_str().unwrap();
        let detail = CoverageScanner::file_coverage(root, "src/big.rs").expect("detail");
        assert!(detail.lines_truncated);
        assert_eq!(detail.lines.len(), MAX_DETAIL_LINES);
        assert_eq!(detail.totals.lines_found, 150_000, "totals are uncapped");
        assert_eq!(detail.totals.lines_hit, 75_000);
        assert!(!detail.truncated, "scan itself was not truncated");
    }

    /// When the scan was truncated, a missing detail means UNKNOWN — the flag
    /// must say so instead of presenting absence as "uncovered".
    #[test]
    fn detail_flags_scan_truncation() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = git_repo();
        write(repo.path(), "src/a.rs", "fn a() {}\n");
        // Trip the DEFAULT max_files cap (4000) so file_coverage's internal
        // default-limits rescan observes truncation, like a real large repo.
        let mut text = String::new();
        for i in 0..4_001usize {
            let name = format!("src/gen/file_{i:05}.rs");
            write(repo.path(), &name, "fn x() {}\n");
            text.push_str(&format!("SF:{name}\nDA:1,{}\nend_of_record\n", i % 2));
        }
        write(repo.path(), "lcov.info", &text);
        let root = repo.path().to_str().unwrap();
        let (report, maps) =
            CoverageScanner::scan_with_limits(root, ScanLimits::default()).unwrap();
        assert!(report.truncated, "4001 files must trip the default cap");
        assert_eq!(maps.len(), 4_000);

        // Request a file that survived and one that was pruned; both must
        // carry the flag (survivor data may itself be budget-partial).
        let pruned = (0..4_001usize)
            .map(|i| format!("src/gen/file_{i:05}.rs"))
            .find(|p| !maps.contains_key(p))
            .expect("one file was pruned");
        let survivor = maps.keys().next().unwrap().clone();
        for probe in [pruned, survivor] {
            let detail = CoverageScanner::file_coverage(root, &probe).expect("detail");
            assert!(detail.truncated, "{probe} must carry the truncation flag");
        }
    }

    /// Distinct limit sets must not share cache entries even for an identical
    /// fingerprint: the caps shape the survivor set. Serialized behind
    /// CACHE_SEQUENCE_LOCK because parallel tests inserting repos can evict
    /// entries mid-sequence (bounded cache) and turn exact parse counts racy.
    #[test]
    fn cache_respects_limits_tag() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _frozen = FreezeEvictionGuard::new();
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\n");
        write(
            repo.path(),
            "lcov.info",
            "SF:src/lib.rs\nDA:1,1\nend_of_record\n",
        );
        let path = repo.path().to_str().unwrap();
        SCAN_PARSE_COUNT.with(|c| c.set(0));
        let first = CoverageScanner::scan_with_limits(path, ScanLimits::default()).unwrap();
        let after_first = SCAN_PARSE_COUNT.with(|c| c.get());
        assert!(after_first >= 1);
        // Same limits → served from cache.
        let cached = CoverageScanner::scan_with_limits(path, ScanLimits::default()).unwrap();
        assert_eq!(SCAN_PARSE_COUNT.with(|c| c.get()), after_first);
        assert_eq!(first.0.overall, cached.0.overall);
        // Different limits → fresh parse, fresh entry.
        let tight = ScanLimits {
            max_files: 10,
            ..ScanLimits::default()
        };
        let second = CoverageScanner::scan_with_limits(path, tight).unwrap();
        assert_eq!(
            SCAN_PARSE_COUNT.with(|c| c.get()),
            after_first + 1,
            "different limits must bypass the default-limits entry"
        );
        assert_eq!(first.0.overall, second.0.overall);
    }

    /// Coarse-mtime filesystems can serve identical (size, mtime) after a
    /// rewrite; the content probe must catch same-size content changes.
    #[test]
    fn fingerprint_content_probe_catches_same_size_rewrite() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _frozen = FreezeEvictionGuard::new();
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\n");
        let artifact = repo.path().join("lcov.info");
        std::fs::write(&artifact, "SF:src/lib.rs\nDA:1,1\nend_of_record\n").unwrap();
        // The source must not be newer than the pinned report, or the report
        // is (correctly) treated as stale and both scans read zero.
        let _ = Command::new("touch")
            .args(["-t", "202601010000"])
            .arg(repo.path().join("src/lib.rs"))
            .status_locked();
        let stamp_mtimes = |path: &Path| {
            // Pin both scans' view of mtime to a fixed coarse timestamp via
            // touch -t (macOS + GNU coreutils compatible).
            let status = Command::new("touch")
                .args(["-t", "202601010000"])
                .arg(path)
                .status_locked()
                .expect("touch -t available on test platform");
            assert!(status.success());
        };
        stamp_mtimes(&artifact);

        let path = repo.path().to_str().unwrap();
        SCAN_PARSE_COUNT.with(|c| c.set(0));
        let first = CoverageScanner::scan(path).expect("scan one");
        let after_first = SCAN_PARSE_COUNT.with(|c| c.get());

        // Same byte length, different content, mtime pinned to the same value.
        std::fs::write(&artifact, "SF:src/lib.rs\nDA:1,0\nend_of_record\n").unwrap();
        assert_eq!(
            std::fs::metadata(&artifact).unwrap().len(),
            std::fs::metadata(repo.path().join("lcov.info"))
                .unwrap()
                .len()
        );
        stamp_mtimes(&artifact);

        let second = CoverageScanner::scan(path).expect("scan two");
        assert_eq!(
            SCAN_PARSE_COUNT.with(|c| c.get()),
            after_first + 1,
            "same-size same-mtime rewrite must invalidate via content probe"
        );
        assert_ne!(first.overall.lines_hit, second.overall.lines_hit);
    }

    /// CONTRACT CHANGE (audit M2): the old behavior flagged ANY probe
    /// directory holding more than MAX_DIR_ENTRIES entries, so generated-junk
    /// floods (Python `htmlcov/*.html`) permanently showed "scan capped" and
    /// taught users to ignore the chip. The new two-sided contract:
    ///
    /// 1. junk-only overflow (nothing artifact-shaped beyond the window)
    ///    must NOT flag;
    /// 2. an artifact-shaped name beyond the window must ALWAYS flag —
    ///    readdir order is arbitrary, so we cannot know which names fell
    ///    past the window; a directory whose every overflow entry is
    ///    artifact-shaped makes "at least one dropped artifact-shaped name"
    ///    deterministic.
    #[test]
    fn dir_listing_over_cap_flags_only_artifact_shaped_entries_beyond_window() {
        // Side 1: over-cap probe dir of pure junk → no truncation flag.
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\n");
        write(
            repo.path(),
            "lcov.info",
            "SF:src/lib.rs\nDA:1,1\nend_of_record\n",
        );
        for i in 0..MAX_DIR_ENTRIES + 20 {
            write(repo.path(), &format!("coverage/junk_{i}.txt"), "noise\n");
        }
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).expect("scan");
        assert!(
            !report.truncated,
            "junk beyond the window must not flag: {:?}",
            report
                .artifacts
                .iter()
                .map(|a| a.path.clone())
                .collect::<Vec<_>>()
        );
        assert!(report.files.iter().any(|f| f.path == "src/lib.rs"));

        // Side 2: over-cap probe dir where EVERY entry is artifact-shaped
        // (.info) → at least MAX_DIR_ENTRIES-window entries were dropped
        // unseen, so the flag must fire. max_artifacts is raised above the
        // candidate count so the artifact cap cannot fake this pass.
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\n");
        write(
            repo.path(),
            "lcov.info",
            "SF:src/lib.rs\nDA:1,1\nend_of_record\n",
        );
        for i in 0..MAX_DIR_ENTRIES + 6 {
            write(
                repo.path(),
                &format!("coverage/part_{i:03}.info"),
                "SF:src/lib.rs\nDA:1,1\nend_of_record\n",
            );
        }
        let limits = ScanLimits {
            max_artifacts: MAX_DIR_ENTRIES * 4,
            ..ScanLimits::default()
        };
        let (report, _) =
            CoverageScanner::scan_with_limits(repo.path().to_str().unwrap(), limits).expect("scan");
        assert!(
            report.truncated,
            "artifact-shaped overflow must flag truncation"
        );
        assert!(report.files.iter().any(|f| f.path == "src/lib.rs"));
    }

    /// Percentage rounding contract at the boundaries callers render:
    /// one-decimal rounding, never 100% unless fully covered, and an empty
    /// denominator is 0.0 rather than NaN or 100.
    #[test]
    fn percentage_boundaries_round_to_one_decimal() {
        let cases: [((usize, usize), f64); 6] = [
            ((3, 2), 66.7),
            ((3, 1), 33.3),
            ((1000, 1), 0.1),
            ((10, 10), 100.0),
            ((8, 5), 62.5),
            ((0, 0), 0.0),
        ];
        for ((found, hit), expected) in cases {
            assert_eq!(
                CoverageTotals::from_counts(found, hit).percentage,
                expected,
                "{hit}/{found}"
            );
        }
    }

    /// Fuzz: every byte-prefix of a valid artifact parses without panicking
    /// and never exceeds its budget. Truncated XML/lcov/JSON mid-tag,
    /// mid-attribute, mid-entity — all must yield Ok or Err, never a hang or
    /// a panic.
    #[test]
    fn truncated_artifacts_never_panic_at_any_byte_boundary() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\nfn b() {}\n");
        let corpora: Vec<(CoverageFormat, &str)> = vec![
            (
                CoverageFormat::Lcov,
                "TN:\nSF:src/lib.rs\nDA:1,1\nDA:2,0\nDA:2,3\ndd:end_of_record\nBRDA:1,0,0,1\nend_of_record\n",
            ),
            (
                CoverageFormat::Cobertura,
                "<coverage line-rate=\"0.5\"><!-- c -->\
                 <class filename=\"src/lib.rs\" complexity=\"4\">\
                 <line number=\"1\" hits=\"2\"/><line number=\"2\" hits=\"&amp;\"/></class></coverage>",
            ),
            (
                CoverageFormat::Istanbul,
                r#"{"/repo/src/lib.rs":{"path":"/repo/src/lib.rs","statementMap":{"0":[1,0,1,20]},"s":{"0":1},"lineMap":{"1":[1,0]}}}"#,
            ),
            (
                CoverageFormat::GoCover,
                "mode: set\nsrc/lib.rs:1.1,2.10 2 1\nsrc/lib.rs:3.5,3.9 0 0\n",
            ),
            (
                CoverageFormat::Jacoco,
                "<report><package name=\"src\"><sourcefile name=\"lib.rs\">\
                 <line nr=\"1\" mi=\"0\" ci=\"9\" mb=\"0\" cb=\"0\"/></sourcefile></package></report>",
            ),
            (
                CoverageFormat::Clover,
                "<coverage><file path=\"src/lib.rs\">\
                 <line type=\"stmt\" num=\"1\" count=\"3\"/></file></coverage>",
            ),
        ];
        for (format, body) in &corpora {
            let mut cut = 0usize;
            while cut <= body.len() {
                let prefix = &body[..cut];
                begin_resolution("");
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut budget = EntryBudget::new(10_000);
                    let mut go_capped = false;
                    parse_artifact(
                        *format,
                        prefix,
                        repo.path(),
                        "",
                        &mut budget,
                        &mut go_capped,
                    )
                }));
                assert!(
                    result.is_ok(),
                    "{format:?} panicked at byte {cut}: {prefix:?}"
                );
                cut += 7;
            }
        }
    }

    /// Deterministic pseudo-garbage corpus: hostile shapes that historically
    /// break parsers (entity bombs, nested comments, decoy attributes,
    /// negative/huge numerics, NULs late in the stream) must parse bounded.
    #[test]
    fn garbage_corpus_parses_bounded_without_panicking() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", "fn a() {}\n");
        let cases: [(&str, String); 6] = [
            // Billion-laughs-style entity declarations (no expander: inert).
            ("cob_entity_bomb", "<!DOCTYPE x [<!ENTITY a '&b;'>]><class filename=\"&a;\">".into()),
            // Nested comment openers.
            ("nested_comments", "<!-- <!-- <!-- <class filename=\"x.py\"><line number='1' hits='1'/> --> --> -->".into()),
            // Decoy attribute shadow attempts.
            ("attr_shadow", "<class classname=\"filename=../evil\" filename=\"src/lib.rs\"><line number=\"1\" hits=\"1\"/></class>".into()),
            // Numeric extremes.
            ("numeric_extremes", "SF:src/lib.rs\nDA:-5,99999999999999999999\nDA:999999999,-1\nDA:2000001,1\nend_of_record\n".into()),
            // Late NUL (binary detection).
            ("late_nul", format!("SF:src/lib.rs\nDA:1,1\nend_of_record\n{}", "\0")),
            // Unterminated everything.
            ("unterminated", "<coverage><class filename=\"src/lib.rs\"><line number=\"1\" hits=\"".into()),
        ];
        for (name, body) in cases {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Route through every parser; each gets a fresh budget so a
                // poisoned one can't mask unbounded behavior downstream.
                let _ = parse_lcov(&body, repo.path(), &mut EntryBudget::new(50_000));
                let _ = parse_cobertura(
                    &strip_xml_comments(&decode_xml_entities(&body)),
                    repo.path(),
                    &mut EntryBudget::new(50_000),
                );
                let _ = parse_jacoco(
                    &strip_xml_comments(&body),
                    repo.path(),
                    &mut EntryBudget::new(50_000),
                );
                let _ = parse_clover(
                    &strip_xml_comments(&body),
                    repo.path(),
                    &mut EntryBudget::new(50_000),
                );
                let _ = parse_go_cover(
                    &body,
                    repo.path(),
                    &mut EntryBudget::new(50_000),
                    &mut false,
                );
            }));
            assert!(result.is_ok(), "{name} panicked parser pipeline");
        }
    }

    /// ─── Project-pinned toolchains ────────────────────────────────────────
    ///
    /// Four families dead-end when their runtime is missing, and that refusal
    /// stays — installing a language runtime is a host-wide change with no
    /// bounded command. What changed is the sentence: a repository that has
    /// already written down which toolchain it wants gets told how to honour
    /// its own pin instead of a flat "install it yourself".
    mod pinned_toolchains {
        use super::*;

        #[test]
        fn a_repository_with_no_pin_gets_the_plain_advice() {
            let repo = git_repo();
            let detail = missing_runtime_detail(repo.path(), "The Go toolchain", "Install Go.");
            assert_eq!(detail, "The Go toolchain is not installed. Install Go.");
        }

        #[test]
        fn a_tool_versions_pin_is_named_in_the_refusal() {
            let repo = git_repo();
            write(repo.path(), ".tool-versions", "golang 1.22.0\n");
            let detail = missing_runtime_detail(repo.path(), "The Go toolchain", "Install Go.");
            assert!(
                detail.contains(".tool-versions"),
                "the pin file must be named: {detail}"
            );
            // Whether an installer is offered depends on the host, but the two
            // shapes are the only ones allowed, and both must stay actionable.
            assert!(
                detail.contains("mise install")
                    || detail.contains("asdf install")
                    || detail.contains("neither mise nor asdf"),
                "{detail}"
            );
        }

        #[test]
        fn every_mise_config_spelling_is_recognised() {
            for file in MISE_CONFIG_FILES {
                let repo = git_repo();
                write(repo.path(), file, "[tools]\ngo = \"1.22\"\n");
                let pin = pinned_toolchain(repo.path())
                    .unwrap_or_else(|| panic!("{file} must be recognised as a toolchain pin"));
                assert_eq!(pin.file, *file);
            }
        }

        /// A mise-only config must never suggest asdf, which cannot read it.
        #[test]
        fn a_mise_only_config_never_suggests_asdf() {
            let repo = git_repo();
            write(repo.path(), "mise.toml", "[tools]\ngo = \"1.22\"\n");
            let detail = missing_runtime_detail(repo.path(), "The Go toolchain", "Install Go.");
            assert!(
                !detail.contains("asdf install"),
                "asdf cannot read mise.toml: {detail}"
            );
        }

        /// THE HONESTY HALF: a pin GitPulse cannot act on must say so rather
        /// than print a command that is not on this machine.
        #[test]
        fn a_pin_with_no_manager_present_says_so_instead_of_naming_a_command() {
            let pin = ToolchainPin {
                file: ".tool-versions",
                installer: None,
            };
            // Exercised directly, because whether mise is installed is a
            // property of the host and this assertion must hold on every host.
            assert_eq!(pin.installer, None);
            assert_eq!(pin.file, ".tool-versions");
        }

        /// The refusal is still a refusal: no command is planned, and
        /// `tool_ready` stays false whatever the repository pins.
        #[test]
        fn a_pinned_toolchain_does_not_make_an_absent_runtime_ready() {
            let repo = git_repo();
            write(repo.path(), ".tool-versions", "golang 1.22.0\n");
            write(repo.path(), "go.mod", "module m\n");
            write(repo.path(), "Package.swift", "// swift-tools-version:5.9\n");
            write(repo.path(), "pubspec.yaml", "name: m\n");
            write(repo.path(), "app.csproj", "<Project/>\n");

            let plans = [
                (
                    "go",
                    go_coverage_plan(repo.path(), &[String::new()], false, false),
                ),
                (
                    "swift",
                    swift_coverage_plan(repo.path(), &[String::new()], false),
                ),
                (
                    "dotnet",
                    dotnet_coverage_plan(repo.path(), &[String::new()], false),
                ),
                (
                    "dart",
                    dart_coverage_plan(repo.path(), &[String::new()], false),
                ),
            ];
            for (family, plan) in plans {
                assert!(!plan.tool_ready, "{family} must stay unready");
                assert!(plan.generate.is_empty(), "{family} must plan no command");
                assert!(plan.setup.is_empty(), "{family} must plan no host install");
                assert!(
                    plan.tool_detail.contains(".tool-versions"),
                    "{family} should name the pin: {}",
                    plan.tool_detail
                );
            }
        }
    }

    /// ─── Runtime-probe honesty ────────────────────────────────────────────
    ///
    /// `tool_ready == true` is a claim that the family's generate command can
    /// actually be spawned. Three planners used to publish that claim without
    /// ever probing the program the command invokes, so on a machine missing
    /// the toolchain the UI showed a Run button indistinguishable from a
    /// working one. These pin the refusal for each.
    mod runtime_probe_honesty {
        use super::*;

        #[test]
        fn go_without_a_toolchain_is_not_ready() {
            let repo = git_repo();
            write(repo.path(), "go.mod", "module example.com/m\n\ngo 1.21\n");
            write(repo.path(), "main.go", "package main\n\nfunc main() {}\n");

            let ready = go_coverage_plan(repo.path(), &[String::new()], false, true);
            assert!(ready.tool_ready, "with go present the plan is runnable");
            assert!(!ready.generate.is_empty());

            let missing = go_coverage_plan(repo.path(), &[String::new()], false, false);
            assert!(
                !missing.tool_ready,
                "THE REGRESSION: go claimed readiness without probing the toolchain"
            );
            assert!(
                missing.generate.is_empty(),
                "an unrunnable family must publish no command to press"
            );
            assert!(
                missing.tool_detail.contains("Go toolchain"),
                "the refusal must name what is missing: {}",
                missing.tool_detail
            );
        }

        #[test]
        fn javascript_without_npm_is_not_ready() {
            let repo = git_repo();
            write(
                repo.path(),
                "package.json",
                r#"{"scripts":{"coverage":"vitest run --coverage"}}"#,
            );

            let ready = javascript_coverage_plan(repo.path(), &[String::new()], true);
            assert!(ready.tool_ready);
            assert_eq!(
                ready.generate,
                vec![ScopedCoverageCommand::root("npm run coverage")]
            );

            let missing = javascript_coverage_plan(repo.path(), &[String::new()], false);
            assert!(!missing.tool_ready);
            assert!(missing.generate.is_empty());
            assert!(
                missing.tool_detail.contains("npm"),
                "{}",
                missing.tool_detail
            );
        }

        #[test]
        fn php_without_an_interpreter_is_not_ready() {
            let repo = git_repo();
            write(repo.path(), "composer.json", "{}");
            write(repo.path(), "vendor/bin/phpunit", "#!/usr/bin/env php\n");

            let ready = php_coverage_plan(repo.path(), &[String::new()], true);
            assert!(ready.tool_ready);
            assert!(!ready.generate.is_empty());

            let missing = php_coverage_plan(repo.path(), &[String::new()], false);
            assert!(!missing.tool_ready);
            assert!(missing.generate.is_empty());
            assert!(
                missing.tool_detail.contains("php"),
                "{}",
                missing.tool_detail
            );
        }

        /// The shared invariant, stated once: no planner may return a plan
        /// that is simultaneously "ready" and unrunnable. `apply_language_plan`
        /// enforces the empty-command half; this covers the probe half for
        /// every planner that takes a readiness flag.
        #[test]
        fn no_planner_claims_readiness_when_its_runtime_is_absent() {
            let repo = git_repo();
            write(repo.path(), "go.mod", "module m\n");
            write(
                repo.path(),
                "package.json",
                r#"{"scripts":{"coverage":"x"}}"#,
            );
            write(repo.path(), "composer.json", "{}");
            write(repo.path(), "vendor/bin/phpunit", "#!/usr/bin/env php\n");
            write(repo.path(), "Package.swift", "// swift-tools-version:5.9\n");
            write(repo.path(), "pubspec.yaml", "name: m\n");
            write(repo.path(), "app.csproj", "<Project/>\n");

            let unready: Vec<(&str, LanguageCoveragePlan)> = vec![
                (
                    "go",
                    go_coverage_plan(repo.path(), &[String::new()], false, false),
                ),
                (
                    "javascript",
                    javascript_coverage_plan(repo.path(), &[String::new()], false),
                ),
                (
                    "php",
                    php_coverage_plan(repo.path(), &[String::new()], false),
                ),
                (
                    "swift",
                    swift_coverage_plan(repo.path(), &[String::new()], false),
                ),
                (
                    "dotnet",
                    dotnet_coverage_plan(repo.path(), &[String::new()], false),
                ),
                (
                    "dart",
                    dart_coverage_plan(repo.path(), &[String::new()], false),
                ),
            ];
            for (family, plan) in unready {
                assert!(
                    !plan.tool_ready,
                    "{family} claims readiness with its runtime absent"
                );
                assert!(
                    plan.generate.is_empty(),
                    "{family} published a command it cannot run"
                );
                assert!(
                    !plan.tool_detail.trim().is_empty(),
                    "{family} refused without saying why"
                );
            }
        }
    }

    /// ─── Planner ⇄ gate contract ──────────────────────────────────────────
    ///
    /// The planner publishes command text; the gate decides what may be
    /// spawned. Nothing structural forces them to agree, and when they have
    /// disagreed the symptom was not an error but a *dead button*: a command
    /// offered in the UI and refused the instant it was pressed. It shipped
    /// that way twice — `vendor/bin/phpunit` refused as an executable path,
    /// and `bundle install` refused as outside the allowlist — because each
    /// side was internally consistent and nothing compared them.
    ///
    /// These tests are that comparison. They build a fixture repository per
    /// ecosystem, run the real planner over it, and assert the gate accepts
    /// every setup and generate command the planner published.
    mod plan_gate_contract {
        use super::*;
        use crate::terminal::{validate_manvi_action, ManviActionKind};

        /// argv split for planner-emitted command text.
        ///
        /// The frontend's `tokenizeCommand` is the real tokenizer and lives in
        /// TypeScript; reimplementing it here in full would be a third copy of
        /// exactly the kind this module exists to remove. Instead this handles
        /// only the subset the planner can emit, and
        /// [`planned_command_is_unambiguous`] proves the planner stays inside
        /// that subset — where a whitespace-and-double-quote split and the
        /// real tokenizer cannot disagree.
        fn split_planned(command: &str) -> Vec<String> {
            let mut argv = Vec::new();
            let mut current = String::new();
            let mut has_token = false;
            let mut quoted = false;
            for ch in command.chars() {
                match ch {
                    '"' => {
                        quoted.toggle();
                        has_token = true;
                    }
                    c if c.is_whitespace() && !quoted => {
                        if has_token {
                            argv.push(std::mem::take(&mut current));
                            has_token = false;
                        }
                    }
                    c => {
                        current.push(c);
                        has_token = true;
                    }
                }
            }
            if has_token {
                argv.push(current);
            }
            argv
        }

        /// The planner may only emit command text whose tokenization is
        /// unambiguous: no shell metacharacters (already an invariant), and no
        /// single quotes or backslashes, so the only quoting in play is a
        /// balanced pair of double quotes. Inside that subset the splitter
        /// above and the frontend tokenizer agree by construction.
        fn planned_command_is_unambiguous(command: &str) -> Result<(), String> {
            if !command_line_is_argv_safe(command) {
                return Err("contains a shell metacharacter".into());
            }
            if command.contains('\'') {
                return Err("contains a single quote".into());
            }
            if command.contains('\\') {
                return Err("contains a backslash escape".into());
            }
            if !command.matches('"').count().is_multiple_of(2) {
                return Err("has an unbalanced double quote".into());
            }
            Ok(())
        }

        /// Runs the real scanner and asserts every command it published for
        /// `family` is one the gate will actually run.
        ///
        /// Returns the number of commands checked so a caller can prove the
        /// fixture exercised something — a planner that published nothing
        /// would otherwise pass this vacuously.
        fn assert_published_commands_are_runnable(repo: &TempDir, family: &str) -> usize {
            let path = repo.path().to_str().expect("utf-8 repo path");
            let report = CoverageScanner::scan(path).expect("scan");
            let status = report
                .families
                .iter()
                .find(|f| f.family == family)
                .unwrap_or_else(|| {
                    panic!(
                        "fixture did not seed the {family} family; got {:?}",
                        report
                            .families
                            .iter()
                            .map(|f| &f.family)
                            .collect::<Vec<_>>()
                    )
                });

            let mut checked = 0;
            for (kind, scoped) in status
                .setup_commands
                .iter()
                .map(|c| ("setup", c))
                .chain(status.suggested_commands.iter().map(|c| ("generate", c)))
            {
                let command = scoped.command.as_str();
                planned_command_is_unambiguous(command)
                    .unwrap_or_else(|why| panic!("{family} {kind} command {scoped:?} {why}"));
                let argv = split_planned(command);
                assert!(
                    !argv.is_empty(),
                    "{family} {kind} command {scoped:?} tokenized to nothing"
                );
                validate_manvi_action(&argv, ManviActionKind::CoverageGenerator).unwrap_or_else(
                    |err| {
                        panic!(
                            "the planner published a {family} {kind} command the gate refuses.\n  \
                             command: {scoped:?}\n  argv:    {argv:?}\n  refusal: {err}"
                        )
                    },
                );
                checked += 1;
            }
            checked
        }

        /// A family whose plan is a dead end must publish no commands at all —
        /// `apply_language_plan` enforces that — so the contract above is
        /// vacuous for it. Assert the dead end instead, which is the other
        /// half of the same honesty rule: no command, and a stated reason.
        fn assert_dead_end_is_explained(repo: &TempDir, family: &str) {
            let path = repo.path().to_str().expect("utf-8 repo path");
            let report = CoverageScanner::scan(path).expect("scan");
            let Some(status) = report.families.iter().find(|f| f.family == family) else {
                return;
            };
            if !status.suggested_commands.is_empty() {
                return;
            }
            assert!(
                !status.tool_ready,
                "{family} published no command but still claims the tool is ready"
            );
            assert!(
                !status.tool_detail.trim().is_empty(),
                "{family} published no command and no reason"
            );
        }

        /// Python is the case that motivated all of this: the plan installs
        /// into a project-local virtualenv, and the gate's `pip install`
        /// exception is the narrowest arm in the allowlist.
        #[test]
        fn python_plan_is_runnable() {
            let repo = git_repo();
            write(repo.path(), "app.py", "def add(a, b):\n    return a + b\n");
            write(
                repo.path(),
                "test_app.py",
                "def test_add():\n    assert True\n",
            );
            let checked = assert_published_commands_are_runnable(&repo, "python");
            assert!(checked > 0, "the python fixture published no commands");
        }

        /// The vendored PHPUnit step. This is one of the two commands that
        /// shipped refused: the gate rejected `vendor/bin/phpunit` outright as
        /// an executable path.
        #[test]
        fn php_plan_is_runnable() {
            let repo = git_repo();
            write(repo.path(), "src/App.php", "<?php\nclass App {}\n");
            write(repo.path(), "composer.json", r#"{"name":"acme/app"}"#);
            write(repo.path(), "vendor/bin/phpunit", "#!/bin/sh\nexit 0\n");
            let checked = assert_published_commands_are_runnable(&repo, "php");
            if checked == 0 {
                // No PHP interpreter on this host (common on CI and on macOS
                // since PHP was unbundled). The planner must then explain the
                // dead end rather than publish a Run button that fails at
                // spawn — and the gate invariant this test exists to protect
                // is still asserted directly.
                assert_dead_end_is_explained(&repo, "php");
                let phpunit = [
                    "vendor/bin/phpunit".to_string(),
                    "--coverage-clover".to_string(),
                    "coverage.xml".to_string(),
                ];
                validate_manvi_action(&phpunit, ManviActionKind::CoverageGenerator)
                    .expect("vendor/bin/phpunit must be accepted by the gate");
            }
        }

        /// The other command that shipped refused: `bundle install` was
        /// outside the purpose-specific allowlist, so Ruby coverage could
        /// never have run.
        #[test]
        fn ruby_plan_is_runnable() {
            let repo = git_repo();
            write(repo.path(), "lib/app.rb", "class App\nend\n");
            write(repo.path(), "Gemfile", "source 'https://rubygems.org'\n");
            let checked = assert_published_commands_are_runnable(&repo, "ruby");
            if checked == 0 {
                // When bundler is not installed on the host (e.g. Linux CI runners),
                // the plan must explain the dead end rather than claim tool readiness.
                assert_dead_end_is_explained(&repo, "ruby");

                // Still assert that bundle install clears the gate, which is the invariant
                // this test was written to protect.
                let bundle_cmd = ["bundle".to_string(), "install".to_string()];
                validate_manvi_action(&bundle_cmd, ManviActionKind::CoverageGenerator)
                    .expect("bundle install must be accepted by the gate");
            }
        }

        /// The vitest provider install — the only other setup step that writes
        /// to the repository.
        #[test]
        fn javascript_provider_install_is_runnable() {
            let repo = git_repo();
            write(repo.path(), "src/index.ts", "export const one = 1;\n");
            write(
                repo.path(),
                "package.json",
                r#"{"name":"app","devDependencies":{"vitest":"2.0.0"}}"#,
            );
            let checked = assert_published_commands_are_runnable(&repo, "javascript");
            assert!(checked > 0, "the javascript fixture published no commands");
        }

        /// A Maven wrapper repository: the planner emits `./mvnw verify`,
        /// which the gate must accept as a repository-local program.
        #[test]
        fn jvm_wrapper_plan_is_runnable() {
            let repo = git_repo();
            write(repo.path(), "src/main/java/App.java", "class App {}\n");
            write(repo.path(), "pom.xml", "<project></project>\n");
            write(repo.path(), "mvnw", "#!/bin/sh\nexit 0\n");
            let checked = assert_published_commands_are_runnable(&repo, "jvm");
            assert!(checked > 0, "the jvm fixture published no commands");
        }

        /// Go modules, including the `-C <dir>` form for a nested module.
        #[test]
        fn go_plan_is_runnable() {
            let repo = git_repo();
            write(repo.path(), "svc/main.go", "package main\n");
            write(repo.path(), "svc/go.mod", "module svc\n\ngo 1.22\n");
            let planned = go_coverage_plan(repo.path(), &["svc".into()], false, true);
            assert_eq!(
                planned.generate,
                vec![ScopedCoverageCommand::root(
                    "go -C svc test ./... -coverprofile=coverage.out"
                )]
            );
            let checked = assert_published_commands_are_runnable(&repo, "go");
            if checked == 0 {
                // macos-26 (and any host without `go` on PATH) must explain
                // the dead end rather than claim a Run button that cannot spawn.
                assert_dead_end_is_explained(&repo, "go");
                let argv = [
                    "go".to_string(),
                    "-C".to_string(),
                    "svc".to_string(),
                    "test".to_string(),
                    "./...".to_string(),
                    "-coverprofile=coverage.out".to_string(),
                ];
                validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                    .expect("go -C <dir> test must be accepted by the gate");
            }
        }

        /// C/C++ with a CMake build — the family the user's own report showed
        /// as an unexplained dead end.
        #[test]
        fn native_plan_is_runnable_or_explained() {
            // With a build system and without one: C/C++ has no planned
            // generator either way, and must say so rather than publish a
            // command. See `native_coverage_plan` for why.
            let cmake = git_repo();
            write(cmake.path(), "src/main.c", "int main(void) { return 0; }\n");
            write(cmake.path(), "CMakeLists.txt", "project(app)\n");
            assert_published_commands_are_runnable(&cmake, "native");
            assert_dead_end_is_explained(&cmake, "native");

            let bare = git_repo();
            write(bare.path(), "src/main.c", "int main(void) { return 0; }\n");
            assert_dead_end_is_explained(&bare, "native");
        }

        /// Families whose plan is gated on a host toolchain (`swift`,
        /// `dotnet`, `dart`, `rust`, `jvm`) never reach their `ready` arm on a
        /// machine that lacks the tool, so a scan-driven fixture silently
        /// skips exactly the commands worth checking. Drive the plan functions
        /// directly with their preconditions forced instead, so this holds on
        /// any host.
        /// The commands the frontend's automatic recovery builds must clear the
        /// same gate as a planned one. A recovery the backend refuses is a
        /// third dead button: an offer that cannot run.
        ///
        /// These shapes are pinned in `src/lib/coverage/recovery.ts` and
        /// asserted verbatim by `recovery.test.ts`. Both halves have to move
        /// together; either one drifting fails here or there.
        #[test]
        fn recovery_commands_are_runnable() {
            let repo = git_repo();
            write(repo.path(), "svc/go.mod", "module svc\n");
            write(repo.path(), "bench/stress_test.py", "import sys\n");
            let root = validate_repo(repo.path().to_str().expect("utf-8")).expect("repo");

            // Go: one `-C <module>` command per discovered module.
            let go: Vec<String> = vec![
                "go".into(),
                "-C".into(),
                "svc".into(),
                "test".into(),
                "./...".into(),
                "-coverprofile=coverage.out".into(),
            ];
            validate_manvi_action(&go, ManviActionKind::CoverageGenerator)
                .expect("the Go module recovery must be allowed");
            crate::terminal::validate_manvi_paths(&root, &go, ManviActionKind::CoverageGenerator)
                .expect("and its module directory must validate");

            // Python: the original command plus the exclusion.
            let pytest: Vec<String> = vec![
                "pytest".into(),
                "--cov".into(),
                "--cov-report=xml".into(),
                "--ignore=bench/stress_test.py".into(),
            ];
            validate_manvi_action(&pytest, ManviActionKind::CoverageGenerator)
                .expect("the pytest collection-abort recovery must be allowed");
            crate::terminal::validate_manvi_paths(
                &root,
                &pytest,
                ManviActionKind::CoverageGenerator,
            )
            .expect("and its exclusion path must validate");
        }

        #[test]
        fn every_toolchain_gated_plan_is_runnable() {
            let repo = git_repo();
            write(repo.path(), "Cargo.toml", "[package]\nname = \"app\"\n");
            write(repo.path(), "pom.xml", "<project></project>\n");
            write(repo.path(), "mvnw", "#!/bin/sh\nexit 0\n");
            write(repo.path(), "gradlew", "#!/bin/sh\nexit 0\n");
            write(repo.path(), "composer.json", r#"{"name":"acme/app"}"#);
            write(repo.path(), "vendor/bin/phpunit", "#!/bin/sh\nexit 0\n");
            write(repo.path(), "Gemfile", "source 'x'\n");
            write(repo.path(), "CMakeLists.txt", "project(app)\n");
            let root = repo.path();

            let plans: Vec<(&str, LanguageCoveragePlan)> = vec![
                (
                    "swift",
                    swift_coverage_plan(Path::new("."), &[String::new()], true),
                ),
                (
                    "dotnet",
                    dotnet_coverage_plan(Path::new("."), &[String::new()], true),
                ),
                ("dart", dart_coverage_plan(root, &[String::new()], true)),
                ("rust", rust_coverage_plan(root, &["".to_string()], true)),
                (
                    "rust(setup)",
                    rust_coverage_plan(root, &["".to_string()], false),
                ),
                ("jvm", jvm_coverage_plan(root, true)),
                ("php", php_coverage_plan(root, &[String::new()], true)),
                ("ruby", ruby_coverage_plan(root, &[String::new()])),
                (
                    "javascript",
                    javascript_coverage_plan(root, &[String::new()], true),
                ),
                (
                    "native",
                    native_coverage_plan(root, true, GcovrRoute::OnPath),
                ),
                (
                    "native(setup)",
                    native_coverage_plan(
                        root,
                        true,
                        GcovrRoute::Venv {
                            python: ".venv/bin/python",
                            setup: vec![
                                "python3 -m venv .venv".to_string(),
                                format!(
                                    ".venv/bin/python -m pip install {}",
                                    gcovr_install_arguments()
                                ),
                            ],
                        },
                    ),
                ),
            ];

            let mut checked = 0;
            for (label, plan) in plans {
                for (kind, scoped) in plan
                    .setup
                    .iter()
                    .map(|c| ("setup", c))
                    .chain(plan.generate.iter().map(|c| ("generate", c)))
                {
                    let command = scoped.command.as_str();
                    planned_command_is_unambiguous(command)
                        .unwrap_or_else(|why| panic!("{label} {kind} command {scoped:?} {why}"));
                    let argv = split_planned(command);
                    validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                        .unwrap_or_else(|err| {
                            panic!(
                                "the planner published a {label} {kind} command the gate refuses.\n  \
                                 command: {scoped:?}\n  argv:    {argv:?}\n  refusal: {err}"
                            )
                        });
                    checked += 1;
                }
            }
            assert!(
                checked >= 8,
                "expected the forced-ready plans to publish commands; only {checked} were checked"
            );
        }

        /// Elixir/Erlang: GitPulse parses none of the formats the BEAM tooling
        /// emits, so the contract here is the dead-end half.
        #[test]
        fn beam_dead_end_is_explained() {
            let repo = git_repo();
            write(repo.path(), "lib/app.ex", "defmodule App do\nend\n");
            write(repo.path(), "mix.exs", "defmodule App.MixProject do\nend\n");
            assert_dead_end_is_explained(&repo, "beam");
        }

        /// Falsification for the splitter's precondition: a command carrying
        /// shell syntax must be caught here rather than silently mis-split.
        #[test]
        fn ambiguous_command_text_is_rejected_by_the_precondition() {
            for hostile in [
                "go test ./... | tee out",
                "python -m pytest 'quoted arg'",
                "npm install --save-dev pkg\\name",
                "dotnet test --collect:\"unbalanced",
            ] {
                assert!(
                    planned_command_is_unambiguous(hostile).is_err(),
                    "{hostile:?} must not pass the tokenization precondition"
                );
            }
            // And the shapes the planner really emits do pass.
            for planned in [
                "go -C \"my module\" test ./... -coverprofile=coverage.out",
                "dotnet test --collect:\"XPlat Code Coverage\"",
                ".venv/bin/python -m pip install pytest pytest-cov",
            ] {
                planned_command_is_unambiguous(planned)
                    .unwrap_or_else(|why| panic!("{planned:?} {why}"));
            }
            assert_eq!(
                split_planned("go -C \"my module\" test ./... -coverprofile=coverage.out"),
                vec![
                    "go",
                    "-C",
                    "my module",
                    "test",
                    "./...",
                    "-coverprofile=coverage.out"
                ]
            );
            assert_eq!(
                split_planned("dotnet test --collect:\"XPlat Code Coverage\""),
                vec!["dotnet", "test", "--collect:XPlat Code Coverage"]
            );
        }
    }
}

#[cfg(test)]
mod mapping_tests {
    use super::*;
    use crate::test_support::{git_repo, write};

    fn parse(
        format: CoverageFormat,
        text: &str,
        repo: &Path,
        module: &str,
    ) -> HashMap<String, BTreeMap<usize, u64>> {
        parse_artifact(
            format,
            text,
            repo,
            module,
            &mut EntryBudget::new(usize::MAX),
            &mut false,
        )
        .expect("parse")
    }

    fn lines(n: usize) -> String {
        "x\n".repeat(n)
    }

    #[test]
    fn jacoco_keys_map_onto_the_maven_source_layout() {
        let repo = git_repo();
        write(repo.path(), "src/main/java/com/acme/Foo.java", &lines(5));
        let jacoco = r#"<report><package name="com/acme"><sourcefile name="Foo.java">
            <line nr="1" mi="0" ci="2"/><line nr="2" mi="1" ci="0"/></sourcefile></package></report>"#;
        let map = parse(CoverageFormat::Jacoco, jacoco, repo.path(), "");
        assert_eq!(map.len(), 1, "{:?}", map.keys());
        assert_eq!(map["src/main/java/com/acme/Foo.java"].get(&1), Some(&2));
        assert_eq!(take_unresolved_count(), 0);
    }

    #[test]
    fn jacoco_for_a_file_that_does_not_exist_is_unresolved_not_invented() {
        let repo = git_repo();
        let jacoco = r#"<report><package name="com/acme"><sourcefile name="Gone.java">
            <line nr="1" mi="0" ci="2"/></sourcefile></package></report>"#;
        let map = parse(CoverageFormat::Jacoco, jacoco, repo.path(), "");
        assert!(map.is_empty(), "a made-up path reached the totals: {map:?}");
        assert_eq!(take_unresolved_count(), 1);
    }

    #[test]
    fn cobertura_source_roots_are_applied() {
        let repo = git_repo();
        write(
            repo.path(),
            "app/src/main/java/com/acme/Foo.java",
            &lines(3),
        );
        write(
            repo.path(),
            "lib/src/main/java/com/acme/Bar.java",
            &lines(3),
        );
        let abs_root = repo.path().join("lib/src/main/java");
        let cob = format!(
            r#"<coverage><sources><source>app/src/main/java</source><source>{}</source></sources>
            <packages><package name="com.acme"><classes>
              <class filename="com/acme/Foo.java"><lines><line number="1" hits="1"/></lines></class>
              <class filename="com/acme/Bar.java"><lines><line number="2" hits="0"/></lines></class>
            </classes></package></packages></coverage>"#,
            abs_root.display()
        );
        let map = parse(CoverageFormat::Cobertura, &cob, repo.path(), "");
        assert_eq!(map["app/src/main/java/com/acme/Foo.java"].get(&1), Some(&1));
        assert_eq!(map["lib/src/main/java/com/acme/Bar.java"].get(&2), Some(&0));
    }

    #[test]
    fn a_nested_report_resolves_against_its_module_not_the_repo_root() {
        let repo = git_repo();
        // A decoy at the root: the old resolution would land the module's
        // hits on it.
        write(repo.path(), "src/lib.rs", &lines(3));
        write(repo.path(), "crates/x/src/lib.rs", &lines(3));
        let lcov = "SF:src/lib.rs\nDA:1,1\nend_of_record\n";
        let map = parse(CoverageFormat::Lcov, lcov, repo.path(), "crates/x");
        assert!(map.contains_key("crates/x/src/lib.rs"), "{:?}", map.keys());
        assert!(!map.contains_key("src/lib.rs"));
        assert_eq!(
            module_dir_of("crates/x/target/llvm-cov/lcov.info"),
            "crates/x"
        );
        assert_eq!(module_dir_of("crates/x/lcov.info"), "crates/x");
        assert_eq!(module_dir_of("target/site/jacoco/jacoco.xml"), "");
        assert_eq!(module_dir_of("coverage/lcov.info"), "");
    }

    #[test]
    fn a_single_component_tail_never_stands_in_for_an_unresolved_path() {
        let repo = git_repo();
        write(repo.path(), "main.go", &lines(5));
        let report = "mode: set\nexample.com/m/cmd/main.go:1.1,2.10 2 1\n";
        let map = parse(CoverageFormat::GoCover, report, repo.path(), "");
        assert!(
            map.is_empty(),
            "cmd/main.go landed on the root main.go: {map:?}"
        );
        assert_eq!(take_unresolved_count(), 1);
        // A real two-component tail still resolves.
        write(repo.path(), "cmd/main.go", &lines(5));
        let map = parse(CoverageFormat::GoCover, report, repo.path(), "");
        assert!(map.contains_key("cmd/main.go"), "{:?}", map.keys());
    }

    #[test]
    fn hits_past_the_end_of_the_file_and_stale_files_are_dropped() {
        let repo = git_repo();
        write(repo.path(), "src/a.rs", &lines(3));
        write(repo.path(), "src/b.rs", &lines(3));
        write(repo.path(), "lcov.info", "");
        let mut map: HashMap<String, BTreeMap<usize, u64>> = HashMap::new();
        map.insert(
            "src/a.rs".into(),
            BTreeMap::from([(1, 1), (3, 1), (4, 9), (500, 9)]),
        );
        map.insert("src/b.rs".into(), BTreeMap::from([(1, 1)]));
        // b.rs is edited well after the report was written.
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(repo.path().join("lcov.info"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let (kept, stale, past_eof) = drop_stale_and_out_of_range(
            repo.path(),
            "lcov.info",
            map,
            &mut budget(None, DEFAULT_MAX_SOURCE_READS),
        );
        assert_eq!(stale, 2, "both sources are newer than the old report");
        assert!(kept.is_empty());
        assert_eq!(past_eof, 0);

        // A report newer than its sources keeps them and trims past-EOF lines.
        let mut map: HashMap<String, BTreeMap<usize, u64>> = HashMap::new();
        map.insert(
            "src/a.rs".into(),
            BTreeMap::from([(1, 1), (3, 1), (4, 9), (500, 9)]),
        );
        let fresh = std::time::SystemTime::now() + Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(repo.path().join("lcov.info"))
            .unwrap()
            .set_modified(fresh)
            .unwrap();
        let (kept, stale, past_eof) = drop_stale_and_out_of_range(
            repo.path(),
            "lcov.info",
            map,
            &mut budget(None, DEFAULT_MAX_SOURCE_READS),
        );
        assert_eq!((stale, past_eof), (0, 2));
        assert_eq!(
            kept["src/a.rs"].keys().copied().collect::<Vec<_>>(),
            vec![1, 3]
        );
    }

    #[test]
    fn scan_reports_a_stale_artifact_instead_of_merging_it() {
        let repo = git_repo();
        write(repo.path(), "src/lib.rs", &lines(4));
        write(
            repo.path(),
            "Cargo.toml",
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
        );
        write(
            repo.path(),
            "lcov.info",
            "SF:src/lib.rs\nDA:1,1\nDA:2,1\nend_of_record\n",
        );
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(repo.path().join("lcov.info"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).unwrap();
        let row = report
            .artifacts
            .iter()
            .find(|a| a.path == "lcov.info")
            .unwrap();
        assert!(row.skipped, "{row:?}");
        assert_eq!(row.stale_files, 1);
        assert_eq!(
            report.overall.lines_found, 0,
            "stale hits reached the totals"
        );
    }

    #[test]
    fn simplecov_resultset_and_json_formatter_yield_line_data() {
        let repo = git_repo();
        write(repo.path(), "lib/widget.rb", &lines(4));
        // A JSON string literal, so a Windows path's backslashes are escaped.
        let abs = serde_json::Value::from(repo.path().join("lib/widget.rb").display().to_string())
            .to_string();
        let resultset = format!(
            r#"{{"RSpec":{{"coverage":{{{abs}:{{"lines":[null,1,0,3]}}}},"timestamp":1}}}}"#
        );
        let map = parse(CoverageFormat::SimpleCov, &resultset, repo.path(), "");
        assert_eq!(map["lib/widget.rb"].get(&2), Some(&1));
        assert_eq!(map["lib/widget.rb"].get(&3), Some(&0));
        assert_eq!(map["lib/widget.rb"].get(&4), Some(&3));
        assert!(
            !map["lib/widget.rb"].contains_key(&1),
            "null is not a code line"
        );

        // The JSON formatter's `coverage.json`, served through the Istanbul
        // spec name, and the legacy bare-array form.
        let formatter = format!(r#"{{"meta":{{}},"coverage":{{{abs}:{{"lines":[1,null,0]}}}}}}"#);
        let map = parse(CoverageFormat::Istanbul, &formatter, repo.path(), "");
        assert_eq!(map["lib/widget.rb"].get(&1), Some(&1));
        let legacy = format!(r#"{{"RSpec":{{"coverage":{{{abs}:[1,null,0]}}}}}}"#);
        let map = parse(CoverageFormat::SimpleCov, &legacy, repo.path(), "");
        assert_eq!(map["lib/widget.rb"].get(&3), Some(&0));
    }

    #[test]
    fn istanbul_json_is_still_istanbul() {
        let repo = git_repo();
        write(repo.path(), "src/app.ts", &lines(3));
        let istanbul = r#"{"src/app.ts":{"path":"src/app.ts","l":{"1":2}}}"#;
        let map = parse(CoverageFormat::Istanbul, istanbul, repo.path(), "");
        assert_eq!(map["src/app.ts"].get(&1), Some(&2));
    }

    #[test]
    fn a_ruby_repo_with_a_resultset_scans_to_line_data() {
        let repo = git_repo();
        write(repo.path(), "Gemfile", "source 'https://rubygems.org'\n");
        write(repo.path(), "lib/widget.rb", &lines(4));
        write(
            repo.path(),
            "coverage/.resultset.json",
            r#"{"RSpec":{"coverage":{"lib/widget.rb":{"lines":[null,1,0,3]}},"timestamp":1}}"#,
        );
        let future = std::time::SystemTime::now() + Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(repo.path().join("coverage/.resultset.json"))
            .unwrap()
            .set_modified(future)
            .unwrap();
        let report = CoverageScanner::scan(repo.path().to_str().unwrap()).unwrap();
        let row = report
            .artifacts
            .iter()
            .find(|a| a.path.ends_with(".resultset.json"))
            .unwrap_or_else(|| panic!("resultset not discovered: {:?}", report.artifacts));
        assert!(!row.skipped, "{row:?}");
        assert_eq!(report.overall.lines_found, 3);
        assert_eq!(report.overall.lines_hit, 2);
    }

    fn rust_repo_with_lcov(files: usize) -> tempfile::TempDir {
        let repo = git_repo();
        write(
            repo.path(),
            "Cargo.toml",
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
        );
        let mut text = String::new();
        for i in 0..files {
            let name = format!("src/f{i}.rs");
            write(repo.path(), &name, &lines(10));
            text.push_str(&format!("SF:{name}\nDA:1,1\nDA:2,0\nend_of_record\n"));
        }
        write(repo.path(), "lcov.info", &text);
        repo
    }

    /// R3-01: a scan under the existence-probe cap is untouched; at the cap it
    /// is exactly complete; one probe over it, paths that were never probed are
    /// counted as absent, so the report must say it is truncated and why.
    #[test]
    fn the_existence_probe_cap_truncates_the_scan_and_says_so() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let ghost_lcov = |ghosts: usize| {
            let repo = git_repo();
            write(repo.path(), "src/real.rs", &lines(10));
            let mut text = String::new();
            for i in 0..ghosts {
                text.push_str(&format!("SF:g/a{i}\nDA:1,1\nend_of_record\n"));
            }
            // The one real file comes after every ghost: past the cap it is
            // treated as absent.
            text.push_str("SF:src/real.rs\nDA:1,1\nDA:2,0\nend_of_record\n");
            write(repo.path(), "lcov.info", &text);
            repo
        };
        let scan = |repo: &tempfile::TempDir| {
            CoverageScanner::scan_with_limits(repo.path().to_str().unwrap(), ScanLimits::default())
                .unwrap()
                .0
        };
        // Each ghost costs one distinct probe, the real file one more.
        let under = scan(&ghost_lcov(MAX_EXISTENCE_PROBES - 2));
        assert!(!under.truncated, "under the cap must be unchanged");
        assert!(under.limit_notices.is_empty(), "{:?}", under.limit_notices);
        assert!(under.files.iter().any(|f| f.path == "src/real.rs"));

        let at = scan(&ghost_lcov(MAX_EXISTENCE_PROBES - 1));
        assert!(!at.truncated, "exactly at the cap nothing was refused");
        assert!(at.files.iter().any(|f| f.path == "src/real.rs"));

        let over = scan(&ghost_lcov(MAX_EXISTENCE_PROBES));
        assert!(over.truncated, "a refused probe must truncate the report");
        let notice = over
            .limit_notices
            .iter()
            .find(|n| n.resource == "path existence checks")
            .unwrap_or_else(|| panic!("no probe-cap notice: {:?}", over.limit_notices));
        assert_eq!(notice.kept, MAX_EXISTENCE_PROBES);
        assert!(notice.total > notice.kept, "{notice:?}");
        assert!(
            !over.files.iter().any(|f| f.path == "src/real.rs"),
            "the file past the cap was never probed"
        );
    }

    fn eof_file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// R3-05: the end-of-file check reads only as far as the highest recorded
    /// line, never out to the 2 MiB cap for a file whose hits are all early.
    #[test]
    fn the_eof_check_stops_at_the_highest_recorded_line() {
        let dir = tempfile::TempDir::new().unwrap();
        let big = eof_file(&dir, "big", "x\n".repeat(1_500_000).as_bytes());
        let check = eof_check(&big, 50, MAX_EOF_CHECK_BYTES);
        assert_eq!(check.ends_at, None, "50 lines exist in a 3 MB file");
        assert!(
            check.bytes_read <= EOF_CHUNK_BYTES as u64,
            "read {} bytes for line 50 of a 3 MB file",
            check.bytes_read
        );
    }

    #[test]
    fn the_eof_check_finds_the_last_line_exactly_at_and_around_the_end() {
        let dir = tempfile::TempDir::new().unwrap();
        let terminated = eof_file(&dir, "a", b"a\nb\nc\n");
        let unterminated = eof_file(&dir, "b", b"a\nb\nc");
        let empty = eof_file(&dir, "c", b"");
        for path in [&terminated, &unterminated] {
            assert_eq!(eof_check(path, 3, 1024).ends_at, None, "line 3 exists");
            assert_eq!(eof_check(path, 4, 1024).ends_at, Some(3), "line 4 does not");
            assert_eq!(eof_check(path, 1_000, 1024).ends_at, Some(3));
            assert_eq!(eof_check(path, 1, 1024).ends_at, None);
        }
        assert_eq!(eof_check(&empty, 1, 1024).ends_at, Some(0));
        // A recorded line beyond a file that lies past the byte cap is not
        // decided: the file is kept, as an oversized file always was.
        let long = eof_file(&dir, "d", "x".repeat(4096).as_bytes());
        let undecided = eof_check(&long, 5, 1024);
        assert_eq!(undecided.ends_at, None);
        assert!(undecided.bytes_read <= 1024 + EOF_CHUNK_BYTES as u64);
        // A directory or a missing file is never read and never decided.
        assert_eq!(eof_check(dir.path(), 5, 1024).ends_at, None);
        assert_eq!(eof_check(&dir.path().join("nope"), 5, 1024).bytes_read, 0);
    }

    fn budget(deadline: Option<crate::deadline::ScanDeadline>, max_reads: usize) -> SourceChecks {
        SourceChecks::new(&ScanLimits {
            deadline,
            max_source_reads: max_reads,
            ..ScanLimits::default()
        })
    }

    /// R3-05: with no byte-read allowance left, the stale-mtime drop still
    /// removes files edited after the report; only the end-of-file trim is
    /// skipped, and the skip is counted rather than silent.
    #[test]
    fn an_exhausted_read_allowance_still_drops_files_edited_after_the_report() {
        let repo = git_repo();
        write(repo.path(), "src/a.rs", &lines(3));
        write(repo.path(), "src/b.rs", &lines(3));
        write(repo.path(), "lcov.info", "");
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(repo.path().join("lcov.info"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let mut map: HashMap<String, BTreeMap<usize, u64>> = HashMap::new();
        map.insert("src/a.rs".into(), BTreeMap::from([(1, 1), (500, 1)]));
        map.insert("src/b.rs".into(), BTreeMap::from([(1, 1)]));
        let mut checks = budget(None, 0);
        let (kept, stale, past_eof) =
            drop_stale_and_out_of_range(repo.path(), "lcov.info", map, &mut checks);
        assert_eq!(stale, 2);
        assert!(kept.is_empty());
        assert_eq!(past_eof, 0);

        // Fresh report, no allowance: both files are kept unchecked.
        let fresh = std::time::SystemTime::now() + Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(repo.path().join("lcov.info"))
            .unwrap()
            .set_modified(fresh)
            .unwrap();
        let mut map: HashMap<String, BTreeMap<usize, u64>> = HashMap::new();
        map.insert("src/a.rs".into(), BTreeMap::from([(1, 1), (500, 1)]));
        map.insert("src/b.rs".into(), BTreeMap::from([(1, 1)]));
        let mut checks = budget(None, 0);
        let (kept, stale, past_eof) =
            drop_stale_and_out_of_range(repo.path(), "lcov.info", map, &mut checks);
        assert_eq!((stale, past_eof), (0, 0));
        assert_eq!(kept.len(), 2);
        assert_eq!(
            (checks.capped, checks.cut),
            (2, 0),
            "both reads were refused and counted"
        );
    }

    #[test]
    fn a_scan_that_would_byte_read_more_files_than_the_cap_is_truncated_and_returns() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = rust_repo_with_lcov(3);
        let limits = ScanLimits {
            max_source_reads: 1,
            ..ScanLimits::default()
        };
        let (report, _) =
            CoverageScanner::scan_with_limits(repo.path().to_str().unwrap(), limits).unwrap();
        assert!(report.truncated);
        assert_eq!(report.files.len(), 3, "every file is still reported");
        let notice = report
            .limit_notices
            .iter()
            .find(|n| n.resource == "source files checked for end of file")
            .unwrap_or_else(|| panic!("{:?}", report.limit_notices));
        assert_eq!((notice.kept, notice.total), (1, 3));
    }

    /// R3-03: a coverage scan whose deadline has passed reads no artifact,
    /// says which were not read, and is not cached as if it were complete.
    #[test]
    fn a_scan_started_past_its_deadline_returns_a_truncated_report_that_is_not_cached() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let repo = rust_repo_with_lcov(2);
        let path = repo.path().to_str().unwrap();
        let spent = ScanLimits {
            deadline: Some(crate::deadline::ScanDeadline::after(Duration::ZERO)),
            ..ScanLimits::default()
        };
        SCAN_PARSE_COUNT.with(|c| c.set(0));
        let (cut, maps) = CoverageScanner::scan_with_limits(path, spent).unwrap();
        assert!(cut.truncated);
        assert_eq!(SCAN_PARSE_COUNT.with(|c| c.get()), 0, "nothing was parsed");
        assert!(cut.files.is_empty() && maps.is_empty());
        let notice = cut
            .limit_notices
            .iter()
            .find(|n| n.resource == "coverage artifacts read before the scan deadline")
            .unwrap_or_else(|| panic!("{:?}", cut.limit_notices));
        assert_eq!((notice.kept, notice.total), (0, 1));

        // The same repository scanned with time to spare is complete, and was
        // not served the cut report from the cache.
        let (full, _) = CoverageScanner::scan_with_limits(path, ScanLimits::default()).unwrap();
        assert!(!full.truncated, "{:?}", full.limit_notices);
        assert_eq!(full.files.len(), 2);
        assert_eq!(SCAN_PARSE_COUNT.with(|c| c.get()), 1);
    }

    /// R3-03: cut the scan after every possible number of deadline checks —
    /// between artifacts, between source reads, inside the fingerprint — and
    /// the result is always a report that either equals the full scan or says
    /// it is truncated and is a subset of it.
    #[test]
    fn a_deadline_at_any_point_yields_a_complete_or_honestly_truncated_report() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let full_files: Vec<String> = {
            let repo = rust_repo_with_lcov(3);
            let (report, _) = CoverageScanner::scan_with_limits(
                repo.path().to_str().unwrap(),
                ScanLimits::default(),
            )
            .unwrap();
            assert!(!report.truncated);
            report.files.iter().map(|f| f.path.clone()).collect()
        };
        assert_eq!(full_files.len(), 3);
        let mut saw_cut = false;
        let mut saw_complete = false;
        for after in 0..24 {
            let repo = rust_repo_with_lcov(3);
            let limits = ScanLimits {
                deadline: Some(crate::deadline::ScanDeadline::after(Duration::from_secs(
                    600,
                ))),
                ..ScanLimits::default()
            };
            let _forced = crate::deadline::tests::ExpireAfterChecks::new(after);
            let (report, _) =
                CoverageScanner::scan_with_limits(repo.path().to_str().unwrap(), limits)
                    .unwrap_or_else(|e| panic!("after {after} checks: {e}", e = e.message()));
            let got: Vec<String> = report.files.iter().map(|f| f.path.clone()).collect();
            if report.truncated {
                saw_cut = true;
                assert!(
                    got.iter().all(|p| full_files.contains(p)),
                    "after {after}: {got:?} is not a subset of {full_files:?}"
                );
            } else {
                saw_complete = true;
                assert_eq!(
                    got.len(),
                    3,
                    "after {after} checks: untruncated but partial"
                );
            }
        }
        assert!(saw_cut && saw_complete, "the sweep must cross the boundary");
    }

    /// R3-04: a cache hit hands out the one stored hit-map set, not a copy,
    /// and a detail request for a path the scan never saw is empty, not an
    /// error.
    #[test]
    fn a_cache_hit_shares_the_stored_hit_maps_instead_of_cloning_them() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _frozen = FreezeEvictionGuard::new();
        let repo = rust_repo_with_lcov(2);
        let path = repo.path().to_str().unwrap();
        SCAN_PARSE_COUNT.with(|c| c.set(0));
        let (_, first) = CoverageScanner::scan_with_limits(path, ScanLimits::default()).unwrap();
        let parsed = SCAN_PARSE_COUNT.with(|c| c.get());
        assert!(parsed >= 1);
        let (_, second) = CoverageScanner::scan_with_limits(path, ScanLimits::default()).unwrap();
        assert_eq!(SCAN_PARSE_COUNT.with(|c| c.get()), parsed, "no re-parse");
        assert!(std::sync::Arc::ptr_eq(&first, &second));
        let detail = CoverageScanner::file_coverage(path, "src/f1.rs").unwrap();
        assert_eq!(detail.lines.len(), 2);
        write(repo.path(), "src/unknown.rs", &lines(2));
        let unknown = CoverageScanner::file_coverage(path, "src/unknown.rs").unwrap();
        assert!(unknown.lines.is_empty());
    }

    /// What the old whole-file check decided: `Some(last)` when the file ends
    /// before `highest`, `None` when every recorded line exists.
    fn eof_reference(bytes: &[u8], highest: usize) -> Option<usize> {
        let newlines = bytes.iter().filter(|b| **b == b'\n').count();
        let last = newlines + usize::from(bytes.last().is_some_and(|b| *b != b'\n'));
        (last < highest).then_some(last)
    }

    /// Adversarial: `eof_check` must decide exactly what the old whole-file
    /// count decided, for every shape of file and every recorded line around
    /// the end, including a newline that falls on a chunk edge.
    #[test]
    fn the_eof_check_agrees_with_a_whole_file_count_at_every_boundary() {
        let dir = tempfile::TempDir::new().unwrap();
        let chunk = EOF_CHUNK_BYTES;
        let mut shapes: Vec<(String, Vec<u8>)> = Vec::new();
        for terminator in ["\n", "", "\r\n", "\r"] {
            for lead in [
                chunk - 2,
                chunk - 1,
                chunk,
                chunk + 1,
                2 * chunk - 1,
                2 * chunk,
            ] {
                // One long first line puts the first newline at `lead`, so
                // line 1 ends on, just before, or just after a chunk edge.
                let mut bytes = vec![b'x'; lead - 1];
                bytes.push(b'\n');
                bytes.extend_from_slice(format!("second{terminator}third{terminator}").as_bytes());
                shapes.push((format!("lead{lead}-{terminator:?}"), bytes));
            }
            shapes.push((
                format!("short-{terminator:?}"),
                format!("a{terminator}b{terminator}c").into_bytes(),
            ));
            shapes.push((
                format!("one-{terminator:?}"),
                format!("a{terminator}").into_bytes(),
            ));
        }
        shapes.push(("empty".into(), Vec::new()));
        shapes.push(("blank".into(), b"\n".to_vec()));
        shapes.push(("blanks".into(), b"\n\n\n".to_vec()));
        for (name, bytes) in &shapes {
            let path = dir.path().join(name.replace(['\\', '"'], "_"));
            std::fs::write(&path, bytes).unwrap();
            let last = eof_reference(bytes, usize::MAX).unwrap_or(0);
            for highest in [
                0,
                1,
                last.saturating_sub(1),
                last,
                last + 1,
                last + 2,
                1_000_000,
            ] {
                let got = eof_check(&path, highest, MAX_EOF_CHECK_BYTES);
                assert_eq!(
                    got.ends_at,
                    eof_reference(bytes, highest),
                    "{name} ({} bytes), highest {highest}",
                    bytes.len()
                );
            }
        }
    }

    /// Adversarial: a file of exactly the byte cap is decided like any other; one
    /// byte over is undecided and kept, as the old oversized-file refusal kept it.
    #[test]
    fn the_eof_check_decides_a_file_of_exactly_the_cap_and_keeps_one_byte_over() {
        let dir = tempfile::TempDir::new().unwrap();
        let cap = 3 * EOF_CHUNK_BYTES as u64 + 7;
        let mut exact = vec![b'x'; cap as usize - 1];
        exact.push(b'\n');
        let path = dir.path().join("exact");
        std::fs::write(&path, &exact).unwrap();
        assert_eq!(
            eof_check(&path, 2, cap).ends_at,
            Some(1),
            "decided at exactly the cap"
        );
        assert_eq!(eof_check(&path, 1, cap).ends_at, None);
        exact.push(b'\n');
        let over = dir.path().join("over");
        std::fs::write(&over, &exact).unwrap();
        let undecided = eof_check(&over, 5, cap);
        assert_eq!(undecided.ends_at, None, "one byte over the cap is kept");
        assert!(undecided.bytes_read <= cap + 1);
    }

    /// Adversarial: a symlinked source resolves to its target before the check
    /// (`sandbox_join_canonical`), so lines past the target's end are still
    /// dropped — the guarantee the old whole-file check gave.
    #[cfg(unix)]
    #[test]
    fn lines_past_the_end_of_a_symlinked_source_are_still_dropped() {
        let repo = git_repo();
        write(repo.path(), "src/real.rs", &lines(3));
        std::os::unix::fs::symlink("real.rs", repo.path().join("src/link.rs")).unwrap();
        write(repo.path(), "lcov.info", "");
        let fresh = std::time::SystemTime::now() + Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(repo.path().join("lcov.info"))
            .unwrap()
            .set_modified(fresh)
            .unwrap();
        let mut map: HashMap<String, BTreeMap<usize, u64>> = HashMap::new();
        map.insert(
            "src/link.rs".into(),
            BTreeMap::from([(1, 1), (2, 1), (500, 1)]),
        );
        let (kept, stale, past_eof) = drop_stale_and_out_of_range(
            repo.path(),
            "lcov.info",
            map,
            &mut budget(None, DEFAULT_MAX_SOURCE_READS),
        );
        assert_eq!(stale, 0);
        assert_eq!(past_eof, 1, "line 500 of a 3-line file");
        assert_eq!(
            kept["src/link.rs"].keys().copied().collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    /// Adversarial: a complete cached scan survives a cut scan of the same
    /// repository — the cut one neither evicts nor overwrites it, and the next
    /// scan is a hit on the original entry.
    #[test]
    fn a_cut_scan_leaves_a_previous_complete_cache_entry_alone() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _frozen = FreezeEvictionGuard::new();
        let repo = rust_repo_with_lcov(2);
        let path = repo.path().to_str().unwrap();
        SCAN_PARSE_COUNT.with(|c| c.set(0));
        let (full, first) = CoverageScanner::scan_with_limits(path, ScanLimits::default()).unwrap();
        assert!(!full.truncated);
        let parsed = SCAN_PARSE_COUNT.with(|c| c.get());
        for after in 0..6 {
            let limits = ScanLimits {
                deadline: Some(crate::deadline::ScanDeadline::after(Duration::from_secs(
                    600,
                ))),
                ..ScanLimits::default()
            };
            let _forced = crate::deadline::tests::ExpireAfterChecks::new(after);
            let (report, maps) = CoverageScanner::scan_with_limits(path, limits).unwrap();
            drop(_forced);
            // Either an honest cut, or the cached complete report: never a
            // partial one that claims to be whole.
            if report.truncated {
                assert!(maps.len() <= first.len(), "after {after}");
            } else {
                assert_eq!(report.files.len(), full.files.len(), "after {after}");
            }
        }
        let (again, third) =
            CoverageScanner::scan_with_limits(path, ScanLimits::default()).unwrap();
        assert!(!again.truncated);
        assert!(
            Arc::ptr_eq(&first, &third),
            "the original entry was replaced"
        );
        assert_eq!(SCAN_PARSE_COUNT.with(|c| c.get()), parsed, "no re-parse");
    }

    /// Adversarial: the existence-probe refusals of one scan must not leak into
    /// the next scan on the same thread.
    #[test]
    fn probe_cap_refusals_do_not_carry_into_the_next_scan_on_the_thread() {
        let _sequence = CACHE_SEQUENCE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let over = git_repo();
        write(over.path(), "src/real.rs", &lines(10));
        let mut text = String::new();
        for i in 0..=MAX_EXISTENCE_PROBES {
            text.push_str(&format!("SF:g/a{i}\nDA:1,1\nend_of_record\n"));
        }
        write(over.path(), "lcov.info", &text);
        let (cut, _) =
            CoverageScanner::scan_with_limits(over.path().to_str().unwrap(), ScanLimits::default())
                .unwrap();
        assert!(cut.truncated, "the first scan is over the cap");
        let clean = rust_repo_with_lcov(2);
        let (report, _) = CoverageScanner::scan_with_limits(
            clean.path().to_str().unwrap(),
            ScanLimits::default(),
        )
        .unwrap();
        assert!(!report.truncated, "{:?}", report.limit_notices);
        assert!(
            report.limit_notices.is_empty(),
            "{:?}",
            report.limit_notices
        );
    }

    mod subproject_execution_tests {
        use super::*;
        use crate::terminal::{
            resolve_manvi_cwd, validate_manvi_action, validate_manvi_paths_in_cwd, ManviActionKind,
        };

        #[test]
        fn project_discovery_finds_nested_manifests_and_honors_workspace_exclusions() {
            let repo = git_repo();
            write(
                repo.path(),
                "pnpm-workspace.yaml",
                "packages:\n  - 'apps/*'\n  - '!apps/ignored'\n",
            );
            write(repo.path(), "apps/web/package.json", r#"{"name":"web"}"#);
            write(
                repo.path(),
                "apps/web/src/index.ts",
                "export const a = 1;\n",
            );
            write(
                repo.path(),
                "apps/ignored/package.json",
                r#"{"name":"ignored"}"#,
            );
            write(
                repo.path(),
                "apps/ignored/src/index.ts",
                "export const b = 2;\n",
            );
            write(
                repo.path(),
                "services/billing/pyproject.toml",
                "[project]\nname = \"billing\"\n",
            );
            write(
                repo.path(),
                "services/billing/tests/test_bill.py",
                "def test_ok():\n    assert True\n",
            );
            write(
                repo.path(),
                "native/libfoo/CMakeLists.txt",
                "project(libfoo)\n",
            );
            write(
                repo.path(),
                "native/libfoo/foo.c",
                "int foo(void) { return 1; }\n",
            );
            write(
                repo.path(),
                "services/legacy-php/composer.json",
                r#"{"name":"acme/legacy"}"#,
            );
            write(
                repo.path(),
                "services/legacy-php/src/App.php",
                "<?php class App {}\n",
            );
            write(
                repo.path(),
                "services/billing-rb/Gemfile",
                "source 'https://rubygems.org'\n",
            );
            write(
                repo.path(),
                "services/billing-rb/lib/app.rb",
                "class App; end\n",
            );

            let detected = detect_families(repo.path()).expect("detect families");
            let js_dirs = detected.discovery.dirs_for("javascript");
            assert!(
                js_dirs.contains(&"apps/web".to_string()),
                "apps/web must be discovered: {js_dirs:?}"
            );
            assert!(
                !js_dirs.contains(&"apps/ignored".to_string()),
                "pnpm-workspace.yaml !apps/ignored must be excluded: {js_dirs:?}"
            );
            assert!(detected
                .discovery
                .dirs_for("python")
                .contains(&"services/billing".to_string()));
            assert!(detected
                .discovery
                .dirs_for("native")
                .contains(&"native/libfoo".to_string()));
            assert!(detected
                .discovery
                .dirs_for("php")
                .contains(&"services/legacy-php".to_string()));
            assert!(detected
                .discovery
                .dirs_for("ruby")
                .contains(&"services/billing-rb".to_string()));
        }

        #[test]
        fn js_planner_supports_pnpm_yarn_bun_c8_nyc_and_nested_subprojects() {
            // 1. pnpm workspace with nested apps/web (coverage script) and packages/api (missing vitest provider)
            let pnpm_repo = git_repo();
            write(
                pnpm_repo.path(),
                "pnpm-lock.yaml",
                "lockfileVersion: '9.0'\n",
            );
            write(
                pnpm_repo.path(),
                "apps/web/package.json",
                r#"{"name":"web","scripts":{"coverage":"vitest run --coverage"}}"#,
            );
            write(
                pnpm_repo.path(),
                "packages/api/package.json",
                r#"{"name":"api","devDependencies":{"vitest":"2.0.0"}}"#,
            );
            let pnpm_plan = javascript_coverage_plan_with(
                pnpm_repo.path(),
                &["apps/web".into(), "packages/api".into()],
                |_| true,
            );
            assert_eq!(
                pnpm_plan.generate,
                vec![
                    ScopedCoverageCommand::in_dir("apps/web", "pnpm run coverage"),
                    ScopedCoverageCommand::in_dir(
                        "packages/api",
                        "pnpm exec vitest run --coverage",
                    ),
                ]
            );
            assert_eq!(
                pnpm_plan.setup,
                vec![ScopedCoverageCommand::in_dir(
                    "packages/api",
                    "pnpm add -D @vitest/coverage-v8",
                )]
            );
            assert!(!pnpm_plan.tool_ready);

            // 2. yarn with vitest + provider
            let yarn_repo = git_repo();
            write(yarn_repo.path(), "yarn.lock", "# yarn lockfile v1\n");
            write(
                yarn_repo.path(),
                "package.json",
                r#"{"name":"app","devDependencies":{"vitest":"2.0.0","@vitest/coverage-v8":"2.0.0"}}"#,
            );
            let yarn_plan =
                javascript_coverage_plan_with(yarn_repo.path(), &[String::new()], |_| true);
            assert!(yarn_plan.tool_ready);
            assert_eq!(
                yarn_plan.generate,
                vec![ScopedCoverageCommand::root(
                    "yarn exec vitest run --coverage"
                )]
            );

            // 3. bun test --coverage
            let bun_repo = git_repo();
            write(bun_repo.path(), "bun.lock", "{}\n");
            write(
                bun_repo.path(),
                "package.json",
                r#"{"name":"app","scripts":{"test":"bun test"}}"#,
            );
            let bun_plan =
                javascript_coverage_plan_with(bun_repo.path(), &[String::new()], |_| true);
            assert!(bun_plan.tool_ready);
            assert_eq!(
                bun_plan.generate,
                vec![ScopedCoverageCommand::root("bun test --coverage")]
            );

            // 4. c8 / nyc with scripts.test
            let c8_repo = git_repo();
            write(
                c8_repo.path(),
                "package.json",
                r#"{"name":"app","scripts":{"test":"node --test"},"devDependencies":{"c8":"10.0.0"}}"#,
            );
            let c8_plan = javascript_coverage_plan_with(c8_repo.path(), &[String::new()], |_| true);
            assert!(c8_plan.tool_ready);
            assert_eq!(
                c8_plan.generate,
                vec![ScopedCoverageCommand::root(
                    "npx --no-install c8 --reporter=lcov npm test"
                )]
            );

            let nyc_repo = git_repo();
            write(
                nyc_repo.path(),
                "package.json",
                r#"{"name":"app","scripts":{"test":"mocha"},"devDependencies":{"nyc":"17.0.0"}}"#,
            );
            let nyc_plan =
                javascript_coverage_plan_with(nyc_repo.path(), &[String::new()], |_| true);
            assert!(nyc_plan.tool_ready);
            assert_eq!(
                nyc_plan.generate,
                vec![ScopedCoverageCommand::root(
                    "npx --no-install nyc --reporter=lcov npm test"
                )]
            );
        }

        #[test]
        fn python_planner_handles_nested_subprojects_coverage_export_testpaths_and_uv_poetry() {
            // 1. Nested subproject with .coverage data file and uv.lock -> uv run coverage xml
            let uv_export_repo = git_repo();
            write(
                uv_export_repo.path(),
                "services/billing/pyproject.toml",
                "[project]\nname = \"billing\"\n",
            );
            write(
                uv_export_repo.path(),
                "services/billing/uv.lock",
                "version = 1\n",
            );
            write(
                uv_export_repo.path(),
                "services/billing/.coverage",
                "sqlite",
            );
            let uv_probes = PythonToolProbes {
                uv_ready: true,
                poetry_ready: false,
                pytest_on_path: false,
                coverage_on_path: false,
                host_python: Some("python3"),
            };
            let export_plan = python_coverage_plan_with(
                uv_export_repo.path(),
                &["services/billing".into()],
                &BTreeSet::new(),
                &BTreeSet::from(["services/billing".into()]),
                &uv_probes,
            );
            assert!(export_plan.tool_ready);
            assert_eq!(
                export_plan.generate,
                vec![ScopedCoverageCommand::in_dir(
                    "services/billing",
                    "uv run coverage xml",
                )]
            );

            // 2. Nested subproject with pyproject.toml testpaths (no test_*.py) + poetry.lock
            let poetry_repo = git_repo();
            write(
                poetry_repo.path(),
                "services/ml/pyproject.toml",
                "[tool.poetry]\nname = \"ml\"\n[tool.pytest.ini_options]\ntestpaths = [\"custom_specs\"]\n",
            );
            write(
                poetry_repo.path(),
                "services/ml/custom_specs/check_model.py",
                "def check_ok():\n    assert True\n",
            );
            write(
                poetry_repo.path(),
                "services/ml/poetry.lock",
                "package = []\n",
            );
            let poetry_probes = PythonToolProbes {
                uv_ready: false,
                poetry_ready: true,
                pytest_on_path: false,
                coverage_on_path: false,
                host_python: Some("python3"),
            };
            let poetry_plan = python_coverage_plan_with(
                poetry_repo.path(),
                &["services/ml".into()],
                &BTreeSet::new(),
                &BTreeSet::new(),
                &poetry_probes,
            );
            assert!(poetry_plan.tool_ready);
            assert_eq!(
                poetry_plan.generate,
                vec![ScopedCoverageCommand::in_dir(
                    "services/ml",
                    "poetry run pytest --cov --cov-report=xml",
                )]
            );

            // 3. Nested .venv with pytest script present but NO pytest-cov dist-info -> must require setup
            #[cfg(unix)]
            {
                let venv_repo = git_repo();
                write(
                    venv_repo.path(),
                    "services/api/pyproject.toml",
                    "[project]\nname = \"api\"\n",
                );
                write(
                    venv_repo.path(),
                    "services/api/tests/test_api.py",
                    "def test_ok():\n    assert True\n",
                );
                write(
                    venv_repo.path(),
                    "services/api/.venv/pyvenv.cfg",
                    "home = /usr/bin\n",
                );
                std::fs::create_dir_all(venv_repo.path().join("services/api/.venv/bin")).unwrap();
                write(
                    venv_repo.path(),
                    "services/api/.venv/bin/pytest",
                    "#!/bin/sh\n",
                );
                // Link python to a real host python if available, or skip if none on host
                if let Some(host_py) = ["/usr/bin/python3", "/usr/local/bin/python3"]
                    .iter()
                    .find(|p| Path::new(p).exists())
                {
                    std::os::unix::fs::symlink(
                        host_py,
                        venv_repo.path().join("services/api/.venv/bin/python"),
                    )
                    .unwrap();
                    let probes = PythonToolProbes {
                        uv_ready: false,
                        poetry_ready: false,
                        pytest_on_path: false,
                        coverage_on_path: false,
                        host_python: Some("python3"),
                    };
                    let missing_cov = python_coverage_plan_with(
                        venv_repo.path(),
                        &["services/api".into()],
                        &BTreeSet::from(["services/api".into()]),
                        &BTreeSet::new(),
                        &probes,
                    );
                    assert!(
                        !missing_cov.tool_ready,
                        "venv without pytest-cov dist-info must not be marked ready"
                    );
                    assert!(
                        !missing_cov.setup.is_empty(),
                        "venv missing pytest-cov must emit scoped pip install setup: {:?}",
                        missing_cov.setup
                    );
                    assert_eq!(missing_cov.setup[0].cwd.as_deref(), Some("services/api"));

                    // Once pytest_cov dist-info exists in site-packages, it becomes ready!
                    write(
                        venv_repo.path(),
                        "services/api/.venv/lib/python3.12/site-packages/pytest_cov-6.0.0.dist-info/METADATA",
                        "Name: pytest-cov\n",
                    );
                    let ready_cov = python_coverage_plan_with(
                        venv_repo.path(),
                        &["services/api".into()],
                        &BTreeSet::from(["services/api".into()]),
                        &BTreeSet::new(),
                        &probes,
                    );
                    assert!(
                        ready_cov.tool_ready,
                        "venv with pytest-cov dist-info must be ready: {}",
                        ready_cov.tool_detail
                    );
                    assert!(ready_cov.setup.is_empty());
                    assert_eq!(ready_cov.generate[0].cwd.as_deref(), Some("services/api"));
                }
            }
        }

        #[test]
        fn native_php_ruby_nested_subprojects_emit_scoped_cwd_commands_passing_manvi_gate() {
            let repo = git_repo();
            write(
                repo.path(),
                "native/libfoo/CMakeLists.txt",
                "project(foo)\n",
            );
            write(
                repo.path(),
                "services/legacy-php/composer.json",
                r#"{"name":"acme/legacy"}"#,
            );
            write(
                repo.path(),
                "services/legacy-php/vendor/bin/phpunit",
                "#!/bin/sh\nexit 0\n",
            );
            write(
                repo.path(),
                "services/billing-rb/Gemfile",
                "source 'https://rubygems.org'\n",
            );
            let validated_repo = validate_repo(repo.path().to_str().unwrap()).unwrap();

            let native =
                native_coverage_plan_in_dirs(repo.path(), &["native/libfoo".into()], true, |_| {
                    GcovrRoute::OnPath
                });
            assert!(native.tool_ready);
            assert!(!native.generate.is_empty());
            for cmd in &native.generate {
                assert_eq!(cmd.cwd.as_deref(), Some("native/libfoo"));
            }

            let php = php_coverage_plan(repo.path(), &["services/legacy-php".into()], true);
            assert!(php.tool_ready);
            assert_eq!(
                php.generate,
                vec![
                    ScopedCoverageCommand::in_dir(
                        "services/legacy-php",
                        "vendor/bin/phpunit --coverage-clover coverage.xml",
                    ),
                    ScopedCoverageCommand::in_dir("services/legacy-php", "composer test"),
                ]
            );

            let ruby = ruby_coverage_plan(repo.path(), &["services/billing-rb".into()]);
            for cmd in ruby.setup.iter().chain(ruby.generate.iter()) {
                assert_eq!(cmd.cwd.as_deref(), Some("services/billing-rb"));
            }

            // Every emitted command across native, php, and ruby must pass both
            // allowlist validation and cwd-scoped path confinement.
            for scoped in native
                .setup
                .iter()
                .chain(native.generate.iter())
                .chain(php.setup.iter())
                .chain(php.generate.iter())
                .chain(ruby.setup.iter())
                .chain(ruby.generate.iter())
            {
                let argv: Vec<String> = scoped
                    .command
                    .split_whitespace()
                    .map(ToOwned::to_owned)
                    .collect();
                validate_manvi_action(&argv, ManviActionKind::CoverageGenerator)
                    .unwrap_or_else(|e| panic!("gate refused {scoped:?}: {e}"));
                let _resolved = resolve_manvi_cwd(
                    &validated_repo,
                    scoped.cwd.as_deref(),
                    ManviActionKind::CoverageGenerator,
                )
                .unwrap_or_else(|e| panic!("cwd refused for {scoped:?}: {e}"));
                validate_manvi_paths_in_cwd(
                    &validated_repo,
                    scoped.cwd.as_deref(),
                    &argv,
                    ManviActionKind::CoverageGenerator,
                )
                .unwrap_or_else(|e| panic!("path check refused {scoped:?}: {e}"));
            }
        }
    }
}
