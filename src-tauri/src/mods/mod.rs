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

/// True when `root` already exists as a directory and contains at least one
/// non-hidden subdirectory (an installed mod directory).
///
/// Used at boot so installations with zero mods skip creating `root` and
/// spawning the recursive `waylode-mod-watcher` thread.
pub fn has_installed_mods(root: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.is_dir()
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.'))
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_installed_mods_is_false_when_root_is_absent_or_empty() {
        let dir = tempfile::tempdir().unwrap();
        let absent = dir.path().join("mods");
        assert!(!has_installed_mods(&absent));
        assert!(!absent.exists(), "checking must not create the mods dir");

        std::fs::create_dir_all(&absent).unwrap();
        assert!(!has_installed_mods(&absent));

        // Files and hidden directories do not count as installed mods.
        std::fs::write(absent.join("state.json"), "{}").unwrap();
        std::fs::create_dir_all(absent.join(".staging")).unwrap();
        assert!(!has_installed_mods(&absent));

        // A non-hidden subdirectory counts as an installed mod directory.
        std::fs::create_dir_all(absent.join("my-theme")).unwrap();
        assert!(has_installed_mods(&absent));
    }
}
