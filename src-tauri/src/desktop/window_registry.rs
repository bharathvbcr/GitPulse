//! Authoritative Rust-managed registry for all workspace windows (`"main"` and
//! detached popout windows).
//!
//! Keeping window creation, visibility, focus, terminal session ownership, and
//! visible alert sessions in one state machine prevents `"main"`-only desktop
//! lifecycle handlers from disrupting active popout windows (hiding the macOS
//! Dock icon, detaching popout terminals on main reload/hibernation, pausing
//! external polling, or firing duplicate OS notifications).
//!
//! The status popover (`"status-popover"`) is intentionally excluded and stays
//! owned by [`super::popover::Presence`].
//!
//! Locking discipline: every method on [`WorkspaceWindowRegistry`] acquires its
//! mutex only for pure in-memory reads/mutations and releases it before any
//! AppKit, Tauri window API, or terminal host IPC call.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindowBuilder};

use super::hibernate::MainWindowLifecycle;
use super::{popover, DesktopState};

/// Canonical label of the primary workspace window.
pub const MAIN_LABEL: &str = "main";
/// Prefix shared by all Rust-created popout window labels (matched by
/// `src-tauri/capabilities/popout.json`).
pub const POPOUT_LABEL_PREFIX: &str = "waylode-popout-";
/// Maximum number of on-screen alert sessions tracked per window, mirroring
/// `alerts::MAX_VISIBLE`.
const MAX_VISIBLE_ALERT_SESSIONS: usize = 8;
/// Maximum byte length of a single visible alert session key.
const MAX_ALERT_SESSION_KEY_LEN: usize = 128;

/// Kind of detached popout workspace window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PopoutKind {
    Diff,
    Terminal,
}

impl PopoutKind {
    /// Query-parameter and label token for this popout kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Diff => "diff",
            Self::Terminal => "terminal",
        }
    }

    /// Default logical dimensions `(width, height)` for a newly opened popout.
    pub const fn default_size(self) -> (f64, f64) {
        match self {
            Self::Diff => (1180.0, 820.0),
            Self::Terminal => (960.0, 620.0),
        }
    }

    /// Base window title before appending an optional repository leaf name.
    pub const fn base_title(self) -> &'static str {
        match self {
            Self::Diff => "Waylode Diff",
            Self::Terminal => "Waylode Terminal",
        }
    }
}

/// Kind of a registered workspace window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceWindowKind {
    Main,
    Popout(PopoutKind),
}

/// Typed state record for one registered workspace window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceWindowRecord {
    pub label: String,
    pub kind: WorkspaceWindowKind,
    pub repo_path: Option<String>,
    pub visible: bool,
    pub minimized: bool,
    pub focused: bool,
    pub attached_terminals: BTreeSet<String>,
    pub visible_alert_sessions: Vec<String>,
}

impl WorkspaceWindowRecord {
    fn new(
        label: String,
        kind: WorkspaceWindowKind,
        repo_path: Option<String>,
        visible: bool,
    ) -> Self {
        Self {
            label,
            kind,
            repo_path,
            visible,
            minimized: false,
            focused: false,
            attached_terminals: BTreeSet::new(),
            visible_alert_sessions: Vec::new(),
        }
    }

    /// Whether this window is currently visible on screen (not hidden and not minimized).
    pub const fn is_on_screen(&self) -> bool {
        self.visible && !self.minimized
    }

    /// Whether this record represents a popout window rather than `"main"`.
    pub const fn is_popout(&self) -> bool {
        matches!(self.kind, WorkspaceWindowKind::Popout(_))
    }
}

/// Aggregate snapshot of all registered workspace windows, safe to inspect
/// without holding the registry mutex.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceWindowSummary {
    pub main_exists: bool,
    pub main_visible: bool,
    pub popout_count: usize,
    pub visible_popout_count: usize,
    pub any_visible: bool,
    pub focused_label: Option<String>,
}

/// Payload returned by [`cmd_open_popout_window`] to the frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedPopoutWindow {
    pub label: String,
    pub url: String,
}

#[derive(Default)]
struct RegistryInner {
    windows: BTreeMap<String, WorkspaceWindowRecord>,
}

impl RegistryInner {
    fn summary(&self) -> WorkspaceWindowSummary {
        let mut summary = WorkspaceWindowSummary::default();
        for record in self.windows.values() {
            if record.focused {
                summary.focused_label = Some(record.label.clone());
            }
            match record.kind {
                WorkspaceWindowKind::Main => {
                    summary.main_exists = true;
                    summary.main_visible = record.is_on_screen();
                }
                WorkspaceWindowKind::Popout(_) => {
                    summary.popout_count += 1;
                    if record.is_on_screen() {
                        summary.visible_popout_count += 1;
                    }
                }
            }
        }
        summary.any_visible = summary.main_visible || summary.visible_popout_count > 0;
        summary
    }

    fn ensure_main(&mut self, default_visible: bool) -> &mut WorkspaceWindowRecord {
        self.windows
            .entry(MAIN_LABEL.to_string())
            .or_insert_with(|| {
                WorkspaceWindowRecord::new(
                    MAIN_LABEL.to_string(),
                    WorkspaceWindowKind::Main,
                    None,
                    default_visible,
                )
            })
    }

    fn aggregate_visible_alert_sessions(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for record in self.windows.values() {
            for id in &record.visible_alert_sessions {
                if seen.insert(id.clone()) {
                    out.push(id.clone());
                }
            }
        }
        out
    }
}

/// Thread-safe registry of `"main"` and every popout workspace window.
#[derive(Default)]
pub struct WorkspaceWindowRegistry {
    next_popout_id: AtomicU64,
    inner: Mutex<RegistryInner>,
}

impl WorkspaceWindowRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, RegistryInner> {
        crate::supervisor::lock_or_recover(&self.inner)
    }

    /// Registers or updates `"main"` with its current visibility/minimized state.
    pub fn register_main(&self, visible: bool, minimized: bool) -> WorkspaceWindowSummary {
        let mut inner = self.lock();
        let record = inner.ensure_main(visible);
        record.visible = visible;
        record.minimized = minimized;
        if !visible || minimized {
            record.focused = false;
        }
        inner.summary()
    }

    /// Allocates a unique popout label and registers its record before the
    /// native `WebviewWindow` is built so early page-load/focus events find it.
    pub fn allocate_and_register_popout(
        &self,
        kind: PopoutKind,
        repo_path: Option<String>,
    ) -> (String, WorkspaceWindowSummary) {
        let seq = self.next_popout_id.fetch_add(1, Ordering::Relaxed) + 1;
        let label = format!("{POPOUT_LABEL_PREFIX}{}-{seq}", kind.as_str());
        let normalized_repo = normalize_repo_path(repo_path);
        let mut inner = self.lock();
        inner.windows.insert(
            label.clone(),
            WorkspaceWindowRecord::new(
                label.clone(),
                WorkspaceWindowKind::Popout(kind),
                normalized_repo,
                true,
            ),
        );
        let summary = inner.summary();
        (label, summary)
    }

    /// Returns whether `label` is a tracked workspace window (`"main"` or a
    /// registered popout). `"status-popover"` is always `false`.
    pub fn is_registered(&self, label: &str) -> bool {
        if label == popover::LABEL {
            return false;
        }
        self.lock().windows.contains_key(label)
    }

    /// Returns whether at least one popout window is currently registered.
    pub fn has_popouts(&self) -> bool {
        self.lock().windows.values().any(|w| w.is_popout())
    }

    /// Returns a point-in-time aggregate summary of all workspace windows.
    pub fn summary(&self) -> WorkspaceWindowSummary {
        self.lock().summary()
    }

    /// Returns a cloned snapshot of one window record, if registered.
    pub fn record(&self, label: &str) -> Option<WorkspaceWindowRecord> {
        self.lock().windows.get(label).cloned()
    }

    /// Returns the labels of all currently registered workspace windows.
    pub fn registered_labels(&self) -> Vec<String> {
        self.lock().windows.keys().cloned().collect()
    }

    /// Records a native focus change for `"main"` or a registered popout.
    /// Returns `None` for non-workspace windows such as `"status-popover"`.
    pub fn on_focus(&self, label: &str, focused: bool) -> Option<WorkspaceWindowSummary> {
        if label == popover::LABEL {
            return None;
        }
        let mut inner = self.lock();
        if label == MAIN_LABEL {
            inner.ensure_main(true);
        } else if !inner.windows.contains_key(label) {
            return None;
        }
        if focused {
            for (key, rec) in inner.windows.iter_mut() {
                rec.focused = key == label;
                if key == label {
                    rec.visible = true;
                    rec.minimized = false;
                }
            }
        } else if let Some(rec) = inner.windows.get_mut(label) {
            rec.focused = false;
        }
        Some(inner.summary())
    }

    /// Marks `label` as hidden (not visible, not focused) and clears its
    /// visible alert sessions.
    pub fn on_hide(&self, label: &str) -> (WorkspaceWindowSummary, Vec<String>) {
        if label == popover::LABEL {
            let inner = self.lock();
            return (inner.summary(), inner.aggregate_visible_alert_sessions());
        }
        let mut inner = self.lock();
        if label == MAIN_LABEL {
            inner.ensure_main(false);
        }
        if let Some(rec) = inner.windows.get_mut(label) {
            rec.visible = false;
            rec.minimized = false;
            rec.focused = false;
            rec.visible_alert_sessions.clear();
        }
        let summary = inner.summary();
        let visible_alerts = inner.aggregate_visible_alert_sessions();
        (summary, visible_alerts)
    }

    /// Handles a page reload for `"main"` or a registered popout: takes ONLY
    /// that window's attached terminal session IDs and clears its visible alert
    /// sessions. Returns `None` if `label` is not a workspace window.
    pub fn on_reload(&self, label: &str) -> Option<(Vec<String>, Vec<String>)> {
        if label == popover::LABEL {
            return None;
        }
        let mut inner = self.lock();
        if label == MAIN_LABEL {
            inner.ensure_main(true);
        } else if !inner.windows.contains_key(label) {
            return None;
        }
        let detached = inner
            .windows
            .get_mut(label)
            .map(|rec| {
                rec.visible_alert_sessions.clear();
                std::mem::take(&mut rec.attached_terminals)
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        let visible_alerts = inner.aggregate_visible_alert_sessions();
        Some((detached, visible_alerts))
    }

    /// Handles window destruction (or popout build rollback) for `"main"` or a
    /// registered popout: removes the record, returns ONLY that window's
    /// attached terminal session IDs, the updated summary, and the remaining
    /// aggregate visible alert sessions.
    pub fn on_destroy(
        &self,
        label: &str,
    ) -> Option<(Vec<String>, WorkspaceWindowSummary, Vec<String>)> {
        if label == popover::LABEL {
            return None;
        }
        let mut inner = self.lock();
        let removed = inner.windows.remove(label);
        if removed.is_none() && label != MAIN_LABEL {
            return None;
        }
        let detached = removed
            .map(|rec| rec.attached_terminals.into_iter().collect())
            .unwrap_or_default();
        let summary = inner.summary();
        let visible_alerts = inner.aggregate_visible_alert_sessions();
        Some((detached, summary, visible_alerts))
    }

    /// Takes all attached terminal session IDs belonging to `label` and clears
    /// its visible alert sessions (used before `"main"` hibernation destroy).
    pub fn take_terminal_sessions(&self, label: &str) -> (Vec<String>, Vec<String>) {
        let mut inner = self.lock();
        let detached = inner
            .windows
            .get_mut(label)
            .map(|rec| {
                rec.visible_alert_sessions.clear();
                std::mem::take(&mut rec.attached_terminals)
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        let visible_alerts = inner.aggregate_visible_alert_sessions();
        (detached, visible_alerts)
    }

    /// Associates a terminal `session_id` with `window_label`, removing it from
    /// any other window that previously held it.
    pub fn attach_terminal(&self, window_label: &str, session_id: &str) {
        if window_label == popover::LABEL || session_id.is_empty() {
            return;
        }
        let mut inner = self.lock();
        for rec in inner.windows.values_mut() {
            rec.attached_terminals.remove(session_id);
        }
        if window_label == MAIN_LABEL {
            inner.ensure_main(true);
        }
        if let Some(rec) = inner.windows.get_mut(window_label) {
            rec.attached_terminals.insert(session_id.to_string());
        }
    }

    /// Disassociates a terminal `session_id` from whichever window held it.
    pub fn detach_terminal(&self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let mut inner = self.lock();
        for rec in inner.windows.values_mut() {
            rec.attached_terminals.remove(session_id);
        }
    }

    /// Updates the visible alert session IDs for `window_label` and returns the
    /// aggregate set across all registered workspace windows.
    pub fn set_visible_alert_sessions(
        &self,
        window_label: &str,
        session_ids: Vec<String>,
    ) -> Vec<String> {
        if window_label == popover::LABEL {
            return self.lock().aggregate_visible_alert_sessions();
        }
        let bounded: Vec<String> = session_ids
            .into_iter()
            .filter(|id| !id.is_empty() && id.len() <= MAX_ALERT_SESSION_KEY_LEN)
            .take(MAX_VISIBLE_ALERT_SESSIONS)
            .collect();
        let mut inner = self.lock();
        if window_label == MAIN_LABEL {
            inner.ensure_main(true);
        }
        if let Some(rec) = inner.windows.get_mut(window_label) {
            rec.visible_alert_sessions = bounded;
        }
        inner.aggregate_visible_alert_sessions()
    }

    /// If a registered workspace window is currently focused AND lists
    /// `session_key` among its visible alert sessions, returns that window's
    /// label.
    pub fn focused_window_sees_session(&self, session_key: &str) -> Option<String> {
        let inner = self.lock();
        inner
            .windows
            .values()
            .find(|rec| {
                rec.focused
                    && rec
                        .visible_alert_sessions
                        .iter()
                        .any(|seen| seen == session_key)
            })
            .map(|rec| rec.label.clone())
    }

    /// Whether a macOS Dock reopen event should restore `"main"`.
    ///
    /// Returns `true` whenever `"main"` is hidden, absent, hibernating, or
    /// hibernated — even if popout windows are currently visible on screen.
    pub fn should_reveal_main_on_reopen(&self, lifecycle: MainWindowLifecycle) -> bool {
        if matches!(
            lifecycle,
            MainWindowLifecycle::Hidden
                | MainWindowLifecycle::Hibernating
                | MainWindowLifecycle::Hibernated
        ) {
            return true;
        }
        let summary = self.summary();
        !summary.main_exists || !summary.main_visible
    }
}

fn normalize_repo_path(repo_path: Option<String>) -> Option<String> {
    repo_path
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
}

/// Builds the relative app URL (`index.html?popout=...`) for a popout window.
pub fn popout_relative_url(kind: PopoutKind, repo_path: Option<&str>) -> String {
    let mut url =
        tauri::Url::parse("http://localhost/index.html").expect("static localhost URL parses");
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("popout", kind.as_str());
        if let Some(repo) = repo_path.map(str::trim).filter(|r| !r.is_empty()) {
            pairs.append_pair("repo", repo);
        }
    }
    match url.query() {
        Some(query) => format!("index.html?{query}"),
        None => "index.html".to_string(),
    }
}

/// Builds the human-readable window title for a popout window.
pub fn popout_window_title(kind: PopoutKind, repo_path: Option<&str>) -> String {
    let base = kind.base_title();
    let Some(repo) = repo_path.map(str::trim).filter(|r| !r.is_empty()) else {
        return base.to_string();
    };
    let leaf = repo.split(['/', '\\']).rfind(|segment| !segment.is_empty());
    match leaf {
        Some(leaf) => format!("{base} — {leaf}"),
        None => base.to_string(),
    }
}

/// Detaches only the given terminal session IDs without holding any registry
/// mutex. Logs the detached count when non-zero.
pub fn detach_window_sessions<R: Runtime>(
    app: &AppHandle<R>,
    window_label: &str,
    session_ids: Vec<String>,
    reason: &str,
) -> usize {
    if session_ids.is_empty() {
        return 0;
    }
    let Some(sessions) = app.try_state::<crate::terminal::TerminalSessions>() else {
        return 0;
    };
    let mut detached = 0usize;
    for session_id in session_ids {
        match crate::terminal::detach_session(&sessions, &session_id) {
            Ok(true) => detached += 1,
            Ok(false) => {}
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "{window_label} {reason}; could not detach terminal session {session_id}: {error}"
                );
            }
        }
    }
    if detached > 0 {
        log::info!(
            target: "terminal",
            "{window_label} {reason}; {detached} terminal session(s) detached and still running"
        );
    }
    detached
}

/// Queries native visibility (`is_visible && !is_minimized`) across all
/// registered workspace windows without holding the registry mutex.
pub fn any_workspace_window_on_screen<R: Runtime>(app: &AppHandle<R>) -> bool {
    let labels = app
        .try_state::<DesktopState>()
        .map(|desktop| desktop.windows.registered_labels())
        .unwrap_or_default();
    if labels.is_empty() {
        return app.get_webview_window(MAIN_LABEL).is_some_and(|window| {
            window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true)
        });
    }
    labels.into_iter().any(|label| {
        app.get_webview_window(&label).is_some_and(|window| {
            window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true)
        })
    })
}

/// Single reconciliation point for desktop-wide visibility, hibernation,
/// external-change polling, and macOS Dock policy.
///
/// Snapshots registry and hibernation state first, then performs all external
/// side effects with no registry lock held.
pub fn reconcile_workspace_windows<R: Runtime>(app: &AppHandle<R>) -> WorkspaceWindowSummary {
    let Some(desktop) = app.try_state::<DesktopState>() else {
        return WorkspaceWindowSummary::default();
    };
    let summary = desktop.windows.summary();
    let main_hibernated = desktop.hibernation.lifecycle() == MainWindowLifecycle::Hibernated;

    crate::workbench::external_changes::note_main_window_on_screen(summary.any_visible);
    let app_hibernated = main_hibernated && !summary.any_visible;
    crate::sysload::sampler::set_app_hibernated(app_hibernated);

    if app_hibernated && desktop.hibernation.take_deferred_idle_trim() {
        super::hibernate::spawn_idle_trim(app);
    }

    #[cfg(target_os = "macos")]
    {
        let state = super::menu_state(app);
        super::apply_dock_policy(
            app,
            super::dock_policy(
                state.show_status_icon,
                state.hide_dock_when_closed,
                summary.any_visible,
            ),
        );
    }

    summary
}

/// Builds and registers a popout `WebviewWindow` on the calling (main) thread.
///
/// Registers the window in [`WorkspaceWindowRegistry`] *before* calling
/// `WebviewWindowBuilder::build()` so early page-load/focus callbacks always
/// observe a registered record. Releases the mutex before building, and rolls
/// back the registration if building fails.
pub fn open_popout_window_impl<R: Runtime>(
    app: &AppHandle<R>,
    kind: PopoutKind,
    repo_path: Option<String>,
) -> Result<OpenedPopoutWindow, String> {
    let desktop = app
        .try_state::<DesktopState>()
        .ok_or_else(|| "Desktop state is unavailable".to_string())?;
    let normalized_repo = normalize_repo_path(repo_path);
    let relative_url = popout_relative_url(kind, normalized_repo.as_deref());
    let title = popout_window_title(kind, normalized_repo.as_deref());
    let (width, height) = kind.default_size();

    let (label, _) = desktop
        .windows
        .allocate_and_register_popout(kind, normalized_repo);

    let builder =
        WebviewWindowBuilder::new(app, &label, WebviewUrl::App(relative_url.clone().into()))
            .title(&title)
            .inner_size(width, height)
            .resizable(true)
            .visible(!super::kept_off_screen());

    let window = match builder.build() {
        Ok(window) => window,
        Err(error) => {
            let _ = desktop.windows.on_destroy(&label);
            let _ = reconcile_workspace_windows(app);
            return Err(error.to_string());
        }
    };

    super::webview_perf::unlock_window_high_refresh_rate(&window);
    let _ = reconcile_workspace_windows(app);

    Ok(OpenedPopoutWindow {
        label,
        url: relative_url,
    })
}

/// Creates a detached diff or terminal popout window in Rust and registers it
/// in [`WorkspaceWindowRegistry`] before its page loads.
#[tauri::command(async)]
pub async fn cmd_open_popout_window(
    app: AppHandle,
    kind: PopoutKind,
    repo_path: Option<String>,
) -> Result<OpenedPopoutWindow, String> {
    super::on_main_thread(app, move |app| {
        open_popout_window_impl(app, kind, repo_path)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{dock_policy, handle_window_event, request_window_close, DockMode};
    use tauri::WindowEvent;

    #[test]
    fn popout_url_and_title_formatting() {
        assert_eq!(
            popout_relative_url(PopoutKind::Diff, Some("/work/my repo")),
            "index.html?popout=diff&repo=%2Fwork%2Fmy+repo"
        );
        assert_eq!(
            popout_relative_url(PopoutKind::Terminal, Some("   ")),
            "index.html?popout=terminal"
        );
        assert_eq!(
            popout_window_title(PopoutKind::Diff, Some("C:\\work\\app\\")),
            "Waylode Diff — app"
        );
        assert_eq!(
            popout_window_title(PopoutKind::Terminal, None),
            "Waylode Terminal"
        );
    }

    #[test]
    fn registry_excludes_status_popover_and_tracks_popouts() {
        let registry = WorkspaceWindowRegistry::default();
        registry.register_main(true, false);

        assert!(!registry.is_registered(popover::LABEL));
        assert!(registry.on_focus(popover::LABEL, true).is_none());
        assert!(registry.on_reload(popover::LABEL).is_none());
        assert!(registry.on_destroy(popover::LABEL).is_none());

        let (popout_label, summary) =
            registry.allocate_and_register_popout(PopoutKind::Terminal, Some("/repo/a".into()));
        assert!(popout_label.starts_with(POPOUT_LABEL_PREFIX));
        assert!(registry.is_registered(&popout_label));
        assert_eq!(summary.popout_count, 1);
        assert_eq!(summary.visible_popout_count, 1);
        assert!(summary.any_visible);

        let record = registry.record(&popout_label).unwrap();
        assert_eq!(
            record.kind,
            WorkspaceWindowKind::Popout(PopoutKind::Terminal)
        );
        assert_eq!(record.repo_path.as_deref(), Some("/repo/a"));
    }

    #[test]
    fn per_window_terminal_ownership_and_reload_isolation() {
        let registry = WorkspaceWindowRegistry::default();
        registry.register_main(true, false);
        let (popout_label, _) =
            registry.allocate_and_register_popout(PopoutKind::Terminal, Some("/repo/a".into()));

        registry.attach_terminal(MAIN_LABEL, "term-main-1");
        registry.attach_terminal(MAIN_LABEL, "term-main-2");
        registry.attach_terminal(&popout_label, "term-popout-1");

        // Reloading main detaches only main's terminals, leaving popout intact.
        let (detached_main, _) = registry.on_reload(MAIN_LABEL).unwrap();
        assert_eq!(
            detached_main,
            vec!["term-main-1".to_string(), "term-main-2".to_string()]
        );
        assert_eq!(
            registry
                .record(&popout_label)
                .unwrap()
                .attached_terminals
                .into_iter()
                .collect::<Vec<_>>(),
            vec!["term-popout-1".to_string()]
        );

        // Moving a terminal session to another window transfers ownership cleanly.
        registry.attach_terminal(MAIN_LABEL, "term-popout-1");
        assert!(registry
            .record(&popout_label)
            .unwrap()
            .attached_terminals
            .is_empty());
        assert!(registry
            .record(MAIN_LABEL)
            .unwrap()
            .attached_terminals
            .contains("term-popout-1"));
    }

    #[test]
    fn focused_window_attended_session_check_is_per_window() {
        let registry = WorkspaceWindowRegistry::default();
        registry.register_main(true, false);
        let (popout_label, _) =
            registry.allocate_and_register_popout(PopoutKind::Terminal, Some("/repo/a".into()));

        registry.set_visible_alert_sessions(MAIN_LABEL, vec!["sess-main".into()]);
        registry.set_visible_alert_sessions(&popout_label, vec!["sess-popout".into()]);

        // Neither window focused yet.
        assert_eq!(registry.focused_window_sees_session("sess-main"), None);
        assert_eq!(registry.focused_window_sees_session("sess-popout"), None);

        // Focus popout: only popout's visible session is attended.
        registry.on_focus(&popout_label, true);
        assert_eq!(
            registry
                .focused_window_sees_session("sess-popout")
                .as_deref(),
            Some(popout_label.as_str())
        );
        assert_eq!(registry.focused_window_sees_session("sess-main"), None);

        // Reloading popout clears its visible alert sessions.
        let _ = registry.on_reload(&popout_label);
        assert_eq!(registry.focused_window_sees_session("sess-popout"), None);

        // Focus main: main's visible session is attended.
        registry.on_focus(MAIN_LABEL, true);
        assert_eq!(
            registry.focused_window_sees_session("sess-main").as_deref(),
            Some(MAIN_LABEL)
        );
    }

    #[test]
    fn reopen_restores_main_when_hidden_or_hibernated_even_with_open_popout() {
        let registry = WorkspaceWindowRegistry::default();
        registry.register_main(true, false);
        let (_popout, _) = registry.allocate_and_register_popout(PopoutKind::Diff, None);

        // Main is visible: reopen does not need to restore it.
        assert!(!registry.should_reveal_main_on_reopen(MainWindowLifecycle::Visible));

        // Main is hidden while popout remains visible: reopen MUST restore main.
        let (summary, _) = registry.on_hide(MAIN_LABEL);
        assert!(summary.any_visible);
        assert!(!summary.main_visible);
        assert!(registry.should_reveal_main_on_reopen(MainWindowLifecycle::Hidden));

        // Main is hibernated/absent while popout remains visible: reopen MUST restore main.
        let _ = registry.on_destroy(MAIN_LABEL);
        assert!(registry.should_reveal_main_on_reopen(MainWindowLifecycle::Hibernated));
    }

    #[test]
    fn open_popout_window_impl_registers_and_keeps_main_close_from_exiting() {
        let app = tauri::test::mock_builder()
            .manage(DesktopState::default())
            .build(crate::context())
            .unwrap();
        let main =
            WebviewWindowBuilder::new(&app, MAIN_LABEL, WebviewUrl::App("index.html".into()))
                .build()
                .unwrap();
        let desktop = app.state::<DesktopState>();
        desktop.windows.register_main(true, false);

        let opened = open_popout_window_impl(
            app.handle(),
            PopoutKind::Diff,
            Some("/work/repo".to_string()),
        )
        .unwrap();
        assert!(opened.label.starts_with(POPOUT_LABEL_PREFIX));
        assert!(app.get_webview_window(&opened.label).is_some());
        assert!(desktop.windows.is_registered(&opened.label));

        // Closing main with tray disabled MUST still hide main (prevent close)
        // because a popout is open, and Dock policy stays Regular.
        let prevented = request_window_close(&main.as_ref().window());
        assert!(
            prevented,
            "closing main while a popout is open must hide main instead of exiting"
        );
        let summary = desktop.windows.summary();
        assert!(!summary.main_visible);
        assert!(summary.any_visible);
        assert_eq!(
            dock_policy(true, true, summary.any_visible),
            DockMode::Regular
        );

        // Destroying the popout drops any_visible to false so Dock can hide.
        let popout_win = app.get_webview_window(&opened.label).unwrap();
        handle_window_event(&popout_win.as_ref().window(), &WindowEvent::Destroyed);
        let after = desktop.windows.summary();
        assert_eq!(after.popout_count, 0);
        assert!(!after.any_visible);
        assert_eq!(
            dock_policy(true, true, after.any_visible),
            DockMode::Accessory
        );
    }

    #[test]
    fn hibernating_main_defers_app_hibernation_and_idle_trim_until_last_popout_closes() {
        let app = tauri::test::mock_builder()
            .manage(DesktopState::default())
            .build(crate::context())
            .unwrap();
        let _main =
            WebviewWindowBuilder::new(&app, MAIN_LABEL, WebviewUrl::App("index.html".into()))
                .build()
                .unwrap();
        let desktop = app.state::<DesktopState>();
        desktop.windows.register_main(false, false);
        let opened = open_popout_window_impl(app.handle(), PopoutKind::Terminal, None).unwrap();

        // Main completes hibernation while a popout is visible.
        crate::desktop::hibernate::complete_hibernated_transition(app.handle());
        assert_eq!(
            desktop.hibernation.lifecycle(),
            MainWindowLifecycle::Hibernated
        );
        assert!(
            desktop.hibernation.has_deferred_idle_trim(),
            "idle trim must be deferred while a popout window remains visible"
        );
        assert!(
            !crate::sysload::sampler::is_app_hibernated(),
            "app-wide hibernation must stay off while a popout window is visible"
        );

        // Destroying the last popout triggers deferred idle trim & app hibernation.
        let popout_win = app.get_webview_window(&opened.label).unwrap();
        handle_window_event(&popout_win.as_ref().window(), &WindowEvent::Destroyed);
        assert!(!desktop.hibernation.has_deferred_idle_trim());
        assert!(crate::sysload::sampler::is_app_hibernated());

        // Reset global sampler flag so other tests in the process aren't affected.
        crate::sysload::sampler::set_app_hibernated(false);
    }

    #[test]
    fn session_host_attended_follows_focused_registered_window() {
        let app = tauri::test::mock_builder()
            .manage(DesktopState::default())
            .build(crate::context())
            .unwrap();
        let main =
            WebviewWindowBuilder::new(&app, MAIN_LABEL, WebviewUrl::App("index.html".into()))
                .build()
                .unwrap();
        let desktop = app.state::<DesktopState>();
        desktop.windows.register_main(true, false);
        let opened = open_popout_window_impl(app.handle(), PopoutKind::Terminal, None).unwrap();
        let popout = app.get_webview_window(&opened.label).unwrap();

        desktop
            .windows
            .set_visible_alert_sessions(MAIN_LABEL, vec!["term-main".into()]);
        desktop
            .windows
            .set_visible_alert_sessions(&opened.label, vec!["term-popout".into()]);

        let host = crate::workbench::notifications::session_host(app.handle());

        // Focus popout window -> only popout's visible session is attended.
        handle_window_event(&popout.as_ref().window(), &WindowEvent::Focused(true));
        assert!(host.attended("term-popout"));
        assert!(!host.attended("term-main"));

        // Focus main window -> only main's visible session is attended.
        handle_window_event(&main.as_ref().window(), &WindowEvent::Focused(true));
        assert!(host.attended("term-main"));
        assert!(!host.attended("term-popout"));

        // Unfocus main window -> neither is attended.
        handle_window_event(&main.as_ref().window(), &WindowEvent::Focused(false));
        assert!(!host.attended("term-main"));
        assert!(!host.attended("term-popout"));
    }
}
