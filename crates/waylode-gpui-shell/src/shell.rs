// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
    format_event_push_script, format_ipc_reply_script, init_script, AccessibilityDisplay,
    BridgeCommand, BridgeEvent, BridgeResponse, DirectBridge, FrontendLogEntry, HostLoadPulseEvent,
    IdleMemoryMode, IdleMemorySettings, Transparency, BRIDGED_COMMANDS, BRIDGED_EVENTS,
};
use crate::handle::{extract_from_gpui_window, HostHandle, NativeHandleKind};
use gpui::{
    div, prelude::*, App, Context, Entity, IntoElement, ParentElement, Render, Styled,
    TestAppContext, VisualTestContext, Window, WindowHandle, WindowOptions,
};
use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Waker};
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

/// Parses `--live-window` CLI arguments into a [`ShellConfig`].
///
/// Accepts `--live-window` plus an optional `--url <URL>` override (defaulting
/// to [`ShellConfig::default`]'s `frontend_url`).
pub fn parse_live_window_args(args: &[String]) -> Result<ShellConfig, String> {
    let mut config = ShellConfig::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--live-window" => {}
            "--url" => {
                i += 1;
                let Some(url) = args.get(i) else {
                    return Err("--url expects a non-empty URL".to_owned());
                };
                if url.trim().is_empty() {
                    return Err("--url expects a non-empty URL".to_owned());
                }
                config.frontend_url = url.clone();
            }
            other => {
                return Err(format!("unknown argument for --live-window: {other}"));
            }
        }
        i += 1;
    }
    Ok(config)
}

struct ScriptQueueInner {
    pending: VecDeque<String>,
    closed: bool,
    waker: Option<Waker>,
}

/// Thread-safe producer handle for queueing JavaScript snippets (formatted IPC
/// replies and pushed bridge events) to be evaluated on the UI thread.
#[derive(Clone)]
pub struct BridgeScriptSender {
    inner: Arc<Mutex<ScriptQueueInner>>,
}

impl BridgeScriptSender {
    /// Pushes a pre-formatted JavaScript snippet onto the queue and wakes any
    /// UI-thread drainer without holding the queue lock across the wake.
    ///
    /// Returns `false` if the owning [`BridgeScriptQueue`] has already dropped.
    pub fn push_script(&self, script: String) -> bool {
        let waker = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.closed {
                return false;
            }
            guard.pending.push_back(script);
            guard.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        true
    }

    /// Formats a raw JSON reply envelope from [`DirectBridge::dispatch_wry_ipc`]
    /// via [`format_ipc_reply_script`] and queues it for UI-thread evaluation.
    ///
    /// Malformed JSON payloads are logged and ignored rather than panicking.
    pub fn enqueue_ipc_reply(&self, reply_json: &str) -> bool {
        match format_ipc_reply_script(reply_json) {
            Ok(script) => self.push_script(script),
            Err(err) => {
                eprintln!("waylode-gpui-shell: ignoring malformed IPC reply JSON: {err}");
                false
            }
        }
    }

    /// Formats a typed [`BridgeEvent`] via [`format_event_push_script`] and
    /// queues it for UI-thread evaluation.
    pub fn enqueue_event(&self, event: &BridgeEvent) -> bool {
        match format_event_push_script(event) {
            Ok(script) => self.push_script(script),
            Err(err) => {
                eprintln!(
                    "waylode-gpui-shell: failed to format event push script for {}: {err}",
                    event.channel()
                );
                false
            }
        }
    }
}

/// Async wakeup handle paired with [`BridgeScriptQueue`] so GPUI's foreground
/// executor can await new scripts without busy-polling.
#[derive(Clone)]
pub struct ScriptQueueSignal {
    inner: Arc<Mutex<ScriptQueueInner>>,
}

impl ScriptQueueSignal {
    /// Resolves to `true` when at least one script is queued, or `false` once
    /// the owning [`BridgeScriptQueue`] has dropped.
    #[must_use]
    pub fn wait_for_scripts(&self) -> WaitForScripts {
        WaitForScripts {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Future returned by [`ScriptQueueSignal::wait_for_scripts`].
pub struct WaitForScripts {
    inner: Arc<Mutex<ScriptQueueInner>>,
}

impl Future for WaitForScripts {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.pending.is_empty() {
            return Poll::Ready(true);
        }
        if guard.closed {
            return Poll::Ready(false);
        }
        guard.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// UI-thread script queue subscribed to a [`DirectBridge`].
///
/// Both `wry` IPC handler replies and pushed [`BridgeEvent`] notifications are
/// enqueued into this queue from arbitrary threads and drained on the main UI
/// thread via [`Self::drain_with`] without holding any mutex lock during script
/// evaluation. Dropping the queue unsubscribes its [`DirectBridge`] listener
/// and signals any waiting foreground task to exit.
pub struct BridgeScriptQueue {
    bridge: DirectBridge,
    sub_id: u64,
    inner: Arc<Mutex<ScriptQueueInner>>,
}

impl BridgeScriptQueue {
    /// Creates a new script queue subscribed to `bridge` for typed event pushes.
    #[must_use]
    pub fn new(bridge: DirectBridge) -> Self {
        let inner = Arc::new(Mutex::new(ScriptQueueInner {
            pending: VecDeque::new(),
            closed: false,
            waker: None,
        }));
        let event_sender = BridgeScriptSender {
            inner: Arc::clone(&inner),
        };
        let sub_id = bridge.subscribe(Arc::new(move |event| {
            let _ = event_sender.enqueue_event(event);
        }));
        Self {
            bridge,
            sub_id,
            inner,
        }
    }

    /// Returns a cloneable, thread-safe producer handle for `wry` IPC callbacks.
    #[must_use]
    pub fn sender(&self) -> BridgeScriptSender {
        BridgeScriptSender {
            inner: Arc::clone(&self.inner),
        }
    }

    /// Returns an async wakeup handle for the UI-thread drain loop.
    #[must_use]
    pub fn signal(&self) -> ScriptQueueSignal {
        ScriptQueueSignal {
            inner: Arc::clone(&self.inner),
        }
    }

    /// Returns the number of scripts currently queued.
    #[must_use]
    pub fn pending_len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending
            .len()
    }

    /// Drains all currently queued scripts in FIFO order and invokes `eval` on
    /// each script **after** releasing the internal queue mutex.
    pub fn drain_with<F: FnMut(&str)>(&self, mut eval: F) -> usize {
        let scripts = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut guard.pending)
        };
        let count = scripts.len();
        for script in scripts {
            eval(&script);
        }
        count
    }
}

impl Drop for BridgeScriptQueue {
    fn drop(&mut self) {
        self.bridge.unsubscribe(self.sub_id);
        let waker = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.closed = true;
            guard.pending.clear();
            guard.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// GPUI root view that owns the [`DirectBridge`] handle and provides the host
/// chrome container into which the `wry` child webview and native GPUI views
/// (such as [`LappiSettingsView`]) are embedded.
pub struct ShellRoot {
    config: ShellConfig,
    bridge: DirectBridge,
    attached_handle: Option<NativeHandleKind>,
    lappi_settings: Option<Entity<LappiSettingsView>>,
    #[cfg(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", feature = "native-webview")
    ))]
    webview: Option<WryWebviewHandle>,
    #[cfg(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", feature = "native-webview")
    ))]
    _script_pump: Option<gpui::Task<()>>,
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
            #[cfg(any(
                target_os = "macos",
                target_os = "windows",
                all(target_os = "linux", feature = "native-webview")
            ))]
            webview: None,
            #[cfg(any(
                target_os = "macos",
                target_os = "windows",
                all(target_os = "linux", feature = "native-webview")
            ))]
            _script_pump: None,
        }
    }

    /// Creates a GPUI root view with an already-constructed [`LappiSettingsView`] child.
    #[must_use]
    pub fn with_lappi_settings(
        config: ShellConfig,
        bridge: DirectBridge,
        lappi_settings: Entity<LappiSettingsView>,
    ) -> Self {
        let mut root = Self::new(config, bridge);
        root.lappi_settings = Some(lappi_settings);
        root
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

    /// Attaches a live `wry` child webview to `window` and spawns the UI-thread
    /// script drain task so IPC replies and bridge events are evaluated on the
    /// main thread without holding locks.
    #[cfg(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", feature = "native-webview")
    ))]
    pub fn attach_live_webview(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Result<(), ShellError> {
        let _ = self.bind_window_handle(window)?;
        let handle = attach_wry_webview(window, &self.config, self.bridge.clone())?;
        let signal = handle.script_signal();
        self.webview = Some(handle);
        self._script_pump = Some(cx.spawn(async move |this, cx| {
            while signal.wait_for_scripts().await {
                if this
                    .update(cx, |root, _cx| {
                        root.drain_webview_scripts();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        Ok(())
    }

    /// Drains any queued IPC reply and event scripts on the UI thread.
    #[cfg(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", feature = "native-webview")
    ))]
    pub fn drain_webview_scripts(&self) -> usize {
        self.webview
            .as_ref()
            .map_or(0, WryWebviewHandle::drain_scripts)
    }
}

impl Render for ShellRoot {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(any(
            target_os = "macos",
            target_os = "windows",
            all(target_os = "linux", feature = "native-webview")
        ))]
        {
            let _ = self.drain_webview_scripts();
        }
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
    let result: Arc<Mutex<Option<Result<LappiViewState, String>>>> = Arc::new(Mutex::new(None));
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

/// Owned handle to a live `wry::WebView` child paired with its UI-thread
/// [`BridgeScriptQueue`].
///
/// Dropping this handle drops the `wry::WebView` on the UI thread and
/// unsubscribes the [`DirectBridge`] event listener.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(target_os = "linux", feature = "native-webview")
))]
pub struct WryWebviewHandle {
    webview: wry::WebView,
    queue: BridgeScriptQueue,
}

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(target_os = "linux", feature = "native-webview")
))]
impl WryWebviewHandle {
    /// Drains all queued IPC reply and event push scripts on the UI thread via
    /// `wry::WebView::evaluate_script` without holding any mutex lock.
    pub fn drain_scripts(&self) -> usize {
        self.queue.drain_with(|script| {
            if let Err(err) = self.webview.evaluate_script(script) {
                eprintln!("waylode-gpui-shell: evaluate_script failed: {err}");
            }
        })
    }

    /// Returns an async wakeup handle for driving [`Self::drain_scripts`] on
    /// GPUI's foreground executor.
    #[must_use]
    pub fn script_signal(&self) -> ScriptQueueSignal {
        self.queue.signal()
    }

    /// Returns a reference to the underlying `wry::WebView`.
    #[must_use]
    pub fn webview(&self) -> &wry::WebView {
        &self.webview
    }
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
) -> Result<WryWebviewHandle, ShellError> {
    let host_handle = extract_from_gpui_window(window)
        .map_err(|err| ShellError::WindowHandleUnavailable(err.to_string()))?;
    if !host_handle.supports_live_wry_child() {
        return Err(ShellError::NativeWebviewDisabled(
            host_handle.attachment_note(),
        ));
    }
    let queue = BridgeScriptQueue::new(bridge.clone());
    let ipc_sender = queue.sender();
    let ipc_bridge = bridge;
    let webview = wry::WebViewBuilder::new()
        .with_url(&config.frontend_url)
        .with_initialization_script(init_script())
        .with_ipc_handler(move |request| {
            let reply = ipc_bridge.dispatch_wry_ipc(request.body());
            let _ = ipc_sender.enqueue_ipc_reply(&reply);
        })
        .build_as_child(&host_handle)
        .map_err(|err| ShellError::WebviewBuildFailed(err.to_string()))?;
    Ok(WryWebviewHandle { webview, queue })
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

/// Launches a live GPUI window hosting [`ShellRoot`] with an attached `wry`
/// child webview pointing at `config.frontend_url`.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(target_os = "linux", feature = "native-webview")
))]
pub fn launch_live_window(config: ShellConfig) -> Result<(), ShellError> {
    use gpui::{px, size, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions};

    let bridge = DirectBridge::default();
    let launch_error: Arc<Mutex<Option<ShellError>>> = Arc::new(Mutex::new(None));
    let launch_error_cb = Arc::clone(&launch_error);

    gpui_platform::application().run(move |cx: &mut gpui::App| {
        let bounds = Bounds::centered(None, size(px(config.width), px(config.height)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(config.title.clone().into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let window_config = config.clone();
        let window_bridge = bridge.clone();
        let err_slot = Arc::clone(&launch_error_cb);

        cx.open_window(options, move |window, cx| {
            cx.new(|cx| {
                let mut root = ShellRoot::new(window_config.clone(), window_bridge.clone());
                if let Err(err) = root.attach_live_webview(window, cx) {
                    eprintln!("waylode-gpui-shell: failed to attach wry webview: {err}");
                    *err_slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(err);
                }
                root
            })
        })
        .detach_and_log_err(cx);

        cx.activate(true);
    });

    if let Some(err) = launch_error
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        return Err(err);
    }
    Ok(())
}

/// Headless Linux build cannot open a live native webview window without
/// `--features native-webview`.
#[cfg(all(target_os = "linux", not(feature = "native-webview")))]
pub fn launch_live_window(_config: ShellConfig) -> Result<(), ShellError> {
    Err(ShellError::NativeWebviewDisabled(
        "Linux live-window mode requires building with `--features native-webview` (libwebkit2gtk-4.1-dev + GTK3 + display server)",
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

    #[test]
    fn script_queue_drains_ipc_replies_and_events_and_unsubscribes_on_drop() {
        let bridge = DirectBridge::default();
        let queue = BridgeScriptQueue::new(bridge.clone());
        let sender = queue.sender();

        let reply = bridge.dispatch_wry_ipc(r#"{"id":42,"cmd":"cmd_host_platform","args":null}"#);
        assert!(sender.enqueue_ipc_reply(&reply));

        let pulse = BridgeEvent::HostLoadPulse(HostLoadPulseEvent {
            state: "fresh".to_owned(),
            pressure: "warn".to_owned(),
            level: Some("warn".to_owned()),
            age_ms: Some(10),
            enabled: true,
            compressor_thrash: false,
            cpu_pct: Some(25.0),
            mem_used_bytes: Some(8_000_000_000),
            mem_total_bytes: Some(16_000_000_000),
            seq: 7,
        });
        assert_eq!(bridge.emit(&pulse), 1);

        let a11y = BridgeEvent::AccessibilityDisplayChanged(AccessibilityDisplay {
            reduce_transparency: Transparency::Reduced,
            reason: None,
            seq: 8,
        });
        assert_eq!(bridge.emit(&a11y), 1);

        // Malformed reply JSON is ignored without panicking.
        assert!(!sender.enqueue_ipc_reply("{malformed"));
        assert_eq!(queue.pending_len(), 3);

        // Verify drain_with releases the queue lock before calling eval by
        // re-entrantly pushing a follow-up script inside the callback.
        let mut evaluated = Vec::new();
        let drained = queue.drain_with(|script| {
            evaluated.push(script.to_owned());
            if evaluated.len() == 1 {
                assert!(sender.enqueue_ipc_reply(r#"{"id":43,"ok":true,"data":null}"#));
            }
        });
        assert_eq!(drained, 3);
        assert!(evaluated[0].contains("__resolve("));
        assert!(evaluated[0].contains(r#""id":42"#));
        assert!(evaluated[1].contains("__emit(\"host-load-pulse\""));
        assert!(evaluated[2].contains("__emit(\"gitpulse-accessibility-display\""));

        let mut follow_up = Vec::new();
        assert_eq!(queue.drain_with(|s| follow_up.push(s.to_owned())), 1);
        assert!(follow_up[0].contains(r#""id":43"#));

        // Dropping the queue unsubscribes its DirectBridge listener and closes the sender.
        drop(queue);
        assert_eq!(bridge.emit(&pulse), 0);
        assert!(!sender.enqueue_ipc_reply(&reply));
    }

    #[test]
    fn parses_live_window_cli_arguments_and_rejects_invalid_flags() {
        let default_cfg = parse_live_window_args(&["--live-window".to_owned()])
            .expect("default live-window config");
        assert_eq!(default_cfg.frontend_url, "http://127.0.0.1:1420");

        let custom_cfg = parse_live_window_args(&[
            "--live-window".to_owned(),
            "--url".to_owned(),
            "http://127.0.0.1:5173".to_owned(),
        ])
        .expect("custom url live-window config");
        assert_eq!(custom_cfg.frontend_url, "http://127.0.0.1:5173");

        assert!(parse_live_window_args(&["--live-window".to_owned(), "--url".to_owned()]).is_err());
        assert!(parse_live_window_args(&[
            "--live-window".to_owned(),
            "--url".to_owned(),
            "   ".to_owned(),
        ])
        .is_err());
        assert!(
            parse_live_window_args(&["--live-window".to_owned(), "--bogus".to_owned(),]).is_err()
        );
    }

    #[cfg(all(target_os = "linux", not(feature = "native-webview")))]
    #[test]
    fn launch_live_window_reports_native_webview_disabled_on_headless_linux() {
        let err = launch_live_window(ShellConfig::default())
            .expect_err("headless linux must return NativeWebviewDisabled");
        assert!(matches!(err, ShellError::NativeWebviewDisabled(_)));
        assert!(err.to_string().contains("native-webview"));
    }
}
