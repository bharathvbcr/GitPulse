//! Internal Mavi backend driver abstraction and capability descriptor.
//!
//! Every Mavi thread — whether backed by Claude Code (`stream-json` stdio),
//! Codex (`codex app-server` JSON-RPC stdio), or an ACP binary (local or over
//! SSH) — is driven through [`MaviBackendDriver`]. `Session` delegates all
//! runtime actions (`send_turn`, `answer`, `interrupt`, `set_mode`, `stop`,
//! `kill_now`) to its driver rather than branching on backend internals.

use super::codex::BackendControl;
use super::session::{MaviBackend, MaviTarget};
use super::wire::{self, Decision, PreparedFileRef, PreparedImage};
use serde::{Deserialize, Serialize};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// Capability matrix advertised by a Mavi backend driver for the current
/// session and mirrored to the frontend on `MaviSummary`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeCapabilities {
    /// Whether the backend supports resuming an existing conversation/session.
    pub supports_resume: bool,
    /// Whether the backend accepts file/image attachments on user turns.
    pub supports_attachments: bool,
    /// Whether the backend supports changing permission mode on a live thread
    /// (mid-turn for Claude/ACP, between turns for Codex).
    pub supports_live_mode_switch: bool,
    /// Whether the thread can hand off bidirectionally with the terminal dock.
    pub supports_terminal_handoff: bool,
    /// Whether the backend can run over Waylode's SSH stdio transport.
    pub supports_ssh: bool,
}

impl RuntimeCapabilities {
    /// Default capability matrix for a backend and target.
    pub fn for_backend(backend: MaviBackend, target: &MaviTarget) -> Self {
        let is_local = matches!(target, MaviTarget::Local { .. });
        match backend {
            MaviBackend::Claude => Self {
                supports_resume: true,
                supports_attachments: true,
                supports_live_mode_switch: true,
                supports_terminal_handoff: is_local,
                supports_ssh: true,
            },
            MaviBackend::Codex => Self {
                supports_resume: true,
                supports_attachments: true,
                supports_live_mode_switch: true,
                supports_terminal_handoff: is_local,
                supports_ssh: true,
            },
            MaviBackend::Acp => Self {
                supports_resume: true,
                supports_attachments: true,
                supports_live_mode_switch: true,
                supports_terminal_handoff: false,
                supports_ssh: true,
            },
        }
    }
}

/// Prepared user turn payload handed from `Session::send_with_attachments` to
/// a [`MaviBackendDriver`].
#[derive(Debug, Clone)]
pub(crate) struct DriverTurnInput {
    /// Serialized Claude `stream-json` line (used by `ClaudeDriver`).
    pub wire_line: String,
    /// Final prompt text (including formatted file-reference section if any).
    pub prompt_text: String,
    /// Validated inline base64 images within `wire::MAX_IMAGE_BYTES` /
    /// `wire::MAX_TOTAL_IMAGE_BYTES`.
    pub images: Vec<PreparedImage>,
    /// Validated file/directory references attached to this turn.
    pub file_refs: Vec<PreparedFileRef>,
}

/// Request handed to [`MaviBackendDriver::set_mode`].
#[derive(Debug, Clone)]
pub(crate) struct DriverModeSwitchRequest {
    pub request_id: String,
    pub mavi_mode: String,
    pub wire_mode: Option<&'static str>,
    pub acknowledged: bool,
    pub timeout: Duration,
}

/// Result of dispatching a mode switch through a driver.
#[derive(Debug)]
pub(crate) enum DriverModeSwitchOutcome {
    /// The driver wrote an asynchronous control frame and `Session::process`
    /// will reconcile the confirmation via `PendingModeSwitch` (Claude).
    PendingWireConfirm,
    /// The driver confirmed the mode switch synchronously over its backend
    /// RPC channel (Codex `thread/resume` or ACP `session/set_mode`).
    Confirmed { effective_mode: String },
}

/// Uniform backend driver interface owned by each Mavi `Session`.
pub(crate) trait MaviBackendDriver: Send + Sync {
    #[allow(dead_code)]
    fn backend(&self) -> MaviBackend;

    fn capabilities(&self) -> RuntimeCapabilities;

    /// Whether the driver requires the session to be between turns (`Ready` or
    /// `Idle`) before accepting a live mode switch.
    fn requires_idle_for_mode_switch(&self) -> bool {
        false
    }

    /// Delivers a validated, prepared user turn to the backend.
    fn send_turn(&self, turn: DriverTurnInput) -> Result<(), String>;

    /// Delivers a permission answer. `wire_line` is the pre-built Claude
    /// `control_response` line; async drivers use `(request_id, decision)`.
    fn answer(&self, request_id: &str, decision: Decision, wire_line: String)
        -> Result<(), String>;

    /// Requests interruption of the active turn.
    fn interrupt(&self, request_id: &str) -> Result<(), String>;

    /// Dispatches a permission mode switch.
    fn set_mode(&self, req: DriverModeSwitchRequest) -> Result<DriverModeSwitchOutcome, String>;

    /// Initiates graceful shutdown of the backend transport.
    fn stop(&self);

    /// Returns `true` if `Session` directly owns the child OS process and
    /// needs `ask_to_stop` / `kill_now` process-group teardown.
    fn owns_host_process(&self) -> bool {
        false
    }
}

/// Claude Code `stream-json` stdio driver backed by `Session`'s stdin writer.
pub(crate) struct ClaudeDriver {
    capabilities: RuntimeCapabilities,
    stdin: Arc<Mutex<Option<mpsc::Sender<String>>>>,
}

impl ClaudeDriver {
    pub(crate) fn new(
        target: &MaviTarget,
        stdin: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    ) -> Self {
        Self {
            capabilities: RuntimeCapabilities::for_backend(MaviBackend::Claude, target),
            stdin,
        }
    }

    fn write_line(&self, line: String) -> Result<(), String> {
        let guard = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(tx) => tx
                .send(line)
                .map_err(|_| "The agent is no longer reading input.".to_string()),
            None => Err("The agent has ended.".into()),
        }
    }
}

impl MaviBackendDriver for ClaudeDriver {
    fn backend(&self) -> MaviBackend {
        MaviBackend::Claude
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        self.capabilities
    }

    fn send_turn(&self, turn: DriverTurnInput) -> Result<(), String> {
        self.write_line(turn.wire_line)
    }

    fn answer(
        &self,
        _request_id: &str,
        _decision: Decision,
        wire_line: String,
    ) -> Result<(), String> {
        self.write_line(wire_line)
    }

    fn interrupt(&self, request_id: &str) -> Result<(), String> {
        self.write_line(wire::interrupt(request_id))
    }

    fn set_mode(&self, req: DriverModeSwitchRequest) -> Result<DriverModeSwitchOutcome, String> {
        let wire_mode = req
            .wire_mode
            .ok_or_else(|| "Unsupported provider permission mode.".to_string())?;
        self.write_line(wire::set_permission_mode(&req.request_id, wire_mode))?;
        Ok(DriverModeSwitchOutcome::PendingWireConfirm)
    }

    fn stop(&self) {
        self.stdin.lock().unwrap_or_else(|p| p.into_inner()).take();
    }

    fn owns_host_process(&self) -> bool {
        true
    }
}

/// Async JSON-RPC backend driver used by Codex (`codex app-server`) and ACP
/// over either local stdio or SSH stdio.
pub(crate) struct AsyncBackendDriver {
    backend: MaviBackend,
    capabilities: RuntimeCapabilities,
    ctrl: Mutex<Option<tokio::sync::mpsc::UnboundedSender<BackendControl>>>,
}

impl AsyncBackendDriver {
    pub(crate) fn new(
        backend: MaviBackend,
        target: &MaviTarget,
        ctrl_tx: tokio::sync::mpsc::UnboundedSender<BackendControl>,
    ) -> Self {
        Self {
            backend,
            capabilities: RuntimeCapabilities::for_backend(backend, target),
            ctrl: Mutex::new(Some(ctrl_tx)),
        }
    }

    fn send_ctrl(&self, cmd: BackendControl) -> Result<(), String> {
        let guard = self.ctrl.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(tx) => tx
                .send(cmd)
                .map_err(|_| "The agent backend has ended.".to_string()),
            None => Err("The agent has ended.".into()),
        }
    }
}

impl MaviBackendDriver for AsyncBackendDriver {
    fn backend(&self) -> MaviBackend {
        self.backend
    }

    fn capabilities(&self) -> RuntimeCapabilities {
        self.capabilities
    }

    fn requires_idle_for_mode_switch(&self) -> bool {
        self.backend == MaviBackend::Codex
    }

    fn send_turn(&self, turn: DriverTurnInput) -> Result<(), String> {
        self.send_ctrl(BackendControl::SendTurn { turn })
    }

    fn answer(
        &self,
        request_id: &str,
        decision: Decision,
        _wire_line: String,
    ) -> Result<(), String> {
        self.send_ctrl(BackendControl::Answer {
            request_id: request_id.to_owned(),
            decision,
        })
    }

    fn interrupt(&self, _request_id: &str) -> Result<(), String> {
        self.send_ctrl(BackendControl::Interrupt)
    }

    fn set_mode(&self, req: DriverModeSwitchRequest) -> Result<DriverModeSwitchOutcome, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel::<Result<String, String>>(1);
        self.send_ctrl(BackendControl::SetMode {
            mode: req.mavi_mode,
            acknowledged: req.acknowledged,
            reply_tx,
        })?;
        match reply_rx.recv_timeout(req.timeout) {
            Ok(Ok(effective_mode)) => Ok(DriverModeSwitchOutcome::Confirmed { effective_mode }),
            Ok(Err(err)) => Err(err),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err("The agent did not confirm the permission mode change in time.".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("The agent ended before confirming the permission mode change.".into())
            }
        }
    }

    fn stop(&self) {
        if let Some(tx) = self.ctrl.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = tx.send(BackendControl::Stop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_reflect_backend_and_target() {
        let local = MaviTarget::Local {
            root: "/tmp/repo".into(),
        };
        let ssh = MaviTarget::Ssh {
            host: "devbox".into(),
            dir: "~/repo".into(),
        };

        let claude_local = RuntimeCapabilities::for_backend(MaviBackend::Claude, &local);
        assert!(claude_local.supports_resume);
        assert!(claude_local.supports_attachments);
        assert!(claude_local.supports_live_mode_switch);
        assert!(claude_local.supports_terminal_handoff);
        assert!(claude_local.supports_ssh);

        let codex_local = RuntimeCapabilities::for_backend(MaviBackend::Codex, &local);
        assert!(codex_local.supports_resume);
        assert!(codex_local.supports_attachments);
        assert!(codex_local.supports_live_mode_switch);
        assert!(codex_local.supports_terminal_handoff);
        assert!(codex_local.supports_ssh);

        let codex_ssh = RuntimeCapabilities::for_backend(MaviBackend::Codex, &ssh);
        assert!(!codex_ssh.supports_terminal_handoff);
        assert!(codex_ssh.supports_ssh);

        let acp_local = RuntimeCapabilities::for_backend(MaviBackend::Acp, &local);
        assert!(acp_local.supports_resume);
        assert!(acp_local.supports_attachments);
        assert!(acp_local.supports_live_mode_switch);
        assert!(!acp_local.supports_terminal_handoff);
        assert!(acp_local.supports_ssh);
    }

    #[test]
    fn async_driver_routes_codex_mode_switch_as_idle_required() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let local = MaviTarget::Local {
            root: "/tmp/repo".into(),
        };
        let codex_driver = AsyncBackendDriver::new(MaviBackend::Codex, &local, tx.clone());
        assert!(codex_driver.requires_idle_for_mode_switch());

        let acp_driver = AsyncBackendDriver::new(MaviBackend::Acp, &local, tx);
        assert!(!acp_driver.requires_idle_for_mode_switch());
    }
}
