// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native GPUI replacement for `LappiSettings.svelte`.
//!
//! Preserves the exact two-switch privacy contract of Waylode's Lappi settings:
//! - Both switches default to off (`ask_on_ambiguous_commit_type = false`,
//!   `record_caller_data = false`).
//! - Asking sends the staged diff to the local Lappi process over a local
//!   socket and is independent from AI commit-message generation (which has its
//!   own consent gate).
//! - Recording writes local-only caller counts (never the patch or commit
//!   message) and uploads nothing. `LAPPI_COLLECT=0` forces recording off
//!   regardless of the switch state.
//! - One automatic load attempt (`load_once` semantics): a failed load surfaces
//!   the error with an explicit `"Try again"` retry control rather than
//!   re-firing in a loop.

use std::sync::{Arc, Mutex};

use gpui::{
    actions, div, prelude::*, px, rgb, AccessibleAction, App, Context, FocusHandle, Focusable,
    KeyBinding, Role, SharedString, Toggled, Window,
};
use serde::{Deserialize, Serialize};

/// Exact label and privacy copy constants pinned by contract tests.
pub const HEADING_LABEL: &str = "Lappi";
pub const ASK_TOGGLE_LABEL: &str = "Ask Lappi on ambiguous commit types";
pub const ASK_TOGGLE_DESCRIPTION: &str = "Off by default. When the staged change has no clear type, the staged diff is sent to the local Lappi process on this computer, over a local socket. This is separate from AI commit-message generation, which has its own consent. Its answer can only pre-select the type in the draft you edit.";
pub const PR_TRIAGE_TOGGLE_LABEL: &str = "Ask Lappi on PR triage";
pub const PR_TRIAGE_TOGGLE_DESCRIPTION: &str = "Off by default. Sends a bounded, redacted local PR triage summary to the local Lappi process over the local socket when you run PR triage. Advisory only — deterministic local triage always runs without it.";
pub const RECORD_TOGGLE_LABEL: &str = "Record Lappi caller data (local only)";
pub const RECORD_TOGGLE_DESCRIPTION: &str = "Off by default. Keeps counts about ambiguous drafts and the type you committed — never the patch or the message — in Lappi's held-out folder on this computer. Nothing is uploaded.";
pub const COLLECT_FORCED_OFF_NOTICE: &str = "LAPPI_COLLECT=0 is set, so nothing is recorded.";
pub const RETRY_BUTTON_LABEL: &str = "Try again";

actions!(
    waylode_lappi_settings,
    [FocusNext, FocusPrev, ToggleFocused, RetryLoad]
);

/// Registers default keyboard bindings for [`LappiSettingsView`].
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, Some("LappiSettings")),
        KeyBinding::new("shift-tab", FocusPrev, Some("LappiSettings")),
        KeyBinding::new("down", FocusNext, Some("LappiSettings")),
        KeyBinding::new("up", FocusPrev, Some("LappiSettings")),
        KeyBinding::new("space", ToggleFocused, Some("LappiSettings")),
        KeyBinding::new("enter", ToggleFocused, Some("LappiSettings")),
        KeyBinding::new("r", RetryLoad, Some("LappiSettings")),
    ]);
}

/// Persisted Lappi switches — mirrors `crate::tool_config::LappiSettings`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LappiSettings {
    #[serde(default)]
    pub ask_on_ambiguous_commit_type: bool,
    #[serde(default)]
    pub ask_on_pr_triage: bool,
    #[serde(default)]
    pub record_caller_data: bool,
}

/// Local held-out caller-record store status — mirrors `crate::lappi::record::StoreStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreStatus {
    pub dir: String,
    pub written: u64,
    pub dropped: u64,
    pub stopped: Option<String>,
    pub last_error: Option<String>,
}

/// Complete view snapshot — mirrors `crate::lappi::LappiView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LappiViewState {
    pub settings: LappiSettings,
    pub collect_forced_off: bool,
    pub socket: Option<String>,
    #[serde(default)]
    pub socket_available: bool,
    pub store: Option<StoreStatus>,
    pub transport_supported: bool,
}

impl Default for LappiViewState {
    fn default() -> Self {
        Self {
            settings: LappiSettings::default(),
            collect_forced_off: false,
            socket: None,
            socket_available: false,
            store: None,
            transport_supported: cfg!(unix),
        }
    }
}

/// Direct Rust state binding for [`LappiSettingsView`].
///
/// Replaces the deleted `cmd_lappi_settings` and `cmd_lappi_settings_save`
/// Tauri JSON IPC commands with an in-process Rust trait boundary.
pub trait LappiBackend: Send + Sync + 'static {
    /// Reads the current switches and local store status.
    fn load(&self) -> Result<LappiViewState, String>;

    /// Persists updated switches and returns the refreshed view snapshot.
    fn save(&self, settings: LappiSettings) -> Result<LappiViewState, String>;
}

/// Production closure-backed [`LappiBackend`] adapter for host applications.
///
/// Lets a desktop host bind `LappiSettingsView` directly to `tool_config` and
/// live `lappi::view()` store status without coupling this crate to `src-tauri`.
pub struct HostLappiBackend {
    loader: Arc<dyn Fn() -> Result<LappiViewState, String> + Send + Sync>,
    saver: Arc<dyn Fn(LappiSettings) -> Result<LappiViewState, String> + Send + Sync>,
}

impl HostLappiBackend {
    pub fn new(
        loader: impl Fn() -> Result<LappiViewState, String> + Send + Sync + 'static,
        saver: impl Fn(LappiSettings) -> Result<LappiViewState, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            loader: Arc::new(loader),
            saver: Arc::new(saver),
        }
    }
}

impl LappiBackend for HostLappiBackend {
    fn load(&self) -> Result<LappiViewState, String> {
        (self.loader)()
    }

    fn save(&self, settings: LappiSettings) -> Result<LappiViewState, String> {
        (self.saver)(settings)
    }
}

/// Deterministic in-memory backend for unit tests, benchmarks, and previews.
#[derive(Debug, Clone)]
pub struct InMemoryLappiBackend {
    inner: Arc<Mutex<InMemoryState>>,
}

#[derive(Debug, Clone)]
struct InMemoryState {
    view: LappiViewState,
    fail_next_load: Option<String>,
    fail_next_save: Option<String>,
    load_calls: usize,
    save_calls: usize,
}

impl InMemoryLappiBackend {
    /// Creates a backend seeded with `view`.
    pub fn new(view: LappiViewState) -> Self {
        Self {
            inner: Arc::new(Mutex::new(InMemoryState {
                view,
                fail_next_load: None,
                fail_next_save: None,
                load_calls: 0,
                save_calls: 0,
            })),
        }
    }

    /// Injects a one-shot failure for the next [`LappiBackend::load`] call.
    pub fn fail_next_load(&self, message: impl Into<String>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.fail_next_load = Some(message.into());
        }
    }

    /// Injects a one-shot failure for the next [`LappiBackend::save`] call.
    pub fn fail_next_save(&self, message: impl Into<String>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.fail_next_save = Some(message.into());
        }
    }

    /// Returns how many times [`LappiBackend::load`] was called.
    pub fn load_calls(&self) -> usize {
        self.inner.lock().map(|g| g.load_calls).unwrap_or(0)
    }

    /// Returns how many times [`LappiBackend::save`] was called.
    pub fn save_calls(&self) -> usize {
        self.inner.lock().map(|g| g.save_calls).unwrap_or(0)
    }
}

impl LappiBackend for InMemoryLappiBackend {
    fn load(&self) -> Result<LappiViewState, String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "lappi backend lock poisoned".to_string())?;
        guard.load_calls += 1;
        if let Some(err) = guard.fail_next_load.take() {
            return Err(err);
        }
        Ok(guard.view.clone())
    }

    fn save(&self, settings: LappiSettings) -> Result<LappiViewState, String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "lappi backend lock poisoned".to_string())?;
        guard.save_calls += 1;
        if let Some(err) = guard.fail_next_save.take() {
            return Err(err);
        }
        guard.view.settings = settings;
        Ok(guard.view.clone())
    }
}

/// Which interactive control currently holds logical keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedControl {
    AskToggle,
    RecordToggle,
    PrTriageToggle,
    RetryButton,
}

/// Formats the local socket availability line.
pub fn format_socket_status(state: &LappiViewState) -> String {
    if !state.transport_supported {
        return "Local Unix socket is not supported on this platform.".to_string();
    }
    match state.socket.as_deref().filter(|s| !s.is_empty()) {
        Some(path) if state.socket_available => format!("Local socket available: {path}"),
        Some(path) => format!("Local socket not running: {path}"),
        None => "Local socket path is not configured.".to_string(),
    }
}

/// Formats the optional store-status line identically to `LappiSettings.svelte`.
pub fn format_store_status(store: &StoreStatus) -> String {
    let mut line = format!("Recorded {}, dropped {}", store.written, store.dropped);
    if let Some(stopped) = store.stopped.as_deref().filter(|s| !s.is_empty()) {
        line.push_str(" · stopped: ");
        line.push_str(&stopped.replace('_', " "));
    }
    if let Some(last_error) = store.last_error.as_deref().filter(|s| !s.is_empty()) {
        line.push_str(" · ");
        line.push_str(last_error);
    }
    line
}

/// Native GPUI view for Waylode's Lappi settings panel.
pub struct LappiSettingsView {
    backend: Arc<dyn LappiBackend>,
    state: LappiViewState,
    busy: bool,
    attempted_initial_load: bool,
    loaded: bool,
    error: Option<String>,
    focused_control: FocusedControl,
    focus_handle: FocusHandle,
    ask_focus_handle: FocusHandle,
    record_focus_handle: FocusHandle,
    pr_triage_focus_handle: FocusHandle,
    retry_focus_handle: FocusHandle,
}

impl LappiSettingsView {
    /// Creates a new view and performs its single automatic initial load.
    pub fn new(backend: Arc<dyn LappiBackend>, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            backend,
            state: LappiViewState::default(),
            busy: false,
            attempted_initial_load: false,
            loaded: false,
            error: None,
            focused_control: FocusedControl::AskToggle,
            focus_handle: cx.focus_handle(),
            ask_focus_handle: cx.focus_handle(),
            record_focus_handle: cx.focus_handle(),
            pr_triage_focus_handle: cx.focus_handle(),
            retry_focus_handle: cx.focus_handle(),
        };
        view.request_initial_load(cx);
        view
    }

    /// Triggers the one-shot automatic load if it has not yet been attempted.
    pub fn request_initial_load(&mut self, cx: &mut Context<Self>) {
        if self.attempted_initial_load {
            return;
        }
        self.attempted_initial_load = true;
        self.reload(cx);
    }

    /// Explicitly retries loading from the Rust backend (used by `"Try again"`).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        match self.backend.load() {
            Ok(next) => {
                self.state = next;
                self.loaded = true;
                if self.focused_control == FocusedControl::RetryButton {
                    self.focused_control = FocusedControl::AskToggle;
                }
            }
            Err(err) => {
                self.error = Some(err);
            }
        }
        self.busy = false;
        cx.notify();
    }

    /// Saves updated switches directly through the Rust backend.
    ///
    /// Requires a successful prior [`LappiBackend::load`] so a failed initial
    /// read cannot overwrite persisted switches with default `false` values.
    pub fn save_settings(&mut self, next: LappiSettings, cx: &mut Context<Self>) {
        if self.busy || !self.loaded || !self.state.transport_supported {
            return;
        }
        self.busy = true;
        self.error = None;
        match self.backend.save(next) {
            Ok(updated) => {
                self.state = updated;
            }
            Err(err) => {
                self.error = Some(err);
            }
        }
        self.busy = false;
        cx.notify();
    }

    /// Toggles `ask_on_ambiguous_commit_type`.
    pub fn toggle_ask(&mut self, cx: &mut Context<Self>) {
        let mut next = self.state.settings;
        next.ask_on_ambiguous_commit_type = !next.ask_on_ambiguous_commit_type;
        self.save_settings(next, cx);
    }

    /// Toggles `record_caller_data`.
    pub fn toggle_record(&mut self, cx: &mut Context<Self>) {
        let mut next = self.state.settings;
        next.record_caller_data = !next.record_caller_data;
        self.save_settings(next, cx);
    }

    /// Toggles `ask_on_pr_triage`.
    pub fn toggle_pr_triage(&mut self, cx: &mut Context<Self>) {
        let mut next = self.state.settings;
        next.ask_on_pr_triage = !next.ask_on_pr_triage;
        self.save_settings(next, cx);
    }

    /// Returns the current immutable view state.
    pub fn state(&self) -> &LappiViewState {
        &self.state
    }

    /// Returns the current error banner text, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Returns the currently focused interactive control.
    pub fn focused_control(&self) -> FocusedControl {
        self.focused_control
    }

    /// Returns whether toggles are currently disabled.
    pub fn toggles_disabled(&self) -> bool {
        self.busy || !self.loaded || !self.state.transport_supported
    }

    /// Returns the persistent GPUI [`FocusHandle`] for a specific control.
    pub fn control_focus_handle(&self, control: FocusedControl) -> FocusHandle {
        self.focus_handle_for(control).clone()
    }

    fn focus_handle_for(&self, control: FocusedControl) -> &FocusHandle {
        match control {
            FocusedControl::AskToggle => &self.ask_focus_handle,
            FocusedControl::RecordToggle => &self.record_focus_handle,
            FocusedControl::PrTriageToggle => &self.pr_triage_focus_handle,
            FocusedControl::RetryButton => &self.retry_focus_handle,
        }
    }

    /// Resolves the active control from native GPUI focus first so AccessKit
    /// and keyboard selection stay synchronized, falling back to logical focus.
    fn active_control(&self, window: &Window) -> FocusedControl {
        if self.ask_focus_handle.is_focused(window) {
            FocusedControl::AskToggle
        } else if self.record_focus_handle.is_focused(window) {
            FocusedControl::RecordToggle
        } else if self.pr_triage_focus_handle.is_focused(window) {
            FocusedControl::PrTriageToggle
        } else if self.error.is_some() && self.retry_focus_handle.is_focused(window) {
            FocusedControl::RetryButton
        } else {
            self.focused_control
        }
    }

    fn focus_order(&self) -> Vec<FocusedControl> {
        let mut order = vec![
            FocusedControl::AskToggle,
            FocusedControl::RecordToggle,
            FocusedControl::PrTriageToggle,
        ];
        if self.error.is_some() {
            order.push(FocusedControl::RetryButton);
        }
        order
    }

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.focus_order();
        let current = self.active_control(window);
        let current_idx = order.iter().position(|c| *c == current).unwrap_or(0);
        let next = order[(current_idx + 1) % order.len()];
        self.focused_control = next;
        let handle = self.focus_handle_for(next).clone();
        window.focus(&handle, cx);
        cx.notify();
    }

    fn on_focus_prev(&mut self, _: &FocusPrev, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.focus_order();
        let current = self.active_control(window);
        let current_idx = order.iter().position(|c| *c == current).unwrap_or(0);
        let prev = order[(current_idx + order.len() - 1) % order.len()];
        self.focused_control = prev;
        let handle = self.focus_handle_for(prev).clone();
        window.focus(&handle, cx);
        cx.notify();
    }

    fn on_toggle_focused(
        &mut self,
        _: &ToggleFocused,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active_control(window);
        self.focused_control = active;
        match active {
            FocusedControl::AskToggle => self.toggle_ask(cx),
            FocusedControl::RecordToggle => self.toggle_record(cx),
            FocusedControl::PrTriageToggle => self.toggle_pr_triage(cx),
            FocusedControl::RetryButton => {
                self.reload(cx);
                if self.error.is_none() {
                    let handle = self.ask_focus_handle.clone();
                    window.focus(&handle, cx);
                }
            }
        }
    }

    fn on_retry_load(&mut self, _: &RetryLoad, window: &mut Window, cx: &mut Context<Self>) {
        self.reload(cx);
        if self.error.is_none() && self.retry_focus_handle.is_focused(window) {
            let handle = self.ask_focus_handle.clone();
            window.focus(&handle, cx);
        }
    }

    /// Executes an accessibility Click action on `control` and restores native
    /// GPUI focus if clearing the error removes a focused Retry button.
    pub(crate) fn activate_control_a11y(
        &mut self,
        control: FocusedControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let retry_had_focus = self.retry_focus_handle.is_focused(window);
        match control {
            FocusedControl::AskToggle => {
                self.focused_control = control;
                self.toggle_ask(cx);
                if self.error.is_none() && retry_had_focus {
                    let handle = self.ask_focus_handle.clone();
                    window.focus(&handle, cx);
                }
            }
            FocusedControl::RecordToggle => {
                self.focused_control = control;
                self.toggle_record(cx);
                if self.error.is_none() && retry_had_focus {
                    let handle = self.record_focus_handle.clone();
                    window.focus(&handle, cx);
                }
            }
            FocusedControl::PrTriageToggle => {
                self.focused_control = control;
                self.toggle_pr_triage(cx);
                if self.error.is_none() && retry_had_focus {
                    let handle = self.pr_triage_focus_handle.clone();
                    window.focus(&handle, cx);
                }
            }
            FocusedControl::RetryButton => {
                self.reload(cx);
                if self.error.is_none() && retry_had_focus {
                    self.focused_control = FocusedControl::AskToggle;
                    let handle = self.ask_focus_handle.clone();
                    window.focus(&handle, cx);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_switch_row(
        &self,
        id: &'static str,
        label: &'static str,
        description: &'static str,
        checked: bool,
        control: FocusedControl,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let disabled = self.toggles_disabled();
        let is_focused = self.active_control(window) == control;
        let toggled = if checked {
            Toggled::True
        } else {
            Toggled::False
        };
        let track_bg = if disabled {
            rgb(0x3b3d4a)
        } else if checked {
            rgb(0x4f8cff)
        } else {
            rgb(0x525666)
        };
        let row_border = if is_focused {
            rgb(0x6ea8fe)
        } else {
            rgb(0x2d303b)
        };

        div()
            .id(id)
            .track_focus(self.focus_handle_for(control))
            .tab_stop(true)
            .role(Role::Switch)
            .aria_label(label)
            .aria_description(description)
            .aria_keyshortcuts("Space Enter")
            .aria_toggled(toggled)
            .on_a11y_action(AccessibleAction::Click, {
                let entity = cx.entity().downgrade();
                move |_, window, cx| {
                    entity
                        .update(cx, |this, cx| {
                            this.activate_control_a11y(control, window, cx);
                        })
                        .ok();
                }
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focused_control = control;
                let handle = this.focus_handle_for(control).clone();
                window.focus(&handle, cx);
                match control {
                    FocusedControl::AskToggle => this.toggle_ask(cx),
                    FocusedControl::RecordToggle => this.toggle_record(cx),
                    FocusedControl::PrTriageToggle => this.toggle_pr_triage(cx),
                    FocusedControl::RetryButton => this.reload(cx),
                }
            }))
            .flex()
            .items_start()
            .justify_between()
            .gap_3()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(row_border)
            .bg(rgb(0x1f222b))
            .when(!disabled, |el| el.cursor_pointer())
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(if disabled {
                                rgb(0x888d9c)
                            } else {
                                rgb(0xe6e9f2)
                            })
                            .child(label),
                    )
                    .child(div().text_xs().text_color(rgb(0x9aa0b2)).child(description)),
            )
            .child(
                div()
                    .w(px(36.0))
                    .h(px(20.0))
                    .rounded_full()
                    .bg(track_bg)
                    .flex()
                    .items_center()
                    .px(px(2.0))
                    .child(
                        div()
                            .size(px(16.0))
                            .rounded_full()
                            .bg(rgb(0xffffff))
                            .when(checked, |el| el.ml(px(16.0))),
                    ),
            )
    }
}

impl Focusable for LappiSettingsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LappiSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .id("lappi-settings")
            .key_context("LappiSettings")
            .track_focus(&self.focus_handle)
            .role(Role::Region)
            .aria_label("Lappi settings")
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_focus_prev))
            .on_action(cx.listener(Self::on_toggle_focused))
            .on_action(cx.listener(Self::on_retry_load))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(0x171921))
            .text_color(rgb(0xe6e9f2))
            .child(
                div()
                    .id("lappi-heading")
                    .role(Role::Heading)
                    .aria_level(3)
                    .aria_label(HEADING_LABEL)
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(HEADING_LABEL),
            )
            .child(self.render_switch_row(
                "lappi-toggle-ask",
                ASK_TOGGLE_LABEL,
                ASK_TOGGLE_DESCRIPTION,
                self.state.settings.ask_on_ambiguous_commit_type,
                FocusedControl::AskToggle,
                window,
                cx,
            ))
            .child(self.render_switch_row(
                "lappi-toggle-record",
                RECORD_TOGGLE_LABEL,
                RECORD_TOGGLE_DESCRIPTION,
                self.state.settings.record_caller_data,
                FocusedControl::RecordToggle,
                window,
                cx,
            ))
            .child(self.render_switch_row(
                "lappi-toggle-pr-triage",
                PR_TRIAGE_TOGGLE_LABEL,
                PR_TRIAGE_TOGGLE_DESCRIPTION,
                self.state.settings.ask_on_pr_triage,
                FocusedControl::PrTriageToggle,
                window,
                cx,
            ));

        let socket_text = SharedString::from(format_socket_status(&self.state));
        root = root.child(
            div()
                .id("lappi-socket-status")
                .role(Role::Status)
                .aria_label(socket_text.clone())
                .text_xs()
                .text_color(rgb(0x9aa0b2))
                .child(socket_text),
        );

        if self.state.collect_forced_off {
            root = root.child(
                div()
                    .id("lappi-collect-off")
                    .role(Role::Status)
                    .aria_label(COLLECT_FORCED_OFF_NOTICE)
                    .text_xs()
                    .text_color(rgb(0x9aa0b2))
                    .child(COLLECT_FORCED_OFF_NOTICE),
            );
        }

        if let Some(store) = &self.state.store {
            let status_text = SharedString::from(format_store_status(store));
            root = root.child(
                div()
                    .id("lappi-store-status")
                    .role(Role::Status)
                    .aria_label(status_text.clone())
                    .text_xs()
                    .text_color(rgb(0x9aa0b2))
                    .child(status_text),
            );
        }

        if let Some(err) = &self.error {
            let err_text = SharedString::from(err.clone());
            let retry_focused = self.active_control(window) == FocusedControl::RetryButton;
            root = root
                .child(
                    div()
                        .id("lappi-error")
                        .role(Role::Alert)
                        .aria_label(err_text.clone())
                        .text_xs()
                        .text_color(rgb(0xf59e0b))
                        .child(err_text),
                )
                .child(
                    div()
                        .id("lappi-retry")
                        .track_focus(&self.retry_focus_handle)
                        .tab_stop(true)
                        .role(Role::Button)
                        .aria_label(RETRY_BUTTON_LABEL)
                        .aria_keyshortcuts("Enter Space R")
                        .on_a11y_action(AccessibleAction::Click, {
                            let entity = cx.entity().downgrade();
                            move |_, window, cx| {
                                entity
                                    .update(cx, |this, cx| {
                                        this.activate_control_a11y(
                                            FocusedControl::RetryButton,
                                            window,
                                            cx,
                                        );
                                    })
                                    .ok();
                            }
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.focused_control = FocusedControl::RetryButton;
                            let retry_handle = this.retry_focus_handle.clone();
                            window.focus(&retry_handle, cx);
                            this.reload(cx);
                            if this.error.is_none() {
                                let ask_handle = this.ask_focus_handle.clone();
                                window.focus(&ask_handle, cx);
                            }
                        }))
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(if retry_focused {
                            rgb(0x6ea8fe)
                        } else {
                            rgb(0x4b5162)
                        })
                        .bg(rgb(0x272b36))
                        .text_xs()
                        .cursor_pointer()
                        .child(RETRY_BUTTON_LABEL),
                );
        }

        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    fn supported_state() -> LappiViewState {
        LappiViewState {
            settings: LappiSettings::default(),
            collect_forced_off: false,
            socket: Some("/tmp/lappi.sock".to_string()),
            socket_available: true,
            store: Some(StoreStatus {
                dir: "/tmp/heldout".to_string(),
                written: 4,
                dropped: 1,
                stopped: Some("store_cap_reached".to_string()),
                last_error: None,
            }),
            transport_supported: true,
        }
    }

    #[test]
    fn copy_contract_matches_privacy_requirements() {
        // Ported from deleted `LappiSettings.copy.test.ts` and `adv_l5_lappi_copy.test.ts`.
        assert!(ASK_TOGGLE_DESCRIPTION.contains("staged diff is sent to the local Lappi process"));
        assert!(ASK_TOGGLE_DESCRIPTION.contains("local socket"));
        assert!(ASK_TOGGLE_DESCRIPTION.contains("separate from AI commit-message generation"));
        assert!(ASK_TOGGLE_DESCRIPTION.contains("has its own consent"));
        assert!(ASK_TOGGLE_DESCRIPTION.contains("Off by default"));
        assert!(ASK_TOGGLE_DESCRIPTION.contains("pre-select the type"));
        assert!(!ASK_TOGGLE_DESCRIPTION
            .to_lowercase()
            .contains("nowhere else"));
        assert!(!ASK_TOGGLE_DESCRIPTION
            .to_lowercase()
            .contains("not to an ai provider"));

        assert!(RECORD_TOGGLE_DESCRIPTION.contains("never the patch or the message"));
        assert!(RECORD_TOGGLE_DESCRIPTION.contains("Nothing is uploaded"));
    }

    #[test]
    fn store_status_formats_stopped_and_last_error() {
        let status = StoreStatus {
            dir: "/tmp/heldout".to_string(),
            written: 12,
            dropped: 2,
            stopped: Some("day_cap_reached".to_string()),
            last_error: Some("disk full".to_string()),
        };
        assert_eq!(
            format_store_status(&status),
            "Recorded 12, dropped 2 · stopped: day cap reached · disk full"
        );
    }

    #[gpui::test]
    async fn initial_render_and_keyboard_navigation_toggle_switches(cx: &mut TestAppContext) {
        let backend = Arc::new(InMemoryLappiBackend::new(supported_state()));
        let backend_dyn: Arc<dyn LappiBackend> = backend.clone();

        cx.update(bind_keys);
        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|cx| LappiSettingsView::new(backend_dyn, cx))
                })
            })
            .await
            .expect("open test window");

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).expect("root view");

        // Exactly one automatic load attempt on mount (`loadOnce` invariant).
        assert_eq!(backend.load_calls(), 1);
        assert_eq!(backend.save_calls(), 0);
        view.read_with(&vcx, |v, _| {
            assert!(!v.state().settings.ask_on_ambiguous_commit_type);
            assert!(!v.state().settings.record_caller_data);
            assert_eq!(v.focused_control(), FocusedControl::AskToggle);
        });

        // Space/Enter toggles the focused Ask switch via GPUI action dispatch.
        let focus = view.read_with(&vcx, |v, _| v.focus_handle.clone());
        vcx.update(|window, cx| {
            focus.dispatch_action(&ToggleFocused, window, cx);
        });
        assert_eq!(backend.save_calls(), 1);
        view.read_with(&vcx, |v, _| {
            assert!(v.state().settings.ask_on_ambiguous_commit_type);
            assert!(!v.state().settings.record_caller_data);
        });

        // FocusNext moves to RecordToggle; ToggleFocused flips record_caller_data.
        vcx.update(|window, cx| {
            focus.dispatch_action(&FocusNext, window, cx);
            focus.dispatch_action(&ToggleFocused, window, cx);
        });
        assert_eq!(backend.save_calls(), 2);
        view.read_with(&vcx, |v, _| {
            assert_eq!(v.focused_control(), FocusedControl::RecordToggle);
            assert!(v.state().settings.ask_on_ambiguous_commit_type);
            assert!(v.state().settings.record_caller_data);
        });

        // FocusPrev wraps back to AskToggle.
        vcx.update(|window, cx| {
            focus.dispatch_action(&FocusPrev, window, cx);
        });
        view.read_with(&vcx, |v, _| {
            assert_eq!(v.focused_control(), FocusedControl::AskToggle);
        });
    }

    #[gpui::test]
    async fn disabled_when_transport_unsupported(cx: &mut TestAppContext) {
        let mut unsupported = supported_state();
        unsupported.transport_supported = false;
        let backend = Arc::new(InMemoryLappiBackend::new(unsupported));
        let backend_dyn: Arc<dyn LappiBackend> = backend.clone();

        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|cx| LappiSettingsView::new(backend_dyn, cx))
                })
            })
            .await
            .expect("open test window");

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).expect("root view");

        let focus = view.read_with(&vcx, |v, _| v.focus_handle.clone());
        vcx.update(|window, cx| {
            focus.dispatch_action(&ToggleFocused, window, cx);
        });

        assert_eq!(backend.save_calls(), 0);
        view.read_with(&vcx, |v, _| {
            assert!(v.toggles_disabled());
            assert!(!v.state().settings.ask_on_ambiguous_commit_type);
        });
    }

    #[gpui::test]
    async fn load_failure_shows_error_and_retry_recovers(cx: &mut TestAppContext) {
        let mut state = supported_state();
        state.collect_forced_off = true;
        let backend = Arc::new(InMemoryLappiBackend::new(state));
        backend.fail_next_load("socket permission denied");
        let backend_dyn: Arc<dyn LappiBackend> = backend.clone();

        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|cx| LappiSettingsView::new(backend_dyn, cx))
                })
            })
            .await
            .expect("open test window");

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).expect("root view");

        // Initial load failed once and did NOT loop.
        assert_eq!(backend.load_calls(), 1);
        view.read_with(&vcx, |v, _| {
            assert_eq!(v.error(), Some("socket permission denied"));
        });

        // Tabbing reaches RetryButton when an error is displayed.
        let focus = view.read_with(&vcx, |v, _| v.focus_handle.clone());
        vcx.update(|window, cx| {
            focus.dispatch_action(&FocusNext, window, cx);
            focus.dispatch_action(&FocusNext, window, cx);
            focus.dispatch_action(&FocusNext, window, cx);
        });
        view.read_with(&vcx, |v, _| {
            assert_eq!(v.focused_control(), FocusedControl::RetryButton);
        });

        // Activating RetryButton clears the error and loads live state.
        vcx.update(|window, cx| {
            focus.dispatch_action(&ToggleFocused, window, cx);
        });
        assert_eq!(backend.load_calls(), 2);
        view.read_with(&vcx, |v, _| {
            assert_eq!(v.error(), None);
            assert!(v.state().collect_forced_off);
            assert_eq!(v.focused_control(), FocusedControl::AskToggle);
        });
    }

    #[gpui::test]
    async fn failed_initial_load_disables_saves_until_retry_succeeds(cx: &mut TestAppContext) {
        let mut state = supported_state();
        state.settings = LappiSettings {
            ask_on_ambiguous_commit_type: true,
            ask_on_pr_triage: false,
            record_caller_data: true,
        };
        let backend = Arc::new(InMemoryLappiBackend::new(state));
        backend.fail_next_load("read failed");
        let backend_dyn: Arc<dyn LappiBackend> = backend.clone();

        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|cx| LappiSettingsView::new(backend_dyn, cx))
                })
            })
            .await
            .expect("open test window");

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).expect("root view");

        // Toggles stay disabled and cannot overwrite persisted state before first successful read.
        let focus = view.read_with(&vcx, |v, _| v.focus_handle.clone());
        vcx.update(|window, cx| {
            focus.dispatch_action(&ToggleFocused, window, cx);
        });
        assert_eq!(backend.save_calls(), 0);
        view.read_with(&vcx, |v, _| {
            assert!(v.toggles_disabled());
            assert_eq!(v.error(), Some("read failed"));
        });

        // Retrying succeeds, restores persisted flags, and re-enables saving.
        vcx.update(|window, cx| {
            focus.dispatch_action(&RetryLoad, window, cx);
        });
        assert_eq!(backend.load_calls(), 2);
        view.read_with(&vcx, |v, _| {
            assert!(!v.toggles_disabled());
            assert!(v.state().settings.ask_on_ambiguous_commit_type);
            assert!(v.state().settings.record_caller_data);
        });

        vcx.update(|window, cx| {
            focus.dispatch_action(&ToggleFocused, window, cx);
        });
        assert_eq!(backend.save_calls(), 1);
        view.read_with(&vcx, |v, _| {
            assert!(!v.state().settings.ask_on_ambiguous_commit_type);
            assert!(v.state().settings.record_caller_data);
        });
    }

    #[gpui::test]
    async fn native_focus_and_keyboard_navigation_stay_synchronized(cx: &mut TestAppContext) {
        let backend = Arc::new(InMemoryLappiBackend::new(supported_state()));
        let backend_dyn: Arc<dyn LappiBackend> = backend.clone();

        cx.update(bind_keys);
        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|cx| LappiSettingsView::new(backend_dyn, cx))
                })
            })
            .await
            .expect("open test window");

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        let view = window.root(&mut vcx).expect("root view");

        let (ask_handle, record_handle) = view.read_with(&vcx, |v, _| {
            (
                v.control_focus_handle(FocusedControl::AskToggle),
                v.control_focus_handle(FocusedControl::RecordToggle),
            )
        });

        // Simulating AccessKit focusing Record directly while focused_control is still Ask.
        vcx.update(|window, cx| {
            window.focus(&record_handle, cx);
            record_handle.dispatch_action(&ToggleFocused, window, cx);
        });
        assert_eq!(backend.save_calls(), 1);
        view.read_with(&vcx, |v, _| {
            assert!(!v.state().settings.ask_on_ambiguous_commit_type);
            assert!(v.state().settings.record_caller_data);
            assert_eq!(v.focused_control(), FocusedControl::RecordToggle);
        });

        // FocusPrev moves native GPUI focus back to AskToggle.
        vcx.update(|window, cx| {
            record_handle.dispatch_action(&FocusPrev, window, cx);
            assert!(ask_handle.is_focused(window));
            assert!(!record_handle.is_focused(window));
        });
    }

    #[gpui::test]
    async fn a11y_recovery_moves_native_focus_off_removed_retry(cx: &mut TestAppContext) {
        let backend = Arc::new(InMemoryLappiBackend::new(supported_state()));
        backend.fail_next_load("transient read failure");
        let backend_dyn: Arc<dyn LappiBackend> = backend.clone();

        cx.update(bind_keys);
        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|cx| LappiSettingsView::new(backend_dyn, cx))
                })
            })
            .await
            .expect("open test window");

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        let view = window.root(&mut vcx).expect("root view");

        let (ask_handle, record_handle, retry_handle) = view.read_with(&vcx, |v, _| {
            (
                v.control_focus_handle(FocusedControl::AskToggle),
                v.control_focus_handle(FocusedControl::RecordToggle),
                v.control_focus_handle(FocusedControl::RetryButton),
            )
        });

        // 1) Retry owns native focus; a11y Click on Retry recovers and moves focus to Ask.
        vcx.update(|window, cx| {
            window.focus(&retry_handle, cx);
            assert!(retry_handle.is_focused(window));
            view.update(cx, |v, cx| {
                v.activate_control_a11y(FocusedControl::RetryButton, window, cx);
            });
            assert!(ask_handle.is_focused(window));
            assert!(!retry_handle.is_focused(window));
        });
        view.read_with(&vcx, |v, _| {
            assert_eq!(v.error(), None);
            assert_eq!(v.focused_control(), FocusedControl::AskToggle);
        });

        // 2) Save fails -> Retry owns native focus -> switch a11y Click clears error
        // and moves native focus off the removed Retry button onto the toggled switch.
        backend.fail_next_save("transient save failure");
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.toggle_ask(cx));
            window.focus(&retry_handle, cx);
            assert!(retry_handle.is_focused(window));
            view.update(cx, |v, cx| {
                v.activate_control_a11y(FocusedControl::RecordToggle, window, cx);
            });
            assert!(record_handle.is_focused(window));
            assert!(!retry_handle.is_focused(window));
        });
        view.read_with(&vcx, |v, _| {
            assert_eq!(v.error(), None);
            assert!(v.state().settings.record_caller_data);
            assert_eq!(v.focused_control(), FocusedControl::RecordToggle);
        });
    }

    #[test]
    fn host_lappi_backend_bridges_production_callbacks_and_socket_status() {
        let stored = Arc::new(Mutex::new(supported_state()));
        let stored_load = stored.clone();
        let stored_save = stored.clone();
        let backend = HostLappiBackend::new(
            move || Ok(stored_load.lock().expect("lock").clone()),
            move |next| {
                let mut guard = stored_save.lock().expect("lock");
                guard.settings = next;
                Ok(guard.clone())
            },
        );
        let initial = backend.load().expect("load");
        assert!(!initial.settings.ask_on_pr_triage);
        assert_eq!(
            format_socket_status(&initial),
            "Local socket available: /tmp/lappi.sock"
        );

        let updated = backend
            .save(LappiSettings {
                ask_on_ambiguous_commit_type: false,
                ask_on_pr_triage: true,
                record_caller_data: false,
            })
            .expect("save");
        assert!(updated.settings.ask_on_pr_triage);
    }
}
