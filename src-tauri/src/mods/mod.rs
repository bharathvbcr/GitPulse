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
    registry: Arc<Mutex<Option<registry::ModRegistry>>>,
    pub watcher: Mutex<Option<watcher::ModWatcher>>,
}

impl ModsState {
    /// Creates an unloaded `ModsState` with zero synchronous disk I/O.
    ///
    /// Registered before window creation so startup does not scan the mods
    /// directory synchronously; post-window setup warms it off the main thread,
    /// and any command arriving earlier initializes it on demand.
    pub fn deferred() -> Self {
        Self {
            registry: Arc::new(Mutex::new(None)),
            watcher: Mutex::new(None),
        }
    }

    pub fn load_default() -> Self {
        let root = mods_root_dir().unwrap_or_else(|_| std::env::temp_dir().join("waylode-mods"));
        Self {
            registry: Arc::new(Mutex::new(Some(registry::ModRegistry::load(&root)))),
            watcher: Mutex::new(None),
        }
    }

    /// Returns whether the mod registry has already been loaded from disk.
    pub fn is_loaded(&self) -> bool {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Returns a clone of the shared lazy registry handle for off-thread commands.
    pub fn registry_handle(&self) -> Arc<Mutex<Option<registry::ModRegistry>>> {
        Arc::clone(&self.registry)
    }

    /// Ensures the registry is loaded from disk, returning the loaded root directory.
    pub fn warm(&self) -> PathBuf {
        Self::with_registry_handle(&self.registry, |reg| reg.root_dir.clone())
    }

    /// Locks the registry handle, lazily loading from disk on first access.
    pub fn with_registry_handle<R>(
        handle: &Mutex<Option<registry::ModRegistry>>,
        f: impl FnOnce(&mut registry::ModRegistry) -> R,
    ) -> R {
        let mut guard = handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reg = guard.get_or_insert_with(|| {
            let root =
                mods_root_dir().unwrap_or_else(|_| std::env::temp_dir().join("waylode-mods"));
            registry::ModRegistry::load(&root)
        });
        f(reg)
    }
}
