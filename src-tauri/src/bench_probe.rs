//! Opt-in `--bench-probe` runtime instrumentation for Waylode.
//!
//! Disabled by default: when `--bench-probe` is not passed on startup, every
//! function in this module performs a single relaxed atomic load and returns
//! immediately with zero heap allocations, zero I/O, and zero telemetry.
//!
//! When enabled via `--bench-probe` (or `--bench-probe=<path>`), emits
//! newline-delimited JSON timestamp records for:
//! - `cold_start_process` (earliest point in `main`)
//! - `cold_start_window_ready` (main window created)
//! - `cold_start_mounted` (Svelte app mounted + first rAF)
//! - `graph_first_paint` (commit graph first non-empty canvas render)
//! - `scroll_raf_cadence` (scroll rAF frame timing summary)
//! - `status_refresh` (working-tree `cmd_get_status` refresh settled)

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

static ENABLED: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<BenchProbeState> = OnceLock::new();

struct BenchProbeState {
    started: Instant,
    output_path: Option<PathBuf>,
    write_lock: Mutex<()>,
}

/// Structured probe event emitted as one NDJSON line.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchProbeRecord {
    pub event: String,
    pub epoch_ms: u64,
    pub monotonic_ns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_monotonic_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// Parses `--bench-probe` or `--bench-probe=<path>` from process arguments.
/// Returns `Some(None)` when enabled with stderr output, `Some(Some(path))`
/// when enabled with an output file path, or `None` when disabled.
pub fn parse_flag(args: &[OsString]) -> Option<Option<PathBuf>> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let Some(s) = arg.to_str() else {
            continue;
        };
        if s == "--bench-probe" {
            // Optional path argument if the next token does not look like a flag.
            if let Some(next) = iter.next() {
                if let Some(next_str) = next.to_str() {
                    if !next_str.starts_with('-') && !next_str.is_empty() {
                        return Some(Some(PathBuf::from(next_str)));
                    }
                }
            }
            return Some(None);
        }
        if let Some(path) = s.strip_prefix("--bench-probe=") {
            if path.is_empty() || path == "-" {
                return Some(None);
            }
            return Some(Some(PathBuf::from(path)));
        }
    }
    None
}

/// Initializes bench probe mode if `--bench-probe` is present in `args`.
/// No-op when the flag is absent.
pub fn init_from_args(args: &[OsString]) -> bool {
    let Some(output_path) = parse_flag(args) else {
        return false;
    };
    let _ = STATE.set(BenchProbeState {
        started: Instant::now(),
        output_path,
        write_lock: Mutex::new(()),
    });
    ENABLED.store(true, Ordering::Release);
    record("cold_start_process", None, None);
    true
}

/// Fast-path check: a single relaxed atomic load when disabled.
#[inline]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Records a bench probe event if and only if `--bench-probe` is enabled.
pub fn record(event: &str, client_monotonic_ms: Option<f64>, meta: Option<Value>) {
    if !is_enabled() {
        return;
    }
    let Some(state) = STATE.get() else {
        return;
    };
    let epoch_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let monotonic_ns = u64::try_from(state.started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let record = BenchProbeRecord {
        event: event.to_owned(),
        epoch_ms,
        monotonic_ns,
        client_monotonic_ms,
        meta,
    };
    let Ok(line) = serde_json::to_string(&record) else {
        return;
    };
    let _guard = state
        .write_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match &state.output_path {
        Some(path) => {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(file, "{line}");
            }
        }
        None => {
            let _ = writeln!(std::io::stderr().lock(), "[bench-probe] {line}");
        }
    }
}

/// Frontend IPC sink for `--bench-probe` timestamps. Immediately returns `Ok(())`
/// when `--bench-probe` is not active.
#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_bench_probe_event(
    event: String,
    client_monotonic_ms: Option<f64>,
    meta: Option<Value>,
) -> Result<(), String> {
    if is_enabled() {
        record(&event, client_monotonic_ms, meta);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn disabled_by_default() {
        assert_eq!(parse_flag(&os(&[])), None);
        assert_eq!(parse_flag(&os(&["--background", "/tmp/repo"])), None);
    }

    #[test]
    fn parses_flag_variants() {
        assert_eq!(parse_flag(&os(&["--bench-probe"])), Some(None));
        assert_eq!(parse_flag(&os(&["--bench-probe=-"])), Some(None));
        assert_eq!(
            parse_flag(&os(&["--bench-probe=/tmp/probe.jsonl"])),
            Some(Some(PathBuf::from("/tmp/probe.jsonl")))
        );
        assert_eq!(
            parse_flag(&os(&["--bench-probe", "/tmp/probe.jsonl"])),
            Some(Some(PathBuf::from("/tmp/probe.jsonl")))
        );
        assert_eq!(
            parse_flag(&os(&["--bench-probe", "--background"])),
            Some(None)
        );
    }
}
