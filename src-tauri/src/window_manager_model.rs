//! Pure data model, monitor geometry clamping, handoff state, and atomic
//! persistence for Waylode's multi-window workspace manager.
//!
//! Kept free of `tauri` GUI types so both headless (`--no-default-features`)
//! and desktop (`gui`) builds compile and unit-test every clamping, lifecycle,
//! and persistence invariant directly.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Schema version for `workspace_windows.json`.
pub const WORKSPACE_WINDOWS_VERSION: u32 = 1;
/// File name under Waylode's per-user config directory.
pub const WORKSPACE_WINDOWS_FILE: &str = "workspace_windows.json";
/// Maximum detached workspace windows persisted or tracked simultaneously.
pub const MAX_MANAGED_WINDOWS: usize = 24;
/// Minimum physical overlap in pixels required for a saved rect to be
/// considered reachable on a connected monitor.
pub const MIN_MONITOR_OVERLAP_PX: i32 = 80;
/// Minimum detached window width in physical/logical pixels.
pub const MIN_POPOUT_WIDTH: u32 = 480;
/// Minimum detached window height in physical/logical pixels.
pub const MIN_POPOUT_HEIGHT: u32 = 360;
const MAX_WINDOW_EXTENT: u32 = 16_384;
const MAX_COORD_ABS: i32 = 32_768;
const MAX_STRING_CHARS: usize = 4096;
const MAX_LABEL_CHARS: usize = 128;

/// All detachable workspace surfaces supported by Waylode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceKind {
    Diff,
    Terminal,
    Files,
    Agents,
    Mavi,
    Fleet,
    Browser,
    Markdown,
    Html,
    Svg,
}

impl SurfaceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Diff => "diff",
            Self::Terminal => "terminal",
            Self::Files => "files",
            Self::Agents => "agents",
            Self::Mavi => "mavi",
            Self::Fleet => "fleet",
            Self::Browser => "browser",
            Self::Markdown => "markdown",
            Self::Html => "html",
            Self::Svg => "svg",
        }
    }

    pub const fn default_size(self) -> (u32, u32) {
        match self {
            Self::Diff => (1180, 820),
            Self::Terminal => (960, 620),
            Self::Files => (1160, 800),
            Self::Agents | Self::Mavi | Self::Fleet => (1240, 820),
            Self::Browser | Self::Markdown | Self::Html | Self::Svg => (1100, 780),
        }
    }

    pub const fn default_title(self) -> &'static str {
        match self {
            Self::Diff => "Waylode Diff",
            Self::Terminal => "Waylode Terminal",
            Self::Files => "Waylode Files",
            Self::Agents => "Waylode Agents",
            Self::Mavi => "Waylode Mavi",
            Self::Fleet => "Waylode Fleet",
            Self::Browser => "Waylode Browser Preview",
            Self::Markdown => "Waylode Markdown Preview",
            Self::Html => "Waylode HTML Preview",
            Self::Svg => "Waylode SVG Preview",
        }
    }
}

/// Physical monitor rectangle reported by the OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Physical window geometry (outer position, inner size, maximized flag).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedWindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub maximized: bool,
}

impl ManagedWindowGeometry {
    pub const fn is_valid_for_min(self, min_width: u32, min_height: u32) -> bool {
        self.width >= min_width
            && self.height >= min_height
            && self.width <= MAX_WINDOW_EXTENT
            && self.height <= MAX_WINDOW_EXTENT
            && self.x.abs() <= MAX_COORD_ABS
            && self.y.abs() <= MAX_COORD_ABS
    }

    pub fn overlaps_monitor(self, monitor: MonitorRect) -> bool {
        let w = i64::from(self.width);
        let h = i64::from(self.height);
        let x0 = i64::from(self.x);
        let y0 = i64::from(self.y);
        let mx0 = i64::from(monitor.x);
        let my0 = i64::from(monitor.y);
        let mx1 = mx0 + i64::from(monitor.width);
        let my1 = my0 + i64::from(monitor.height);
        let overlap_x = (x0 + w).min(mx1) - x0.max(mx0);
        let overlap_y = (y0 + h).min(my1) - y0.max(my0);
        overlap_x >= i64::from(MIN_MONITOR_OVERLAP_PX)
            && overlap_y >= i64::from(MIN_MONITOR_OVERLAP_PX)
    }
}

/// Clamps `geom` to the set of currently connected `monitors` so unplugged
/// displays never strand a restored window off-screen.
///
/// - Returns `None` if `geom` is invalid or `monitors` is empty.
/// - Preserves exact physical coordinates if `geom` overlaps any live monitor
///   by at least [`MIN_MONITOR_OVERLAP_PX`] on both axes.
/// - Otherwise fits the saved size inside the primary monitor (`monitors[0]`)
///   and centers it there.
pub fn clamp_geometry_to_monitors(
    geom: ManagedWindowGeometry,
    monitors: &[MonitorRect],
    min_width: u32,
    min_height: u32,
) -> Option<ManagedWindowGeometry> {
    if !geom.is_valid_for_min(min_width, min_height) || monitors.is_empty() {
        return None;
    }
    if monitors.iter().any(|m| geom.overlaps_monitor(*m)) {
        return Some(geom);
    }
    let home = monitors[0];
    if home.width == 0 || home.height == 0 {
        return None;
    }
    let fit_w = geom.width.min(home.width).max(min_width.min(home.width));
    let fit_h = geom.height.min(home.height).max(min_height.min(home.height));
    let x = home.x.saturating_add(((home.width - fit_w) / 2) as i32);
    let y = home.y.saturating_add(((home.height - fit_h) / 2) as i32);
    Some(ManagedWindowGeometry {
        x,
        y,
        width: fit_w,
        height: fit_h,
        maximized: geom.maximized,
    })
}

/// Computes a human-readable display label (`"Display 1"`, `"Display 2"`, ...)
/// for the monitor containing the majority of `geom`.
pub fn display_label_for_geometry(
    geom: ManagedWindowGeometry,
    monitors: &[MonitorRect],
) -> Option<String> {
    let mut best_idx = None;
    let mut best_area: i64 = 0;
    for (idx, m) in monitors.iter().enumerate() {
        let x0 = i64::from(geom.x).max(i64::from(m.x));
        let y0 = i64::from(geom.y).max(i64::from(m.y));
        let x1 = (i64::from(geom.x) + i64::from(geom.width))
            .min(i64::from(m.x) + i64::from(m.width));
        let y1 = (i64::from(geom.y) + i64::from(geom.height))
            .min(i64::from(m.y) + i64::from(m.height));
        let area = (x1 - x0).max(0) * (y1 - y0).max(0);
        if area > best_area {
            best_area = area;
            best_idx = Some(idx);
        }
    }
    best_idx.map(|i| format!("Display {}", i + 1))
}

/// Descriptor for a detached workspace surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SurfaceDescriptor {
    pub kind: SurfaceKind,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub tab_id: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub display_label: Option<String>,
    #[serde(default)]
    pub handoff: Option<serde_json::Value>,
}

impl SurfaceDescriptor {
    pub fn bounded(self) -> Self {
        Self {
            kind: self.kind,
            repo_path: self
                .repo_path
                .map(|s| cap_str(s.trim(), MAX_STRING_CHARS))
                .filter(|s| !s.is_empty()),
            title: self
                .title
                .map(|s| cap_str(s.trim(), 256))
                .filter(|s| !s.is_empty()),
            file_path: self
                .file_path
                .map(|s| cap_str(s.trim(), MAX_STRING_CHARS))
                .filter(|s| !s.is_empty()),
            tab_id: self
                .tab_id
                .map(|s| cap_str(s.trim(), 128))
                .filter(|s| !s.is_empty()),
            url: self
                .url
                .map(|s| cap_str(s.trim(), 2048))
                .filter(|s| !s.is_empty()),
            display_label: self
                .display_label
                .map(|s| cap_str(s.trim(), 64))
                .filter(|s| !s.is_empty()),
            handoff: self.handoff,
        }
    }
}

/// Record tracked for each open or persisted detached workspace window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedWindowRecord {
    pub label: String,
    pub surface: SurfaceDescriptor,
    #[serde(default)]
    pub geometry: Option<ManagedWindowGeometry>,
    #[serde(default)]
    pub created_at_ms: u64,
}

impl ManagedWindowRecord {
    pub fn is_valid_popout_label(label: &str) -> bool {
        label.starts_with("waylode-popout-")
            && label.len() <= MAX_LABEL_CHARS
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }
}

/// On-disk schema for persisted detached workspace windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceWindowsFile {
    pub version: u32,
    pub windows: Vec<ManagedWindowRecord>,
}

impl Default for WorkspaceWindowsFile {
    fn default() -> Self {
        Self {
            version: WORKSPACE_WINDOWS_VERSION,
            windows: Vec::new(),
        }
    }
}

/// Reads persisted detached windows from `path`, discarding corrupt or
/// out-of-range entries.
pub fn read_workspace_windows(path: &Path) -> Vec<ManagedWindowRecord> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(file) = serde_json::from_str::<WorkspaceWindowsFile>(&raw) else {
        return Vec::new();
    };
    if file.version > WORKSPACE_WINDOWS_VERSION {
        return Vec::new();
    }
    file.windows
        .into_iter()
        .filter(|rec| ManagedWindowRecord::is_valid_popout_label(&rec.label))
        .take(MAX_MANAGED_WINDOWS)
        .map(|mut rec| {
            rec.surface = rec.surface.bounded();
            rec
        })
        .collect()
}

/// Atomically writes `windows` to `path`.
pub fn write_workspace_windows(path: &Path, windows: &[ManagedWindowRecord]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let payload = WorkspaceWindowsFile {
        version: WORKSPACE_WINDOWS_VERSION,
        windows: windows.iter().take(MAX_MANAGED_WINDOWS).cloned().collect(),
    };
    let json = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    devmap_query::write_atomic(path, json.as_bytes())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Pure in-memory registry for detached workspace windows, one-shot handoff
/// payloads, and hibernation/quit suspension flags.
#[derive(Debug, Default)]
pub struct WindowRegistry {
    open: HashMap<String, ManagedWindowRecord>,
    handoffs: HashMap<String, serde_json::Value>,
    suspended_for_hibernation: Vec<ManagedWindowRecord>,
    preserving_on_shutdown: bool,
    counter: u64,
}

impl WindowRegistry {
    pub fn next_label(&mut self, kind: SurfaceKind) -> String {
        self.counter = self.counter.wrapping_add(1);
        let mut label = format!("waylode-popout-{}-{}", kind.as_str(), self.counter);
        while self.open.contains_key(&label) {
            self.counter = self.counter.wrapping_add(1);
            label = format!("waylode-popout-{}-{}", kind.as_str(), self.counter);
        }
        label
    }

    pub fn register(&mut self, record: ManagedWindowRecord) -> Result<(), String> {
        if !ManagedWindowRecord::is_valid_popout_label(&record.label) {
            return Err("invalid popout window label".into());
        }
        if !self.open.contains_key(&record.label) && self.open.len() >= MAX_MANAGED_WINDOWS {
            return Err(format!(
                "maximum of {MAX_MANAGED_WINDOWS} detached workspace windows reached"
            ));
        }
        if let Some(handoff) = record.surface.handoff.clone() {
            self.handoffs.insert(record.label.clone(), handoff);
        }
        self.open.insert(record.label.clone(), record);
        Ok(())
    }

    pub fn unregister(&mut self, label: &str) -> Option<ManagedWindowRecord> {
        self.handoffs.remove(label);
        self.open.remove(label)
    }

    pub fn get(&self, label: &str) -> Option<&ManagedWindowRecord> {
        self.open.get(label)
    }

    pub fn list(&self) -> Vec<ManagedWindowRecord> {
        let mut items: Vec<ManagedWindowRecord> = self.open.values().cloned().collect();
        items.sort_by(|a, b| a.created_at_ms.cmp(&b.created_at_ms).then(a.label.cmp(&b.label)));
        items
    }

    pub fn update_geometry(
        &mut self,
        label: &str,
        geometry: ManagedWindowGeometry,
        display_label: Option<String>,
    ) -> bool {
        let Some(rec) = self.open.get_mut(label) else {
            return false;
        };
        if geometry.is_valid_for_min(MIN_POPOUT_WIDTH, MIN_POPOUT_HEIGHT) {
            rec.geometry = Some(geometry);
        }
        if let Some(dl) = display_label {
            rec.surface.display_label = Some(cap_str(dl.trim(), 64));
        }
        true
    }

    /// Atomically takes a window's initial handoff payload once so mounted
    /// surfaces receive their transferred tabs/PTYs/filters without duplicating.
    pub fn take_handoff(&mut self, label: &str) -> Option<serde_json::Value> {
        self.handoffs.remove(label)
    }

    pub fn set_preserving_on_shutdown(&mut self, preserving: bool) {
        self.preserving_on_shutdown = preserving;
    }

    pub fn is_preserving_on_shutdown(&self) -> bool {
        self.preserving_on_shutdown
    }

    /// Snapshots all open detached windows for hibernation teardown.
    pub fn suspend_for_hibernation(&mut self) -> Vec<ManagedWindowRecord> {
        self.preserving_on_shutdown = true;
        let snapshot = self.list();
        self.suspended_for_hibernation = snapshot.clone();
        snapshot
    }

    /// Returns and clears windows suspended during hibernation so they can be
    /// recreated on wake.
    pub fn take_suspended_for_wake(&mut self) -> Vec<ManagedWindowRecord> {
        self.preserving_on_shutdown = false;
        std::mem::take(&mut self.suspended_for_hibernation)
    }
}

fn cap_str(input: &str, max_chars: usize) -> String {
    match input.char_indices().nth(max_chars) {
        Some((end, _)) => input[..end].to_owned(),
        None => input.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_preserves_geometry_when_monitor_is_connected() {
        let monitors = [
            MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            MonitorRect {
                x: 1920,
                y: 0,
                width: 2560,
                height: 1440,
            },
        ];
        let geom = ManagedWindowGeometry {
            x: 2020,
            y: 120,
            width: 1240,
            height: 820,
            maximized: false,
        };
        assert_eq!(
            clamp_geometry_to_monitors(geom, &monitors, MIN_POPOUT_WIDTH, MIN_POPOUT_HEIGHT),
            Some(geom)
        );
        assert_eq!(
            display_label_for_geometry(geom, &monitors).as_deref(),
            Some("Display 2")
        );
    }

    #[test]
    fn clamp_recenters_window_when_saved_monitor_was_unplugged() {
        let primary_only = [MonitorRect {
            x: 0,
            y: 0,
            width: 1440,
            height: 900,
        }];
        let stranded = ManagedWindowGeometry {
            x: 2200,
            y: 100,
            width: 1200,
            height: 800,
            maximized: false,
        };
        let clamped = clamp_geometry_to_monitors(
            stranded,
            &primary_only,
            MIN_POPOUT_WIDTH,
            MIN_POPOUT_HEIGHT,
        )
        .expect("should clamp onto primary display");
        assert_eq!(clamped.width, 1200);
        assert_eq!(clamped.height, 800);
        assert_eq!(clamped.x, 120);
        assert_eq!(clamped.y, 50);
    }

    #[test]
    fn registry_handoff_is_take_once_and_hibernation_round_trips() {
        let mut reg = WindowRegistry::default();
        let label = reg.next_label(SurfaceKind::Agents);
        assert!(label.starts_with("waylode-popout-agents-"));

        let record = ManagedWindowRecord {
            label: label.clone(),
            surface: SurfaceDescriptor {
                kind: SurfaceKind::Agents,
                repo_path: Some("/Users/dev/GitPulse".into()),
                title: Some("Detached Agents".into()),
                file_path: None,
                tab_id: None,
                url: None,
                display_label: Some("Display 2".into()),
                handoff: Some(serde_json::json!({ "agentFilter": "running", "splitTerminal": true })),
            },
            geometry: Some(ManagedWindowGeometry {
                x: 2000,
                y: 80,
                width: 1240,
                height: 820,
                maximized: false,
            }),
            created_at_ms: 1_700_000_000_000,
        };
        reg.register(record).unwrap();

        assert!(reg.take_handoff(&label).is_some());
        assert!(reg.take_handoff(&label).is_none());

        let suspended = reg.suspend_for_hibernation();
        assert_eq!(suspended.len(), 1);
        assert!(reg.is_preserving_on_shutdown());
        let woken = reg.take_suspended_for_wake();
        assert_eq!(woken.len(), 1);
        assert!(!reg.is_preserving_on_shutdown());
    }

    #[test]
    fn persistence_round_trips_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(WORKSPACE_WINDOWS_FILE);
        let rec = ManagedWindowRecord {
            label: "waylode-popout-files-1".into(),
            surface: SurfaceDescriptor {
                kind: SurfaceKind::Files,
                repo_path: Some("/work/repo".into()),
                title: Some("Waylode Files".into()),
                file_path: Some("src/main.rs".into()),
                tab_id: None,
                url: None,
                display_label: Some("Display 1".into()),
                handoff: None,
            },
            geometry: Some(ManagedWindowGeometry {
                x: 100,
                y: 100,
                width: 1160,
                height: 800,
                maximized: false,
            }),
            created_at_ms: 42,
        };
        write_workspace_windows(&path, &[rec.clone()]).unwrap();
        let loaded = read_workspace_windows(&path);
        assert_eq!(loaded, vec![rec]);
    }
}
