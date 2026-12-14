//! Supervised file watcher for `<config_dir>/settings.json`.
//!
//! Emits [`super::EVENT_SETTINGS_CHANGED`] whenever `settings.json` is edited
//! externally (e.g. via Git dotfiles sync or `$EDITOR`) so frontend Svelte
//! stores stay in sync with disk.

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Runtime};

use super::{EVENT_SETTINGS_CHANGED, SETTINGS_FILENAME};

/// Holds the active `notify` watcher handle for `<config_dir>/settings.json`.
pub struct SettingsWatcher {
    _watcher: RecommendedWatcher,
}

impl SettingsWatcher {
    /// Starts watching `config_dir` (non-recursively) for modifications to `settings.json`.
    pub fn start<R: Runtime>(app: AppHandle<R>, config_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(config_dir).map_err(|e| e.to_string())?;
        let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        })
        .map_err(|e| e.to_string())?;
        watcher
            .watch(config_dir, RecursiveMode::NonRecursive)
            .map_err(|e| e.to_string())?;

        crate::supervisor::spawn_once("waylode-settings-watcher", "settings watcher", move || {
            let quiet = Duration::from_millis(250);
            let mut last_event: Option<Instant> = None;
            loop {
                let wait = last_event.map(|at| quiet.saturating_sub(at.elapsed()));
                let received = match wait {
                    Some(d) => rx.recv_timeout(d),
                    None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                match received {
                    Ok(Ok(event)) => {
                        let touches_settings = event.paths.iter().any(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n == SETTINGS_FILENAME)
                        });
                        if touches_settings {
                            last_event = Some(Instant::now());
                        }
                    }
                    Ok(Err(_)) => {}
                    Err(RecvTimeoutError::Timeout) => {
                        if last_event.take().is_some() {
                            let _ = app.emit(EVENT_SETTINGS_CHANGED, ());
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        if last_event.take().is_some() {
                            let _ = app.emit(EVENT_SETTINGS_CHANGED, ());
                        }
                        break;
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;

        Ok(Self { _watcher: watcher })
    }
}
