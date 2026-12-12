//! What the engine says about a session other than its output.
//!
//! The engine (spawn, reader, flow control, kill and reap) used to take a
//! Tauri `AppHandle` and emit `terminal-loss`, `terminal-exit` and
//! `terminal-incident` itself, and call `alerts::offer` from the reader. That
//! tied it to the app process: a PTY could not outlive the app because the code
//! that owns it could not run anywhere else. It now reports through a
//! [`SessionEvents`] its caller supplies. In the app that is [`AppEvents`],
//! which does exactly what the engine used to; in `gitpulse-ptyd` it is a frame
//! to whichever app is connected (`host::server`).

#[cfg(feature = "gui")]
use super::{incident, session_ledger};
use super::{TerminalExitPayload, TerminalLossPayload};
#[cfg(feature = "gui")]
use std::sync::Arc;
#[cfg(feature = "gui")]
use tauri::{AppHandle, Emitter};

/// How a session ended, with what the incident recorder needs.
#[derive(Debug, Clone)]
pub struct SessionEnded {
    pub payload: TerminalExitPayload,
    /// The session's `dead` flag as the reader found it: set by Close,
    /// shutdown and the reader's own failure paths, so those never count as
    /// an external death.
    pub ended_by_gitpulse: bool,
    /// The program as it was requested (`claude`, or the user's shell).
    pub program: String,
    /// Where it started.
    pub cwd: String,
    /// Origin recorded by the terminal host when the host itself ended the
    /// session (e.g. `KillOrigin::IdleReaper`), so the app logs and attributes
    /// it on reconnect.
    pub kill_origin: Option<super::KillOrigin>,
}

/// Where the engine reports a session's events. Called from its reader thread;
/// an implementation must not block on anything a reader could be waiting for.
pub trait SessionEvents: Send + Sync {
    /// Output a live view will never see. Emitted as `terminal-loss`.
    fn loss(&self, payload: TerminalLossPayload);
    /// Something the session's output asked attention for.
    fn notice(&self, notice: crate::alerts::Notice);
    /// The output scanner gave up on this many sequences since the last call.
    fn scan_drops(&self, dropped: u64);
    /// The session ended. Called once, after its last byte was sent and its
    /// entry left the session map.
    fn exit(&self, ended: SessionEnded);
    /// A connection to the terminal host listed its sessions: the one moment a
    /// reconcile that could not ask the host earlier can run. Must not block.
    fn host_adopted(&self) {}
    /// A session was recorded in the durable ledger: the recovery view changed.
    fn session_recorded(&self) {}
}

/// The engine's events, inside the app: the Tauri events and banners the
/// frontend listens for, and the incident record.
#[cfg(feature = "gui")]
pub struct AppEvents<R: tauri::Runtime> {
    app: AppHandle<R>,
    incidents: Arc<incident::Recorder>,
    session_ledger: Arc<session_ledger::SessionLedger>,
}

#[cfg(feature = "gui")]
impl<R: tauri::Runtime> AppEvents<R> {
    pub fn new(
        app: &AppHandle<R>,
        incidents: Arc<incident::Recorder>,
        session_ledger: Arc<session_ledger::SessionLedger>,
    ) -> Self {
        Self {
            app: app.clone(),
            incidents,
            session_ledger,
        }
    }
}

#[cfg(feature = "gui")]
impl<R: tauri::Runtime> SessionEvents for AppEvents<R> {
    fn loss(&self, payload: TerminalLossPayload) {
        if let Err(error) = self.app.emit("terminal-loss", payload) {
            log::warn!(target: "terminal", "could not report skipped output: {error}");
        }
    }

    fn notice(&self, notice: crate::alerts::Notice) {
        crate::alerts::offer(notice);
    }

    fn scan_drops(&self, dropped: u64) {
        crate::alerts::record_scan_drops(dropped);
    }

    fn session_recorded(&self) {
        self.session_ledger.emit_view(&self.app);
    }

    fn host_adopted(&self) {
        let should_reconcile = self.session_ledger.reconcile_pending();
        let app = self.app.clone();
        let spawned = crate::supervisor::spawn_one_of_many(
            "terminal-ledger-reconcile",
            "terminal session ledger reconcile",
            move || {
                use tauri::Manager as _;
                let Some(terminals) = app.try_state::<super::TerminalSessions>() else {
                    return;
                };
                terminals.sync_protected_to_host();
                if should_reconcile && terminals.retry_session_ledger_reconcile().is_some() {
                    terminals.session_ledger().emit_view(&app);
                }
            },
        );
        if let Err(error) = spawned {
            log::warn!(target: "terminal", "ledger reconcile retry did not start: {error}");
        }
    }

    fn exit(&self, ended: SessionEnded) {
        if let Some(origin) = ended.kill_origin {
            self.session_ledger.set_closed_by(&ended.payload.id, origin);
        }
        {
            use tauri::Manager as _;
            if let Some(terminals) = self.app.try_state::<super::TerminalSessions>() {
                if let Some(info) = terminals
                    .orchestration
                    .take_child_exit_audit(&ended.payload.id)
                {
                    let ui = super::orchestrate::AppOrchestrateUiSink::new(self.app.clone());
                    terminals.audit_broker.record_exit(
                        &terminals,
                        Some(&ui),
                        info.repo_path,
                        info.parent_session_id,
                        ended.payload.id.clone(),
                        info.launcher,
                        info.title,
                        info.child_alias,
                        Some(info.cwd),
                        ended.payload.exit_code,
                        Some(info.duration_ms),
                    );
                }
            }
        }
        self.session_ledger.record_lifecycle(
            "exit",
            serde_json::json!({
                "session_id": ended.payload.id,
                "exit_code": ended.payload.exit_code,
                "signal": ended.payload.signal,
                "error": ended.payload.error,
                "reaped": ended.payload.reaped,
                "ended_by_gitpulse": ended.ended_by_gitpulse,
                "origin": ended.kill_origin,
                "program": ended.program,
                "cwd": ended.cwd,
            }),
        );
        let ledger_changed = self.session_ledger.record_exit(
            &ended.payload.id,
            session_ledger::ExitFacts {
                ended_by_gitpulse: ended.ended_by_gitpulse,
                exit_code: ended.payload.exit_code,
                signal: Some(ended.payload.signal.as_str()).filter(|s| !s.is_empty()),
                error: ended.payload.error.as_deref(),
                reaped: ended.payload.reaped,
            },
        );
        incident::report_exit(
            &self.incidents,
            &self.app,
            ended.ended_by_gitpulse,
            &ended.payload,
            &ended.program,
            &ended.cwd,
        );
        if let Err(e) = self.app.emit("terminal-exit", ended.payload) {
            log::warn!(target: "terminal", "failed to emit terminal-exit event: {e}");
        }
        if ledger_changed {
            self.session_ledger.emit_view(&self.app);
        }
    }
}

#[cfg(all(test, feature = "gui"))]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tauri::Listener as _;

    #[test]
    fn exit_emits_terminal_exit_before_async_ledger_view() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let ledger = Arc::new(session_ledger::SessionLedger::open(
            dir.path().join(session_ledger::SESSION_LEDGER_FILE),
        ));
        ledger.record_spawn(session_ledger::NewSessionRow {
            terminal_id: "term-order-1".into(),
            launcher: "claude".into(),
            native_id: Some("88888888-8888-4888-8888-888888888888".into()),
            repo_path: repo.to_string_lossy().into_owned(),
            start_dir: Some(repo.to_string_lossy().into_owned()),
            cwd: repo.to_string_lossy().into_owned(),
            mode: Some("edit".into()),
            reopen_row_id: None,
            parent_row_id: None,
        });

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let (ledger_tx, ledger_rx) = std::sync::mpsc::channel();
        {
            let order = Arc::clone(&order);
            app.listen("terminal-exit", move |_| {
                order.lock().unwrap().push("terminal-exit");
            });
        }
        {
            let order = Arc::clone(&order);
            app.listen(session_ledger::SESSION_LEDGER_EVENT, move |_| {
                order.lock().unwrap().push("session-ledger");
                let _ = ledger_tx.send(());
            });
        }

        let events = AppEvents::new(
            app.handle(),
            Arc::new(incident::Recorder::default()),
            Arc::clone(&ledger),
        );
        events.exit(SessionEnded {
            payload: TerminalExitPayload {
                id: "term-order-1".into(),
                exit_code: None,
                signal: "SIGKILL".into(),
                error: None,
                reaped: true,
                ended_by_gitpulse: false,
            },
            ended_by_gitpulse: false,
            program: "claude".into(),
            cwd: repo.to_string_lossy().into_owned(),
            kill_origin: None,
        });

        // terminal-exit must already have been emitted synchronously by the time exit() returns.
        assert_eq!(
            order.lock().unwrap().first().copied(),
            Some("terminal-exit")
        );

        // The coalesced background ledger emission arrives afterwards.
        ledger_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("coalesced session ledger event should be emitted");
        let events_seen = order.lock().unwrap().clone();
        assert_eq!(events_seen[0], "terminal-exit");
        assert!(events_seen.contains(&"session-ledger"));
    }
}
