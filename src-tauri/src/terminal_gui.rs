//! Tauri runtime adapters for [`waylode_core::terminal`].

use std::collections::HashMap;
use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager, Runtime};

use waylode_core::ipc_error::CommandError;
use waylode_core::isolation::policy::IsolationSpawnSpec;
use waylode_core::terminal::events::{SessionEnded, SessionEvents};
use waylode_core::terminal::incident;
use waylode_core::terminal::orchestrate::{
    ChildStateEmitter, MaviChildStatePayload, OrchestrateUiSink, TerminalChildClosedPayload,
    TerminalChildSpawnedPayload, TerminalOpenFileRequestPayload, CHILD_CLOSED_EVENT,
    CHILD_SPAWNED_EVENT, MAVI_CHILD_STATE_EVENT, OPEN_FILE_REQUEST_EVENT,
};
use waylode_core::terminal::session_identity::Launcher;
use waylode_core::terminal::session_ledger::{
    ExitFacts, SessionLedger, SpawnHints, SESSION_LEDGER_EVENT,
};
use waylode_core::terminal::sink::OutputSink;
use waylode_core::terminal::{
    SessionObserver, TerminalLossPayload, TerminalSessions, TerminalSpawned,
};

pub type OutputChannel = tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>;

pub fn output_sink_from_channel(channel: OutputChannel) -> OutputSink {
    OutputSink::from_fn(move |_, bytes| {
        let body = match bytes {
            Some(data) => tauri::ipc::InvokeResponseBody::Raw(data.to_vec()),
            None => tauri::ipc::InvokeResponseBody::Json(
                waylode_core::terminal::sink::END_OF_OUTPUT.into(),
            ),
        };
        channel.send(body).map_err(|error| error.to_string())
    })
    .relayed_to_views()
}

pub fn emit_session_ledger_view<R: Runtime>(ledger: &SessionLedger, app: &AppHandle<R>) {
    if let Err(error) = app.emit(SESSION_LEDGER_EVENT, ledger.view()) {
        log::warn!(target: "terminal", "could not emit session ledger view: {error}");
    }
}

/// Delivers terminal session lifecycle events through a Tauri [`AppHandle`].
pub struct AppEvents<R: Runtime = tauri::Wry> {
    app: AppHandle<R>,
    incidents: Arc<incident::Recorder>,
    session_ledger: Arc<SessionLedger>,
}

impl<R: Runtime> AppEvents<R> {
    pub fn new(
        app: &AppHandle<R>,
        incidents: Arc<incident::Recorder>,
        session_ledger: Arc<SessionLedger>,
    ) -> Self {
        Self {
            app: app.clone(),
            incidents,
            session_ledger,
        }
    }
}

impl<R: Runtime> SessionEvents for AppEvents<R> {
    fn loss(&self, payload: TerminalLossPayload) {
        if let Err(error) = self.app.emit("terminal-loss", payload) {
            log::warn!(target: "terminal", "could not report skipped output: {error}");
        }
    }

    fn notice(&self, notice: waylode_core::alerts::Notice) {
        waylode_core::alerts::offer(notice);
    }

    fn scan_drops(&self, dropped: u64) {
        waylode_core::alerts::record_scan_drops(dropped);
    }

    fn session_recorded(&self) {
        emit_session_ledger_view(&self.session_ledger, &self.app);
    }

    fn host_adopted(&self) {
        if !self.session_ledger.reconcile_pending() {
            return;
        }
        let app = self.app.clone();
        let spawned = waylode_core::supervisor::spawn_one_of_many(
            "terminal-ledger-reconcile",
            "terminal session ledger reconcile",
            move || {
                let Some(terminals) = app.try_state::<TerminalSessions>() else {
                    return;
                };
                if terminals.retry_session_ledger_reconcile().is_some() {
                    emit_session_ledger_view(terminals.session_ledger(), &app);
                }
            },
        );
        if let Err(error) = spawned {
            log::warn!(target: "terminal", "ledger reconcile retry did not start: {error}");
        }
    }

    fn exit(&self, ended: SessionEnded) {
        self.session_ledger.record_lifecycle(
            "exit",
            serde_json::json!({
                "session_id": ended.payload.id,
                "exit_code": ended.payload.exit_code,
                "signal": ended.payload.signal,
                "error": ended.payload.error,
                "reaped": ended.payload.reaped,
                "ended_by_gitpulse": ended.ended_by_gitpulse,
                "program": ended.program,
                "cwd": ended.cwd,
            }),
        );
        if self.session_ledger.record_exit(
            &ended.payload.id,
            ExitFacts {
                ended_by_gitpulse: ended.ended_by_gitpulse,
                exit_code: ended.payload.exit_code,
                signal: Some(ended.payload.signal.as_str()).filter(|s| !s.is_empty()),
                error: ended.payload.error.as_deref(),
                reaped: ended.payload.reaped,
            },
        ) {
            emit_session_ledger_view(&self.session_ledger, &self.app);
        }
        let app_for_incident = self.app.clone();
        let sink: incident::Sink = Arc::new(move |payload| {
            if let Err(error) = app_for_incident.emit("terminal-incident", payload) {
                log::warn!(target: "terminal", "could not emit terminal-incident: {error}");
            }
        });
        incident::report_exit_with_sink(
            &self.incidents,
            sink,
            ended.ended_by_gitpulse,
            &ended.payload,
            &ended.program,
            &ended.cwd,
        );
        if let Err(e) = self.app.emit("terminal-exit", ended.payload) {
            log::warn!(target: "terminal", "failed to emit terminal-exit event: {e}");
        }
    }
}

/// Emits `mavi-child-state` events to the Tauri app.
pub struct AppChildStateEmitter<R: Runtime = tauri::Wry> {
    app: AppHandle<R>,
}

impl<R: Runtime> AppChildStateEmitter<R> {
    pub fn new(app: AppHandle<R>) -> Self {
        Self { app }
    }
}

impl<R: Runtime> ChildStateEmitter for AppChildStateEmitter<R> {
    fn mavi_child_state(&self, payload: MaviChildStatePayload) {
        if let Err(error) = self.app.emit(MAVI_CHILD_STATE_EVENT, payload) {
            log::warn!(target: "terminal", "could not emit mavi-child-state: {error}");
        }
    }
}

/// Delivers orchestration tab/focus events through a Tauri [`AppHandle`].
pub struct AppOrchestrateUiSink<R: Runtime = tauri::Wry> {
    app: AppHandle<R>,
}

impl<R: Runtime> AppOrchestrateUiSink<R> {
    pub fn new(app: AppHandle<R>) -> Self {
        Self { app }
    }
}

impl<R: Runtime> OrchestrateUiSink for AppOrchestrateUiSink<R> {
    fn child_spawned(&self, payload: TerminalChildSpawnedPayload) {
        if let Err(error) =
            crate::desktop::deliver_to_main(&self.app, CHILD_SPAWNED_EVENT, payload, false)
        {
            log::warn!(target: "terminal", "could not announce spawned child terminal: {error}");
        }
    }

    fn child_closed(&self, payload: TerminalChildClosedPayload) {
        if let Err(error) =
            crate::desktop::deliver_to_main(&self.app, CHILD_CLOSED_EVENT, payload, false)
        {
            log::warn!(target: "terminal", "could not announce closed child terminal: {error}");
        }
    }

    fn open_file_requested(&self, payload: TerminalOpenFileRequestPayload) {
        if let Err(error) = self.app.emit(OPEN_FILE_REQUEST_EVENT, payload) {
            log::warn!(target: "terminal", "could not announce terminal open-file request: {error}");
        }
    }

    fn session_events(&self, state: &TerminalSessions) -> Arc<dyn SessionEvents> {
        Arc::new(AppEvents::new(
            &self.app,
            state.incidents_arc(),
            state.session_ledger_arc(),
        ))
    }
}

pub fn bind_app<R: Runtime>(sessions: &TerminalSessions, app: &AppHandle<R>) {
    let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(
        app,
        sessions.incidents_arc(),
        sessions.session_ledger_arc(),
    ));
    let child_emitter: Arc<dyn ChildStateEmitter> =
        Arc::new(AppChildStateEmitter::new(app.clone()));
    let ui_app = app.clone();
    let parent_exit_ui_factory: Arc<dyn Fn() -> Arc<dyn OrchestrateUiSink> + Send + Sync> =
        Arc::new(move || Arc::new(AppOrchestrateUiSink::new(ui_app.clone())));
    sessions.bind_host_events(events, child_emitter, parent_exit_ui_factory);
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_session_recorded<R: Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    start_dir: Option<&str>,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
    hints: SpawnHints,
) -> Result<TerminalSpawned, CommandError> {
    spawn_session_recorded_isolated(
        app, state, repo_path, start_dir, rows, cols, program, args, env, output, hints, None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_session_recorded_isolated<R: Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    repo_path: &str,
    start_dir: Option<&str>,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    output: OutputSink,
    hints: SpawnHints,
    isolation: Option<IsolationSpawnSpec>,
) -> Result<TerminalSpawned, CommandError> {
    let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(
        app,
        state.incidents_arc(),
        state.session_ledger_arc(),
    ));
    waylode_core::terminal::spawn_session_with_events(
        state, repo_path, start_dir, rows, cols, program, args, env, output, events, None, hints,
        isolation,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_tracked_session_isolated<R: Runtime>(
    app: &AppHandle<R>,
    state: &TerminalSessions,
    cwd: &str,
    rows: u16,
    cols: u16,
    launcher: Launcher,
    program: String,
    args: Vec<String>,
    output: OutputSink,
    observer: Arc<dyn SessionObserver>,
    isolation: Option<IsolationSpawnSpec>,
) -> Result<TerminalSpawned, CommandError> {
    let events: Arc<dyn SessionEvents> = Arc::new(AppEvents::new(
        app,
        state.incidents_arc(),
        state.session_ledger_arc(),
    ));
    waylode_core::terminal::spawn_tracked_session_with_events(
        state, cwd, rows, cols, launcher, program, args, output, events, observer, isolation,
    )
}
