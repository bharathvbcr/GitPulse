pub mod css_sanitizer;
pub mod fs_guard;
pub mod package;
pub mod registry;
pub mod schema;
pub mod watcher;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static SAFE_MODE: AtomicBool = AtomicBool::new(false);
static SAFE_MODE_REASON: OnceLock<Mutex<Option<String>>> = OnceLock::new();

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
        Self::with_root(root)
    }

    /// Creates a `ModsState` backed by a specific mods root directory.
    pub fn with_root(root: PathBuf) -> Self {
        Self {
            registry: Arc::new(Mutex::new(registry::ModRegistry::load(&root))),
            watcher: Mutex::new(None),
        }
    }

    /// Updates Safe Mode state, drops `ModWatcher` when entering Safe Mode to
    /// release OS file watches, starts `ModWatcher` when exiting Safe Mode if
    /// not already running, and emits `EVENT_MODS_CHANGED`.
    pub fn apply_safe_mode<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        on: bool,
        reason: Option<String>,
    ) {
        use tauri::Emitter as _;

        set_safe_mode(on, reason);
        let mut guard = self
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if on {
            *guard = None;
        } else if guard.is_none() {
            let root = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .root_dir
                .clone();
            match watcher::ModWatcher::start(app.clone(), &root) {
                Ok(w) => *guard = Some(w),
                Err(e) => {
                    log::warn!(target: "mods", "Failed to start mod watcher: {e}");
                }
            }
        }
        drop(guard);
        let _ = app.emit(watcher::EVENT_MODS_CHANGED, ());
    }
}

#[cfg(test)]
pub(crate) fn safe_mode_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tauri::Listener as _;

    #[test]
    fn apply_safe_mode_drops_and_restarts_watcher_and_emits_mods_changed() {
        let _guard = safe_mode_test_lock();
        let tmp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = ModsState::with_root(tmp.path().to_path_buf());

        let events = Arc::new(AtomicUsize::new(0));
        let events_clone = Arc::clone(&events);
        app.listen(watcher::EVENT_MODS_CHANGED, move |_| {
            events_clone.fetch_add(1, Ordering::SeqCst);
        });

        // Booting in Safe Mode keeps the watcher stopped.
        state.apply_safe_mode(app.handle(), true, Some("safe boot".into()));
        assert!(is_safe_mode());
        assert!(state.watcher.lock().unwrap().is_none());
        assert_eq!(events.load(Ordering::SeqCst), 1);

        // Exiting Safe Mode starts the watcher immediately and emits an event.
        state.apply_safe_mode(app.handle(), false, None);
        assert!(!is_safe_mode());
        assert!(state.watcher.lock().unwrap().is_some());
        assert_eq!(events.load(Ordering::SeqCst), 2);

        // Re-entering Safe Mode drops the watcher to release OS watches.
        state.apply_safe_mode(app.handle(), true, Some("manual".into()));
        assert!(is_safe_mode());
        assert!(state.watcher.lock().unwrap().is_none());
        assert_eq!(events.load(Ordering::SeqCst), 3);

        // Clean up global Safe Mode state for other tests.
        set_safe_mode(false, None);
    }
}
