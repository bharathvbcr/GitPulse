//! Adaptive Linux WebKitGTK pre-runtime graphics guard.
//!
//! WebKitGTK 2.50.4 (Ubuntu 22.04) can SIGSEGV inside `AcceleratedBackingStore`
//! when `WEBKIT_DISABLE_DMABUF_RENDERER=1` is set on complex views, while
//! leaving DMABUF enabled without a usable hardware DRM render node stalls
//! GBM/Skia. Pairing `WEBKIT_DISABLE_DMABUF_RENDERER=0` with
//! `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1`, `WEBKIT_SKIA_ENABLE_CPU_RENDERING=1`,
//! and `LIBGL_ALWAYS_SOFTWARE=1` avoids both while preserving hardware
//! acceleration on healthy Linux desktops.
//!
//! This module runs from `main()` while the process is still single-threaded,
//! before `waylode_lib::run()` spawns thread pools or initializes GTK/WebKit.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
#[cfg(target_os = "linux")]
use std::time::{SystemTime, UNIX_EPOCH};

/// The validated Linux WebKitGTK SHM + CPU fallback profile.
pub const FALLBACK_PROFILE: [(&str, &str); 4] = [
    ("WEBKIT_DISABLE_DMABUF_RENDERER", "0"),
    ("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1"),
    ("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "1"),
    ("LIBGL_ALWAYS_SOFTWARE", "1"),
];

/// Matches `logging::crash::{SCHEMA, MAX_FILE_BYTES, SAFE_MODE_LAUNCHES, SAFE_MODE_WINDOW_SECS}`.
const CRASH_SCHEMA: u32 = 1;
const CRASH_MAX_FILE_BYTES: u64 = 64 * 1024;
const CRASH_LOOP_LAUNCHES: usize = 3;
const CRASH_LOOP_WINDOW_SECS: u64 = 5 * 60;
const LAUNCHES_FILE: &str = "launches.json";
const SESSION_FILE: &str = "session.json";
#[cfg(target_os = "linux")]
const DEFAULT_DRI_DIR: &str = "/dev/dri";

/// High-level rendering mode selected before GTK/WebKit initialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RendererMode {
    /// No fallback condition triggered and no caller overrides were present.
    Hardware,
    /// At least one fallback condition triggered and one or more profile
    /// variables were applied by the guard.
    AdaptiveFallback,
    /// Caller-supplied `WEBKIT_*` / `LIBGL_ALWAYS_SOFTWARE` overrides govern
    /// rendering (either no fallback triggered, or all four profile variables
    /// were already supplied by the caller).
    CallerOverride,
}

impl RendererMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hardware => "hardware",
            Self::AdaptiveFallback => "adaptive_fallback",
            Self::CallerOverride => "caller_override",
        }
    }
}

/// Condition that activated the SHM + CPU fallback profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FallbackTrigger {
    SafeMode(String),
    CrashLoop {
        unclean_count: usize,
        window_secs: u64,
    },
    UncleanPreviousLaunch(&'static str),
    NoHardwareDrmRenderNode,
}

impl FallbackTrigger {
    pub fn describe(&self) -> String {
        match self {
            Self::SafeMode(reason) => format!("safe mode ({reason})"),
            Self::CrashLoop {
                unclean_count,
                window_secs,
            } => format!("crash loop ({unclean_count} unclean launches within {window_secs}s)"),
            Self::UncleanPreviousLaunch(source) => format!("unclean previous launch ({source})"),
            Self::NoHardwareDrmRenderNode => {
                "no readable hardware DRM render node under /dev/dri/renderD*".to_string()
            }
        }
    }
}

/// Outcome of the pre-runtime Linux graphics guard evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardDecision {
    pub mode: RendererMode,
    pub triggers: Vec<FallbackTrigger>,
    pub applied_env: Vec<(&'static str, &'static str)>,
    pub preserved_overrides: Vec<(&'static str, String)>,
}

impl GuardDecision {
    /// Human-readable startup log line describing the active rendering mode,
    /// triggers, applied profile variables, and any preserved caller overrides.
    pub fn describe(&self) -> String {
        let mut parts = vec![format!(
            "linux webkitgtk renderer mode={}",
            self.mode.as_str()
        )];
        if !self.triggers.is_empty() {
            let triggers: Vec<String> = self
                .triggers
                .iter()
                .map(FallbackTrigger::describe)
                .collect();
            parts.push(format!("triggers=[{}]", triggers.join("; ")));
        }
        if !self.applied_env.is_empty() {
            let applied: Vec<String> = self
                .applied_env
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            parts.push(format!("applied=[{}]", applied.join(", ")));
        }
        if !self.preserved_overrides.is_empty() {
            let preserved: Vec<String> = self
                .preserved_overrides
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            parts.push(format!("caller_overrides=[{}]", preserved.join(", ")));
        }
        parts.join(" ")
    }
}

/// Read-only view of `<log dir>/crash/launches.json` and `session.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashHistory {
    Clean,
    UncleanPreviousLaunch(&'static str),
    CrashLoop {
        unclean_count: usize,
        window_secs: u64,
    },
}

#[derive(Deserialize)]
struct LaunchesRecord {
    schema: u32,
    launches: Vec<LaunchEntryRecord>,
}

#[derive(Deserialize)]
struct LaunchEntryRecord {
    at: u64,
    clean: bool,
}

#[derive(Deserialize)]
struct SessionRecord {
    schema: u32,
}

/// Reads up to `CRASH_MAX_FILE_BYTES` from a regular file without modifying or
/// removing anything on disk. Returns `None` on missing, non-regular, oversized,
/// or unreadable files so startup can never be blocked.
fn read_bounded_readonly(dir: &Path, name: &str) -> Option<Vec<u8>> {
    let path = dir.join(name);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > CRASH_MAX_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    fs::File::open(&path)
        .ok()?
        .take(CRASH_MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > CRASH_MAX_FILE_BYTES {
        return None;
    }
    Some(bytes)
}

/// Read-only, non-fatal inspection of `<log dir>/crash/launches.json` and
/// `session.json` matching `logging::crash`'s schema.
pub fn inspect_crash_history(crash_dir: &Path, now_secs: u64) -> CrashHistory {
    if let Some(bytes) = read_bounded_readonly(crash_dir, LAUNCHES_FILE) {
        if let Ok(record) = serde_json::from_slice::<LaunchesRecord>(&bytes) {
            if record.schema == CRASH_SCHEMA {
                let unclean_in_window = record
                    .launches
                    .iter()
                    .filter(|l| !l.clean && now_secs.saturating_sub(l.at) <= CRASH_LOOP_WINDOW_SECS)
                    .count();
                if unclean_in_window >= CRASH_LOOP_LAUNCHES {
                    return CrashHistory::CrashLoop {
                        unclean_count: unclean_in_window,
                        window_secs: CRASH_LOOP_WINDOW_SECS,
                    };
                }
                if record.launches.last().is_some_and(|l| !l.clean) {
                    return CrashHistory::UncleanPreviousLaunch("launches.json");
                }
            }
        }
    }
    if let Some(bytes) = read_bounded_readonly(crash_dir, SESSION_FILE) {
        if let Ok(session) = serde_json::from_slice::<SessionRecord>(&bytes) {
            if session.schema == CRASH_SCHEMA {
                return CrashHistory::UncleanPreviousLaunch("session.json");
            }
        }
    }
    CrashHistory::Clean
}

fn is_render_node_name(name: &OsStr) -> bool {
    let Some(text) = name.to_str() else {
        return false;
    };
    let Some(suffix) = text.strip_prefix("renderD") else {
        return false;
    };
    !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
}

/// Returns `true` if at least one `renderD<digits>` node under `dri_dir` can be
/// opened read-only without blocking.
pub fn has_readable_drm_render_node(dri_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dri_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        if !is_render_node_name(&entry.file_name()) {
            continue;
        }
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NONBLOCK);
        }
        if opts.open(entry.path()).is_ok() {
            return true;
        }
    }
    false
}

/// Pure decision function for the Linux WebKitGTK startup guard.
pub fn evaluate(
    safe_mode_reason: Option<String>,
    crash_history: CrashHistory,
    has_drm_render_node: bool,
    existing_env: &BTreeMap<String, String>,
) -> GuardDecision {
    let mut triggers = Vec::new();
    if let Some(reason) = safe_mode_reason {
        triggers.push(FallbackTrigger::SafeMode(reason));
    }
    match crash_history {
        CrashHistory::Clean => {}
        CrashHistory::CrashLoop {
            unclean_count,
            window_secs,
        } => triggers.push(FallbackTrigger::CrashLoop {
            unclean_count,
            window_secs,
        }),
        CrashHistory::UncleanPreviousLaunch(source) => {
            triggers.push(FallbackTrigger::UncleanPreviousLaunch(source))
        }
    }
    if !has_drm_render_node {
        triggers.push(FallbackTrigger::NoHardwareDrmRenderNode);
    }

    let mut preserved_overrides = Vec::new();
    let mut applied_env = Vec::new();
    let needs_fallback = !triggers.is_empty();

    for &(key, value) in &FALLBACK_PROFILE {
        if let Some(existing) = existing_env.get(key) {
            preserved_overrides.push((key, existing.clone()));
        } else if needs_fallback {
            applied_env.push((key, value));
        }
    }

    let mode = if !applied_env.is_empty() {
        RendererMode::AdaptiveFallback
    } else if !preserved_overrides.is_empty() {
        RendererMode::CallerOverride
    } else {
        RendererMode::Hardware
    };

    GuardDecision {
        mode,
        triggers,
        applied_env,
        preserved_overrides,
    }
}

static RECORDED_DECISION: OnceLock<GuardDecision> = OnceLock::new();

/// Returns the decision recorded by [`apply_pre_runtime_guard`], if it ran.
pub fn recorded_decision() -> Option<&'static GuardDecision> {
    RECORDED_DECISION.get()
}

/// Evaluates the Linux WebKitGTK startup guard and applies any needed fallback
/// environment variables while `main()` is still single-threaded, strictly
/// before `waylode_lib::run()` spawns worker threads or initializes GTK.
#[cfg(target_os = "linux")]
pub fn apply_pre_runtime_guard(args: &[OsString]) -> &'static GuardDecision {
    let safe_mode_reason = crate::mods::safe_mode_requested_in_env_or_args(args);
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let crash_history = crate::logging::pre_runtime_log_dir()
        .map(|dir| inspect_crash_history(&dir.join("crash"), now_secs))
        .unwrap_or(CrashHistory::Clean);
    let has_drm = has_readable_drm_render_node(Path::new(DEFAULT_DRI_DIR));

    let mut existing_env = BTreeMap::new();
    for &(key, _) in &FALLBACK_PROFILE {
        if let Some(val) = std::env::var_os(key) {
            existing_env.insert(key.to_string(), val.to_string_lossy().into_owned());
        }
    }

    let decision = evaluate(safe_mode_reason, crash_history, has_drm, &existing_env);
    for &(key, value) in &decision.applied_env {
        // SAFETY: Called from `main()` before `waylode_lib::run()` spawns any
        // threads (async runtime, rayon pool, or GTK/WebKit).
        std::env::set_var(key, value);
    }

    RECORDED_DECISION.get_or_init(|| decision)
}

/// Logs the Linux WebKitGTK renderer mode and trigger reason recorded before
/// runtime initialization. Safe to call on non-Linux targets (no-op when no
/// decision was recorded).
pub fn log_startup_decision() {
    if let Some(decision) = recorded_decision() {
        log::info!(target: "setup", "{}", decision.describe());
    }
}

/// Resolves `<log dir>/crash` for pre-runtime inspection if a log directory is
/// available. Exposed for diagnostics/tests.
#[allow(dead_code)]
pub fn pre_runtime_crash_dir() -> Option<PathBuf> {
    crate::logging::pre_runtime_log_dir().map(|dir| dir.join("crash"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn env_map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn healthy_drm_node_with_no_triggers_keeps_hardware_rendering() {
        let decision = evaluate(None, CrashHistory::Clean, true, &BTreeMap::new());
        assert_eq!(decision.mode, RendererMode::Hardware);
        assert!(decision.triggers.is_empty());
        assert!(decision.applied_env.is_empty());
        assert!(decision.preserved_overrides.is_empty());
        assert!(decision.describe().contains("mode=hardware"));
    }

    #[test]
    fn safe_mode_applies_full_shm_cpu_profile() {
        let decision = evaluate(
            Some("Started with --safe-mode / --no-mods flag".into()),
            CrashHistory::Clean,
            true,
            &BTreeMap::new(),
        );
        assert_eq!(decision.mode, RendererMode::AdaptiveFallback);
        assert_eq!(decision.applied_env, FALLBACK_PROFILE.to_vec());
        assert!(decision.preserved_overrides.is_empty());
        assert!(decision.describe().contains("mode=adaptive_fallback"));
        assert!(decision.describe().contains("safe mode"));
    }

    #[test]
    fn missing_drm_render_node_applies_full_shm_cpu_profile() {
        let decision = evaluate(None, CrashHistory::Clean, false, &BTreeMap::new());
        assert_eq!(decision.mode, RendererMode::AdaptiveFallback);
        assert_eq!(
            decision.triggers,
            vec![FallbackTrigger::NoHardwareDrmRenderNode]
        );
        assert_eq!(decision.applied_env, FALLBACK_PROFILE.to_vec());
        assert!(decision.describe().contains("/dev/dri/renderD*"));
    }

    #[test]
    fn prior_crash_loop_or_unclean_launch_applies_fallback() {
        let loop_decision = evaluate(
            None,
            CrashHistory::CrashLoop {
                unclean_count: 3,
                window_secs: 300,
            },
            true,
            &BTreeMap::new(),
        );
        assert_eq!(loop_decision.mode, RendererMode::AdaptiveFallback);
        assert_eq!(loop_decision.applied_env, FALLBACK_PROFILE.to_vec());
        assert!(loop_decision.describe().contains("crash loop"));

        let unclean_decision = evaluate(
            None,
            CrashHistory::UncleanPreviousLaunch("session.json"),
            true,
            &BTreeMap::new(),
        );
        assert_eq!(unclean_decision.mode, RendererMode::AdaptiveFallback);
        assert_eq!(unclean_decision.applied_env, FALLBACK_PROFILE.to_vec());
        assert!(unclean_decision
            .describe()
            .contains("unclean previous launch"));
    }

    #[test]
    fn caller_supplied_env_overrides_are_never_overwritten() {
        // Partial caller override with a fallback trigger: preserves the caller's
        // variable and applies only the remaining unset variables.
        let existing = env_map(&[
            ("WEBKIT_DISABLE_DMABUF_RENDERER", "1"),
            ("LIBGL_ALWAYS_SOFTWARE", "0"),
        ]);
        let decision = evaluate(None, CrashHistory::Clean, false, &existing);
        assert_eq!(decision.mode, RendererMode::AdaptiveFallback);
        assert_eq!(
            decision.applied_env,
            vec![
                ("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1"),
                ("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "1"),
            ]
        );
        assert_eq!(
            decision.preserved_overrides,
            vec![
                ("WEBKIT_DISABLE_DMABUF_RENDERER", "1".to_string()),
                ("LIBGL_ALWAYS_SOFTWARE", "0".to_string()),
            ]
        );
        let line = decision.describe();
        assert!(line.contains(
            "caller_overrides=[WEBKIT_DISABLE_DMABUF_RENDERER=1, LIBGL_ALWAYS_SOFTWARE=0]"
        ));

        // Caller override on a healthy GPU: preserves caller override and applies nothing.
        let healthy_override = evaluate(
            None,
            CrashHistory::Clean,
            true,
            &env_map(&[("WEBKIT_DISABLE_DMABUF_RENDERER", "1")]),
        );
        assert_eq!(healthy_override.mode, RendererMode::CallerOverride);
        assert!(healthy_override.applied_env.is_empty());
        assert_eq!(
            healthy_override.preserved_overrides,
            vec![("WEBKIT_DISABLE_DMABUF_RENDERER", "1".to_string())]
        );

        // Full caller override with a fallback trigger: applies nothing, reports CallerOverride.
        let all_set = env_map(&[
            ("WEBKIT_DISABLE_DMABUF_RENDERER", "1"),
            ("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "0"),
            ("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "0"),
            ("LIBGL_ALWAYS_SOFTWARE", "0"),
        ]);
        let full_override = evaluate(None, CrashHistory::Clean, false, &all_set);
        assert_eq!(full_override.mode, RendererMode::CallerOverride);
        assert!(full_override.applied_env.is_empty());
        assert_eq!(full_override.preserved_overrides.len(), 4);
    }

    #[test]
    fn inspect_crash_history_detects_crash_loop_unclean_session_and_clean_launches() {
        let dir = TempDir::new().unwrap();
        let crash = dir.path();

        // Missing directory/files -> Clean (non-fatal).
        assert_eq!(inspect_crash_history(crash, 1_000), CrashHistory::Clean);

        // Clean launches -> Clean.
        fs::write(
            crash.join(LAUNCHES_FILE),
            r#"{"schema":1,"launches":[{"session_id":"1-900","at":900,"clean":true}]}"#,
        )
        .unwrap();
        assert_eq!(inspect_crash_history(crash, 1_000), CrashHistory::Clean);

        // Surviving session.json -> UncleanPreviousLaunch.
        fs::write(crash.join(SESSION_FILE), r#"{"schema":1}"#).unwrap();
        assert_eq!(
            inspect_crash_history(crash, 1_000),
            CrashHistory::UncleanPreviousLaunch("session.json")
        );

        // Latest launch unclean in launches.json -> UncleanPreviousLaunch.
        fs::remove_file(crash.join(SESSION_FILE)).unwrap();
        fs::write(
            crash.join(LAUNCHES_FILE),
            r#"{"schema":1,"launches":[{"session_id":"1-800","at":800,"clean":true},{"session_id":"2-950","at":950,"clean":false}]}"#,
        )
        .unwrap();
        assert_eq!(
            inspect_crash_history(crash, 1_000),
            CrashHistory::UncleanPreviousLaunch("launches.json")
        );

        // Three unclean launches within 5 minutes -> CrashLoop.
        fs::write(
            crash.join(LAUNCHES_FILE),
            r#"{"schema":1,"launches":[{"session_id":"1-800","at":800,"clean":false},{"session_id":"2-900","at":900,"clean":false},{"session_id":"3-950","at":950,"clean":false}]}"#,
        )
        .unwrap();
        assert_eq!(
            inspect_crash_history(crash, 1_000),
            CrashHistory::CrashLoop {
                unclean_count: 3,
                window_secs: CRASH_LOOP_WINDOW_SECS,
            }
        );
    }

    #[test]
    fn inspect_crash_history_is_readonly_and_non_fatal_on_corrupt_or_oversized_files() {
        let dir = TempDir::new().unwrap();
        let crash = dir.path();

        let corrupt_launches = crash.join(LAUNCHES_FILE);
        let corrupt_session = crash.join(SESSION_FILE);
        fs::write(&corrupt_launches, b"{not valid json").unwrap();
        fs::write(
            &corrupt_session,
            vec![b'x'; (CRASH_MAX_FILE_BYTES + 16) as usize],
        )
        .unwrap();

        assert_eq!(inspect_crash_history(crash, 1_000), CrashHistory::Clean);
        // Must remain strictly read-only: files are not removed or altered.
        assert!(corrupt_launches.exists());
        assert!(corrupt_session.exists());

        // Wrong schema version is ignored non-fatally.
        fs::write(
            &corrupt_launches,
            r#"{"schema":99,"launches":[{"at":999,"clean":false}]}"#,
        )
        .unwrap();
        fs::write(&corrupt_session, r#"{"schema":99}"#).unwrap();
        assert_eq!(inspect_crash_history(crash, 1_000), CrashHistory::Clean);
    }

    #[test]
    fn drm_render_node_detection_handles_missing_empty_and_readable_nodes() {
        let dir = TempDir::new().unwrap();
        assert!(!has_readable_drm_render_node(&dir.path().join("missing")));
        assert!(!has_readable_drm_render_node(dir.path()));

        // Non-render nodes (e.g. card0, controlD64) do not count.
        fs::write(dir.path().join("card0"), b"").unwrap();
        fs::write(dir.path().join("renderD"), b"").unwrap();
        fs::write(dir.path().join("renderDabc"), b"").unwrap();
        assert!(!has_readable_drm_render_node(dir.path()));

        // A readable renderD128 node counts as a healthy hardware render node.
        let node = dir.path().join("renderD128");
        fs::write(&node, b"").unwrap();
        assert!(has_readable_drm_render_node(dir.path()));
    }
}
