//! Durable per-repository coverage verification store and delta engine.
//!
//! Records a bounded ring buffer of up to [`MAX_VERIFICATION_RUNS`] (10)
//! coverage snapshots per repository, links coding-agent terminal session IDs,
//! computes overall, language-level, and file-level deltas in Rust, and
//! persists history atomically across repository switches and app restarts.

use crate::analyzer::coverage::{
    CoverageLanguageSplit, CoverageReport, CoverageScanner, CoverageTotals, FileCoverageSummary,
};
use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of verification runs retained per repository.
pub const MAX_VERIFICATION_RUNS: usize = 10;
/// Maximum number of per-file deltas returned in one IPC payload.
pub const MAX_CHANGED_FILES_IN_DELTA: usize = 200;
/// Cap on stored file summaries per persisted run to bound disk usage.
const MAX_STORED_FILES_PER_RUN: usize = 4_000;

static RUN_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Coverage delta for a single programming language between two runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LanguageCoverageDelta {
    pub language: String,
    pub previous_percentage: f64,
    pub current_percentage: f64,
    pub percentage_delta: f64,
    pub lines_hit_delta: i64,
    pub lines_found_delta: i64,
}

/// Coverage delta for a single source file between two runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileCoverageDelta {
    pub path: String,
    pub language: String,
    pub previous_percentage: f64,
    pub current_percentage: f64,
    pub percentage_delta: f64,
    pub lines_hit_delta: i64,
    pub lines_found_delta: i64,
    /// One of `"improved"`, `"regressed"`, `"added"`, or `"removed"`.
    pub status: String,
}

/// Overall, language-level, and file-level coverage changes between two runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoverageDelta {
    pub overall_percentage_delta: f64,
    pub overall_lines_hit_delta: i64,
    pub overall_lines_found_delta: i64,
    pub languages: Vec<LanguageCoverageDelta>,
    pub files: Vec<FileCoverageDelta>,
    pub total_changed_files: usize,
}

/// One recorded coverage verification run in a repository's history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoverageVerificationRun {
    pub id: String,
    pub recorded_at_ms: u64,
    pub trigger: String,
    pub session_id: Option<String>,
    pub session_launcher: Option<String>,
    pub session_status: Option<String>,
    pub overall: CoverageTotals,
    pub languages: Vec<CoverageLanguageSplit>,
    pub artifact_paths: Vec<String>,
    pub truncated: bool,
    pub delta: Option<CoverageDelta>,
}

/// Verification history returned to the frontend for one repository.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoverageVerificationHistory {
    pub repo_path: String,
    pub active_session_id: Option<String>,
    /// Most recent run first, capped at [`MAX_VERIFICATION_RUNS`].
    pub runs: Vec<CoverageVerificationRun>,
}

/// Internal persisted representation holding file summaries so deltas can be
/// computed across restarts without bloating the IPC wire payload.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredVerificationRun {
    run: CoverageVerificationRun,
    #[serde(default)]
    files: Vec<FileCoverageSummary>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedRepoHistory {
    active_session_id: Option<String>,
    /// Chronological ring buffer (oldest at front, newest at back), max 10.
    runs: VecDeque<StoredVerificationRun>,
}

/// Process-wide coverage verification store managed by Tauri.
#[derive(Clone)]
pub struct CoverageVerificationState {
    inner: Arc<Mutex<HashMap<String, PersistedRepoHistory>>>,
    storage_dir: Option<PathBuf>,
}

impl Default for CoverageVerificationState {
    fn default() -> Self {
        let storage_dir =
            crate::tool_config::default_config_dir().map(|dir| dir.join("coverage_verification"));
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            storage_dir,
        }
    }
}

impl CoverageVerificationState {
    /// Creates an isolated verification store backed by `dir` (for tests).
    pub fn with_storage_dir(dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            storage_dir: Some(dir),
        }
    }

    /// Returns the last [`MAX_VERIFICATION_RUNS`] verification runs for `repo_path`.
    pub fn get_history(
        &self,
        repo_path: &str,
    ) -> Result<CoverageVerificationHistory, CommandError> {
        let canonical = canonical_repo_key(repo_path)?;
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        let entry = self.load_or_init(&mut guard, &canonical);
        Ok(to_public_history(&canonical, entry))
    }

    /// Scans `repo_path` and records a new verification snapshot in the ring buffer.
    pub fn scan_and_record(
        &self,
        repo_path: &str,
        trigger: &str,
        session_id: Option<String>,
        session_launcher: Option<String>,
        session_status: Option<String>,
    ) -> Result<CoverageVerificationHistory, CommandError> {
        let report = CoverageScanner::scan(repo_path)?;
        self.record_report(
            repo_path,
            &report,
            trigger,
            session_id,
            session_launcher,
            session_status,
        )
    }

    /// Records an already-scanned [`CoverageReport`] into the repository's ring
    /// buffer, computing deltas against the immediately preceding run.
    pub fn record_report(
        &self,
        repo_path: &str,
        report: &CoverageReport,
        trigger: &str,
        session_id: Option<String>,
        session_launcher: Option<String>,
        session_status: Option<String>,
    ) -> Result<CoverageVerificationHistory, CommandError> {
        let canonical = canonical_repo_key(repo_path)?;
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        let entry = self.load_or_init(&mut guard, &canonical);

        let linked_session = session_id.or_else(|| entry.active_session_id.clone());
        let prev = entry.runs.back();
        let delta = prev.map(|previous| compute_delta(previous, report));

        let now_ms = now_epoch_ms();
        let seq = RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let artifact_paths: Vec<String> = report
            .artifacts
            .iter()
            .filter(|a| !a.skipped)
            .map(|a| a.path.clone())
            .collect();

        let run = CoverageVerificationRun {
            id: format!("cov-{now_ms}-{seq}"),
            recorded_at_ms: now_ms,
            trigger: trigger.to_string(),
            session_id: linked_session,
            session_launcher,
            session_status,
            overall: report.overall,
            languages: report.languages.clone(),
            artifact_paths,
            truncated: report.truncated,
            delta,
        };

        let stored_files = if report.files.len() > MAX_STORED_FILES_PER_RUN {
            report.files[..MAX_STORED_FILES_PER_RUN].to_vec()
        } else {
            report.files.clone()
        };

        entry.runs.push_back(StoredVerificationRun {
            run,
            files: stored_files,
        });
        while entry.runs.len() > MAX_VERIFICATION_RUNS {
            entry.runs.pop_front();
        }

        let snapshot = entry.clone();
        let public = to_public_history(&canonical, entry);
        drop(guard);

        self.persist_history(&canonical, &snapshot);
        Ok(public)
    }

    /// Handles coding-agent session lifecycle notifications from the frontend.
    ///
    /// - On start / running: links `session_id` to `repo_path` and records a
    ///   baseline snapshot if the latest run is not already linked to this session.
    /// - On `"exited"`: clears `active_session_id` (if matching), runs a fresh
    ///   coverage scan, and records a completed verification snapshot with deltas.
    pub fn notify_session(
        &self,
        repo_path: &str,
        session_id: String,
        launcher: Option<String>,
        status: String,
    ) -> Result<CoverageVerificationHistory, CommandError> {
        let canonical = canonical_repo_key(repo_path)?;
        let normalized_status = status.trim().to_ascii_lowercase();

        if normalized_status == "exited" {
            {
                let mut guard = crate::supervisor::lock_or_recover(&self.inner);
                let entry = self.load_or_init(&mut guard, &canonical);
                if entry.active_session_id.as_deref() == Some(session_id.as_str()) {
                    entry.active_session_id = None;
                }
            }
            return self.scan_and_record(
                &canonical,
                "session_exited",
                Some(session_id),
                launcher,
                Some("exited".to_string()),
            );
        }

        let needs_baseline = {
            let mut guard = crate::supervisor::lock_or_recover(&self.inner);
            let entry = self.load_or_init(&mut guard, &canonical);
            entry.active_session_id = Some(session_id.clone());
            let already_recorded = entry.runs.back().and_then(|r| r.run.session_id.as_deref())
                == Some(session_id.as_str());
            if already_recorded {
                let snapshot = entry.clone();
                let public = to_public_history(&canonical, entry);
                drop(guard);
                self.persist_history(&canonical, &snapshot);
                return Ok(public);
            }
            true
        };

        if needs_baseline {
            return self.scan_and_record(
                &canonical,
                "session_started",
                Some(session_id),
                launcher,
                Some(status),
            );
        }

        self.get_history(&canonical)
    }

    fn load_or_init<'a>(
        &self,
        map: &'a mut HashMap<String, PersistedRepoHistory>,
        canonical_repo: &str,
    ) -> &'a mut PersistedRepoHistory {
        map.entry(canonical_repo.to_string())
            .or_insert_with(|| self.read_from_disk(canonical_repo).unwrap_or_default())
    }

    fn history_file_path(&self, canonical_repo: &str) -> Option<PathBuf> {
        let dir = self.storage_dir.as_ref()?;
        let digest = Sha256::digest(canonical_repo.as_bytes());
        Some(dir.join(format!("{digest:x}.json")))
    }

    fn read_from_disk(&self, canonical_repo: &str) -> Option<PersistedRepoHistory> {
        let path = self.history_file_path(canonical_repo)?;
        let bytes = std::fs::read(&path).ok()?;
        let mut parsed: PersistedRepoHistory = serde_json::from_slice(&bytes).ok()?;
        while parsed.runs.len() > MAX_VERIFICATION_RUNS {
            parsed.runs.pop_front();
        }
        Some(parsed)
    }

    fn persist_history(&self, canonical_repo: &str, history: &PersistedRepoHistory) {
        let Some(path) = self.history_file_path(canonical_repo) else {
            return;
        };
        let Some(parent) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let Ok(bytes) = serde_json::to_vec(history) else {
            return;
        };
        let tmp_name = format!(
            ".{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("history")
        );
        let tmp_path = parent.join(tmp_name);
        if std::fs::write(&tmp_path, bytes).is_ok() {
            let _ = std::fs::rename(&tmp_path, &path);
        }
    }
}

fn canonical_repo_key(repo_path: &str) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    Ok(repo.to_string_lossy().into_owned())
}

fn to_public_history(repo_path: &str, entry: &PersistedRepoHistory) -> CoverageVerificationHistory {
    let runs = entry.runs.iter().rev().map(|s| s.run.clone()).collect();
    CoverageVerificationHistory {
        repo_path: repo_path.to_string(),
        active_session_id: entry.active_session_id.clone(),
        runs,
    }
}

fn round_tenths(value: f64) -> f64 {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded == -0.0 {
        0.0
    } else {
        rounded
    }
}

fn compute_delta(previous: &StoredVerificationRun, current: &CoverageReport) -> CoverageDelta {
    let overall_percentage_delta =
        round_tenths(current.overall.percentage - previous.run.overall.percentage);
    let overall_lines_hit_delta =
        current.overall.lines_hit as i64 - previous.run.overall.lines_hit as i64;
    let overall_lines_found_delta =
        current.overall.lines_found as i64 - previous.run.overall.lines_found as i64;

    // Language-level deltas
    let prev_langs: BTreeMap<&str, &CoverageLanguageSplit> = previous
        .run
        .languages
        .iter()
        .map(|l| (l.language.as_str(), l))
        .collect();
    let curr_langs: BTreeMap<&str, &CoverageLanguageSplit> = current
        .languages
        .iter()
        .map(|l| (l.language.as_str(), l))
        .collect();

    let mut all_langs: Vec<&str> = prev_langs
        .keys()
        .chain(curr_langs.keys())
        .copied()
        .collect();
    all_langs.sort_unstable();
    all_langs.dedup();

    let mut languages = Vec::new();
    for lang in all_langs {
        let p = prev_langs.get(lang).copied();
        let c = curr_langs.get(lang).copied();
        let prev_pct = p.map_or(0.0, |v| v.percentage);
        let curr_pct = c.map_or(0.0, |v| v.percentage);
        let pct_delta = round_tenths(curr_pct - prev_pct);
        let hit_delta = c.map_or(0, |v| v.lines_hit as i64) - p.map_or(0, |v| v.lines_hit as i64);
        let found_delta =
            c.map_or(0, |v| v.lines_found as i64) - p.map_or(0, |v| v.lines_found as i64);
        if pct_delta != 0.0 || hit_delta != 0 || found_delta != 0 {
            languages.push(LanguageCoverageDelta {
                language: lang.to_string(),
                previous_percentage: prev_pct,
                current_percentage: curr_pct,
                percentage_delta: pct_delta,
                lines_hit_delta: hit_delta,
                lines_found_delta: found_delta,
            });
        }
    }

    // File-level deltas
    let prev_files: HashMap<&str, &FileCoverageSummary> = previous
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    let curr_files: HashMap<&str, &FileCoverageSummary> =
        current.files.iter().map(|f| (f.path.as_str(), f)).collect();

    let mut files = Vec::new();
    for (path, curr) in &curr_files {
        match prev_files.get(path) {
            Some(prev) => {
                let pct_delta = round_tenths(curr.percentage - prev.percentage);
                let hit_delta = curr.lines_hit as i64 - prev.lines_hit as i64;
                let found_delta = curr.lines_found as i64 - prev.lines_found as i64;
                if pct_delta != 0.0 || hit_delta != 0 || found_delta != 0 {
                    let status = if pct_delta > 0.0 || (pct_delta == 0.0 && hit_delta > 0) {
                        "improved"
                    } else {
                        "regressed"
                    };
                    files.push(FileCoverageDelta {
                        path: (*path).to_string(),
                        language: curr.language.clone(),
                        previous_percentage: prev.percentage,
                        current_percentage: curr.percentage,
                        percentage_delta: pct_delta,
                        lines_hit_delta: hit_delta,
                        lines_found_delta: found_delta,
                        status: status.to_string(),
                    });
                }
            }
            None => {
                files.push(FileCoverageDelta {
                    path: (*path).to_string(),
                    language: curr.language.clone(),
                    previous_percentage: 0.0,
                    current_percentage: curr.percentage,
                    percentage_delta: round_tenths(curr.percentage),
                    lines_hit_delta: curr.lines_hit as i64,
                    lines_found_delta: curr.lines_found as i64,
                    status: "added".to_string(),
                });
            }
        }
    }
    for (path, prev) in &prev_files {
        if !curr_files.contains_key(path) {
            files.push(FileCoverageDelta {
                path: (*path).to_string(),
                language: prev.language.clone(),
                previous_percentage: prev.percentage,
                current_percentage: 0.0,
                percentage_delta: round_tenths(-prev.percentage),
                lines_hit_delta: -(prev.lines_hit as i64),
                lines_found_delta: -(prev.lines_found as i64),
                status: "removed".to_string(),
            });
        }
    }

    // Sort by largest absolute percentage change, then largest absolute hit change, then path.
    files.sort_by(|a, b| {
        b.percentage_delta
            .abs()
            .total_cmp(&a.percentage_delta.abs())
            .then_with(|| b.lines_hit_delta.abs().cmp(&a.lines_hit_delta.abs()))
            .then_with(|| a.path.cmp(&b.path))
    });

    let total_changed_files = files.len();
    if files.len() > MAX_CHANGED_FILES_IN_DELTA {
        files.truncate(MAX_CHANGED_FILES_IN_DELTA);
    }

    CoverageDelta {
        overall_percentage_delta,
        overall_lines_hit_delta,
        overall_lines_found_delta,
        languages,
        files,
        total_changed_files,
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn init_repo() -> TempDir {
        let dir = TempDir::new().expect("tempdir");
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output()
                .expect("git");
            assert!(out.status.success());
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/a.ts"),
            "export const a = 1;\nexport const b = 2;\n",
        )
        .unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
        dir
    }

    fn make_report(files: Vec<(&str, &str, usize, usize)>) -> CoverageReport {
        let mut total_found = 0;
        let mut total_hit = 0;
        let mut lang_map: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
        let file_summaries: Vec<FileCoverageSummary> = files
            .into_iter()
            .map(|(path, lang, found, hit)| {
                total_found += found;
                total_hit += hit;
                let entry = lang_map.entry(lang.to_string()).or_insert((0, 0, 0));
                entry.0 += 1;
                entry.1 += found;
                entry.2 += hit;
                let pct = if found == 0 {
                    0.0
                } else {
                    round_tenths((hit as f64 / found as f64) * 100.0)
                };
                FileCoverageSummary {
                    path: path.to_string(),
                    language: lang.to_string(),
                    color_hex: "#3178c6".to_string(),
                    lines_found: found,
                    lines_hit: hit,
                    percentage: pct,
                }
            })
            .collect();
        let overall_pct = if total_found == 0 {
            0.0
        } else {
            round_tenths((total_hit as f64 / total_found as f64) * 100.0)
        };
        let languages = lang_map
            .into_iter()
            .map(
                |(language, (file_count, found, hit))| CoverageLanguageSplit {
                    language,
                    color_hex: "#3178c6".to_string(),
                    files: file_count,
                    lines_found: found,
                    lines_hit: hit,
                    percentage: if found == 0 {
                        0.0
                    } else {
                        round_tenths((hit as f64 / found as f64) * 100.0)
                    },
                },
            )
            .collect();
        CoverageReport {
            families: Vec::new(),
            languages,
            artifacts: Vec::new(),
            files: file_summaries,
            overall: CoverageTotals {
                lines_found: total_found,
                lines_hit: total_hit,
                percentage: overall_pct,
            },
            truncated: false,
            limit_notices: Vec::new(),
            go_modules: Vec::new(),
            go_modules_partial: false,
        }
    }

    #[test]
    fn ring_buffer_caps_at_ten_and_persists_across_restarts() {
        let repo = init_repo();
        let storage = TempDir::new().expect("storage");
        let repo_str = repo.path().to_string_lossy().into_owned();

        let store = CoverageVerificationState::with_storage_dir(storage.path().to_path_buf());
        for i in 1..=13 {
            let report = make_report(vec![("src/a.ts", "TypeScript", 20, i)]);
            store
                .record_report(
                    &repo_str,
                    &report,
                    "artifact_changed",
                    Some(format!("sess-{i}")),
                    Some("claude".to_string()),
                    Some("running".to_string()),
                )
                .expect("record");
        }

        let history = store.get_history(&repo_str).expect("history");
        assert_eq!(history.runs.len(), MAX_VERIFICATION_RUNS);
        // Newest run is first (13/20 = 65.0%), previous was 12/20 = 60.0%.
        assert_eq!(history.runs[0].overall.lines_hit, 13);
        let delta = history.runs[0].delta.as_ref().expect("delta");
        assert_eq!(delta.overall_percentage_delta, 5.0);
        assert_eq!(delta.overall_lines_hit_delta, 1);
        assert_eq!(delta.files.len(), 1);
        assert_eq!(delta.files[0].status, "improved");

        // Simulate app restart with a fresh state pointed at the same storage dir.
        let reloaded = CoverageVerificationState::with_storage_dir(storage.path().to_path_buf());
        let restored = reloaded.get_history(&repo_str).expect("restored");
        assert_eq!(restored.runs.len(), MAX_VERIFICATION_RUNS);
        assert_eq!(restored.runs[0].overall.lines_hit, 13);
        assert_eq!(
            restored.runs[0]
                .delta
                .as_ref()
                .unwrap()
                .overall_percentage_delta,
            5.0
        );
    }

    #[test]
    fn computes_language_and_file_deltas_including_added_removed_regressed() {
        let repo = init_repo();
        let storage = TempDir::new().expect("storage");
        let repo_str = repo.path().to_string_lossy().into_owned();
        let store = CoverageVerificationState::with_storage_dir(storage.path().to_path_buf());

        let r1 = make_report(vec![
            ("src/a.ts", "TypeScript", 10, 5),
            ("src/old.rs", "Rust", 10, 8),
        ]);
        store
            .record_report(&repo_str, &r1, "manual_rescan", None, None, None)
            .unwrap();

        let r2 = make_report(vec![
            ("src/a.ts", "TypeScript", 10, 8),
            ("src/new.py", "Python", 10, 10),
        ]);
        let history = store
            .record_report(&repo_str, &r2, "artifact_changed", None, None, None)
            .unwrap();

        let delta = history.runs[0].delta.as_ref().unwrap();
        assert_eq!(delta.overall_percentage_delta, 25.0);
        assert_eq!(delta.overall_lines_hit_delta, 5);
        assert_eq!(delta.total_changed_files, 3);
        assert!(delta
            .files
            .iter()
            .any(|f| f.path == "src/a.ts" && f.status == "improved" && f.percentage_delta == 30.0));
        assert!(delta
            .files
            .iter()
            .any(|f| f.path == "src/new.py" && f.status == "added" && f.percentage_delta == 100.0));
        assert!(delta.files.iter().any(|f| f.path == "src/old.rs"
            && f.status == "removed"
            && f.percentage_delta == -80.0));
        assert_eq!(delta.languages.len(), 3);
    }

    #[test]
    fn notify_session_links_start_and_records_final_snapshot_on_exit() {
        let repo = init_repo();
        let storage = TempDir::new().expect("storage");
        let repo_str = repo.path().to_string_lossy().into_owned();
        let store = CoverageVerificationState::with_storage_dir(storage.path().to_path_buf());

        let started = store
            .notify_session(
                &repo_str,
                "term-42".to_string(),
                Some("claude".to_string()),
                "running".to_string(),
            )
            .expect("start session");
        assert_eq!(started.active_session_id.as_deref(), Some("term-42"));
        assert_eq!(started.runs.len(), 1);
        assert_eq!(started.runs[0].trigger, "session_started");

        // Write a coverage artifact while session is running.
        std::fs::create_dir_all(repo.path().join("coverage")).unwrap();
        std::fs::write(
            repo.path().join("coverage/lcov.info"),
            "SF:src/a.ts\nDA:1,1\nDA:2,1\nLF:2\nLH:2\nend_of_record\n",
        )
        .unwrap();

        let exited = store
            .notify_session(
                &repo_str,
                "term-42".to_string(),
                Some("claude".to_string()),
                "exited".to_string(),
            )
            .expect("exit session");
        assert_eq!(exited.active_session_id, None);
        assert_eq!(exited.runs.len(), 2);
        assert_eq!(exited.runs[0].trigger, "session_exited");
        assert_eq!(exited.runs[0].session_id.as_deref(), Some("term-42"));
        assert_eq!(exited.runs[0].overall.percentage, 100.0);
        assert_eq!(
            exited.runs[0]
                .delta
                .as_ref()
                .unwrap()
                .overall_percentage_delta,
            100.0
        );
    }
}
