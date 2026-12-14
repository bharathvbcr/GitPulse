//! Tauri runtime adapters for [`waylode_core::terminal`].

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Runtime};

use waylode_core::terminal::events::{
    SessionEvents, TerminalExitEvent, TerminalTitleEvent, TERMINAL_EXIT_EVENT,
    TERMINAL_OUTPUT_EVENT, TERMINAL_TITLE_EVENT,
};
use waylode_core::terminal::incident::TERMINAL_INCIDENT_EVENT;
use waylode_core::terminal::orchestrate::{
    OrchestrateOpenEvent, OrchestrateTabFocusEvent, OrchestrateTabLaunchEvent, OrchestrateUiSink,
    ORCHESTRATE_OPEN_EVENT, ORCHESTRATE_TAB_FOCUS_EVENT, ORCHESTRATE_TAB_LAUNCH_EVENT,
};
use waylode_core::terminal::session_ledger::{SessionLedger, TERMINAL_SESSION_LEDGER_EVENT};
use waylode_core::terminal::sink::OutputSink;
use waylode_core::terminal::{
    TerminalOutputEvent, TerminalSessions, TerminalSpawned,
};
use waylode_core::ipc_error::CommandError;

pub type OutputChannel = tauri::ipc::Channel<TerminalOutputEvent>;

pub fn output_sink_from_channel(channel: OutputChannel) -> OutputSink {
    OutputSink::from_fn(move |event| channel.send(event).is_ok())
}

pub fn output_sink_from_events<R: Runtime>(app: AppHandle<R>) -> OutputSink {
    OutputSink::from_fn(move |event| app.emit(TERMINAL_OUTPUT_EVENT, event).is_ok())
}

/// Delivers terminal session lifecycle events through a Tauri [`AppHandle`].
pub struct AppEvents<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> AppEvents<R> {
    pub fn new(app: AppHandle<R>) -> Self {
        Self { app }
    }
}

impl<R: Runtime> SessionEvents for AppEvents<R> {
    fn emit_exit(&self, event: TerminalExitEvent) {
        let _ = self.app.emit(TERMINAL_EXIT_EVENT, event);
    }

    fn emit_title(&self, event: TerminalTitleEvent) {
        let _ = self.app.emit(TERMINAL_TITLE_EVENT, event);
    }

    fn report_exit(&self, incidents: &waylode_core::terminal::incident::Incidents, event: &TerminalExitEvent) {
        let app = self.app.clone();
        waylode_core::terminal::incident::report_exit_with_sink(
            incidents,
            event,
            move |incident| {
                let _ = app.emit(TERMINAL_INCIDENT_EVENT, incident);
            },
        );
    }

    fn emit_session_ledger_view(&self, ledger: &SessionLedger) {
        emit_session_ledger_view(ledger, &self.app);
    }
}

/// Delivers orchestration tab/focus events through a Tauri [`AppHandle`].
pub struct AppOrchestrateUiSink<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> AppOrchestrateUiSink<R> {
    pub fn new(app: AppHandle<R>) -> Self {
        Self { app }
    }
}

impl<R: Runtime> OrchestrateUiSink for AppOrchestrateUiSink<R> {
    fn emit_open(&self, event: &OrchestrateOpenEvent) -> Result<(), String> {
        self.app
            .emit(ORCHESTRATE_OPEN_EVENT, event)
            .map_err(|e| e.to_string())
    }

    fn emit_tab_launch(&self, event: &OrchestrateTabLaunchEvent) -> Result<(), String> {
        self.app
            .emit(ORCHESTRATE_TAB_LAUNCH_EVENT, event)
            .map_err(|e| e.to_string())
    }

    fn emit_tab_focus(&self, event: &OrchestrateTabFocusEvent) -> Result<(), String> {
        self.app
            .emit(ORCHESTRATE_TAB_FOCUS_EVENT, event)
            .map_err(|e| e.to_string())
    }
}

pub fn emit_session_ledger_view<R: Runtime>(ledger: &SessionLedger, app: &AppHandle<R>) {
    let _ = app.emit(TERMINAL_SESSION_LEDGER_EVENT, ledger.view());
}

pub fn bind_app<R: Runtime>(sessions: &TerminalSessions, app: &AppHandle<R>) {
    let app_clone = app.clone();
    let app_for_sink = app.clone();
    sessions.bind_host_events(
        Arc::new(AppEvents::new(app_clone)),
        Arc::new(move || output_sink_from_events(app_for_sink.clone())),
    );
    sessions.bind_orchestration_sinks(
        Arc::new(AppOrchestrateUiSink::new(app.clone())),
        crate::workbench::notifications::session_host(app),
    );
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_session<R: Runtime>(
    sessions: &TerminalSessions,
    app: &AppHandle<R>,
    cwd: &str,
    cols: u16,
    rows: u16,
    command: Option<String>,
    env: Option<std::collections::HashMap<String, String>>,
    output: OutputSink,
    context: Option<waylode_core::terminal::SessionContext>,
) -> Result<TerminalSpawned, CommandError> {
    let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(app.clone()));
    sessions.spawn_session_with_events(events, cwd, cols, rows, command, env, output, context)
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_tracked_session<R: Runtime>(
    sessions: &TerminalSessions,
    app: &AppHandle<R>,
    cwd: &str,
    cols: u16,
    rows: u16,
    command: Option<String>,
    env: Option<std::collections::HashMap<String, String>>,
    output: OutputSink,
    context: Option<waylode_core::terminal::SessionContext>,
    observer: Arc<dyn waylode_core::terminal::SessionObserver>,
) -> Result<TerminalSpawned, CommandError> {
    let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(app.clone()));
    sessions.spawn_tracked_session_with_events(
        events, cwd, cols, rows, command, env, output, context, observer,
    )
}
