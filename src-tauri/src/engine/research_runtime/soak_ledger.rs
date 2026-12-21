// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded, append-only JSONL soak ledger for opt-in Waylode research studies.
//!
//! All state lives strictly under `<git-common-dir>/gitpulse/research-soak/trials.jsonl`
//! with `0700`/`0600` permissions on Unix. Recording a soak trial never mutates
//! working trees, index state, or Git refs.

use crate::engine::git_cli::resolve_git_common_dir;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Current JSONL schema version emitted by [`SoakTrialRecord`].
pub const SOAK_LEDGER_SCHEMA_VERSION: u32 = 1;

/// Subdirectory under `<git-common-dir>/gitpulse/` holding research soak logs.
pub const SOAK_LEDGER_DIR_NAME: &str = "research-soak";

/// Append-only JSONL ledger filename inside [`SOAK_LEDGER_DIR_NAME`].
pub const SOAK_LEDGER_FILE_NAME: &str = "trials.jsonl";

/// Maximum byte size retained in `trials.jsonl` before oldest lines are trimmed.
pub const MAX_SOAK_LEDGER_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum number of lines retained when trimming an oversized ledger.
const TRIM_TARGET_BYTES: usize = 3 * 1024 * 1024;

/// Process-local mutex serializing appends/trims to avoid interleaved JSONL lines.
static LEDGER_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// One deterministic JSONL trial record emitted by the `research_runtime` dispatcher.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoakTrialRecord {
    pub schema_version: u32,
    pub ts_ms: u64,
    pub study_id: String,
    pub feature: String,
    pub hook: String,
    pub outcome: String,
    pub latency_ms: u64,
    pub fallback_count: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub detail: BTreeMap<String, serde_json::Value>,
}

/// Aggregated per-study counts read from a repository's soak ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SoakLedgerSummary {
    pub total_records: u64,
    pub records_by_study: BTreeMap<String, u64>,
    pub fallbacks_by_study: BTreeMap<String, u64>,
}

/// Resolves `<git-common-dir>/gitpulse/research-soak/trials.jsonl` for `repo_path`
/// without creating directories or mutating repository state.
pub fn soak_ledger_path(repo_path: &Path) -> Option<PathBuf> {
    let common_dir = resolve_git_common_dir(repo_path).ok()?;
    Some(
        common_dir
            .join("gitpulse")
            .join(SOAK_LEDGER_DIR_NAME)
            .join(SOAK_LEDGER_FILE_NAME),
    )
}

/// Current epoch timestamp in milliseconds.
pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

/// Appends one deterministic JSONL trial record to `<git-common-dir>/gitpulse/research-soak/trials.jsonl`.
///
/// Fails softly (returning `Err`) if `repo_path` is not a valid Git repository or
/// disk I/O fails so research soak telemetry can never disrupt production workflows.
pub fn append_soak_record(repo_path: &Path, record: &SoakTrialRecord) -> Result<PathBuf, String> {
    let Some(path) = soak_ledger_path(repo_path) else {
        return Err(format!(
            "cannot resolve git common dir for {}",
            repo_path.display()
        ));
    };
    let Some(parent) = path.parent() else {
        return Err(format!("missing parent directory for {}", path.display()));
    };

    let mut line =
        serde_json::to_string(record).map_err(|e| format!("serialize soak record: {e}"))?;
    line.push('\n');

    let _guard = LEDGER_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    fs::create_dir_all(parent)
        .map_err(|e| format!("create soak ledger dir {}: {e}", parent.display()))?;
    set_dir_mode_0700(parent);

    // Enforce bounded file size by trimming oldest complete JSONL lines when full.
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len().saturating_add(line.len() as u64) > MAX_SOAK_LEDGER_BYTES {
            let _ = trim_ledger_tail(&path, TRIM_TARGET_BYTES);
        }
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("open soak ledger {}: {e}", path.display()))?;
    set_file_mode_0600(&path);
    file.write_all(line.as_bytes())
        .map_err(|e| format!("append soak ledger {}: {e}", path.display()))?;
    let _ = file.flush();

    Ok(path)
}

/// Reads all valid JSONL trial records from `<git-common-dir>/gitpulse/research-soak/trials.jsonl`.
///
/// Strictly read-only; returns an empty vector if the file does not exist.
pub fn read_soak_records(repo_path: &Path) -> Vec<SoakTrialRecord> {
    let Some(path) = soak_ledger_path(repo_path) else {
        return Vec::new();
    };
    let Ok(bytes) = fs::read(&path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<SoakTrialRecord>(line).ok())
        .collect()
}

/// Summarizes record and fallback counts by study ID from a repository's soak ledger.
pub fn summarize_soak_ledger(repo_path: &Path) -> SoakLedgerSummary {
    let mut summary = SoakLedgerSummary::default();
    for rec in read_soak_records(repo_path) {
        summary.total_records = summary.total_records.saturating_add(1);
        *summary
            .records_by_study
            .entry(rec.study_id.clone())
            .or_insert(0) += 1;
        *summary.fallbacks_by_study.entry(rec.study_id).or_insert(0) += rec.fallback_count;
    }
    summary
}

fn trim_ledger_tail(path: &Path, target_bytes: usize) -> std::io::Result<()> {
    let bytes = fs::read(path)?;
    if bytes.len() <= target_bytes {
        return Ok(());
    }
    let start = bytes.len().saturating_sub(target_bytes);
    // Advance past the partial line so every retained line is valid JSONL.
    let slice = match bytes[start..].iter().position(|&b| b == b'\n') {
        Some(offset) => &bytes[start + offset + 1..],
        None => &[][..],
    };
    let tmp = path.with_extension("jsonl.tmp");
    fs::write(&tmp, slice)?;
    set_file_mode_0600(&tmp);
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(unix)]
fn set_dir_mode_0700(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_dir_mode_0700(_path: &Path) {}

#[cfg(unix)]
fn set_file_mode_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_file_mode_0600(_path: &Path) {}
