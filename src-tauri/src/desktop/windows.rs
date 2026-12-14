//! Rust window manager: single authority for multi-window registration,
//! pop-out creation, per-window terminal ownership, and native geometry
//! persistence with cross-platform mixed-DPI monitor clamping.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, PhysicalPosition, PhysicalSize, Position,
    Runtime, Size, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window,
};

/// Label prefix shared by every detached pop-out window.
pub const POPOUT_LABEL_PREFIX: &str = "waylode-popout-";
/// Minimum logical/physical width for the main window (mirrors `tauri.conf.json`).
pub const MIN_MAIN_WIDTH: u32 = 900;
/// Minimum logical/physical height for the main window (mirrors `tauri.conf.json`).
pub const MIN_MAIN_HEIGHT: u32 = 600;
/// Minimum width for a detached pop-out window.
pub const MIN_POPOUT_WIDTH: u32 = 640;
/// Minimum height for a detached pop-out window.
pub const MIN_POPOUT_HEIGHT: u32 = 420;
/// Maximum plausible window dimension on any desktop.
const MAX_WINDOW_EXTENT: u32 = 16_384;
/// Maximum plausible absolute coordinate on any multi-monitor desktop.
const MAX_WINDOW_COORD: i32 = 32_768;
/// Minimum pixels of a window that must land on a live monitor to be grabbable.
const MIN_VISIBLE_PX: i64 = 80;
/// Debounce window for disk writes after move/resize bursts.
const GEOMETRY_DEBOUNCE: Duration = Duration::from_millis(400);
/// Persisted geometry file name inside the app config directory.
const GEOMETRY_FILE_NAME: &str = "window_geometry.json";
/// On-disk schema version for [`PersistedGeometryFile`].
const GEOMETRY_FILE_VERSION: u32 = 1;

/// Kind of detached pop-out window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PopoutKind {
    Diff,
    Terminal,
}

impl PopoutKind {
    /// Lowercase identifier used in window labels and query strings.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Diff => "diff",
            Self::Terminal => "terminal",
        }
    }

    /// Separate persistence key so diff and terminal pop-outs never overwrite
    /// `"main"` or each other.
    pub const fn geometry_key(self) -> &'static str {
        match self {
            Self::Diff => "popout:diff",
            Self::Terminal => "popout:terminal",
        }
    }

    /// Default initial logical size `(width, height)` when no saved bounds exist.
    pub const fn default_size(self) -> (f64, f64) {
        match self {
            Self::Diff => (1180.0, 820.0),
            Self::Terminal => (960.0, 620.0),
        }
    }

    /// Minimum `(width, height)` enforced on restore and persistence.
    pub const fn min_size(self) -> (u32, u32) {
        (MIN_POPOUT_WIDTH, MIN_POPOUT_HEIGHT)
    }

    /// Native title bar string matching the frontend's `popoutWindowTitle`.
    pub fn window_title(self, repo_path: Option<&str>) -> String {
        let base = match self {
            Self::Diff => "Waylode Diff",
            Self::Terminal => "Waylode Terminal",
        };
        let leaf = repo_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|path| path.split(['/', '\\']).rfind(|seg| !seg.is_empty()));
        match leaf {
            Some(name) => format!("{base} — {name}"),
            None => base.to_string(),
        }
    }
}

/// Functional role of a managed desktop window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowRole {
    Main,
    StatusPopover,
    Popout {
        kind: PopoutKind,
        repo_path: Option<String>,
    },
}

impl WindowRole {
    /// Persistence key for windows that remember their geometry.
    pub const fn geometry_key(&self) -> Option<&'static str> {
        match self {
            Self::Main => Some("main"),
            Self::Popout { kind, .. } => Some(kind.geometry_key()),
            Self::StatusPopover => None,
        }
    }

    /// Minimum `(width, height)` for windows that remember their geometry.
    pub const fn min_size(&self) -> Option<(u32, u32)> {
        match self {
            Self::Main => Some((MIN_MAIN_WIDTH, MIN_MAIN_HEIGHT)),
            Self::Popout { kind, .. } => Some(kind.min_size()),
            Self::StatusPopover => None,
        }
    }

    /// True when this role represents a detached pop-out window.
    pub const fn is_popout(&self) -> bool {
        matches!(self, Self::Popout { .. })
    }
}

/// One registered window and the terminal sessions currently attached to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowEntry {
    pub role: WindowRole,
    pub terminal_sessions: HashSet<String>,
}

/// Saved outer position, inner size, maximized state, and optional display scale.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_factor: Option<f64>,
}

impl WindowBounds {
    /// True when dimensions and coordinates are within plausible desktop limits.
    pub fn is_plausible(&self, min_width: u32, min_height: u32) -> bool {
        self.width >= min_width
            && self.height >= min_height
            && self.width <= MAX_WINDOW_EXTENT
            && self.height <= MAX_WINDOW_EXTENT
            && self.x.abs() <= MAX_WINDOW_COORD
            && self.y.abs() <= MAX_WINDOW_COORD
            && self
                .scale_factor
                .is_none_or(|s| s.is_finite() && (0.25..=16.0).contains(&s))
    }
}

/// A live monitor rectangle in physical pixel space together with its DPI scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
}

impl MonitorRect {
    fn safe_scale(self) -> f64 {
        if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        }
    }
}

/// Bounds clamped to a live monitor plus that monitor's scale factor for
/// platform-appropriate placement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClampedBounds {
    pub bounds: WindowBounds,
    pub target_scale: f64,
}

/// Clamps `bounds` against `monitors`, preserving position when at least
/// [`MIN_VISIBLE_PX`] overlaps a live monitor and recentering onto `monitors[0]`
/// (with DPI-proportional sizing when `scale_factor` changed) after a display
/// unplug.
pub fn clamp_bounds(
    bounds: WindowBounds,
    monitors: &[MonitorRect],
    min_width: u32,
    min_height: u32,
) -> Option<ClampedBounds> {
    if monitors.is_empty()
        || bounds.width == 0
        || bounds.height == 0
        || bounds.width > MAX_WINDOW_EXTENT
        || bounds.height > MAX_WINDOW_EXTENT
        || bounds.x.abs() > MAX_WINDOW_COORD
        || bounds.y.abs() > MAX_WINDOW_COORD
    {
        return None;
    }

    let sized = WindowBounds {
        width: bounds.width.max(min_width),
        height: bounds.height.max(min_height),
        ..bounds
    };

    // Pick the live monitor with the largest overlap >= MIN_VISIBLE_PX on both axes.
    let mut best: Option<(i64, MonitorRect)> = None;
    for &monitor in monitors {
        let overlap_x = (i64::from(sized.x) + i64::from(sized.width))
            .min(i64::from(monitor.x) + i64::from(monitor.width))
            - i64::from(sized.x).max(i64::from(monitor.x));
        let overlap_y = (i64::from(sized.y) + i64::from(sized.height))
            .min(i64::from(monitor.y) + i64::from(monitor.height))
            - i64::from(sized.y).max(i64::from(monitor.y));
        if overlap_x >= MIN_VISIBLE_PX && overlap_y >= MIN_VISIBLE_PX {
            let area = overlap_x.saturating_mul(overlap_y);
            if best.is_none_or(|(best_area, _)| area > best_area) {
                best = Some((area, monitor));
            }
        }
    }

    if let Some((_, monitor)) = best {
        let target_scale = monitor.safe_scale();
        return Some(ClampedBounds {
            bounds: WindowBounds {
                scale_factor: Some(target_scale),
                ..sized
            },
            target_scale,
        });
    }

    // The saved monitor is gone or the window was dragged off-screen. Recenter
    // onto the primary/first live monitor, preserving logical size when moving
    // across different DPI scales.
    let home = monitors[0];
    if home.width == 0 || home.height == 0 {
        return None;
    }
    let home_scale = home.safe_scale();
    let (desired_w, desired_h) = match bounds.scale_factor {
        Some(saved_scale) if saved_scale.is_finite() && (0.25..=16.0).contains(&saved_scale) => {
            let ratio = home_scale / saved_scale;
            let w = (f64::from(sized.width) * ratio).round().max(1.0) as u32;
            let h = (f64::from(sized.height) * ratio).round().max(1.0) as u32;
            (w.max(min_width), h.max(min_height))
        }
        _ => (sized.width, sized.height),
    };
    let fit_w = desired_w.min(home.width);
    let fit_h = desired_h.min(home.height);
    let x = home.x + ((i64::from(home.width) - i64::from(fit_w)) / 2) as i32;
    let y = home.y + ((i64::from(home.height) - i64::from(fit_h)) / 2) as i32;
    Some(ClampedBounds {
        bounds: WindowBounds {
            x,
            y,
            width: fit_w,
            height: fit_h,
            maximized: bounds.maximized,
            scale_factor: Some(home_scale),
        },
        target_scale: home_scale,
    })
}

/// Converts clamped physical bounds into platform-native Tauri position/size.
///
/// On macOS, tao converts a `PhysicalPosition`/`PhysicalSize` using the scale
/// factor of the window's *current* display rather than the target display,
/// which shifts and rescales windows moving between 1x and 2x monitors. Dividing
/// by the target monitor's scale produces global AppKit logical points. Windows
/// and Linux accept physical pixels directly.
pub fn window_frame_for_platform(
    bounds: WindowBounds,
    target_scale: f64,
    is_macos: bool,
) -> (Position, Size) {
    if is_macos {
        let scale = if target_scale.is_finite() && target_scale > 0.0 {
            target_scale
        } else {
            1.0
        };
        (
            LogicalPosition::new(f64::from(bounds.x) / scale, f64::from(bounds.y) / scale).into(),
            LogicalSize::new(
                f64::from(bounds.width) / scale,
                f64::from(bounds.height) / scale,
            )
            .into(),
        )
    } else {
        (
            PhysicalPosition::new(bounds.x, bounds.y).into(),
            PhysicalSize::new(bounds.width, bounds.height).into(),
        )
    }
}

/// Enforces that a lifecycle command was invoked strictly from `"main"`.
pub fn require_main_window(label: &str) -> Result<(), String> {
    if label == "main" {
        Ok(())
    } else {
        Err(format!(
            "command is restricted to the main window (called from {label:?})"
        ))
    }
}

/// Builds the relative URL path for a pop-out window (`popout.html?popout=...`).
pub fn build_popout_url_path(kind: PopoutKind, repo_path: Option<&str>) -> String {
    let mut url = format!("popout.html?popout={}", kind.as_str());
    if let Some(repo) = repo_path.map(str::trim).filter(|s| !s.is_empty()) {
        url.push_str("&repo=");
        url.push_str(&percent_encode_query_value(repo));
    }
    url
}

fn percent_encode_query_value(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedGeometryFile {
    version: u32,
    windows: BTreeMap<String, WindowBounds>,
}

struct GeometryInner {
    path: Option<PathBuf>,
    loaded: bool,
    windows: BTreeMap<String, WindowBounds>,
    dirty: bool,
    generation: u64,
    flush_worker_active: bool,
    debounce: Duration,
}

impl GeometryInner {
    fn new(path: Option<PathBuf>, debounce: Duration) -> Self {
        Self {
            path,
            loaded: false,
            windows: BTreeMap::new(),
            dirty: false,
            generation: 0,
            flush_worker_active: false,
            debounce,
        }
    }

    fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let Some(ref path) = self.path else {
            return;
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return;
        };
        let Ok(parsed) = serde_json::from_str::<PersistedGeometryFile>(&raw) else {
            return;
        };
        if parsed.version != GEOMETRY_FILE_VERSION {
            return;
        }
        self.windows = parsed.windows;
    }

    fn snapshot_for_write(&self) -> Option<(PathBuf, PersistedGeometryFile)> {
        let path = self.path.clone()?;
        Some((
            path,
            PersistedGeometryFile {
                version: GEOMETRY_FILE_VERSION,
                windows: self.windows.clone(),
            },
        ))
    }
}

fn write_geometry_file(path: &Path, payload: &PersistedGeometryFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create geometry dir: {e}"))?;
    }
    let json =
        serde_json::to_string_pretty(payload).map_err(|e| format!("serialize geometry: {e}"))?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp, json).map_err(|e| format!("write geometry temp: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename geometry file: {e}")
    })
}

/// Shared registry of active windows, per-window terminal ownership, and
/// debounced native window geometry persistence.
pub struct WindowRegistry {
    entries: Mutex<HashMap<String, WindowEntry>>,
    next_popout_id: AtomicU64,
    geometry: Arc<(Mutex<GeometryInner>, Condvar)>,
}

impl Default for WindowRegistry {
    fn default() -> Self {
        let path = crate::tool_config::default_config_dir().map(|d| d.join(GEOMETRY_FILE_NAME));
        Self::with_geometry_path_and_debounce(path, GEOMETRY_DEBOUNCE)
    }
}

impl WindowRegistry {
    /// Creates a registry backed by a specific geometry file path (used in tests).
    pub fn with_geometry_path(path: PathBuf) -> Self {
        Self::with_geometry_path_and_debounce(Some(path), GEOMETRY_DEBOUNCE)
    }

    fn with_geometry_path_and_debounce(path: Option<PathBuf>, debounce: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            next_popout_id: AtomicU64::new(1),
            geometry: Arc::new((
                Mutex::new(GeometryInner::new(path, debounce)),
                Condvar::new(),
            )),
        }
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, WindowEntry>> {
        crate::supervisor::lock_or_recover(&self.entries)
    }

    /// Allocates the next unique pop-out window label (`waylode-popout-{kind}-{n}`).
    pub fn next_popout_label(&self, kind: PopoutKind) -> String {
        let id = self.next_popout_id.fetch_add(1, Ordering::Relaxed);
        format!("{POPOUT_LABEL_PREFIX}{}-{id}", kind.as_str())
    }

    /// Registers a window with its role, preserving any terminal sessions if
    /// re-registered under the same label.
    pub fn register_window(&self, label: impl Into<String>, role: WindowRole) {
        let label = label.into();
        let mut entries = self.entries();
        entries
            .entry(label)
            .and_modify(|entry| entry.role = role.clone())
            .or_insert_with(|| WindowEntry {
                role,
                terminal_sessions: HashSet::new(),
            });
    }

    /// Removes a window from the registry and returns its entry (including any
    /// still-attached terminal sessions).
    pub fn unregister_window(&self, label: &str) -> Option<WindowEntry> {
        self.entries().remove(label)
    }

    /// Returns the registered role for `label`, if any.
    pub fn role_of(&self, label: &str) -> Option<WindowRole> {
        self.entries().get(label).map(|entry| entry.role.clone())
    }

    /// True if `label` is registered as a pop-out or carries the pop-out prefix.
    pub fn is_popout(&self, label: &str) -> bool {
        self.entries().get(label).map_or_else(
            || label.starts_with(POPOUT_LABEL_PREFIX),
            |e| e.role.is_popout(),
        )
    }

    /// Records that `session_id` is currently owned by `window_label`.
    /// Removes `session_id` from any other window first so a re-attached
    /// session has exactly one owner.
    pub fn attach_terminal_session(&self, window_label: &str, session_id: impl Into<String>) {
        let session_id = session_id.into();
        let mut entries = self.entries();
        for (label, entry) in entries.iter_mut() {
            if label != window_label {
                entry.terminal_sessions.remove(&session_id);
            }
        }
        if let Some(entry) = entries.get_mut(window_label) {
            entry.terminal_sessions.insert(session_id);
        } else {
            let role = infer_role_from_label(window_label);
            let mut sessions = HashSet::new();
            sessions.insert(session_id);
            entries.insert(
                window_label.to_string(),
                WindowEntry {
                    role,
                    terminal_sessions: sessions,
                },
            );
        }
    }

    /// Removes `session_id` from whichever window currently owns it.
    pub fn detach_terminal_session(&self, session_id: &str) {
        let mut entries = self.entries();
        for entry in entries.values_mut() {
            entry.terminal_sessions.remove(session_id);
        }
    }

    /// Drains and returns all terminal session IDs registered to `window_label`
    /// without removing the window entry itself (used on page reload).
    pub fn take_terminal_sessions(&self, window_label: &str) -> Vec<String> {
        let mut entries = self.entries();
        let Some(entry) = entries.get_mut(window_label) else {
            return Vec::new();
        };
        entry.terminal_sessions.drain().collect()
    }

    /// Returns a snapshot of terminal session IDs currently owned by `window_label`.
    pub fn terminal_sessions_for(&self, window_label: &str) -> Vec<String> {
        self.entries()
            .get(window_label)
            .map(|e| e.terminal_sessions.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Reads the saved geometry for `key` (`"main"`, `"popout:diff"`, `"popout:terminal"`).
    pub fn saved_bounds(&self, key: &str) -> Option<WindowBounds> {
        let mut guard = crate::supervisor::lock_or_recover(&self.geometry.0);
        guard.ensure_loaded();
        guard.windows.get(key).copied()
    }

    /// Records live bounds for `key`, preserving the last normal rectangle when
    /// maximized, and schedules a debounced atomic write to disk.
    pub fn record_bounds(&self, key: &str, bounds: WindowBounds, min_width: u32, min_height: u32) {
        let should_spawn = {
            let mut guard = crate::supervisor::lock_or_recover(&self.geometry.0);
            guard.ensure_loaded();
            let next = if bounds.maximized {
                match guard.windows.get(key).copied() {
                    Some(prev) if prev.is_plausible(min_width, min_height) => WindowBounds {
                        maximized: true,
                        ..prev
                    },
                    _ if bounds.is_plausible(min_width, min_height) => bounds,
                    _ => return,
                }
            } else if bounds.is_plausible(min_width, min_height) {
                bounds
            } else {
                return;
            };
            if guard.windows.get(key) == Some(&next) {
                return;
            }
            guard.windows.insert(key.to_string(), next);
            guard.dirty = true;
            guard.generation = guard.generation.wrapping_add(1);
            self.geometry.1.notify_all();
            if guard.path.is_some() && !guard.flush_worker_active {
                guard.flush_worker_active = true;
                true
            } else {
                false
            }
        };

        if should_spawn {
            let shared = Arc::clone(&self.geometry);
            let spawned = crate::supervisor::spawn_once(
                "window-geometry-flush",
                "window geometry flush",
                move || debounce_flush_loop(shared),
            );
            if let Err(error) = spawned {
                log::warn!(target: "desktop", "window geometry debounce worker did not start: {error}");
                let mut guard = crate::supervisor::lock_or_recover(&self.geometry.0);
                guard.flush_worker_active = false;
                if let Some((path, payload)) = guard.snapshot_for_write() {
                    guard.dirty = false;
                    drop(guard);
                    if let Err(err) = write_geometry_file(&path, &payload) {
                        log::warn!(target: "desktop", "window geometry fallback write failed: {err}");
                    }
                }
            }
        }
    }

    /// One-time migration from legacy frontend `localStorage` (`gitpulse_window_state`).
    /// Imports into `"main"` only when no native `"main"` geometry exists yet.
    pub fn migrate_legacy_main_bounds(&self, bounds: WindowBounds) -> bool {
        if !bounds.is_plausible(MIN_MAIN_WIDTH, MIN_MAIN_HEIGHT) {
            return false;
        }
        let snapshot = {
            let mut guard = crate::supervisor::lock_or_recover(&self.geometry.0);
            guard.ensure_loaded();
            if guard.windows.contains_key("main") {
                return false;
            }
            guard.windows.insert("main".to_string(), bounds);
            guard.dirty = false;
            guard.snapshot_for_write()
        };
        if let Some((path, payload)) = snapshot {
            if let Err(err) = write_geometry_file(&path, &payload) {
                log::warn!(target: "desktop", "legacy window geometry migration write failed: {err}");
            }
        }
        true
    }

    /// Immediately writes any pending geometry changes to disk.
    pub fn flush_geometry(&self) {
        let snapshot = {
            let mut guard = crate::supervisor::lock_or_recover(&self.geometry.0);
            if !guard.dirty {
                return;
            }
            guard.dirty = false;
            self.geometry.1.notify_all();
            guard.snapshot_for_write()
        };
        if let Some((path, payload)) = snapshot {
            if let Err(err) = write_geometry_file(&path, &payload) {
                log::warn!(target: "desktop", "window geometry flush failed: {err}");
            }
        }
    }
}

fn debounce_flush_loop(shared: Arc<(Mutex<GeometryInner>, Condvar)>) {
    loop {
        let snapshot = {
            let mut guard = crate::supervisor::lock_or_recover(&shared.0);
            if !guard.dirty {
                guard.flush_worker_active = false;
                return;
            }
            let target_gen = guard.generation;
            let deadline = Instant::now() + guard.debounce;
            loop {
                if !guard.dirty {
                    guard.flush_worker_active = false;
                    return;
                }
                if guard.generation != target_gen {
                    break;
                }
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                guard = shared
                    .1
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            if guard.generation != target_gen {
                continue;
            }
            if !guard.dirty {
                guard.flush_worker_active = false;
                return;
            }
            guard.dirty = false;
            guard.snapshot_for_write()
        };

        if let Some((path, payload)) = snapshot {
            if let Err(err) = write_geometry_file(&path, &payload) {
                log::warn!(target: "desktop", "debounced window geometry write failed: {err}");
            }
        }
    }
}

fn infer_role_from_label(label: &str) -> WindowRole {
    if label == "main" {
        WindowRole::Main
    } else if label == super::popover::LABEL {
        WindowRole::StatusPopover
    } else if let Some(rest) = label.strip_prefix(POPOUT_LABEL_PREFIX) {
        let kind = if rest.starts_with("terminal") {
            PopoutKind::Terminal
        } else {
            PopoutKind::Diff
        };
        WindowRole::Popout {
            kind,
            repo_path: None,
        }
    } else {
        WindowRole::Popout {
            kind: PopoutKind::Diff,
            repo_path: None,
        }
    }
}

/// Collects live monitor rectangles from Tauri.
pub fn live_monitors<R: Runtime>(app: &AppHandle<R>) -> Vec<MonitorRect> {
    app.available_monitors()
        .unwrap_or_default()
        .into_iter()
        .map(|monitor| {
            let pos = monitor.position();
            let size = monitor.size();
            MonitorRect {
                x: pos.x,
                y: pos.y,
                width: size.width,
                height: size.height,
                scale_factor: monitor.scale_factor(),
            }
        })
        .collect()
}

/// Applies `bounds` clamped to live monitors onto `window` before it is shown.
pub fn apply_clamped_bounds<R: Runtime>(
    app: &AppHandle<R>,
    window: &WebviewWindow<R>,
    bounds: WindowBounds,
    min_width: u32,
    min_height: u32,
) -> bool {
    let monitors = live_monitors(app);
    let Some(clamped) = clamp_bounds(bounds, &monitors, min_width, min_height) else {
        return false;
    };
    let (position, size) = window_frame_for_platform(
        clamped.bounds,
        clamped.target_scale,
        cfg!(target_os = "macos"),
    );
    if let Err(err) = window.set_size(size) {
        log::debug!(target: "desktop", "Could not restore window size for {}: {err}", window.label());
    }
    if let Err(err) = window.set_position(position) {
        log::debug!(target: "desktop", "Could not restore window position for {}: {err}", window.label());
    }
    if clamped.bounds.maximized {
        if let Err(err) = window.maximize() {
            log::debug!(target: "desktop", "Could not restore maximized state for {}: {err}", window.label());
        }
    }
    true
}

/// Restores saved geometry for `key` onto `window` before showing it.
pub fn restore_window_bounds<R: Runtime>(
    app: &AppHandle<R>,
    window: &WebviewWindow<R>,
    key: &str,
    min_width: u32,
    min_height: u32,
) -> bool {
    let Some(bounds) = app
        .try_state::<super::DesktopState>()
        .and_then(|desktop| desktop.windows.saved_bounds(key))
    else {
        return false;
    };
    apply_clamped_bounds(app, window, bounds, min_width, min_height)
}

/// Captures a window's current bounds and records them under its role's key.
pub fn record_window_geometry<R: Runtime>(window: &Window<R>) {
    let label = window.label();
    let app = window.app_handle();
    let Some(desktop) = app.try_state::<super::DesktopState>() else {
        return;
    };
    let role = desktop
        .windows
        .role_of(label)
        .unwrap_or_else(|| infer_role_from_label(label));
    let (Some(key), Some((min_w, min_h))) = (role.geometry_key(), role.min_size()) else {
        return;
    };
    if window.is_minimized().unwrap_or(false) {
        return;
    }
    let Ok(pos) = window.outer_position() else {
        return;
    };
    let Ok(size) = window.inner_size() else {
        return;
    };
    let maximized = window.is_maximized().unwrap_or(false);
    let scale_factor = window
        .scale_factor()
        .ok()
        .filter(|s| s.is_finite() && *s > 0.0);
    desktop.windows.record_bounds(
        key,
        WindowBounds {
            x: pos.x,
            y: pos.y,
            width: size.width,
            height: size.height,
            maximized,
            scale_factor,
        },
        min_w,
        min_h,
    );
}

/// Detaches all terminal sessions registered to `window_label` without
/// affecting any other window (such as `"main"`).
pub fn detach_window_terminals<R: Runtime>(app: &AppHandle<R>, window_label: &str) -> usize {
    let Some(desktop) = app.try_state::<super::DesktopState>() else {
        return 0;
    };
    let session_ids = desktop.windows.take_terminal_sessions(window_label);
    detach_session_list(app, &session_ids)
}

/// Detaches a specific list of terminal session IDs via `TerminalSessions`.
pub fn detach_session_list<R: Runtime>(app: &AppHandle<R>, session_ids: &[String]) -> usize {
    if session_ids.is_empty() {
        return 0;
    }
    let Some(sessions) = app.try_state::<crate::terminal::TerminalSessions>() else {
        return 0;
    };
    let mut detached = 0;
    for session_id in session_ids {
        match crate::terminal::detach_session(&sessions, session_id) {
            Ok(true) => detached += 1,
            Ok(false) => {}
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "failed to detach session {session_id}: {error}"
                );
            }
        }
    }
    detached
}

/// Response returned by [`cmd_open_popout`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PopoutOpenResponse {
    pub label: String,
    pub url: String,
}

/// Creates, registers, positions, and shows a detached pop-out window pointed
/// at the dedicated `popout.html` entry point.
pub fn open_popout<R: Runtime>(
    app: &AppHandle<R>,
    kind: PopoutKind,
    repo_path: Option<String>,
) -> Result<PopoutOpenResponse, String> {
    let normalized_repo = repo_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let desktop = app.state::<super::DesktopState>();
    let label = desktop.windows.next_popout_label(kind);
    let url_path = build_popout_url_path(kind, normalized_repo.as_deref());
    let title = kind.window_title(normalized_repo.as_deref());
    let (default_w, default_h) = kind.default_size();
    let (min_w, min_h) = kind.min_size();

    let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(PathBuf::from(&url_path)))
        .title(&title)
        .visible(false)
        .inner_size(default_w, default_h)
        .min_inner_size(f64::from(min_w), f64::from(min_h))
        .resizable(true);

    let window = builder.build().map_err(|err| err.to_string())?;

    desktop.windows.register_window(
        label.clone(),
        WindowRole::Popout {
            kind,
            repo_path: normalized_repo,
        },
    );

    restore_window_bounds(app, &window, kind.geometry_key(), min_w, min_h);

    if !super::kept_off_screen() {
        if let Err(err) = window.show() {
            log::warn!(target: "desktop", "Could not show popout window {label}: {err}");
        }
    }

    Ok(PopoutOpenResponse {
        label,
        url: url_path,
    })
}

/// Opens a detached diff or terminal window from Rust so it is registered in
/// [`super::DesktopState`], positioned at its clamped saved bounds before
/// showing, and loaded from `popout.html`.
#[tauri::command(async)]
pub async fn cmd_open_popout(
    app: AppHandle,
    kind: PopoutKind,
    repo_path: Option<String>,
) -> Result<PopoutOpenResponse, String> {
    super::on_main_thread(app, move |app| open_popout(app, kind, repo_path)).await
}

/// One-time migration of legacy `localStorage` (`gitpulse_window_state`) bounds
/// for `"main"` into Rust's native geometry store.
#[tauri::command(async)]
pub fn cmd_migrate_window_geometry(
    window: Window,
    app: AppHandle,
    bounds: WindowBounds,
) -> Result<bool, String> {
    require_main_window(window.label())?;
    let desktop = app.state::<super::DesktopState>();
    Ok(desktop.windows.migrate_legacy_main_bounds(bounds))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP_1X: MonitorRect = MonitorRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scale_factor: 1.0,
    };
    const RETINA_2X: MonitorRect = MonitorRect {
        x: 0,
        y: 0,
        width: 3024,
        height: 1964,
        scale_factor: 2.0,
    };
    const EXTERNAL_1X: MonitorRect = MonitorRect {
        x: 1920,
        y: 0,
        width: 2560,
        height: 1440,
        scale_factor: 1.0,
    };

    fn sample_bounds() -> WindowBounds {
        WindowBounds {
            x: 120,
            y: 140,
            width: 1280,
            height: 850,
            maximized: false,
            scale_factor: Some(1.0),
        }
    }

    #[test]
    fn registry_tracks_window_roles_and_terminal_ownership() {
        let registry = WindowRegistry::with_geometry_path_and_debounce(None, GEOMETRY_DEBOUNCE);
        registry.register_window("main", WindowRole::Main);
        registry.register_window("status-popover", WindowRole::StatusPopover);
        let pop_label = registry.next_popout_label(PopoutKind::Terminal);
        assert!(pop_label.starts_with("waylode-popout-terminal-"));
        registry.register_window(
            pop_label.clone(),
            WindowRole::Popout {
                kind: PopoutKind::Terminal,
                repo_path: Some("/repo/app".into()),
            },
        );

        assert_eq!(registry.role_of("main"), Some(WindowRole::Main));
        assert_eq!(
            registry.role_of("status-popover"),
            Some(WindowRole::StatusPopover)
        );
        assert!(registry.is_popout(&pop_label));
        assert!(!registry.is_popout("main"));

        registry.attach_terminal_session("main", "sess-main-1");
        registry.attach_terminal_session(&pop_label, "sess-pop-1");
        registry.attach_terminal_session(&pop_label, "sess-pop-2");

        // Re-attaching a session moves ownership to the new window cleanly.
        registry.attach_terminal_session("main", "sess-pop-2");
        assert_eq!(
            registry.terminal_sessions_for(&pop_label),
            vec!["sess-pop-1"]
        );
        let main_sessions = registry.terminal_sessions_for("main");
        assert!(main_sessions.contains(&"sess-main-1".to_string()));
        assert!(main_sessions.contains(&"sess-pop-2".to_string()));

        // Reloading a pop-out drains only its sessions without removing the window.
        let reloaded = registry.take_terminal_sessions(&pop_label);
        assert_eq!(reloaded, vec!["sess-pop-1"]);
        assert!(registry.terminal_sessions_for(&pop_label).is_empty());
        assert!(registry.role_of(&pop_label).is_some());
        assert_eq!(registry.terminal_sessions_for("main").len(), 2);

        // Destroying a pop-out unregisters it and hands back its remaining sessions.
        registry.attach_terminal_session(&pop_label, "sess-pop-3");
        let removed = registry
            .unregister_window(&pop_label)
            .expect("popout entry");
        assert!(removed.terminal_sessions.contains("sess-pop-3"));
        assert!(registry.role_of(&pop_label).is_none());
        assert_eq!(
            registry.terminal_sessions_for("main").len(),
            2,
            "main terminal ownership must be unaffected"
        );
    }

    #[test]
    fn monitor_clamping_handles_valid_unplugged_and_mixed_dpi_displays() {
        let on_external = WindowBounds {
            x: 3200,
            y: 200,
            width: 1280,
            height: 850,
            maximized: false,
            scale_factor: Some(1.0),
        };
        // Still plugged in: keeps exact position and external's scale factor.
        let kept = clamp_bounds(
            on_external,
            &[LAPTOP_1X, EXTERNAL_1X],
            MIN_MAIN_WIDTH,
            MIN_MAIN_HEIGHT,
        )
        .expect("clamped");
        assert_eq!(kept.bounds.x, 3200);
        assert_eq!(kept.bounds.y, 200);
        assert_eq!(kept.target_scale, 1.0);

        // Unplug external monitor, leaving only a 2x Retina display: recenters
        // and scales logical dimensions proportionally (1280*2 = 2560 <= 3024).
        let unplugged = clamp_bounds(on_external, &[RETINA_2X], MIN_MAIN_WIDTH, MIN_MAIN_HEIGHT)
            .expect("recentered");
        assert_eq!(unplugged.target_scale, 2.0);
        assert_eq!(unplugged.bounds.width, 2560);
        assert_eq!(unplugged.bounds.height, 1700);
        assert!(unplugged.bounds.x >= RETINA_2X.x);
        assert!(unplugged.bounds.x + unplugged.bounds.width as i32 <= RETINA_2X.width as i32);
        assert!(unplugged.bounds.y >= RETINA_2X.y);
        assert!(unplugged.bounds.y + unplugged.bounds.height as i32 <= RETINA_2X.height as i32);

        // macOS converts physical coords to logical points using target display scale.
        let (mac_pos, mac_size) = window_frame_for_platform(unplugged.bounds, 2.0, true);
        assert!(matches!(mac_pos, Position::Logical(_)));
        assert!(matches!(mac_size, Size::Logical(s) if (s.width - 1280.0).abs() < 0.01));

        // Windows/Linux keep physical coordinates directly.
        let (win_pos, win_size) = window_frame_for_platform(on_external, 1.5, false);
        assert!(matches!(win_pos, Position::Physical(p) if p.x == 3200 && p.y == 200));
        assert!(matches!(win_size, Size::Physical(s) if s.width == 1280 && s.height == 850));

        // Degenerate inputs and empty monitor list return None.
        assert!(clamp_bounds(sample_bounds(), &[], MIN_MAIN_WIDTH, MIN_MAIN_HEIGHT).is_none());
        assert!(clamp_bounds(
            WindowBounds {
                width: 0,
                ..sample_bounds()
            },
            &[LAPTOP_1X],
            MIN_MAIN_WIDTH,
            MIN_MAIN_HEIGHT
        )
        .is_none());
    }

    #[test]
    fn geometry_persistence_isolates_keys_preserves_normal_rect_and_migrates_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(GEOMETRY_FILE_NAME);
        let registry = WindowRegistry::with_geometry_path_and_debounce(
            Some(path.clone()),
            Duration::from_millis(20),
        );

        // One-time legacy migration populates "main" when absent.
        assert!(registry.migrate_legacy_main_bounds(sample_bounds()));
        // A second migration does not overwrite existing native bounds.
        assert!(!registry.migrate_legacy_main_bounds(WindowBounds {
            x: 500,
            ..sample_bounds()
        }));
        assert_eq!(registry.saved_bounds("main").unwrap().x, 120);

        // Maximizing "main" preserves its normal restore rectangle.
        registry.record_bounds(
            "main",
            WindowBounds {
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
                maximized: true,
                scale_factor: Some(1.0),
            },
            MIN_MAIN_WIDTH,
            MIN_MAIN_HEIGHT,
        );
        let main_saved = registry.saved_bounds("main").unwrap();
        assert!(main_saved.maximized);
        assert_eq!(main_saved.width, 1280);
        assert_eq!(main_saved.height, 850);

        // Moving a pop-out never alters "main" or another pop-out kind.
        let diff_bounds = WindowBounds {
            x: 2000,
            y: 100,
            width: 1180,
            height: 820,
            maximized: false,
            scale_factor: Some(1.0),
        };
        registry.record_bounds(
            PopoutKind::Diff.geometry_key(),
            diff_bounds,
            MIN_POPOUT_WIDTH,
            MIN_POPOUT_HEIGHT,
        );
        registry.flush_geometry();

        // Reloading from disk into a fresh registry restores both independently.
        let reloaded = WindowRegistry::with_geometry_path(path);
        assert_eq!(reloaded.saved_bounds("main"), Some(main_saved));
        assert_eq!(
            reloaded.saved_bounds(PopoutKind::Diff.geometry_key()),
            Some(diff_bounds)
        );
        assert_eq!(
            reloaded.saved_bounds(PopoutKind::Terminal.geometry_key()),
            None
        );
    }

    #[test]
    fn require_main_window_rejects_popout_and_popover_labels() {
        assert!(require_main_window("main").is_ok());
        assert!(require_main_window("waylode-popout-diff-1").is_err());
        assert!(require_main_window("waylode-popout-terminal-2").is_err());
        assert!(require_main_window("status-popover").is_err());
    }

    #[test]
    fn popout_url_and_title_formatting() {
        assert_eq!(
            build_popout_url_path(PopoutKind::Diff, Some("/code/my app")),
            "popout.html?popout=diff&repo=%2Fcode%2Fmy%20app"
        );
        assert_eq!(
            build_popout_url_path(PopoutKind::Terminal, Some("  ")),
            "popout.html?popout=terminal"
        );
        assert_eq!(
            PopoutKind::Diff.window_title(Some("C:\\work\\app\\")),
            "Waylode Diff — app"
        );
        assert_eq!(PopoutKind::Terminal.window_title(None), "Waylode Terminal");
    }

    #[test]
    fn open_popout_registers_window_with_popout_html_entry() {
        let app = tauri::test::mock_builder()
            .manage(super::super::DesktopState::default())
            .build(crate::context())
            .unwrap();
        let res = open_popout(
            app.handle(),
            PopoutKind::Diff,
            Some("/work/repo".to_string()),
        )
        .expect("open_popout");
        assert!(res.label.starts_with("waylode-popout-diff-"));
        assert_eq!(res.url, "popout.html?popout=diff&repo=%2Fwork%2Frepo");
        let desktop = app.state::<super::super::DesktopState>();
        assert_eq!(
            desktop.windows.role_of(&res.label),
            Some(WindowRole::Popout {
                kind: PopoutKind::Diff,
                repo_path: Some("/work/repo".to_string()),
            })
        );
    }
}
