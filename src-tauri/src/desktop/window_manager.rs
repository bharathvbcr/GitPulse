//! Multi-window workspace manager for Waylode.
//!
//! Tracks all open detached workspace windows (`waylode-popout-*`), builds each
//! window through the shared config-driven chrome pipeline (preserving macOS
//! Overlay titlebar, vibrancy `windowEffects`, `hiddenTitle`,
//! `trafficLightPosition`, and 120 Hz unlock), persists physical geometry and
//! surface descriptors across restarts and hibernation, and coordinates
//! cross-window state sync and re-dock handoffs.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindow};

use crate::window_manager_model::{
    clamp_geometry_to_monitors, display_label_for_geometry, read_workspace_windows,
    write_workspace_windows, ManagedWindowGeometry, ManagedWindowRecord, MonitorRect,
    SurfaceDescriptor, SurfaceKind, WindowRegistry, MIN_POPOUT_HEIGHT, MIN_POPOUT_WIDTH,
    WORKSPACE_WINDOWS_FILE,
};

pub const WINDOW_REDOCK_EVENT: &str = "waylode-window-redock";
pub const WINDOW_SYNC_EVENT: &str = "waylode-window-sync";
pub const WINDOW_CLOSED_EVENT: &str = "waylode-window-closed";

#[derive(Default)]
pub struct WindowManager {
    registry: Mutex<WindowRegistry>,
}

impl WindowManager {
    fn persistence_path() -> Option<PathBuf> {
        crate::tool_config::default_config_dir().map(|dir| dir.join(WORKSPACE_WINDOWS_FILE))
    }

    fn persist_locked(reg: &WindowRegistry) {
        let Some(path) = Self::persistence_path() else {
            return;
        };
        let records = reg.list();
        if let Err(err) = write_workspace_windows(&path, &records) {
            log::warn!(target: "desktop", "Could not persist workspace windows: {err}");
        }
    }

    pub fn list(&self) -> Vec<ManagedWindowRecord> {
        crate::supervisor::lock_or_recover(&self.registry).list()
    }

    pub fn take_handoff(&self, label: &str) -> Option<serde_json::Value> {
        crate::supervisor::lock_or_recover(&self.registry).take_handoff(label)
    }

    pub fn is_preserving_on_shutdown(&self) -> bool {
        crate::supervisor::lock_or_recover(&self.registry).is_preserving_on_shutdown()
    }

    pub fn update_geometry_from_window<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        window: &WebviewWindow<R>,
    ) {
        let label = window.label();
        if !ManagedWindowRecord::is_valid_popout_label(label) {
            return;
        }
        let Some(geom) = capture_managed_geometry(window) else {
            return;
        };
        let monitors = live_monitors(app);
        let display_label = display_label_for_geometry(geom, &monitors);
        let mut reg = crate::supervisor::lock_or_recover(&self.registry);
        if reg.update_geometry(label, geom, display_label) {
            Self::persist_locked(&reg);
        }
    }

    pub fn update_geometry_explicit(
        &self,
        label: &str,
        geometry: ManagedWindowGeometry,
        display_label: Option<String>,
    ) -> bool {
        let mut reg = crate::supervisor::lock_or_recover(&self.registry);
        let updated = reg.update_geometry(label, geometry, display_label);
        if updated {
            Self::persist_locked(&reg);
        }
        updated
    }

    pub fn note_window_destroyed<R: Runtime>(&self, app: &AppHandle<R>, label: &str) {
        if !ManagedWindowRecord::is_valid_popout_label(label) {
            return;
        }
        let mut reg = crate::supervisor::lock_or_recover(&self.registry);
        if reg.is_preserving_on_shutdown() {
            return;
        }
        if let Some(removed) = reg.unregister(label) {
            Self::persist_locked(&reg);
            drop(reg);
            let _ = app.emit_to(
                "main",
                WINDOW_CLOSED_EVENT,
                serde_json::json!({
                    "label": removed.label,
                    "surface": removed.surface,
                }),
            );
        }
    }

    /// Captures all open detached window geometries, marks them suspended so
    /// their teardown does not erase the saved layout, and destroys their
    /// WebViews during main-window hibernation (without killing PTYs).
    pub fn suspend_all_for_hibernation<R: Runtime>(&self, app: &AppHandle<R>) {
        let labels: Vec<String> = {
            let reg = crate::supervisor::lock_or_recover(&self.registry);
            reg.list().into_iter().map(|r| r.label).collect()
        };
        for label in &labels {
            if let Some(win) = app.get_webview_window(label) {
                self.update_geometry_from_window(app, &win);
            }
        }
        let suspended = {
            let mut reg = crate::supervisor::lock_or_recover(&self.registry);
            let snap = reg.suspend_for_hibernation();
            Self::persist_locked(&reg);
            snap
        };
        for rec in suspended {
            if let Some(win) = app.get_webview_window(&rec.label) {
                if let Err(err) = win.destroy() {
                    log::warn!(
                        target: "desktop",
                        "Could not destroy detached window {} for hibernation: {err}",
                        rec.label
                    );
                }
            }
        }
    }

    /// Preserves all currently open detached windows on clean app quit so they
    /// reopen on their saved monitors on next launch.
    pub fn prepare_for_quit<R: Runtime>(&self, app: &AppHandle<R>) {
        let labels: Vec<String> = {
            let reg = crate::supervisor::lock_or_recover(&self.registry);
            reg.list().into_iter().map(|r| r.label).collect()
        };
        for label in &labels {
            if let Some(win) = app.get_webview_window(label) {
                self.update_geometry_from_window(app, &win);
            }
        }
        let mut reg = crate::supervisor::lock_or_recover(&self.registry);
        reg.set_preserving_on_shutdown(true);
        Self::persist_locked(&reg);
    }

    /// Restores either hibernation-suspended detached windows or persisted
    /// windows from `workspace_windows.json`, clamping coordinates to live
    /// monitors.
    pub fn restore_saved_windows<R: Runtime>(
        &self,
        app: &AppHandle<R>,
    ) -> Vec<ManagedWindowRecord> {
        let candidates = {
            let mut reg = crate::supervisor::lock_or_recover(&self.registry);
            let suspended = reg.take_suspended_for_wake();
            if !suspended.is_empty() {
                suspended
            } else {
                Self::persistence_path()
                    .map(|p| read_workspace_windows(&p))
                    .unwrap_or_default()
            }
        };
        let mut restored = Vec::new();
        for rec in candidates {
            if app.get_webview_window(&rec.label).is_some() {
                restored.push(rec);
                continue;
            }
            match open_popout_window_internal(
                app,
                Some(rec.label.clone()),
                rec.surface.clone(),
                rec.geometry,
                None,
            ) {
                Ok(opened) => restored.push(opened.record),
                Err(err) => {
                    log::warn!(
                        target: "desktop",
                        "Could not restore detached window {}: {err}",
                        rec.label
                    );
                }
            }
        }
        restored
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenPopoutRequest {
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
    pub handoff: Option<serde_json::Value>,
    #[serde(default)]
    pub geometry: Option<ManagedWindowGeometry>,
    #[serde(default)]
    pub preferred_label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenPopoutResponse {
    pub label: String,
    pub url: String,
    pub display_label: Option<String>,
    pub record: ManagedWindowRecord,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedockRequest {
    pub label: String,
    #[serde(default)]
    pub handoff: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowSyncEnvelope {
    pub source_label: String,
    pub channel: String,
    pub payload: serde_json::Value,
    #[serde(default)]
    pub sent_at_ms: u64,
}

pub fn live_monitors<R: Runtime>(app: &AppHandle<R>) -> Vec<MonitorRect> {
    app.available_monitors()
        .unwrap_or_default()
        .into_iter()
        .map(|m| {
            let pos = m.position();
            let size = m.size();
            MonitorRect {
                x: pos.x,
                y: pos.y,
                width: size.width,
                height: size.height,
            }
        })
        .collect()
}

pub fn capture_managed_geometry<R: Runtime>(
    window: &WebviewWindow<R>,
) -> Option<ManagedWindowGeometry> {
    let pos = window.outer_position().ok()?;
    let size = window.inner_size().ok()?;
    let maximized = window.is_maximized().unwrap_or(false);
    let geom = ManagedWindowGeometry {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
        maximized,
    };
    geom.is_valid_for_min(MIN_POPOUT_WIDTH, MIN_POPOUT_HEIGHT)
        .then_some(geom)
}

fn build_popout_url_path(label: &str, surface: &SurfaceDescriptor) -> String {
    let mut query = vec![
        format!("popout={}", surface.kind.as_str()),
        format!("window={}", urlencoding_component(label)),
    ];
    if let Some(repo) = &surface.repo_path {
        query.push(format!("repo={}", urlencoding_component(repo)));
    }
    if let Some(file) = &surface.file_path {
        query.push(format!("file={}", urlencoding_component(file)));
    }
    if let Some(tab_id) = &surface.tab_id {
        query.push(format!("tab={}", urlencoding_component(tab_id)));
    }
    if let Some(url) = &surface.url {
        query.push(format!("url={}", urlencoding_component(url)));
    }
    if let Some(display) = &surface.display_label {
        query.push(format!("display={}", urlencoding_component(display)));
    }
    format!("index.html?{}", query.join("&"))
}

fn urlencoding_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
        }
    }
    out
}

fn open_popout_window_internal<R: Runtime>(
    app: &AppHandle<R>,
    preferred_label: Option<String>,
    raw_surface: SurfaceDescriptor,
    saved_geometry: Option<ManagedWindowGeometry>,
    title_override: Option<String>,
) -> Result<OpenPopoutResponse, String> {
    let mut surface = raw_surface.bounded();
    let label = {
        let desktop = app.state::<super::DesktopState>();
        let mut reg = crate::supervisor::lock_or_recover(&desktop.windows.registry);
        match preferred_label.filter(|l| ManagedWindowRecord::is_valid_popout_label(l)) {
            Some(l) => l,
            None => reg.next_label(surface.kind),
        }
    };

    let monitors = live_monitors(app);
    let clamped = saved_geometry.and_then(|g| {
        clamp_geometry_to_monitors(g, &monitors, MIN_POPOUT_WIDTH, MIN_POPOUT_HEIGHT)
    });
    let display_label = clamped
        .and_then(|g| display_label_for_geometry(g, &monitors))
        .or_else(|| surface.display_label.clone())
        .or_else(|| (!monitors.is_empty()).then(|| "Display 1".to_owned()));
    surface.display_label = display_label.clone();

    let (default_w, default_h) = surface.kind.default_size();
    let title = title_override
        .or_else(|| surface.title.clone())
        .unwrap_or_else(|| surface.kind.default_title().to_owned());
    let url_path = build_popout_url_path(&label, &surface);

    let record = ManagedWindowRecord {
        label: label.clone(),
        surface: surface.clone(),
        geometry: clamped,
        created_at_ms: now_ms(),
    };
    {
        let desktop = app.state::<super::DesktopState>();
        let mut reg = crate::supervisor::lock_or_recover(&desktop.windows.registry);
        reg.register(record.clone())?;
        WindowManager::persist_locked(&reg);
    }

    let built = super::hibernate::build_workspace_window(
        app,
        &label,
        &title,
        WebviewUrl::App(url_path.clone().into()),
        default_w,
        default_h,
        MIN_POPOUT_WIDTH,
        MIN_POPOUT_HEIGHT,
        clamped,
        true,
    );

    let window = match built {
        Ok(win) => win,
        Err(err) => {
            let desktop = app.state::<super::DesktopState>();
            let mut reg = crate::supervisor::lock_or_recover(&desktop.windows.registry);
            reg.unregister(&label);
            WindowManager::persist_locked(&reg);
            return Err(err);
        }
    };

    let desktop = app.state::<super::DesktopState>();
    desktop.windows.update_geometry_from_window(app, &window);
    let final_record = crate::supervisor::lock_or_recover(&desktop.windows.registry)
        .get(&label)
        .cloned()
        .unwrap_or(record);

    Ok(OpenPopoutResponse {
        label,
        url: url_path,
        display_label: final_record.surface.display_label.clone(),
        record: final_record,
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[tauri::command(async)]
pub async fn cmd_window_open_popout(
    app: AppHandle,
    request: OpenPopoutRequest,
) -> Result<OpenPopoutResponse, String> {
    let surface = SurfaceDescriptor {
        kind: request.kind,
        repo_path: request.repo_path,
        title: request.title.clone(),
        file_path: request.file_path,
        tab_id: request.tab_id,
        url: request.url,
        display_label: None,
        handoff: request.handoff,
    };
    super::on_main_thread(app, move |app| {
        open_popout_window_internal(
            app,
            request.preferred_label,
            surface,
            request.geometry,
            request.title,
        )
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_window_redock(app: AppHandle, request: RedockRequest) -> Result<bool, String> {
    if !ManagedWindowRecord::is_valid_popout_label(&request.label) {
        return Err("invalid popout window label".into());
    }
    super::on_main_thread(app, move |app| {
        let removed = {
            let desktop = app.state::<super::DesktopState>();
            let mut reg = crate::supervisor::lock_or_recover(&desktop.windows.registry);
            let rec = reg.unregister(&request.label);
            WindowManager::persist_locked(&reg);
            rec
        };
        let payload = serde_json::json!({
            "label": request.label,
            "surface": removed.as_ref().map(|r| &r.surface),
            "handoff": request.handoff.or_else(|| removed.and_then(|r| r.surface.handoff)),
        });
        if let Err(err) = super::deliver_to_main(app, WINDOW_REDOCK_EVENT, payload, true) {
            log::warn!(target: "desktop", "Could not deliver redock event to main: {err}");
        }
        if let Some(win) = app.get_webview_window(&request.label) {
            if let Err(err) = win.close() {
                log::warn!(target: "desktop", "Could not close redocked window {}: {err}", request.label);
            }
        }
        Ok(true)
    })
    .await
}

#[tauri::command(async)]
pub fn cmd_window_list(app: AppHandle) -> Result<Vec<ManagedWindowRecord>, String> {
    Ok(app.state::<super::DesktopState>().windows.list())
}

#[tauri::command(async)]
pub async fn cmd_window_update_geometry(
    app: AppHandle,
    label: String,
    geometry: Option<ManagedWindowGeometry>,
    display_label: Option<String>,
) -> Result<bool, String> {
    if !ManagedWindowRecord::is_valid_popout_label(&label) {
        return Err("invalid popout window label".into());
    }
    super::on_main_thread(app, move |app| {
        let desktop = app.state::<super::DesktopState>();
        if let Some(geom) = geometry {
            return Ok(desktop
                .windows
                .update_geometry_explicit(&label, geom, display_label));
        }
        if let Some(win) = app.get_webview_window(&label) {
            desktop.windows.update_geometry_from_window(app, &win);
            return Ok(true);
        }
        Ok(false)
    })
    .await
}

#[tauri::command(async)]
pub fn cmd_window_take_handoff(
    app: AppHandle,
    label: String,
) -> Result<Option<serde_json::Value>, String> {
    if !ManagedWindowRecord::is_valid_popout_label(&label) {
        return Err("invalid popout window label".into());
    }
    Ok(app
        .state::<super::DesktopState>()
        .windows
        .take_handoff(&label))
}

#[tauri::command(async)]
pub fn cmd_window_sync_publish(
    app: AppHandle,
    mut envelope: WindowSyncEnvelope,
) -> Result<usize, String> {
    if envelope.sent_at_ms == 0 {
        envelope.sent_at_ms = now_ms();
    }
    let mut delivered = 0usize;
    for (label, _) in app.webview_windows() {
        if label == envelope.source_label || label == super::popover::LABEL {
            continue;
        }
        if app.emit_to(&label, WINDOW_SYNC_EVENT, &envelope).is_ok() {
            delivered += 1;
        }
    }
    Ok(delivered)
}

#[tauri::command(async)]
pub async fn cmd_window_restore_all(app: AppHandle) -> Result<Vec<ManagedWindowRecord>, String> {
    super::on_main_thread(app, move |app| {
        let desktop = app.state::<super::DesktopState>();
        Ok(desktop.windows.restore_saved_windows(app))
    })
    .await
}
