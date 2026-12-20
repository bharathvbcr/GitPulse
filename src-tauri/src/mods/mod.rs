// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod css_sanitizer;
pub mod package;
pub mod registry;
pub mod schema;
pub mod watcher;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadState {
    Pending,
    Loading,
    Ready,
}

struct LoadReadyGuard {
    state: Arc<(Mutex<LoadState>, Condvar)>,
}

impl Drop for LoadReadyGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = LoadState::Ready;
        cvar.notify_all();
    }
}

/// Shareable handle for background population and command-side waiting on the
/// deferred mod registry load.
#[derive(Clone)]
pub struct ModsLoader {
    pub registry: Arc<Mutex<registry::ModRegistry>>,
    load_state: Arc<(Mutex<LoadState>, Condvar)>,
}

impl ModsLoader {
    /// Populates the mod registry from disk if it has not already been loaded.
    /// Disk I/O runs without holding the registry mutex; a drop guard ensures
    /// waiters are always woken even if loading panics.
    pub fn populate_from_disk(&self) {
        let should_load = {
            let (lock, _) = &*self.load_state;
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *state == LoadState::Pending {
                *state = LoadState::Loading;
                true
            } else {
                false
            }
        };
        if !should_load {
            return;
        }
        let _guard = LoadReadyGuard {
            state: Arc::clone(&self.load_state),
        };
        let root = {
            let reg = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.root_dir.clone()
        };
        let loaded = registry::ModRegistry::load(&root);
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *reg = loaded;
    }

    /// Blocks until the mod registry has been populated from disk. If no
    /// background load has started yet (`Pending`), populates synchronously as
    /// a deadlock-free fallback.
    pub fn ensure_loaded(&self) {
        let need_sync_load = {
            let (lock, cvar) = &*self.load_state;
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match *state {
                LoadState::Ready => return,
                LoadState::Pending => {
                    *state = LoadState::Loading;
                    true
                }
                LoadState::Loading => {
                    while *state == LoadState::Loading {
                        state = cvar
                            .wait(state)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    false
                }
            }
        };
        if need_sync_load {
            let _guard = LoadReadyGuard {
                state: Arc::clone(&self.load_state),
            };
            let root = {
                let reg = self
                    .registry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                reg.root_dir.clone()
            };
            let loaded = registry::ModRegistry::load(&root);
            let mut reg = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *reg = loaded;
        }
    }

    /// Returns true once disk population has completed.
    pub fn is_loaded(&self) -> bool {
        let (lock, _) = &*self.load_state;
        *lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            == LoadState::Ready
    }
}

pub struct ModsState {
    pub registry: Arc<Mutex<registry::ModRegistry>>,
    pub watcher: Mutex<Option<watcher::ModWatcher>>,
    load_state: Arc<(Mutex<LoadState>, Condvar)>,
}

impl ModsState {
    /// Creates an empty `ModsState` without performing disk I/O. The desktop
    /// shell manages this before creating the main WebView and populates it
    /// asynchronously on a background thread via [`ModsLoader::populate_from_disk`].
    pub fn empty() -> Self {
        let root = mods_root_dir().unwrap_or_else(|_| std::env::temp_dir().join("waylode-mods"));
        Self::empty_at(root)
    }

    /// Creates an empty `ModsState` rooted at `root` without touching disk.
    pub fn empty_at(root: PathBuf) -> Self {
        Self {
            registry: Arc::new(Mutex::new(registry::ModRegistry::empty(root))),
            watcher: Mutex::new(None),
            load_state: Arc::new((Mutex::new(LoadState::Pending), Condvar::new())),
        }
    }

    pub fn load_default() -> Self {
        let root = mods_root_dir().unwrap_or_else(|_| std::env::temp_dir().join("waylode-mods"));
        Self {
            registry: Arc::new(Mutex::new(registry::ModRegistry::load(&root))),
            watcher: Mutex::new(None),
            load_state: Arc::new((Mutex::new(LoadState::Ready), Condvar::new())),
        }
    }

    pub fn loader(&self) -> ModsLoader {
        ModsLoader {
            registry: Arc::clone(&self.registry),
            load_state: Arc::clone(&self.load_state),
        }
    }

    pub fn populate_from_disk(&self) {
        self.loader().populate_from_disk();
    }

    pub fn ensure_loaded(&self) {
        self.loader().ensure_loaded();
    }
}
