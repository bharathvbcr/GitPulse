//! Authoritative multi-window state hub for Waylode.
//!
//! Main and detached popout webviews hydrate from [`cmd_sync_snapshot`] in a
//! single IPC round trip and stay synchronized via ordered [`DELTA_EVENT`]
//! (`window-state-delta`) broadcasts carrying a monotonic `revision`.
//!
//! All state mutations serialize behind a single mutex (`HubInner`). The lock
//! is never nested with terminal or git locks and is always dropped before
//! emitting Tauri events, eliminating deadlock and split-brain risks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// Tauri event emitted to all webviews whenever authoritative state changes.
pub const DELTA_EVENT: &str = "window-state-delta";

/// Persisted filename inside the per-user Waylode config directory.
const HUB_FILENAME: &str = "window-state-hub.v1.json";

/// Theme preference persisted across launches and synced across windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

/// Wire representation of a live terminal session slot held across windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionEntry {
    pub key: String,
    #[serde(default)]
    pub window_label: String,
    pub repo_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_slot: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues_run_id: Option<String>,
}

/// Partial update to an existing terminal session reservation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionPatch {
    #[serde(default)]
    pub status: Option<String>,
    /// `Some(Some(t))` sets title; `Some(None)` clears title; `None` leaves unchanged.
    #[serde(default)]
    pub title: Option<Option<String>>,
    #[serde(default)]
    pub is_active: Option<bool>,
    #[serde(default)]
    pub split_slot: Option<Option<i32>>,
    #[serde(default)]
    pub attention: Option<Option<String>>,
    #[serde(default)]
    pub isolation: Option<Option<serde_json::Value>>,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Atomic operation on the global terminal session registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TerminalSlotOp {
    Reserve {
        record: TerminalSessionEntry,
    },
    Adopt {
        record: TerminalSessionEntry,
    },
    Update {
        key: String,
        patch: TerminalSessionPatch,
    },
    Release {
        key: String,
    },
    HandOver {
        #[serde(rename = "oldKey")]
        old_key: String,
        next: TerminalSessionEntry,
    },
}

/// Structured result for [`cmd_sync_terminal_slot`] so capacity refusals cross
/// IPC cleanly without string-matching error messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum TerminalSlotResponse {
    Ok { delta: Box<WindowStateDelta> },
    CapacityExceeded { limit: usize },
    AlreadyReserved { key: String },
    NotFound { key: String },
}

/// Compact Mavi metadata slice persisted across launches and synced across windows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviStateSlice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panes: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsent: Option<serde_json::Value>,
}

/// Partial update to Mavi metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviSlicePatch {
    #[serde(default)]
    pub records: Option<serde_json::Value>,
    #[serde(default)]
    pub panes: Option<serde_json::Value>,
    #[serde(default)]
    pub unsent: Option<serde_json::Value>,
}

/// One-time migration payload collected from browser `localStorage` on first launch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyMigrationPayload {
    #[serde(default)]
    pub theme: Option<ThemePreference>,
    #[serde(default)]
    pub keymap: Option<serde_json::Value>,
    #[serde(default)]
    pub workspace: Option<serde_json::Value>,
    #[serde(default)]
    pub workspace_epoch: Option<u64>,
    #[serde(default)]
    pub mavi: Option<MaviStateSlice>,
}

/// Per-window unsaved editor drafts: `window_label -> repo -> owner -> sorted paths`.
pub type EditorDraftsByWindow = BTreeMap<String, BTreeMap<String, BTreeMap<String, Vec<String>>>>;

/// Complete state snapshot returned by [`cmd_sync_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowStateSnapshot {
    pub revision: u64,
    pub migrated_legacy: bool,
    pub theme: ThemePreference,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keymap: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<serde_json::Value>,
    pub workspace_epoch: u64,
    pub terminal_sessions: Vec<TerminalSessionEntry>,
    pub editor_drafts: EditorDraftsByWindow,
    pub mavi: MaviStateSlice,
}

/// Compact delta event broadcast over [`DELTA_EVENT`]. Only changed slices are
/// serialized so payloads remain small (never file contents or terminal scrollback).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowStateDelta {
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<ThemePreference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keymap: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_epoch: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_sessions: Option<Vec<TerminalSessionEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_drafts: Option<EditorDraftsByWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mavi: Option<MaviStateSlice>,
}

/// Durable on-disk representation persisted atomically to `<config_dir>/window-state-hub.v1.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedHubState {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    migrated_legacy: bool,
    #[serde(default)]
    theme: ThemePreference,
    #[serde(default)]
    keymap: Option<serde_json::Value>,
    #[serde(default)]
    workspace: Option<serde_json::Value>,
    #[serde(default)]
    workspace_epoch: u64,
    #[serde(default)]
    mavi: MaviStateSlice,
}

struct HubInner {
    persist_path: Option<PathBuf>,
    revision: u64,
    migrated_legacy: bool,
    theme: ThemePreference,
    keymap: Option<serde_json::Value>,
    workspace: Option<serde_json::Value>,
    workspace_epoch: u64,
    terminal_sessions: BTreeMap<String, TerminalSessionEntry>,
    editor_drafts: EditorDraftsByWindow,
    mavi: MaviStateSlice,
}

impl HubInner {
    fn new(persist_path: Option<PathBuf>) -> Self {
        let mut inner = Self {
            persist_path,
            revision: 0,
            migrated_legacy: false,
            theme: ThemePreference::System,
            keymap: None,
            workspace: None,
            workspace_epoch: 0,
            terminal_sessions: BTreeMap::new(),
            editor_drafts: BTreeMap::new(),
            mavi: MaviStateSlice::default(),
        };
        inner.load_from_disk();
        inner
    }

    fn load_from_disk(&mut self) {
        let Some(path) = self.persist_path.as_deref() else {
            return;
        };
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                log::warn!(
                    target: "window_state",
                    "failed to read {}: {error}",
                    path.display()
                );
                return;
            }
        };
        match serde_json::from_slice::<PersistedHubState>(&bytes) {
            Ok(persisted) => {
                self.migrated_legacy = persisted.migrated_legacy;
                self.theme = persisted.theme;
                self.keymap = persisted.keymap;
                self.workspace = persisted.workspace;
                self.workspace_epoch = persisted.workspace_epoch;
                self.mavi = persisted.mavi;
            }
            Err(error) => {
                log::warn!(
                    target: "window_state",
                    "ignoring corrupt {}: {error}",
                    path.display()
                );
            }
        }
    }

    fn persist_durable(&self) {
        let Some(path) = self.persist_path.as_deref() else {
            return;
        };
        let doc = PersistedHubState {
            version: 1,
            migrated_legacy: self.migrated_legacy,
            theme: self.theme,
            keymap: self.keymap.clone(),
            workspace: self.workspace.clone(),
            workspace_epoch: self.workspace_epoch,
            mavi: self.mavi.clone(),
        };
        match serde_json::to_vec(&doc) {
            Ok(bytes) => {
                if let Err(error) = write_hub_file(path, &bytes) {
                    log::warn!(
                        target: "window_state",
                        "failed to persist {}: {error}",
                        path.display()
                    );
                }
            }
            Err(error) => {
                log::warn!(
                    target: "window_state",
                    "failed to serialize hub state: {error}"
                );
            }
        }
    }

    fn next_revision(&mut self) -> u64 {
        self.revision = self.revision.saturating_add(1);
        self.revision
    }

    fn snapshot(&self) -> WindowStateSnapshot {
        WindowStateSnapshot {
            revision: self.revision,
            migrated_legacy: self.migrated_legacy,
            theme: self.theme,
            keymap: self.keymap.clone(),
            workspace: self.workspace.clone(),
            workspace_epoch: self.workspace_epoch,
            terminal_sessions: self.terminal_sessions.values().cloned().collect(),
            editor_drafts: self.editor_drafts.clone(),
            mavi: self.mavi.clone(),
        }
    }

    fn empty_delta(&mut self, origin_window: Option<String>) -> WindowStateDelta {
        let revision = self.next_revision();
        WindowStateDelta {
            revision,
            origin_window,
            theme: None,
            keymap: None,
            workspace: None,
            workspace_epoch: None,
            terminal_sessions: None,
            editor_drafts: None,
            mavi: None,
        }
    }
}

fn write_hub_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    devmap_query::write_atomic(path, bytes)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn normalize_draft_paths(paths: Vec<String>) -> Vec<String> {
    let mut set = BTreeSet::new();
    for path in paths {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            set.insert(trimmed.to_string());
        }
    }
    set.into_iter().collect()
}

/// Managed Rust state hub shared across every Tauri window.
#[derive(Clone)]
pub struct WindowStateHub {
    inner: Arc<Mutex<HubInner>>,
}

impl Default for WindowStateHub {
    fn default() -> Self {
        Self::new_with_path(None)
    }
}

impl WindowStateHub {
    /// Creates a hub backed by `<default_config_dir>/window-state-hub.v1.json`.
    pub fn load_default() -> Self {
        let path = crate::tool_config::default_config_dir().map(|dir| dir.join(HUB_FILENAME));
        Self::new_with_path(path)
    }

    /// Creates a hub backed by an explicit path (or in-memory when `None`).
    pub fn new_with_path(path: Option<PathBuf>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HubInner::new(path))),
        }
    }

    /// Returns the complete authoritative state snapshot in one call.
    pub fn snapshot(&self) -> WindowStateSnapshot {
        let guard = crate::supervisor::lock_or_recover(&self.inner);
        guard.snapshot()
    }

    /// Performs a one-time migration of legacy `localStorage` data if the hub
    /// has not yet migrated. Subsequent calls are idempotent no-ops.
    pub fn migrate_legacy(
        &self,
        origin_window: Option<String>,
        payload: LegacyMigrationPayload,
    ) -> (WindowStateSnapshot, Option<WindowStateDelta>) {
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        if guard.migrated_legacy {
            return (guard.snapshot(), None);
        }

        let mut changed_theme = None;
        let mut changed_keymap = None;
        let mut changed_workspace = None;
        let mut changed_epoch = None;
        let mut changed_mavi = None;

        if let Some(theme) = payload.theme {
            if guard.theme == ThemePreference::System && theme != ThemePreference::System {
                guard.theme = theme;
                changed_theme = Some(theme);
            }
        }
        if guard.keymap.is_none() {
            if let Some(keymap) = payload.keymap {
                guard.keymap = Some(keymap.clone());
                changed_keymap = Some(keymap);
            }
        }
        if guard.workspace.is_none() {
            if let Some(mut workspace) = payload.workspace {
                let epoch = payload.workspace_epoch.unwrap_or(1).max(1);
                if let Some(obj) = workspace.as_object_mut() {
                    obj.insert("epoch".to_string(), serde_json::json!(epoch));
                }
                guard.workspace_epoch = epoch;
                guard.workspace = Some(workspace.clone());
                changed_workspace = Some(workspace);
                changed_epoch = Some(epoch);
            }
        }
        if let Some(mavi) = payload.mavi {
            let mut mavi_changed = false;
            if guard.mavi.records.is_none() && mavi.records.is_some() {
                guard.mavi.records = mavi.records;
                mavi_changed = true;
            }
            if guard.mavi.panes.is_none() && mavi.panes.is_some() {
                guard.mavi.panes = mavi.panes;
                mavi_changed = true;
            }
            if guard.mavi.unsent.is_none() && mavi.unsent.is_some() {
                guard.mavi.unsent = mavi.unsent;
                mavi_changed = true;
            }
            if mavi_changed {
                changed_mavi = Some(guard.mavi.clone());
            }
        }

        guard.migrated_legacy = true;
        let delta = if changed_theme.is_some()
            || changed_keymap.is_some()
            || changed_workspace.is_some()
            || changed_mavi.is_some()
        {
            let mut delta = guard.empty_delta(origin_window);
            delta.theme = changed_theme;
            delta.keymap = changed_keymap;
            delta.workspace = changed_workspace;
            delta.workspace_epoch = changed_epoch;
            delta.mavi = changed_mavi;
            Some(delta)
        } else {
            None
        };

        guard.persist_durable();
        (guard.snapshot(), delta)
    }

    /// Updates the theme preference and persists atomically.
    pub fn set_theme(
        &self,
        origin_window: Option<String>,
        preference: ThemePreference,
    ) -> WindowStateDelta {
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        guard.theme = preference;
        guard.migrated_legacy = true;
        let mut delta = guard.empty_delta(origin_window);
        delta.theme = Some(preference);
        guard.persist_durable();
        delta
    }

    /// Updates the keymap configuration and persists atomically.
    pub fn set_keymap(
        &self,
        origin_window: Option<String>,
        keymap: serde_json::Value,
    ) -> WindowStateDelta {
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        guard.keymap = Some(keymap.clone());
        guard.migrated_legacy = true;
        let mut delta = guard.empty_delta(origin_window);
        delta.keymap = Some(keymap);
        guard.persist_durable();
        delta
    }

    /// Updates the canonical workspace snapshot with a single Rust-owned
    /// monotonic `workspace_epoch` and persists atomically.
    pub fn update_workspace(
        &self,
        origin_window: Option<String>,
        mut workspace: serde_json::Value,
        bump_epoch: bool,
    ) -> WindowStateDelta {
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        if bump_epoch || guard.workspace_epoch == 0 {
            guard.workspace_epoch = guard.workspace_epoch.saturating_add(1);
        }
        let epoch = guard.workspace_epoch;
        if let Some(obj) = workspace.as_object_mut() {
            obj.insert("epoch".to_string(), serde_json::json!(epoch));
        }
        guard.workspace = Some(workspace.clone());
        guard.migrated_legacy = true;
        let mut delta = guard.empty_delta(origin_window);
        delta.workspace = Some(workspace);
        delta.workspace_epoch = Some(epoch);
        guard.persist_durable();
        delta
    }

    /// Atomically applies a terminal session slot operation against `limit`.
    pub fn apply_terminal_slot(
        &self,
        origin_window: String,
        op: TerminalSlotOp,
        limit: usize,
    ) -> TerminalSlotResponse {
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        let effective_limit = limit.max(1);
        match op {
            TerminalSlotOp::Reserve { mut record } => {
                if guard.terminal_sessions.contains_key(&record.key) {
                    return TerminalSlotResponse::AlreadyReserved { key: record.key };
                }
                if guard.terminal_sessions.len() >= effective_limit {
                    return TerminalSlotResponse::CapacityExceeded {
                        limit: effective_limit,
                    };
                }
                if record.window_label.is_empty() {
                    record.window_label = origin_window.clone();
                }
                guard.terminal_sessions.insert(record.key.clone(), record);
            }
            TerminalSlotOp::Adopt { mut record } => {
                if guard.terminal_sessions.contains_key(&record.key) {
                    return TerminalSlotResponse::AlreadyReserved { key: record.key };
                }
                if record.window_label.is_empty() {
                    record.window_label = origin_window.clone();
                }
                guard.terminal_sessions.insert(record.key.clone(), record);
            }
            TerminalSlotOp::Update { key, patch } => {
                if !guard.terminal_sessions.contains_key(&key) {
                    return TerminalSlotResponse::NotFound { key };
                }
                if let Some(ref sid) = patch.session_id {
                    if !sid.is_empty() {
                        guard.terminal_sessions.retain(|other_key, other| {
                            other_key == &key || other.session_id.as_deref() != Some(sid.as_str())
                        });
                    }
                }
                if let Some(entry) = guard.terminal_sessions.get_mut(&key) {
                    if let Some(status) = patch.status {
                        entry.status = status;
                    }
                    if let Some(title) = patch.title {
                        entry.title = title;
                    }
                    if let Some(is_active) = patch.is_active {
                        entry.is_active = Some(is_active);
                    }
                    if let Some(split_slot) = patch.split_slot {
                        entry.split_slot = split_slot;
                    }
                    if let Some(attention) = patch.attention {
                        entry.attention = attention;
                    }
                    if let Some(isolation) = patch.isolation {
                        entry.isolation = isolation;
                    }
                    if let Some(session_id) = patch.session_id {
                        if !session_id.is_empty() {
                            entry.session_id = Some(session_id);
                        }
                    }
                }
            }
            TerminalSlotOp::Release { key } => {
                guard.terminal_sessions.remove(&key);
            }
            TerminalSlotOp::HandOver { old_key, mut next } => {
                if next.key != old_key && guard.terminal_sessions.contains_key(&next.key) {
                    return TerminalSlotResponse::AlreadyReserved { key: next.key };
                }
                guard.terminal_sessions.remove(&old_key);
                if next.window_label.is_empty() {
                    next.window_label = origin_window.clone();
                }
                guard.terminal_sessions.insert(next.key.clone(), next);
            }
        }

        let mut delta = guard.empty_delta(Some(origin_window));
        delta.terminal_sessions = Some(guard.terminal_sessions.values().cloned().collect());
        TerminalSlotResponse::Ok {
            delta: Box::new(delta),
        }
    }

    /// Replaces the unsaved editor draft paths for `(window_label, repo, owner)`.
    pub fn set_editor_drafts(
        &self,
        window_label: String,
        repo: String,
        owner: String,
        paths: Vec<String>,
    ) -> WindowStateDelta {
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        let normalized = normalize_draft_paths(paths);
        if normalized.is_empty() {
            if let Some(repos) = guard.editor_drafts.get_mut(&window_label) {
                if let Some(owners) = repos.get_mut(&repo) {
                    owners.remove(&owner);
                    if owners.is_empty() {
                        repos.remove(&repo);
                    }
                }
                if repos.is_empty() {
                    guard.editor_drafts.remove(&window_label);
                }
            }
        } else {
            guard
                .editor_drafts
                .entry(window_label.clone())
                .or_default()
                .entry(repo)
                .or_default()
                .insert(owner, normalized);
        }

        let mut delta = guard.empty_delta(Some(window_label));
        delta.editor_drafts = Some(guard.editor_drafts.clone());
        delta
    }

    /// Updates Mavi metadata (`records`, `panes`, and/or `unsent`) and persists atomically.
    pub fn set_mavi_state(
        &self,
        origin_window: Option<String>,
        patch: MaviSlicePatch,
    ) -> WindowStateDelta {
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        if let Some(records) = patch.records {
            guard.mavi.records = Some(records);
        }
        if let Some(panes) = patch.panes {
            guard.mavi.panes = Some(panes);
        }
        if let Some(unsent) = patch.unsent {
            guard.mavi.unsent = Some(unsent);
        }
        guard.migrated_legacy = true;
        let mut delta = guard.empty_delta(origin_window);
        delta.mavi = Some(guard.mavi.clone());
        guard.persist_durable();
        delta
    }

    /// Removes all ephemeral state owned by `window_label` (unsaved draft paths
    /// and ephemeral terminal session bindings). Returns a delta if anything
    /// was removed so all surviving windows update immediately.
    pub fn on_window_destroyed(&self, window_label: &str) -> Option<WindowStateDelta> {
        let mut guard = crate::supervisor::lock_or_recover(&self.inner);
        let removed_drafts = guard.editor_drafts.remove(window_label).is_some();

        let before_sessions = guard.terminal_sessions.len();
        guard
            .terminal_sessions
            .retain(|_, entry| entry.window_label != window_label);
        let removed_sessions = guard.terminal_sessions.len() != before_sessions;

        if !removed_drafts && !removed_sessions {
            return None;
        }

        let mut delta = guard.empty_delta(Some(window_label.to_string()));
        if removed_drafts {
            delta.editor_drafts = Some(guard.editor_drafts.clone());
        }
        if removed_sessions {
            delta.terminal_sessions = Some(guard.terminal_sessions.values().cloned().collect());
        }
        Some(delta)
    }
}

#[cfg(feature = "gui")]
fn emit_delta<R: tauri::Runtime>(app: &tauri::AppHandle<R>, delta: &WindowStateDelta) {
    use tauri::Emitter as _;
    if let Err(error) = app.emit(DELTA_EVENT, delta) {
        log::debug!(
            target: "window_state",
            "could not broadcast {DELTA_EVENT} rev {}: {error}",
            delta.revision
        );
    }
}

/// Called from `desktop::handle_window_event` on `WindowEvent::Destroyed`.
#[cfg(feature = "gui")]
pub fn handle_window_destroyed<R: tauri::Runtime>(app: &tauri::AppHandle<R>, window_label: &str) {
    use tauri::Manager as _;
    let Some(hub) = app.try_state::<WindowStateHub>() else {
        return;
    };
    if let Some(delta) = hub.on_window_destroyed(window_label) {
        emit_delta(app, &delta);
    }
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_sync_snapshot(
    hub: tauri::State<'_, WindowStateHub>,
) -> Result<WindowStateSnapshot, String> {
    Ok(hub.snapshot())
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_sync_migrate_legacy(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    hub: tauri::State<'_, WindowStateHub>,
    payload: LegacyMigrationPayload,
) -> Result<WindowStateSnapshot, String> {
    let (snapshot, delta) = hub.migrate_legacy(Some(window.label().to_string()), payload);
    if let Some(ref d) = delta {
        emit_delta(&app, d);
    }
    Ok(snapshot)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_sync_set_theme(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    hub: tauri::State<'_, WindowStateHub>,
    preference: ThemePreference,
) -> Result<WindowStateDelta, String> {
    let delta = hub.set_theme(Some(window.label().to_string()), preference);
    emit_delta(&app, &delta);
    Ok(delta)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_sync_set_keymap(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    hub: tauri::State<'_, WindowStateHub>,
    keymap: serde_json::Value,
) -> Result<WindowStateDelta, String> {
    let delta = hub.set_keymap(Some(window.label().to_string()), keymap);
    emit_delta(&app, &delta);
    Ok(delta)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_sync_update_workspace(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    hub: tauri::State<'_, WindowStateHub>,
    workspace: serde_json::Value,
    bump_epoch: Option<bool>,
) -> Result<WindowStateDelta, String> {
    let delta = hub.update_workspace(
        Some(window.label().to_string()),
        workspace,
        bump_epoch.unwrap_or(true),
    );
    emit_delta(&app, &delta);
    Ok(delta)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_sync_terminal_slot(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    hub: tauri::State<'_, WindowStateHub>,
    terminals: tauri::State<'_, crate::terminal::TerminalSessions>,
    op: TerminalSlotOp,
) -> Result<TerminalSlotResponse, String> {
    // Lock-free atomic read before acquiring WindowStateHub's mutex so lock
    // ordering never nests with TerminalSessions locks.
    let limit = terminals.session_limit();
    let response = hub.apply_terminal_slot(window.label().to_string(), op, limit);
    if let TerminalSlotResponse::Ok { ref delta } = response {
        emit_delta(&app, delta);
    }
    Ok(response)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_sync_set_editor_drafts(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    hub: tauri::State<'_, WindowStateHub>,
    repo: String,
    owner: String,
    paths: Vec<String>,
) -> Result<WindowStateDelta, String> {
    let delta = hub.set_editor_drafts(window.label().to_string(), repo, owner, paths);
    emit_delta(&app, &delta);
    Ok(delta)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_sync_set_mavi_state(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    hub: tauri::State<'_, WindowStateHub>,
    patch: MaviSlicePatch,
) -> Result<WindowStateDelta, String> {
    let delta = hub.set_mavi_state(Some(window.label().to_string()), patch);
    emit_delta(&app, &delta);
    Ok(delta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn sample_entry(key: &str, window_label: &str) -> TerminalSessionEntry {
        TerminalSessionEntry {
            key: key.to_string(),
            window_label: window_label.to_string(),
            repo_path: "/repos/app".to_string(),
            checkout: None,
            family: None,
            label: "Shell".to_string(),
            launcher: Some("shell".to_string()),
            status: "running".to_string(),
            session_id: None,
            title: None,
            parent_session_id: None,
            child_alias: None,
            is_active: None,
            split_slot: None,
            attention: None,
            isolation: None,
            task_run_id: None,
            continues_run_id: None,
        }
    }

    #[test]
    fn concurrent_32nd_terminal_slot_allows_exactly_one_winner() {
        let hub = WindowStateHub::default();
        for i in 0..31 {
            let res = hub.apply_terminal_slot(
                "main".to_string(),
                TerminalSlotOp::Reserve {
                    record: sample_entry(&format!("slot-{i}"), "main"),
                },
                32,
            );
            assert!(matches!(res, TerminalSlotResponse::Ok { .. }));
        }

        let barrier = Arc::new(Barrier::new(2));
        let h1 = hub.clone();
        let b1 = barrier.clone();
        let t1 = std::thread::spawn(move || {
            b1.wait();
            h1.apply_terminal_slot(
                "main".to_string(),
                TerminalSlotOp::Reserve {
                    record: sample_entry("race-main", "main"),
                },
                32,
            )
        });

        let h2 = hub.clone();
        let b2 = barrier.clone();
        let t2 = std::thread::spawn(move || {
            b2.wait();
            h2.apply_terminal_slot(
                "waylode-popout-terminal-1".to_string(),
                TerminalSlotOp::Reserve {
                    record: sample_entry("race-popout", "waylode-popout-terminal-1"),
                },
                32,
            )
        });

        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();

        let successes = [&r1, &r2]
            .iter()
            .filter(|r| matches!(r, TerminalSlotResponse::Ok { .. }))
            .count();
        let refused = [&r1, &r2]
            .iter()
            .filter(|r| matches!(r, TerminalSlotResponse::CapacityExceeded { limit: 32 }))
            .count();

        assert_eq!(successes, 1, "exactly one window must win the 32nd slot");
        assert_eq!(
            refused, 1,
            "the competing window must receive CapacityExceeded(32)"
        );
        assert_eq!(hub.snapshot().terminal_sessions.len(), 32);
    }

    #[test]
    fn window_destroyed_immediately_clears_popout_drafts_and_ephemeral_sessions() {
        let hub = WindowStateHub::default();
        hub.set_editor_drafts(
            "main".to_string(),
            "/repos/a".to_string(),
            "documents".to_string(),
            vec!["src/main.ts".to_string()],
        );
        hub.set_editor_drafts(
            "waylode-popout-diff-1".to_string(),
            "/repos/b".to_string(),
            "documents".to_string(),
            vec!["src/popout.ts".to_string()],
        );
        let _ = hub.apply_terminal_slot(
            "waylode-popout-diff-1".to_string(),
            TerminalSlotOp::Reserve {
                record: sample_entry("popout-term", "waylode-popout-diff-1"),
            },
            32,
        );
        let _ = hub.apply_terminal_slot(
            "main".to_string(),
            TerminalSlotOp::Reserve {
                record: sample_entry("main-term", "main"),
            },
            32,
        );

        let delta = hub
            .on_window_destroyed("waylode-popout-diff-1")
            .expect("destroying popout with drafts & sessions must emit a delta");

        assert!(delta.editor_drafts.is_some());
        assert!(delta.terminal_sessions.is_some());

        let snap = hub.snapshot();
        assert!(!snap.editor_drafts.contains_key("waylode-popout-diff-1"));
        assert!(snap.editor_drafts.contains_key("main"));
        assert_eq!(snap.terminal_sessions.len(), 1);
        assert_eq!(snap.terminal_sessions[0].key, "main-term");

        // Second destroy is a no-op.
        assert!(hub.on_window_destroyed("waylode-popout-diff-1").is_none());
    }

    #[test]
    fn durable_persistence_and_one_time_legacy_migration_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(HUB_FILENAME);

        {
            let hub = WindowStateHub::new_with_path(Some(file.clone()));
            let (snap, delta) = hub.migrate_legacy(
                Some("main".to_string()),
                LegacyMigrationPayload {
                    theme: Some(ThemePreference::Dark),
                    keymap: Some(serde_json::json!({ "preset": "vim-triage" })),
                    workspace: Some(serde_json::json!({
                        "version": 1,
                        "tabs": [{ "path": "/repos/one" }],
                        "activePath": "/repos/one"
                    })),
                    workspace_epoch: Some(3),
                    mavi: Some(MaviStateSlice {
                        records: Some(serde_json::json!([{ "key": "t1" }])),
                        panes: Some(serde_json::json!({ "keys": ["t1"], "focused": 0 })),
                        unsent: Some(serde_json::json!({ "t1": "hello" })),
                    }),
                },
            );
            assert!(snap.migrated_legacy);
            assert!(delta.is_some());
            assert_eq!(snap.workspace_epoch, 3);

            // Second migration call is ignored even with different data.
            let (snap2, delta2) = hub.migrate_legacy(
                Some("waylode-popout-diff-1".to_string()),
                LegacyMigrationPayload {
                    theme: Some(ThemePreference::Light),
                    ..Default::default()
                },
            );
            assert!(delta2.is_none());
            assert_eq!(snap2.theme, ThemePreference::Dark);

            // Workspace mutation advances epoch monotonically.
            let d = hub.update_workspace(
                Some("main".to_string()),
                serde_json::json!({ "version": 1, "tabs": [{ "path": "/repos/two" }] }),
                true,
            );
            assert_eq!(d.workspace_epoch, Some(4));
            assert!(d.revision > snap.revision);
        }

        // Reload from disk in a fresh hub instance.
        let reloaded = WindowStateHub::new_with_path(Some(file));
        let snap = reloaded.snapshot();
        assert!(snap.migrated_legacy);
        assert_eq!(snap.theme, ThemePreference::Dark);
        assert_eq!(snap.workspace_epoch, 4);
        assert_eq!(
            snap.keymap.as_ref().and_then(|v| v.get("preset")),
            Some(&serde_json::json!("vim-triage"))
        );
        assert!(snap.mavi.records.is_some());
        assert!(snap.mavi.panes.is_some());
        assert!(snap.mavi.unsent.is_some());
    }
}
