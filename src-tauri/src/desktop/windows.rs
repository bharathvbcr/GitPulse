//! Multi-window registry, unified command routing policy, and Tauri window commands.
//!
//! Tracks `"main"` and every open detached popout (`diff`, `terminal`) in a single
//! thread-safe registry owned by [`super::DesktopState`]. Native menu events and
//! frontend IPC commands both resolve their target window through [`routing_policy`]
//! so detached windows never silently mutate `"main"` or background state.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

use super::actions::NativeAction;
use super::{DesktopState, REDOCK_EVENT, WINDOWS_CHANGED_EVENT};

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const MAIN_WINDOW_TITLE: &str = "Main Window";

/// Category of a tracked application window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowKind {
    Main,
    Diff,
    Terminal,
}

impl WindowKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Diff => "diff",
            Self::Terminal => "terminal",
        }
    }
}

/// Snapshot of an open window tracked by [`WindowRegistry`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowEntry {
    pub label: String,
    pub kind: WindowKind,
    pub title: String,
    pub repo_path: Option<String>,
    pub focused: bool,
}

impl WindowEntry {
    pub fn main_default() -> Self {
        Self {
            label: MAIN_WINDOW_LABEL.to_string(),
            kind: WindowKind::Main,
            title: MAIN_WINDOW_TITLE.to_string(),
            repo_path: None,
            focused: true,
        }
    }

    /// Display label used in the native `Window` submenu.
    pub fn menu_title(&self) -> String {
        if self.kind == WindowKind::Main {
            if let Some(repo) = self.repo_path.as_deref().and_then(repo_leaf_name) {
                return format!("{MAIN_WINDOW_TITLE} — {repo}");
            }
            return MAIN_WINDOW_TITLE.to_string();
        }
        if self.title.trim().is_empty() {
            match self.kind {
                WindowKind::Diff => "Detached Diff".to_string(),
                WindowKind::Terminal => "Detached Terminal".to_string(),
                WindowKind::Main => MAIN_WINDOW_TITLE.to_string(),
            }
        } else {
            self.title.clone()
        }
    }
}

fn repo_leaf_name(path: &str) -> Option<&str> {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
}

/// Event payload emitted to `"main"` when a detached popout is re-docked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedockPayload {
    pub label: String,
    pub kind: WindowKind,
    pub repo_path: Option<String>,
}

/// Routing policy for every [`NativeAction`] and window IPC command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandRoutingPolicy {
    /// Route to the currently focused window (falling back to `"main"`).
    FocusedWindow,
    /// Always route to `"main"`, revealing it if hidden, hibernated, or unfocused.
    MainWindowAndReveal,
    /// Route to a specific window label.
    SpecificWindow(String),
    /// Broadcast to `"main"` and every open detached window.
    Broadcast,
    /// Handled directly in Rust window management (focus / re-dock).
    NativeWindowControl,
}

/// Maps a [`NativeAction`] to its unified routing policy.
pub fn routing_policy(action: &NativeAction) -> CommandRoutingPolicy {
    match action {
        NativeAction::FocusWindow(_) | NativeAction::RedockFocusedWindow => {
            CommandRoutingPolicy::NativeWindowControl
        }
        // Window-local accelerators execute inside the focused detached window
        // without mutating `"main"`.
        NativeAction::FocusFilter
        | NativeAction::Refresh
        | NativeAction::ZoomIn
        | NativeAction::ZoomOut
        | NativeAction::ResetZoom
        | NativeAction::Palette
        | NativeAction::ToggleTheme => CommandRoutingPolicy::FocusedWindow,
        // Explicit global appearance preference changes apply across all windows.
        NativeAction::ThemeSystem | NativeAction::ThemeLight | NativeAction::ThemeDark => {
            CommandRoutingPolicy::Broadcast
        }
        // Everything else (repo mutations, tabs, views, sections, settings,
        // fleet, agents, terminal dock, detach, help) belongs to `"main"`.
        _ => CommandRoutingPolicy::MainWindowAndReveal,
    }
}

#[derive(Debug)]
struct WindowRegistryInner {
    entries: Vec<WindowEntry>,
}

impl Default for WindowRegistryInner {
    fn default() -> Self {
        Self {
            entries: vec![WindowEntry::main_default()],
        }
    }
}

/// Thread-safe registry of `"main"` and all active detached popout windows.
#[derive(Debug, Default)]
pub struct WindowRegistry {
    inner: Mutex<WindowRegistryInner>,
}

impl WindowRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_main(entries: &mut Vec<WindowEntry>) {
        if !entries.iter().any(|e| e.label == MAIN_WINDOW_LABEL) {
            entries.insert(0, WindowEntry::main_default());
        }
    }

    /// Registers or updates a detached popout window and marks it focused.
    pub fn register_popout(
        &self,
        label: String,
        kind: WindowKind,
        title: String,
        repo_path: Option<String>,
    ) -> Vec<WindowEntry> {
        let mut inner = crate::supervisor::lock_or_recover(&self.inner);
        Self::ensure_main(&mut inner.entries);
        if label.is_empty() || label == MAIN_WINDOW_LABEL {
            return inner.entries.clone();
        }
        for entry in &mut inner.entries {
            entry.focused = false;
        }
        if let Some(existing) = inner.entries.iter_mut().find(|e| e.label == label) {
            existing.kind = kind;
            existing.title = title;
            existing.repo_path = repo_path;
            existing.focused = true;
        } else {
            inner.entries.push(WindowEntry {
                label,
                kind,
                title,
                repo_path,
                focused: true,
            });
        }
        inner.entries.clone()
    }

    /// Updates the main window's active repository path so its switcher label stays current.
    pub fn set_main_repo_path(&self, repo_path: Option<String>) -> bool {
        let mut inner = crate::supervisor::lock_or_recover(&self.inner);
        Self::ensure_main(&mut inner.entries);
        if let Some(main) = inner
            .entries
            .iter_mut()
            .find(|e| e.label == MAIN_WINDOW_LABEL)
        {
            if main.repo_path != repo_path {
                main.repo_path = repo_path;
                return true;
            }
        }
        false
    }

    /// Records a focus change for `label`. Returns `true` if the tracked focus
    /// state changed.
    pub fn set_focused(&self, label: &str, focused: bool) -> bool {
        if label == super::popover::LABEL {
            return false;
        }
        let mut inner = crate::supervisor::lock_or_recover(&self.inner);
        Self::ensure_main(&mut inner.entries);
        if !inner.entries.iter().any(|e| e.label == label) {
            // A popout may gain OS focus before its frontend registration IPC arrives.
            if label.starts_with("waylode-popout-") {
                let kind = if label.contains("-terminal-") {
                    WindowKind::Terminal
                } else {
                    WindowKind::Diff
                };
                let title = match kind {
                    WindowKind::Diff => "Detached Diff".to_string(),
                    WindowKind::Terminal => "Detached Terminal".to_string(),
                    WindowKind::Main => MAIN_WINDOW_TITLE.to_string(),
                };
                inner.entries.push(WindowEntry {
                    label: label.to_string(),
                    kind,
                    title,
                    repo_path: None,
                    focused: false,
                });
            } else {
                return false;
            }
        }
        let mut changed = false;
        if focused {
            for entry in &mut inner.entries {
                let next = entry.label == label;
                if entry.focused != next {
                    entry.focused = next;
                    changed = true;
                }
            }
        } else if let Some(entry) = inner.entries.iter_mut().find(|e| e.label == label) {
            if entry.focused {
                entry.focused = false;
                changed = true;
            }
        }
        changed
    }

    /// Removes a destroyed popout window, or marks `"main"` unfocused when hibernated.
    pub fn unregister(&self, label: &str) -> Option<WindowEntry> {
        if label == super::popover::LABEL {
            return None;
        }
        let mut inner = crate::supervisor::lock_or_recover(&self.inner);
        if label == MAIN_WINDOW_LABEL {
            if let Some(main) = inner
                .entries
                .iter_mut()
                .find(|e| e.label == MAIN_WINDOW_LABEL)
            {
                main.focused = false;
            }
            return None;
        }
        let pos = inner.entries.iter().position(|e| e.label == label)?;
        Some(inner.entries.remove(pos))
    }

    /// Returns all tracked windows with `"main"` first, followed by popouts.
    pub fn list(&self) -> Vec<WindowEntry> {
        let mut inner = crate::supervisor::lock_or_recover(&self.inner);
        Self::ensure_main(&mut inner.entries);
        inner.entries.clone()
    }

    /// Returns the currently focused window, if any.
    pub fn focused(&self) -> Option<WindowEntry> {
        let inner = crate::supervisor::lock_or_recover(&self.inner);
        inner.entries.iter().find(|e| e.focused).cloned()
    }

    /// Returns the entry for `label`, if registered.
    pub fn get(&self, label: &str) -> Option<WindowEntry> {
        let inner = crate::supervisor::lock_or_recover(&self.inner);
        inner.entries.iter().find(|e| e.label == label).cloned()
    }

    /// Returns the currently focused popout window, or `None` if `"main"` or nothing is focused.
    pub fn focused_popout(&self) -> Option<WindowEntry> {
        self.focused().filter(|e| e.kind != WindowKind::Main)
    }

    /// Whether a detached popout window currently holds focus.
    pub fn is_popout_focused(&self) -> bool {
        self.focused_popout().is_some()
    }
}

/// Broadcasts the current window list to every open webview so banners and
/// command palettes stay live.
pub fn emit_windows_changed<R: Runtime>(app: &AppHandle<R>) {
    let list = app.state::<DesktopState>().windows.list();
    let _ = app.emit(WINDOWS_CHANGED_EVENT, &list);
}

/// Refreshes ONLY the native `Window` submenu in place (never rebuilding the
/// root menu) so open menus do not flicker.
pub fn sync_window_submenu<R: Runtime>(app: &AppHandle<R>) {
    let windows = app.state::<DesktopState>().windows.list();
    let state = super::menu_state(app);
    if let Some(menu) = app.menu() {
        if let Err(error) = super::menu::update_window_submenu(app, &menu, &windows, &state) {
            log::warn!(target: "desktop", "Could not update Window submenu: {error}");
        }
    }
}

/// Focuses `"main"` (waking it if hibernated) or a specific detached window.
pub fn focus_window<R: Runtime>(app: &AppHandle<R>, label: &str) -> Result<(), String> {
    if label == MAIN_WINDOW_LABEL {
        super::reveal_main(app)?;
        let desktop = app.state::<DesktopState>();
        desktop.windows.set_focused(MAIN_WINDOW_LABEL, true);
        sync_window_submenu(app);
        emit_windows_changed(app);
        return Ok(());
    }
    let window = app
        .get_webview_window(label)
        .ok_or_else(|| format!("Window '{label}' is no longer open"))?;
    let _ = window.unminimize();
    let _ = window.show();
    if !super::kept_off_screen() {
        window.set_focus().map_err(|e| e.to_string())?;
    }
    let desktop = app.state::<DesktopState>();
    desktop.windows.set_focused(label, true);
    sync_window_submenu(app);
    emit_windows_changed(app);
    Ok(())
}

/// Atomically restores a detached window's pane in `"main"`, focuses `"main"`,
/// and closes the detached window.
pub fn redock_window<R: Runtime>(
    app: &AppHandle<R>,
    label: Option<&str>,
) -> Result<Option<WindowEntry>, String> {
    let desktop = app.state::<DesktopState>();
    let target = match label {
        Some(lbl) if lbl != MAIN_WINDOW_LABEL => desktop.windows.get(lbl),
        Some(_) => return Ok(None),
        None => desktop.windows.focused_popout(),
    };
    let Some(entry) = target else {
        return Ok(None);
    };
    let payload = RedockPayload {
        label: entry.label.clone(),
        kind: entry.kind,
        repo_path: entry.repo_path.clone(),
    };
    super::deliver_to_main(app, REDOCK_EVENT, payload, true)?;
    if let Some(win) = app.get_webview_window(&entry.label) {
        let _ = win.close();
    }
    desktop.windows.unregister(&entry.label);
    desktop.windows.set_focused(MAIN_WINDOW_LABEL, true);
    sync_window_submenu(app);
    emit_windows_changed(app);
    Ok(Some(entry))
}

#[tauri::command]
pub fn cmd_list_windows(state: State<DesktopState>) -> Vec<WindowEntry> {
    state.windows.list()
}

#[tauri::command]
pub async fn cmd_register_popout_window(
    app: AppHandle,
    label: String,
    kind: WindowKind,
    title: String,
    repo_path: Option<String>,
) -> Result<Vec<WindowEntry>, String> {
    if label.is_empty() || label == MAIN_WINDOW_LABEL {
        return Err("Invalid popout window label".to_string());
    }
    let list = app
        .state::<DesktopState>()
        .windows
        .register_popout(label, kind, title, repo_path);
    let handle = app.clone();
    super::on_main_thread(app, move |app| {
        sync_window_submenu(app);
        Ok(())
    })
    .await?;
    emit_windows_changed(&handle);
    Ok(list)
}

#[tauri::command]
pub async fn cmd_focus_window(app: AppHandle, label: String) -> Result<(), String> {
    super::on_main_thread(app, move |app| focus_window(app, &label)).await
}

#[tauri::command]
pub async fn cmd_redock_window(
    app: AppHandle,
    label: Option<String>,
) -> Result<Option<WindowEntry>, String> {
    super::on_main_thread(app, move |app| redock_window(app, label.as_deref())).await
}

#[tauri::command]
pub async fn cmd_dispatch_window_command(
    app: AppHandle,
    id: String,
    target_label: Option<String>,
    path: Option<String>,
) -> Result<(), String> {
    let raw_id = match path {
        Some(ref p) if !p.is_empty() && !id.contains(':') => format!("{id}:{p}"),
        _ => id,
    };
    let action =
        NativeAction::parse(&raw_id).ok_or_else(|| format!("Unknown desktop command: {raw_id}"))?;
    super::on_main_thread(app, move |app| {
        super::dispatch_command(app, action, false, target_label.as_deref())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_starts_with_main_focused_and_tracks_popout_lifecycle() {
        let reg = WindowRegistry::new();
        let initial = reg.list();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].label, "main");
        assert_eq!(initial[0].kind, WindowKind::Main);
        assert!(initial[0].focused);
        assert!(!reg.is_popout_focused());

        // Register a diff popout: becomes focused, main loses focus.
        let after_diff = reg.register_popout(
            "waylode-popout-diff-1".into(),
            WindowKind::Diff,
            "Waylode Diff — waylode".into(),
            Some("/code/waylode".into()),
        );
        assert_eq!(after_diff.len(), 2);
        assert!(!after_diff[0].focused);
        assert!(after_diff[1].focused);
        assert!(reg.is_popout_focused());
        assert_eq!(
            reg.focused_popout().map(|e| e.label),
            Some("waylode-popout-diff-1".into())
        );

        // Register a terminal popout: takes focus.
        reg.register_popout(
            "waylode-popout-terminal-2".into(),
            WindowKind::Terminal,
            "Waylode Terminal — waylode".into(),
            Some("/code/waylode".into()),
        );
        assert_eq!(reg.list().len(), 3);
        assert_eq!(
            reg.focused().map(|e| e.label),
            Some("waylode-popout-terminal-2".into())
        );

        // Focus main again.
        assert!(reg.set_focused("main", true));
        assert!(!reg.set_focused("main", true)); // idempotent
        assert!(!reg.is_popout_focused());
        assert_eq!(reg.focused().map(|e| e.label), Some("main".into()));

        // Destroy diff popout; main and terminal remain.
        let removed = reg.unregister("waylode-popout-diff-1");
        assert_eq!(
            removed.map(|e| e.label),
            Some("waylode-popout-diff-1".into())
        );
        assert_eq!(reg.list().len(), 2);

        // Status popover is ignored.
        assert!(!reg.set_focused(super::super::popover::LABEL, true));
        assert_eq!(reg.list().len(), 2);
    }

    #[test]
    fn unregister_main_preserves_entry_and_clears_focus() {
        let reg = WindowRegistry::new();
        assert!(reg.unregister("main").is_none());
        let entries = reg.list();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, "main");
        assert!(!entries[0].focused);
    }

    #[test]
    fn routing_policy_separates_window_local_native_broadcast_and_main_actions() {
        // Window-local actions route to FocusedWindow.
        for action in [
            NativeAction::FocusFilter,
            NativeAction::Refresh,
            NativeAction::ZoomIn,
            NativeAction::ZoomOut,
            NativeAction::ResetZoom,
            NativeAction::Palette,
            NativeAction::ToggleTheme,
        ] {
            assert_eq!(
                routing_policy(&action),
                CommandRoutingPolicy::FocusedWindow,
                "{action:?} should route to FocusedWindow"
            );
        }

        // Native window controls are handled in Rust.
        assert_eq!(
            routing_policy(&NativeAction::FocusWindow("waylode-popout-diff-1".into())),
            CommandRoutingPolicy::NativeWindowControl
        );
        assert_eq!(
            routing_policy(&NativeAction::RedockFocusedWindow),
            CommandRoutingPolicy::NativeWindowControl
        );

        // Explicit theme selections broadcast.
        for action in [
            NativeAction::ThemeSystem,
            NativeAction::ThemeLight,
            NativeAction::ThemeDark,
        ] {
            assert_eq!(routing_policy(&action), CommandRoutingPolicy::Broadcast);
        }

        // Main-window-only actions reveal main before running.
        for action in [
            NativeAction::Open,
            NativeAction::Settings,
            NativeAction::Fleet,
            NativeAction::Agents,
            NativeAction::TerminalDock,
            NativeAction::Fetch,
            NativeAction::DetachActivePane,
            NativeAction::TabHistory,
        ] {
            assert_eq!(
                routing_policy(&action),
                CommandRoutingPolicy::MainWindowAndReveal,
                "{action:?} should route to MainWindowAndReveal"
            );
        }
    }
}
