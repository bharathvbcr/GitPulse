pub mod css_sanitizer;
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
        Self {
            registry: Arc::new(Mutex::new(registry::ModRegistry::load(&root))),
            watcher: Mutex::new(None),
        }
    }

    /// Synchronizes `ModWatcher` with the installed mod set: starts watching
    /// only when at least one mod is installed and safe mode is off, and drops
    /// the watcher handle when zero mods remain (or safe mode is turned on).
    pub fn sync_watcher<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>) {
        self.sync_watcher_with(|root| watcher::ModWatcher::start(app.clone(), root));
    }

    pub(crate) fn sync_watcher_with<F>(&self, start: F)
    where
        F: FnOnce(&std::path::Path) -> Result<watcher::ModWatcher, String>,
    {
        let (has_mods, root) = {
            let reg = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (reg.has_installed_mods(), reg.root_dir.clone())
        };
        let mut guard = self
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !has_mods || is_safe_mode() {
            *guard = None;
            return;
        }
        if guard.is_none() {
            match start(&root) {
                Ok(w) => *guard = Some(w),
                Err(error) => {
                    log::warn!(target: "mods", "mod watcher did not start: {error}");
                }
            }
        }
    }
}

#[cfg(test)]
mod demand_watcher_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_state(root: &std::path::Path) -> ModsState {
        ModsState {
            registry: Arc::new(Mutex::new(registry::ModRegistry::load(root))),
            watcher: Mutex::new(None),
        }
    }

    fn write_mod(root: &std::path::Path, id: &str) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            format!(
                r#"{{"schema_version":1,"id":"{id}","name":"Test {id}","version":"1.0.0","kind":"theme"}}"#
            ),
        )
        .unwrap();
    }

    fn dummy_watcher(root: &std::path::Path) -> Result<watcher::ModWatcher, String> {
        watcher::ModWatcher::start_headless(root)
    }

    #[test]
    fn mod_watcher_is_demand_driven_across_boot_install_and_uninstall() {
        set_safe_mode(false, None);
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let starts = AtomicUsize::new(0);

        // Boot with zero installed mods: watcher must not start.
        state.sync_watcher_with(|root| {
            starts.fetch_add(1, Ordering::SeqCst);
            dummy_watcher(root)
        });
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(state.watcher.lock().unwrap().is_none());

        // Install first mod: watcher starts on demand.
        write_mod(dir.path(), "alpha");
        state.sync_watcher_with(|root| {
            starts.fetch_add(1, Ordering::SeqCst);
            dummy_watcher(root)
        });
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(state.watcher.lock().unwrap().is_some());

        // Install second mod: existing watcher stays active without restarting.
        write_mod(dir.path(), "beta");
        state.sync_watcher_with(|root| {
            starts.fetch_add(1, Ordering::SeqCst);
            dummy_watcher(root)
        });
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(state.watcher.lock().unwrap().is_some());

        // Uninstall one mod while another remains: watcher stays active.
        state.registry.lock().unwrap().remove_mod("alpha").unwrap();
        state.sync_watcher_with(|root| {
            starts.fetch_add(1, Ordering::SeqCst);
            dummy_watcher(root)
        });
        assert!(state.watcher.lock().unwrap().is_some());

        // Uninstall final mod: watcher handle is dropped.
        state.registry.lock().unwrap().remove_mod("beta").unwrap();
        state.sync_watcher_with(|root| {
            starts.fetch_add(1, Ordering::SeqCst);
            dummy_watcher(root)
        });
        assert!(state.watcher.lock().unwrap().is_none());
    }
}
