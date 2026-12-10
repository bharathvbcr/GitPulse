pub mod css_sanitizer;
pub mod package;
pub mod registry;
pub mod schema;
pub mod watcher;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static SAFE_MODE: AtomicBool = AtomicBool::new(false);
static SAFE_MODE_REASON: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static MODS_REVISION: AtomicU64 = AtomicU64::new(0);

/// Returns the next strictly monotonic revision for mod snapshots and change
/// notifications so the frontend can ignore stale or already-adopted events.
pub fn next_mods_revision() -> u64 {
    MODS_REVISION.fetch_add(1, Ordering::SeqCst) + 1
}

fn reason_lock() -> &'static Mutex<Option<String>> {
    SAFE_MODE_REASON.get_or_init(|| Mutex::new(None))
}

pub fn set_safe_mode(on: bool, reason: Option<String>) {
    SAFE_MODE.store(on, Ordering::SeqCst);
    let mut guard = reason_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = if on { reason } else { None };
}

pub fn is_safe_mode() -> bool {
    SAFE_MODE.load(Ordering::SeqCst)
}

pub fn safe_mode_reason() -> Option<String> {
    reason_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub fn safe_mode_requested_in_env_or_args(args: &[std::ffi::OsString]) -> Option<String> {
    if args.iter().any(|a| a == "--safe-mode" || a == "--no-mods") {
        return Some("Started with --safe-mode / --no-mods flag".into());
    }
    if crate::env_compat::is_truthy_compat("WAYLODE_SAFE_MODE", "GITPULSE_SAFE_MODE") {
        return Some("Started with WAYLODE_SAFE_MODE=1".into());
    }
    None
}

pub fn mods_root_dir() -> Result<PathBuf, String> {
    if let Ok(override_dir) = std::env::var("WAYLODE_MODS_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let cfg = crate::tool_config::config_path().map_err(|e| e.to_string())?;
    let parent = cfg
        .parent()
        .ok_or_else(|| "Unable to determine Waylode config directory".to_string())?;
    Ok(parent.join("mods"))
}

pub struct ModsState {
    pub registry: Arc<Mutex<registry::ModRegistry>>,
    pub watcher: Mutex<Option<watcher::ModWatcher>>,
}

impl ModsState {
    pub fn load_default() -> Self {
        let root = mods_root_dir().unwrap_or_else(|_| std::env::temp_dir().join("waylode-mods"));
        Self {
            registry: Arc::new(Mutex::new(registry::ModRegistry::load(&root))),
            watcher: Mutex::new(None),
        }
    }
}
