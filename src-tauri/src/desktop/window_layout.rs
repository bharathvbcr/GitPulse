//! Rust-managed native multi-window layout store for detached diff and terminal
//! windows.
//!
//! Detached windows are created and tracked natively in Rust under
//! `waylode-popout-*` labels so their identifiers, kinds, repository paths, and
//! physical bounds persist atomically to `window_layout.json` in the app data
//! directory across cold restarts and hibernation wakes.
//!
//! - On normal close (`WindowEvent::Destroyed`), the entry is removed from the
//!   registry and manifest.
//! - During hibernation teardown (`prepare_hibernate_main` /
//!   `finalize_hibernate_destroy`) or app quit (`RunEvent::ExitRequested` /
//!   `RunEvent::Exit`), detached windows are preserved in the manifest so wake
//!   or the next cold launch restores the exact layout.
//! - On safe-mode launch, restoration is skipped while the saved manifest file
//!   remains intact on disk.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window,
    WindowEvent,
};

use super::hibernate::{apply_clamped_geometry, WindowGeometry};
use super::DesktopState;

/// Label prefix shared with `src-tauri/capabilities/popout.json`.
pub const POPOUT_LABEL_PREFIX: &str = "waylode-popout-";
/// Maximum detached windows persisted or restored to prevent runaway webviews.
pub const MAX_DETACHED_WINDOWS: usize = 12;
/// Minimum physical/logical width enforced for detached windows.
pub const MIN_DETACHED_WIDTH: u32 = 480;
/// Minimum physical/logical height enforced for detached windows.
pub const MIN_DETACHED_HEIGHT: u32 = 320;
/// Default size for a detached diff window.
pub const DEFAULT_DIFF_SIZE: (u32, u32) = (1180, 820);
/// Default size for a detached terminal window.
pub const DEFAULT_TERMINAL_SIZE: (u32, u32) = (960, 620);

const MANIFEST_FILE_NAME: &str = "window_layout.json";
const MANIFEST_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_REPO_PATH_CHARS: usize = 4096;
const MAX_ID_CHARS: usize = 128;
const DEBOUNCE_WRITE_DELAY: Duration = Duration::from_millis(300);

/// Kind of detached popout window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetachedWindowKind {
    Diff,
    Terminal,
}

impl DetachedWindowKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Diff => "diff",
            Self::Terminal => "terminal",
        }
    }

    pub const fn default_size(self) -> (u32, u32) {
        match self {
            Self::Diff => DEFAULT_DIFF_SIZE,
            Self::Terminal => DEFAULT_TERMINAL_SIZE,
        }
    }

    pub const fn title_prefix(self) -> &'static str {
        match self {
            Self::Diff => "Waylode Diff",
            Self::Terminal => "Waylode Terminal",
        }
    }
}

/// Persisted metadata and physical geometry for a single detached window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetachedWindowEntry {
    pub id: String,
    pub kind: DetachedWindowKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<WindowGeometry>,
}

impl DetachedWindowEntry {
    fn sanitized(self) -> Option<Self> {
        let id = self.id.trim();
        if id.is_empty()
            || !id.starts_with(POPOUT_LABEL_PREFIX)
            || id.len() > MAX_ID_CHARS
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        let repo_path = sanitize_repo_path(self.repo_path);
        let geometry = self
            .geometry
            .filter(|g| g.is_valid_for_min(MIN_DETACHED_WIDTH, MIN_DETACHED_HEIGHT));
        Some(Self {
            id: id.to_owned(),
            kind: self.kind,
            repo_path,
            geometry,
        })
    }
}

const fn default_manifest_version() -> u32 {
    MANIFEST_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WindowLayoutManifest {
    #[serde(default = "default_manifest_version")]
    version: u32,
    #[serde(default)]
    windows: Vec<DetachedWindowEntry>,
}

#[derive(Default)]
struct WindowLayoutInner {
    loaded: bool,
    manifest_path: Option<PathBuf>,
    next_seq: u64,
    entries: Vec<DetachedWindowEntry>,
    parked_for_hibernation: HashSet<String>,
}

/// Thread-safe native registry and persistence coordinator owned by `DesktopState`.
#[derive(Default)]
pub struct WindowLayoutState {
    inner: Mutex<WindowLayoutInner>,
    write_gen: AtomicU64,
    hibernating_teardown: AtomicBool,
    shutting_down: AtomicBool,
}

impl WindowLayoutState {
    /// Overrides the manifest path (primarily for isolated unit tests).
    pub fn set_manifest_path(&self, path: PathBuf) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.manifest_path = Some(path);
        inner.loaded = false;
    }

    /// Marks the start of app shutdown and flushes any pending manifest writes.
    pub fn begin_app_shutdown<R: Runtime>(&self, app: &AppHandle<R>) {
        self.shutting_down.store(true, Ordering::Release);
        self.flush_now(app);
    }

    /// Clears the hibernation teardown flag (e.g. when hibernation is cancelled
    /// or wake begins).
    pub fn clear_hibernating_teardown(&self) {
        self.hibernating_teardown.store(false, Ordering::Release);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.parked_for_hibernation.clear();
    }

    fn is_preserving_on_destroy(&self, label: &str) -> bool {
        if self.shutting_down.load(Ordering::Acquire)
            || self.hibernating_teardown.load(Ordering::Acquire)
        {
            return true;
        }
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.parked_for_hibernation.contains(label)
    }

    fn resolve_manifest_path<R: Runtime>(&self, app: &AppHandle<R>) -> Option<PathBuf> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(path) = inner.manifest_path.clone() {
            return Some(path);
        }
        let resolved = default_manifest_path(app);
        if let Some(ref path) = resolved {
            inner.manifest_path = Some(path.clone());
        }
        resolved
    }

    /// Loads the manifest from disk once if not yet loaded.
    pub fn ensure_loaded<R: Runtime>(&self, app: &AppHandle<R>) {
        {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if inner.loaded {
                return;
            }
        }
        let path = self.resolve_manifest_path(app);
        let loaded_entries = path
            .as_deref()
            .map(read_manifest_entries)
            .unwrap_or_default();

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.loaded {
            return;
        }
        inner.loaded = true;
        if inner.entries.is_empty() {
            inner.entries = loaded_entries;
        } else {
            // Merge without duplicating IDs or exceeding the cap.
            for entry in loaded_entries {
                if inner.entries.len() >= MAX_DETACHED_WINDOWS {
                    break;
                }
                if !inner.entries.iter().any(|e| e.id == entry.id) {
                    inner.entries.push(entry);
                }
            }
        }
    }

    /// Lists all tracked detached window entries.
    pub fn list<R: Runtime>(&self, app: &AppHandle<R>) -> Vec<DetachedWindowEntry> {
        self.ensure_loaded(app);
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .clone()
    }

    /// Clears all persisted detached window entries and updates the manifest on disk.
    pub fn clear<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), String> {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.loaded = true;
            inner.entries.clear();
            inner.parked_for_hibernation.clear();
        }
        self.write_gen.fetch_add(1, Ordering::AcqRel);
        self.flush_to_disk(app)
    }

    /// Snapshots live geometry of all open tracked detached windows and flushes
    /// the manifest to disk before hibernation teardown.
    pub fn capture_open_windows<R: Runtime>(&self, app: &AppHandle<R>) {
        self.ensure_loaded(app);
        let labels: Vec<String> = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.entries.iter().map(|e| e.id.clone()).collect()
        };

        let mut updates: Vec<(String, WindowGeometry)> = Vec::new();
        for label in labels {
            if let Some(win) = app.get_webview_window(&label) {
                if let Some(geom) = capture_detached_geometry(&win.as_ref().window()) {
                    updates.push((label, geom));
                }
            }
        }

        if !updates.is_empty() {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (label, geom) in updates {
                if let Some(entry) = inner.entries.iter_mut().find(|e| e.id == label) {
                    entry.geometry = Some(merge_geometry(entry.geometry, geom));
                }
            }
        }

        if let Err(err) = self.flush_to_disk(app) {
            log::warn!(
                target: "desktop",
                "Could not flush detached window layout before hibernation: {err}"
            );
        }
    }

    /// Closes open detached windows cleanly for hibernation teardown while
    /// preserving their manifest entries for wake restoration.
    pub fn teardown_for_hibernation<R: Runtime>(&self, app: &AppHandle<R>) -> usize {
        self.hibernating_teardown.store(true, Ordering::Release);
        let labels: Vec<String> = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids: Vec<String> = inner.entries.iter().map(|e| e.id.clone()).collect();
            for id in &ids {
                inner.parked_for_hibernation.insert(id.clone());
            }
            ids
        };

        let mut closed = 0;
        for label in labels {
            if let Some(win) = app.get_webview_window(&label) {
                if let Err(err) = win.destroy() {
                    log::warn!(
                        target: "desktop",
                        "Could not destroy detached window {label} for hibernation: {err}"
                    );
                } else {
                    closed += 1;
                }
            }
        }
        closed
    }

    /// Immediately writes the current manifest state to disk if a path is available.
    pub fn flush_now<R: Runtime>(&self, app: &AppHandle<R>) {
        if let Err(err) = self.flush_to_disk(app) {
            log::warn!(target: "desktop", "Could not flush detached window layout: {err}");
        }
    }

    fn allocate_label<R: Runtime>(&self, app: &AppHandle<R>, kind: DetachedWindowKind) -> Result<String, String> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.entries.len() >= MAX_DETACHED_WINDOWS {
            return Err(format!(
                "Maximum number of detached windows ({MAX_DETACHED_WINDOWS}) reached"
            ));
        }
        loop {
            inner.next_seq = inner.next_seq.wrapping_add(1);
            let candidate = format!("{POPOUT_LABEL_PREFIX}{}-{}", kind.as_str(), inner.next_seq);
            let in_registry = inner.entries.iter().any(|e| e.id == candidate);
            let in_runtime = app.get_webview_window(&candidate).is_some();
            if !in_registry && !in_runtime {
                return Ok(candidate);
            }
        }
    }

    fn upsert_entry(&self, entry: DetachedWindowEntry) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.loaded = true;
        if let Some(existing) = inner.entries.iter_mut().find(|e| e.id == entry.id) {
            *existing = entry;
        } else if inner.entries.len() < MAX_DETACHED_WINDOWS {
            inner.entries.push(entry);
        }
    }

    fn update_geometry(&self, label: &str, geom: WindowGeometry) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = inner.entries.iter_mut().find(|e| e.id == label) else {
            return false;
        };
        let next = merge_geometry(entry.geometry, geom);
        if entry.geometry == Some(next) {
            return false;
        }
        entry.geometry = Some(next);
        true
    }

    fn remove_entry(&self, label: &str) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = inner.entries.len();
        inner.entries.retain(|e| e.id != label);
        inner.entries.len() != before
    }

    fn flush_to_disk<R: Runtime>(&self, app: &AppHandle<R>) -> Result<(), String> {
        let Some(path) = self.resolve_manifest_path(app) else {
            return Ok(());
        };
        let entries = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.entries.clone()
        };
        write_manifest_entries(&path, &entries)
    }

    fn schedule_debounced_write<R: Runtime>(&self, app: &AppHandle<R>) {
        let Some(path) = self.resolve_manifest_path(app) else {
            return;
        };
        let expected_gen = self.write_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let handle = app.clone();
        let _ = std::thread::Builder::new()
            .name("window-layout-flush".into())
            .spawn(move || {
                std::thread::sleep(DEBOUNCE_WRITE_DELAY);
                let Some(desktop) = handle.try_state::<DesktopState>() else {
                    return;
                };
                if desktop.window_layout.write_gen.load(Ordering::Acquire) != expected_gen {
                    return;
                }
                let entries = {
                    let inner = desktop
                        .window_layout
                        .inner
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    inner.entries.clone()
                };
                if let Err(err) = write_manifest_entries(&path, &entries) {
                    log::warn!(
                        target: "desktop",
                        "Debounced window layout write failed: {err}"
                    );
                }
            });
    }
}

/// Returns whether safe mode is active (either crash-loop safe mode or
/// explicit `--safe-mode` / env flag).
pub fn is_safe_mode_active() -> bool {
    crate::logging::crash::safe_mode() || crate::mods::is_safe_mode()
}

/// Builds a relative popout URL (`index.html?popout=<kind>[&repo=<encoded>]`).
pub fn popout_relative_url(kind: DetachedWindowKind, repo_path: Option<&str>) -> String {
    let mut url = format!("index.html?popout={}", kind.as_str());
    if let Some(repo) = repo_path.map(str::trim).filter(|r| !r.is_empty()) {
        url.push_str("&repo=");
        url.push_str(&encode_query_component(repo));
    }
    url
}

/// Builds the native window title matching `popoutWindowTitle` in `src/lib/windowing/popout.ts`.
pub fn popout_window_title(kind: DetachedWindowKind, repo_path: Option<&str>) -> String {
    let base = kind.title_prefix();
    let Some(repo) = repo_path.map(str::trim).filter(|r| !r.is_empty()) else {
        return base.to_owned();
    };
    let leaf = repo
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .next_back();
    match leaf {
        Some(name) => format!("{base} — {name}"),
        None => base.to_owned(),
    }
}

/// Creates a new detached window natively on the main thread, records it in
/// `DesktopState::window_layout`, and persists the layout manifest.
pub fn open_detached_window<R: Runtime>(
    app: &AppHandle<R>,
    kind: DetachedWindowKind,
    repo_path: Option<String>,
) -> Result<DetachedWindowEntry, String> {
    let desktop = app
        .try_state::<DesktopState>()
        .ok_or_else(|| "DesktopState is unavailable".to_owned())?;
    desktop.window_layout.ensure_loaded(app);

    let repo_path = sanitize_repo_path(repo_path);
    let id = desktop.window_layout.allocate_label(app, kind)?;
    let window = build_detached_window(app, &id, kind, repo_path.as_deref(), None)?;

    let geometry = capture_detached_geometry(&window.as_ref().window());
    let entry = DetachedWindowEntry {
        id,
        kind,
        repo_path,
        geometry,
    };
    desktop.window_layout.upsert_entry(entry.clone());
    if let Err(err) = desktop.window_layout.flush_to_disk(app) {
        log::warn!(target: "desktop", "Could not persist newly opened detached window: {err}");
    }
    Ok(entry)
}

/// Restores all persisted detached windows from the layout manifest.
///
/// Skips restoration entirely when safe mode is active while preserving the
/// saved manifest file on disk. Returns the number of windows newly created.
pub fn restore_persisted_windows<R: Runtime>(app: &AppHandle<R>) -> usize {
    restore_persisted_windows_with_safe_mode(app, is_safe_mode_active())
}

pub(crate) fn restore_persisted_windows_with_safe_mode<R: Runtime>(
    app: &AppHandle<R>,
    safe_mode: bool,
) -> usize {
    if safe_mode {
        log::warn!(
            target: "desktop",
            "safe mode: skipping detached window restoration; layout manifest left intact on disk"
        );
        return 0;
    }
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return 0;
    };
    desktop.window_layout.clear_hibernating_teardown();
    desktop.window_layout.ensure_loaded(app);

    let entries = {
        let inner = desktop
            .window_layout
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.clone()
    };

    let mut restored = 0;
    for entry in entries.into_iter().take(MAX_DETACHED_WINDOWS) {
        if app.get_webview_window(&entry.id).is_some() {
            continue;
        }
        match build_detached_window(
            app,
            &entry.id,
            entry.kind,
            entry.repo_path.as_deref(),
            entry.geometry,
        ) {
            Ok(_) => {
                restored += 1;
            }
            Err(err) => {
                log::warn!(
                    target: "desktop",
                    "Could not restore detached window {}: {err}",
                    entry.id
                );
            }
        }
    }
    restored
}

/// Handles native Tauri window events (`Moved`, `Resized`, `Destroyed`) for
/// detached popout windows.
pub fn handle_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    let label = window.label();
    if !label.starts_with(POPOUT_LABEL_PREFIX) {
        return;
    }
    let app = window.app_handle();
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return;
    };

    match event {
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
            if desktop.window_layout.is_preserving_on_destroy(label)
                || desktop.hibernation.is_intentional_teardown()
                || desktop.hibernation.is_closing_to_quit()
            {
                return;
            }
            if let Some(geom) = capture_detached_geometry(window) {
                if desktop.window_layout.update_geometry(label, geom) {
                    desktop.window_layout.schedule_debounced_write(app);
                }
            }
        }
        WindowEvent::Destroyed => {
            if desktop.window_layout.is_preserving_on_destroy(label)
                || desktop.hibernation.is_intentional_teardown()
                || desktop.hibernation.is_closing_to_quit()
            {
                return;
            }
            if desktop.window_layout.remove_entry(label) {
                desktop.window_layout.write_gen.fetch_add(1, Ordering::AcqRel);
                desktop.window_layout.flush_now(app);
            }
        }
        _ => {}
    }
}

/// Builds a detached popout window hidden (`visible: false`), applies clamped
/// physical geometry before first paint if saved, unlocks 120 Hz, and shows it
/// (unless `kept_off_screen()` is set).
fn build_detached_window<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    kind: DetachedWindowKind,
    repo_path: Option<&str>,
    saved_geometry: Option<WindowGeometry>,
) -> Result<WebviewWindow<R>, String> {
    if let Some(existing) = app.get_webview_window(label) {
        return Ok(existing);
    }

    let url = WebviewUrl::App(popout_relative_url(kind, repo_path).into());
    let title = popout_window_title(kind, repo_path);
    let (default_w, default_h) = kind.default_size();

    let builder = WebviewWindowBuilder::new(app, label, url)
        .title(title)
        .visible(false)
        .inner_size(f64::from(default_w), f64::from(default_h))
        .min_inner_size(f64::from(MIN_DETACHED_WIDTH), f64::from(MIN_DETACHED_HEIGHT))
        .resizable(true)
        .accept_first_mouse(true);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(16.0, 14.0));

    let window = builder.build().map_err(|err| err.to_string())?;

    if let Some(geom) = saved_geometry {
        apply_clamped_geometry(app, &window, geom, MIN_DETACHED_WIDTH, MIN_DETACHED_HEIGHT);
    }

    super::webview_perf::unlock_window_high_refresh_rate(&window);
    if !super::kept_off_screen() {
        if let Err(err) = window.show() {
            log::warn!(
                target: "desktop",
                "Could not show detached window {label}: {err}"
            );
        }
    }
    Ok(window)
}

fn capture_detached_geometry<R: Runtime>(window: &Window<R>) -> Option<WindowGeometry> {
    let pos = window.outer_position().ok()?;
    let size = window.inner_size().ok()?;
    let maximized = window.is_maximized().unwrap_or(false);
    let geom = WindowGeometry {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
        maximized,
    };
    if maximized {
        // Maximized windows report screen-filling size; allow through so
        // `merge_geometry` can preserve the previous normal rectangle while
        // updating the maximized flag.
        (geom.width > 0 && geom.height > 0).then_some(geom)
    } else {
        geom.is_valid_for_min(MIN_DETACHED_WIDTH, MIN_DETACHED_HEIGHT)
            .then_some(geom)
    }
}

/// Merges a newly captured geometry onto the previous one without losing the
/// normal restore rectangle when the window is maximized.
fn merge_geometry(previous: Option<WindowGeometry>, next: WindowGeometry) -> WindowGeometry {
    if next.maximized {
        if let Some(prev) = previous {
            if prev.is_valid_for_min(MIN_DETACHED_WIDTH, MIN_DETACHED_HEIGHT) {
                return WindowGeometry {
                    maximized: true,
                    ..prev
                };
            }
        }
    }
    next
}

fn sanitize_repo_path(repo_path: Option<String>) -> Option<String> {
    repo_path.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let capped = match trimmed.char_indices().nth(MAX_REPO_PATH_CHARS) {
            Some((end, _)) => &trimmed[..end],
            None => trimmed,
        };
        Some(capped.to_owned())
    })
}

fn encode_query_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(*byte));
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "%{byte:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
fn default_manifest_path<R: Runtime>(_app: &AppHandle<R>) -> Option<PathBuf> {
    // Tests stay isolated from the host filesystem unless they configure a
    // temporary manifest path via `WindowLayoutState::set_manifest_path`.
    None
}

#[cfg(not(test))]
fn default_manifest_path<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .or_else(crate::tool_config::default_config_dir)
        .map(|dir| dir.join(MANIFEST_FILE_NAME))
}

fn read_bounded_manifest(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut raw = String::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    Some(raw)
}

fn read_manifest_entries(path: &Path) -> Vec<DetachedWindowEntry> {
    let Some(raw) = read_bounded_manifest(path) else {
        return Vec::new();
    };
    let parsed: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(err) => {
            log::warn!(
                target: "desktop",
                "Ignoring malformed window layout manifest {}: {err}",
                path.display()
            );
            return Vec::new();
        }
    };
    let version = parsed
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(u64::from(MANIFEST_VERSION));
    if version == 0 || version > u64::from(MANIFEST_VERSION) {
        return Vec::new();
    }
    let Some(items) = parsed.get("windows").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };

    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for item in items {
        if entries.len() >= MAX_DETACHED_WINDOWS {
            break;
        }
        let Ok(candidate) = serde_json::from_value::<DetachedWindowEntry>(item.clone()) else {
            continue;
        };
        let Some(clean) = candidate.sanitized() else {
            continue;
        };
        if seen.insert(clean.id.clone()) {
            entries.push(clean);
        }
    }
    entries
}

fn write_manifest_entries(path: &Path, entries: &[DetachedWindowEntry]) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "refusing to overwrite non-regular window layout manifest {}",
                path.display()
            ));
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let manifest = WindowLayoutManifest {
        version: MANIFEST_VERSION,
        windows: entries.iter().take(MAX_DETACHED_WINDOWS).cloned().collect(),
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    devmap_query::write_atomic(path, json.as_bytes()).map_err(|e| e.to_string())?;
    Ok(())
}

// --- Tauri IPC commands -----------------------------------------------------

#[tauri::command(async)]
pub async fn cmd_window_layout_open(
    app: AppHandle,
    kind: DetachedWindowKind,
    repo_path: Option<String>,
) -> Result<DetachedWindowEntry, String> {
    super::on_main_thread(app, move |app| open_detached_window(app, kind, repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_window_layout_list(app: AppHandle) -> Result<Vec<DetachedWindowEntry>, String> {
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return Ok(Vec::new());
    };
    Ok(desktop.window_layout.list(&app))
}

#[tauri::command(async)]
pub async fn cmd_window_layout_clear(app: AppHandle) -> Result<(), String> {
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return Ok(());
    };
    desktop.window_layout.clear(&app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::hibernate::{clamp_geometry_to_monitors, MainWindowLifecycle};

    fn test_app() -> (tauri::App<tauri::test::MockRuntime>, tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let manifest_path = dir.path().join(MANIFEST_FILE_NAME);
        let state = DesktopState::default();
        state.window_layout.set_manifest_path(manifest_path.clone());
        let app = tauri::test::mock_builder()
            .manage(state)
            .build(crate::context())
            .unwrap();
        (app, dir, manifest_path)
    }

    #[test]
    fn url_and_title_helpers_encode_repo_paths() {
        assert_eq!(
            popout_relative_url(DetachedWindowKind::Diff, Some("/work/my repo&1")),
            "index.html?popout=diff&repo=%2Fwork%2Fmy%20repo%261"
        );
        assert_eq!(
            popout_relative_url(DetachedWindowKind::Terminal, Some("   ")),
            "index.html?popout=terminal"
        );
        assert_eq!(
            popout_window_title(DetachedWindowKind::Diff, Some("C:\\work\\app\\")),
            "Waylode Diff — app"
        );
        assert_eq!(
            popout_window_title(DetachedWindowKind::Terminal, None),
            "Waylode Terminal"
        );
    }

    #[test]
    fn manifest_round_trip_ignores_malformed_entries_and_enforces_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MANIFEST_FILE_NAME);

        // Malformed JSON is ignored gracefully.
        fs::write(&path, "{not valid json").unwrap();
        assert!(read_manifest_entries(&path).is_empty());

        // Partial corruption: valid entries survive while invalid ones are skipped,
        // and total count is capped at MAX_DETACHED_WINDOWS.
        let mut raw_entries = vec![
            serde_json::json!({ "id": "bad-prefix-1", "kind": "diff" }),
            serde_json::json!({ "id": "waylode-popout-diff-bad", "kind": "unknown" }),
        ];
        for i in 0..(MAX_DETACHED_WINDOWS + 5) {
            raw_entries.push(serde_json::json!({
                "id": format!("waylode-popout-diff-{i}"),
                "kind": "diff",
                "repoPath": format!("/repo/{i}"),
                "geometry": { "x": 100, "y": 100, "width": 1000, "height": 700, "maximized": false }
            }));
        }
        let manifest_json = serde_json::json!({
            "version": 1,
            "windows": raw_entries,
        });
        fs::write(&path, serde_json::to_string(&manifest_json).unwrap()).unwrap();
        let loaded = read_manifest_entries(&path);
        assert_eq!(loaded.len(), MAX_DETACHED_WINDOWS);
        assert_eq!(loaded[0].id, "waylode-popout-diff-0");
        assert_eq!(loaded[0].repo_path.as_deref(), Some("/repo/0"));
    }

    #[test]
    fn disconnected_monitor_geometry_clamps_onto_available_monitor() {
        let offscreen = WindowGeometry {
            x: 3200,
            y: 120,
            width: 1180,
            height: 820,
            maximized: false,
        };
        let laptop = [(0, 0, 1440, 900)];
        let clamped = clamp_geometry_to_monitors(
            offscreen,
            MIN_DETACHED_WIDTH,
            MIN_DETACHED_HEIGHT,
            &laptop,
        )
        .unwrap();
        assert!(clamped.overlaps_monitor(0, 0, 1440, 900));
        assert_eq!(clamped.width, 1180);
        assert_eq!(clamped.height, 820);
        assert_eq!(clamped.x, (1440 - 1180) / 2);
        assert_eq!(clamped.y, (900 - 820) / 2);

        // Too-small geometry is raised to minimum detached bounds.
        let tiny = WindowGeometry {
            x: 50,
            y: 50,
            width: 120,
            height: 100,
            maximized: false,
        };
        let raised =
            clamp_geometry_to_monitors(tiny, MIN_DETACHED_WIDTH, MIN_DETACHED_HEIGHT, &laptop)
                .unwrap();
        assert_eq!(raised.width, MIN_DETACHED_WIDTH);
        assert_eq!(raised.height, MIN_DETACHED_HEIGHT);
    }

    #[test]
    fn open_close_and_cold_restart_restore_detached_windows() {
        let (app, _dir, manifest_path) = test_app();
        let diff = open_detached_window(
            app.handle(),
            DetachedWindowKind::Diff,
            Some("/work/alpha".into()),
        )
        .unwrap();
        let term = open_detached_window(
            app.handle(),
            DetachedWindowKind::Terminal,
            Some("/work/beta".into()),
        )
        .unwrap();

        assert!(diff.id.starts_with(POPOUT_LABEL_PREFIX));
        assert!(term.id.starts_with(POPOUT_LABEL_PREFIX));
        assert_ne!(diff.id, term.id);
        assert!(app.get_webview_window(&diff.id).is_some());
        assert!(app.get_webview_window(&term.id).is_some());

        let persisted = read_manifest_entries(&manifest_path);
        assert_eq!(persisted.len(), 2);

        // Closing one detached window removes it from the manifest.
        let term_win = app.get_webview_window(&term.id).unwrap();
        handle_window_event(&term_win.as_ref().window(), &WindowEvent::Destroyed);
        let after_close = read_manifest_entries(&manifest_path);
        assert_eq!(after_close.len(), 1);
        assert_eq!(after_close[0].id, diff.id);

        // Simulate a cold restart with a fresh DesktopState pointing at the same manifest.
        let fresh_state = DesktopState::default();
        fresh_state.window_layout.set_manifest_path(manifest_path);
        let relaunched = tauri::test::mock_builder()
            .manage(fresh_state)
            .build(crate::context())
            .unwrap();
        let restored = restore_persisted_windows_with_safe_mode(relaunched.handle(), false);
        assert_eq!(restored, 1);
        assert!(relaunched.get_webview_window(&diff.id).is_some());
        assert!(relaunched.get_webview_window(&term.id).is_none());
    }

    #[test]
    fn safe_mode_skips_restoration_and_preserves_manifest_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let manifest_path = dir.path().join(MANIFEST_FILE_NAME);
        let seed = vec![DetachedWindowEntry {
            id: "waylode-popout-diff-1".into(),
            kind: DetachedWindowKind::Diff,
            repo_path: Some("/work/safe".into()),
            geometry: Some(WindowGeometry {
                x: 80,
                y: 80,
                width: 1180,
                height: 820,
                maximized: false,
            }),
        }];
        write_manifest_entries(&manifest_path, &seed).unwrap();
        let before_bytes = fs::read(&manifest_path).unwrap();

        let state = DesktopState::default();
        state.window_layout.set_manifest_path(manifest_path.clone());
        let app = tauri::test::mock_builder()
            .manage(state)
            .build(crate::context())
            .unwrap();

        let restored = restore_persisted_windows_with_safe_mode(app.handle(), true);
        assert_eq!(restored, 0);
        assert!(app.get_webview_window("waylode-popout-diff-1").is_none());
        assert_eq!(
            fs::read(&manifest_path).unwrap(),
            before_bytes,
            "safe mode must leave the saved layout manifest intact on disk"
        );
    }

    #[test]
    fn hibernation_teardown_preserves_entries_and_reveal_main_restores_them() {
        let (app, _dir, manifest_path) = test_app();
        let entry = open_detached_window(
            app.handle(),
            DetachedWindowKind::Diff,
            Some("/work/hiber".into()),
        )
        .unwrap();
        let desktop = app.state::<DesktopState>();

        // Capture & tear down detached windows as hibernation does.
        desktop.window_layout.capture_open_windows(app.handle());
        let closed = desktop.window_layout.teardown_for_hibernation(app.handle());
        assert_eq!(closed, 1);

        // Even if WindowEvent::Destroyed arrives during hibernation, entry stays persisted.
        if let Some(win) = app.get_webview_window(&entry.id) {
            handle_window_event(&win.as_ref().window(), &WindowEvent::Destroyed);
        }
        assert_eq!(read_manifest_entries(&manifest_path).len(), 1);

        // Mark main hibernated and wake via reveal_main.
        desktop
            .hibernation
            .set_lifecycle(MainWindowLifecycle::Hibernated);
        crate::desktop::reveal_main(app.handle()).unwrap();

        assert!(app.get_webview_window("main").is_some());
        assert!(app.get_webview_window(&entry.id).is_some());
    }

    #[test]
    fn app_shutdown_preserves_detached_entries_on_destroyed() {
        let (app, _dir, manifest_path) = test_app();
        let entry = open_detached_window(
            app.handle(),
            DetachedWindowKind::Terminal,
            Some("/work/quit".into()),
        )
        .unwrap();
        let desktop = app.state::<DesktopState>();

        desktop.window_layout.begin_app_shutdown(app.handle());
        let win = app.get_webview_window(&entry.id).unwrap();
        handle_window_event(&win.as_ref().window(), &WindowEvent::Destroyed);

        let persisted = read_manifest_entries(&manifest_path);
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].id, entry.id);
    }

    #[test]
    fn clear_empties_registry_and_manifest() {
        let (app, _dir, manifest_path) = test_app();
        open_detached_window(app.handle(), DetachedWindowKind::Diff, None).unwrap();
        assert_eq!(read_manifest_entries(&manifest_path).len(), 1);

        app.state::<DesktopState>()
            .window_layout
            .clear(app.handle())
            .unwrap();
        assert!(read_manifest_entries(&manifest_path).is_empty());
        assert!(app
            .state::<DesktopState>()
            .window_layout
            .list(app.handle())
            .is_empty());
    }
}
