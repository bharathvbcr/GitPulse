//! GPUI root view + `wry` child webview host + headless bridge runner.
//!
//! On desktop hosts with a native webview backend (`macOS` WKWebView, `Windows`
//! WebView2, or `Linux` with `--features native-webview`), [`attach_wry_webview`]
//! extracts a [`HostHandle`] from `&gpui::Window` and attaches a `wry::WebView`
//! child serving the existing Svelte frontend with `window.__WAYLODE_GPUI_BRIDGE__`
//! injected via `with_initialization_script`.
//!
//! In headless CI and Linux sandboxes without a display server, [`HeadlessShell`]
//! exercises the exact same [`DirectBridge`] command/event surface and `wry` IPC
//! wire protocol without requiring X11, Wayland, or WebKit2GTK.

use crate::bridge::{
    format_event_push_script, init_script, AccessibilityDisplay, BridgeCommand, BridgeEvent,
    BridgeResponse, DirectBridge, FrontendLogEntry, HostLoadPulseEvent, IdleMemoryMode,
    IdleMemorySettings, Transparency, BRIDGED_COMMANDS, BRIDGED_EVENTS,
};
use crate::handle::{extract_from_gpui_window, HostHandle, NativeHandleKind};
use gpui::{
    div, prelude::*, App, Context, Entity, IntoElement, ParentElement, Render, Styled,
    TestAppContext, VisualTestContext, Window, WindowHandle, WindowOptions,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use waylode_gpui_views::lappi_settings::{
    bind_keys as bind_lappi_keys, LappiBackend, LappiSettingsView, LappiViewState,
};
use waylode_gpui_views::WaylodeLappiBackend;

/// Configuration for launching or testing the Stage 2 GPUI + `wry` shell.
#[derive(Debug, Clone)]
pub struct ShellConfig {
    /// Dev server URL (e.g. `http://127.0.0.1:1420`) or built frontend entry URL.
    pub frontend_url: String,
    /// Optional built Svelte `dist/` directory for packaged asset loading.
    pub dist_dir: Option<PathBuf>,
    /// Initial window title.
    pub title: String,
    /// Initial logical window width in pixels.
    pub width: f32,
    /// Initial logical window height in pixels.
    pub height: f32,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            frontend_url: "http://127.0.0.1:1420".to_owned(),
            dist_dir: None,
            title: "Waylode (GPUI + wry Stage 2 Prototype)".to_owned(),
            width: 1280.0,
            height: 820.0,
        }
    }
}

/// Errors returned when attaching a `wry` child webview to a GPUI window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellError {
    /// The GPUI window could not yield a raw window handle.
    WindowHandleUnavailable(String),
    /// The current target/feature combination was built without a live native webview backend.
    NativeWebviewDisabled(&'static str),
    /// `wry::WebViewBuilder::build_as_child` failed.
    WebviewBuildFailed(String),
}

impl std::fmt::Display for ShellError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WindowHandleUnavailable(reason) => {
                write!(f, "GPUI window handle unavailable: {reason}")
            }
            Self::NativeWebviewDisabled(note) => write!(f, "native webview disabled: {note}"),
            Self::WebviewBuildFailed(reason) => write!(f, "wry webview build failed: {reason}"),
        }
    }
}

impl std::error::Error for ShellError {}

/// GPUI root view that owns the [`DirectBridge`] handle and provides the host
/// chrome container into which the `wry` child webview and native GPUI views
/// (such as [`LappiSettingsView`]) are embedded.
pub struct ShellRoot {
    config: ShellConfig,
    bridge: DirectBridge,
    attached_handle: Option<NativeHandleKind>,
    lappi_settings: Option<Entity<LappiSettingsView>>,
}

impl ShellRoot {
    /// Creates a new GPUI root view backed by `bridge`.
    #[must_use]
    pub fn new(config: ShellConfig, bridge: DirectBridge) -> Self {
        Self {
            config,
            bridge,
            attached_handle: None,
            lappi_settings: None,
        }
    }

    /// Creates a GPUI root view with an already-constructed [`LappiSettingsView`] child.
    #[must_use]
    pub fn with_lappi_settings(
        config: ShellConfig,
        bridge: DirectBridge,
        lappi_settings: Entity<LappiSettingsView>,
    ) -> Self {
        Self {
            config,
            bridge,
            attached_handle: None,
            lappi_settings: Some(lappi_settings),
        }
    }

    /// Creates a GPUI root view mounting [`LappiSettingsView`] backed by the
    /// production [`WaylodeLappiBackend`] (live `waylode_lib::lappi::view()`
    /// and `waylode_lib::tool_config::set_lappi_settings`).
    pub fn with_production_lappi_settings(
        config: ShellConfig,
        bridge: DirectBridge,
        cx: &mut Context<Self>,
    ) -> Self {
        let backend: Arc<dyn LappiBackend> = Arc::new(WaylodeLappiBackend::new());
        let lappi_settings = cx.new(|cx| LappiSettingsView::new(backend, cx));
        Self::with_lappi_settings(config, bridge, lappi_settings)
    }

    /// Returns a reference to the shared direct Rust bridge.
    #[must_use]
    pub fn bridge(&self) -> &DirectBridge {
        &self.bridge
    }

    /// Returns the shell configuration.
    #[must_use]
    pub fn config(&self) -> &ShellConfig {
        &self.config
    }

    /// Returns the mounted [`LappiSettingsView`] entity, if attached.
    #[must_use]
    pub fn lappi_settings(&self) -> Option<&Entity<LappiSettingsView>> {
        self.lappi_settings.as_ref()
    }

    /// Records the native handle kind once the GPUI window has been realized.
    pub fn bind_window_handle(&mut self, window: &Window) -> Result<HostHandle, ShellError> {
        let handle = extract_from_gpui_window(window)
            .map_err(|err| ShellError::WindowHandleUnavailable(err.to_string()))?;
        self.attached_handle = Some(handle.kind());
        Ok(handle)
    }

    /// Returns the bound native handle kind, if any.
    #[must_use]
    pub const fn attached_handle(&self) -> Option<NativeHandleKind> {
        self.attached_handle
    }
}

impl Render for ShellRoot {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.config.title.clone());
        if let Some(lappi_settings) = &self.lappi_settings {
            root = root.child(lappi_settings.clone());
        }
        root
    }
}

/// Registers Lappi keyboard bindings (`Tab`, `Shift-Tab`, `Up`, `Down`,
/// `Space`, `Enter`, `r`) and opens a GPUI window hosting [`LappiSettingsView`]
/// with the supplied [`LappiBackend`].
pub fn mount_lappi_settings(
    cx: &mut App,
    backend: Arc<dyn LappiBackend>,
) -> gpui::Task<gpui::Result<WindowHandle<LappiSettingsView>>> {
    bind_lappi_keys(cx);
    cx.open_window(WindowOptions::default(), |_, cx| {
        cx.new(|cx| LappiSettingsView::new(backend, cx))
    })
}

/// Opens a GPUI window hosting [`LappiSettingsView`] wired to the production
/// [`WaylodeLappiBackend`].
pub fn mount_production_lappi_settings(
    cx: &mut App,
) -> gpui::Task<gpui::Result<WindowHandle<LappiSettingsView>>> {
    mount_lappi_settings(cx, Arc::new(WaylodeLappiBackend::new()))
}

/// Registers Lappi keyboard bindings and opens a [`ShellRoot`] GPUI window
/// embedding [`LappiSettingsView`] wired to the production [`WaylodeLappiBackend`].
pub fn mount_shell_with_production_lappi(
    cx: &mut App,
    config: ShellConfig,
    bridge: DirectBridge,
) -> gpui::Task<gpui::Result<WindowHandle<ShellRoot>>> {
    bind_lappi_keys(cx);
    cx.open_window(WindowOptions::default(), |_, cx| {
        cx.new(|cx| ShellRoot::with_production_lappi_settings(config, bridge, cx))
    })
}

/// Exercises mounting [`ShellRoot`] + [`LappiSettingsView`] + [`WaylodeLappiBackend`]
/// in a headless GPUI `TestAppContext` without requiring a display server.
pub fn verify_headless_lappi_mount() -> Result<LappiViewState, String> {
    let result: Arc<std::sync::Mutex<Option<Result<LappiViewState, String>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let out = Arc::clone(&result);

    gpui::run_test_once(
        1,
        Box::new(move |dispatcher| {
            let mut cx = TestAppContext::build(dispatcher, None);
            cx.update(bind_lappi_keys);
            let window = cx.add_window(|_, cx| {
                ShellRoot::with_production_lappi_settings(
                    ShellConfig::default(),
                    DirectBridge::default(),
                    cx,
                )
            });
            let mut vcx = VisualTestContext::from_window(window.into(), &cx);
            vcx.run_until_parked();
            let outcome = window
                .root(&mut vcx)
                .map_err(|err| format!("failed to read ShellRoot: {err}"))
                .and_then(|root| {
                    let lappi = root
                        .read_with(&vcx, |r, _| r.lappi_settings().cloned())
                        .ok_or_else(|| "ShellRoot missing LappiSettingsView".to_owned())?;
                    lappi.read_with(&vcx, |view, _| {
                        if let Some(err) = view.error() {
                            Err(format!("LappiSettingsView load error: {err}"))
                        } else {
                            Ok(view.state().clone())
                        }
                    })
                });
            if let Ok(mut guard) = out.lock() {
                *guard = Some(outcome);
            }
        }),
    );

    let outcome = result
        .lock()
        .map_err(|_| "headless lappi mount lock poisoned".to_owned())?
        .take()
        .unwrap_or_else(|| Err("headless lappi mount did not produce a result".to_owned()));
    outcome
}

/// Attaches a `wry::WebView` child hosting the Svelte frontend to a GPUI
/// [`Window`] using its `raw_window_handle::HasWindowHandle`.
///
/// Compiled with live `wry::WebViewBuilder::build_as_child` on macOS, Windows,
/// and Linux (`--features native-webview`).
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(target_os = "linux", feature = "native-webview")
))]
pub fn attach_wry_webview(
    window: &Window,
    config: &ShellConfig,
    bridge: DirectBridge,
) -> Result<wry::WebView, ShellError> {
    let host_handle = extract_from_gpui_window(window)
        .map_err(|err| ShellError::WindowHandleUnavailable(err.to_string()))?;
    if !host_handle.supports_live_wry_child() {
        return Err(ShellError::NativeWebviewDisabled(
            host_handle.attachment_note(),
        ));
    }
    let ipc_bridge = bridge.clone();
    let webview = wry::WebViewBuilder::new()
        .with_url(&config.frontend_url)
        .with_initialization_script(init_script())
        .with_ipc_handler(move |request| {
            let _reply = ipc_bridge.dispatch_wry_ipc(request.body());
        })
        .build_as_child(&host_handle)
        .map_err(|err| ShellError::WebviewBuildFailed(err.to_string()))?;
    Ok(webview)
}

/// Headless fallback when built on Linux without `--features native-webview`
/// (e.g., CI sandboxes lacking `libwebkit2gtk-4.1-dev`).
#[cfg(all(target_os = "linux", not(feature = "native-webview")))]
pub fn attach_wry_webview(
    window: &Window,
    _config: &ShellConfig,
    _bridge: DirectBridge,
) -> Result<(), ShellError> {
    let host_handle = extract_from_gpui_window(window)
        .map_err(|err| ShellError::WindowHandleUnavailable(err.to_string()))?;
    Err(ShellError::NativeWebviewDisabled(
        host_handle.attachment_note(),
    ))
}

/// Summary produced by [`HeadlessShell::verify_all`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessVerification {
    pub handle_kind: NativeHandleKind,
    pub commands_verified: usize,
    pub events_verified: usize,
    pub wry_ipc_roundtrips: usize,
    pub init_script_bytes: usize,
}

/// Display-less shell harness that exercises the GPUI shell configuration,
/// native handle adapter, direct Rust bridge, `wry` IPC wire handler, and
/// typed event channels in CI and Linux sandboxes.
pub struct HeadlessShell {
    config: ShellConfig,
    handle: HostHandle,
    bridge: DirectBridge,
}

impl HeadlessShell {
    /// Creates a headless shell with default config and a fresh [`DirectBridge`].
    #[must_use]
    pub fn new(config: ShellConfig) -> Self {
        Self {
            config,
            handle: HostHandle::headless(),
            bridge: DirectBridge::default(),
        }
    }

    /// Returns the shell's [`DirectBridge`].
    #[must_use]
    pub fn bridge(&self) -> &DirectBridge {
        &self.bridge
    }

    /// Returns the headless [`HostHandle`].
    #[must_use]
    pub const fn handle(&self) -> HostHandle {
        self.handle
    }

    /// Returns the shell configuration.
    #[must_use]
    pub fn config(&self) -> &ShellConfig {
        &self.config
    }

    /// Exercises every bridged command, both typed event channels, the `wry`
    /// init script, and the `wry` IPC handler end-to-end.
    pub fn verify_all(&self) -> Result<HeadlessVerification, String> {
        let script = init_script();
        for cmd in BRIDGED_COMMANDS {
            if !script.contains(cmd) {
                return Err(format!("init_script missing command `{cmd}`"));
            }
        }
        for event in BRIDGED_EVENTS {
            if !script.contains(event) {
                return Err(format!("init_script missing event `{event}`"));
            }
        }

        // 1. Exercise all 12 commands directly in Rust.
        let commands = vec![
            BridgeCommand::HostPlatform,
            BridgeCommand::GetAccessibilityDisplay,
            BridgeCommand::DiagnosticSetDetailed { enabled: true },
            BridgeCommand::DiagnosticLogForward {
                entries: vec![FrontendLogEntry {
                    level: "info".to_owned(),
                    source: "headless-shell".to_owned(),
                    message: "stage2 bridge smoke check".to_owned(),
                    at_ms: 1_700_000_000_000,
                }],
            },
            BridgeCommand::DiagnosticLogTail { max_lines: Some(8) },
            BridgeCommand::DiagnosticPersistedLog { max_lines: Some(8) },
            BridgeCommand::DiagnosticLogFiles,
            BridgeCommand::DegradedSubsystems,
            BridgeCommand::DaemonStatus,
            BridgeCommand::CrashSafeModeStatus,
            BridgeCommand::IdleMemorySettings,
            BridgeCommand::IdleMemorySettingsSave {
                settings: IdleMemorySettings {
                    mode: IdleMemoryMode::Balanced,
                },
            },
        ];

        for cmd in &commands {
            self.bridge
                .dispatch(cmd.clone())
                .map_err(|err| format!("direct dispatch failed for {cmd:?}: {err}"))?;
        }

        // 2. Exercise both typed event channels + webview push script formatting.
        let received = Arc::new(AtomicUsize::new(0));
        let received_clone = Arc::clone(&received);
        let sub_id = self.bridge.subscribe(Arc::new(move |_| {
            received_clone.fetch_add(1, Ordering::Relaxed);
        }));

        let events = [
            BridgeEvent::AccessibilityDisplayChanged(AccessibilityDisplay {
                reduce_transparency: Transparency::Reduced,
                reason: None,
                seq: 100,
            }),
            BridgeEvent::HostLoadPulse(HostLoadPulseEvent {
                state: "fresh".to_owned(),
                pressure: "normal".to_owned(),
                level: Some("normal".to_owned()),
                age_ms: Some(5),
                enabled: true,
                compressor_thrash: false,
                cpu_pct: Some(7.5),
                mem_used_bytes: Some(2_000_000_000),
                mem_total_bytes: Some(16_000_000_000),
                seq: 101,
            }),
        ];

        for event in &events {
            self.bridge.emit(event);
            let push_js = format_event_push_script(event)
                .map_err(|err| format!("failed to format push script: {err}"))?;
            if !push_js.contains(event.channel()) {
                return Err(format!("push script missing channel {}", event.channel()));
            }
        }
        self.bridge.unsubscribe(sub_id);

        if received.load(Ordering::Relaxed) != events.len() {
            return Err("typed event subscriber did not receive all events".to_owned());
        }

        // Verify accessibility event updated state observed by subsequent command.
        match self.bridge.dispatch(BridgeCommand::GetAccessibilityDisplay) {
            Ok(BridgeResponse::AccessibilityDisplay(display))
                if display.reduce_transparency == Transparency::Reduced => {}
            other => {
                return Err(format!(
                    "expected accessibility state Reduced after event, got {other:?}"
                ));
            }
        }

        // 3. Exercise wry IPC JSON envelope round-trips.
        let ipc_requests = [
            r#"{"id":1,"cmd":"cmd_host_platform","args":null}"#,
            r#"{"id":2,"cmd":"cmd_diagnostic_log_tail","args":{"maxLines":4}}"#,
            r#"{"id":3,"cmd":"cmd_idle_memory_settings","args":null}"#,
        ];
        for raw in ipc_requests {
            let reply = self.bridge.dispatch_wry_ipc(raw);
            let parsed: serde_json::Value = serde_json::from_str(&reply)
                .map_err(|err| format!("invalid wry IPC reply JSON: {err}"))?;
            if parsed.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                return Err(format!("wry IPC request failed: {reply}"));
            }
        }

        Ok(HeadlessVerification {
            handle_kind: self.handle.kind(),
            commands_verified: commands.len(),
            events_verified: events.len(),
            wry_ipc_roundtrips: ipc_requests.len(),
            init_script_bytes: script.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_shell_verifies_full_command_and_event_bridge() {
        let shell = HeadlessShell::new(ShellConfig::default());
        let summary = shell.verify_all().expect("headless shell verification");
        assert_eq!(summary.handle_kind, NativeHandleKind::Headless);
        assert_eq!(summary.commands_verified, BRIDGED_COMMANDS.len());
        assert_eq!(summary.events_verified, BRIDGED_EVENTS.len());
        assert_eq!(summary.wry_ipc_roundtrips, 3);
        assert!(summary.init_script_bytes > 200);
    }

    #[test]
    fn shell_root_constructs_with_gpui_render_impl() {
        let root = ShellRoot::new(ShellConfig::default(), DirectBridge::default());
        assert_eq!(root.attached_handle(), None);
        assert!(root.config().title.contains("GPUI"));
    }
}
