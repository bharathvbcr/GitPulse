//! Wire protocol for the local `wayloded` Unix socket IPC bridge.

use crate::remote::ptyd_handoff::{TakeoverAck, TakeoverPtydRequest};
use crate::runner::transport::supervisor::MachineStatusSnapshot;
use crate::runner::types::{RunnerSession, RunnerStatus};
use serde::{Deserialize, Serialize};

/// Hard ceiling on a single NDJSON bridge frame (2 MiB).
pub const MAX_BRIDGE_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Wire representation of [`RunnerStatus`] that supports both `Serialize` and `Deserialize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerStatusWire {
    pub build: String,
    pub primary: bool,
    pub problem: Option<String>,
    pub platform_supported: bool,
    pub multiplexing: bool,
    pub multiplexing_note: Option<String>,
    pub kill_switch_problem: Option<String>,
}

impl From<RunnerStatus> for RunnerStatusWire {
    fn from(s: RunnerStatus) -> Self {
        Self {
            build: s.build.to_string(),
            primary: s.primary,
            problem: s.problem,
            platform_supported: s.platform_supported,
            multiplexing: s.multiplexing,
            multiplexing_note: s.multiplexing_note,
            kill_switch_problem: s.kill_switch_problem,
        }
    }
}

impl From<RunnerStatusWire> for RunnerStatus {
    fn from(w: RunnerStatusWire) -> Self {
        Self {
            build: "present",
            primary: w.primary,
            problem: w.problem,
            platform_supported: w.platform_supported,
            multiplexing: w.multiplexing,
            multiplexing_note: w.multiplexing_note,
            kill_switch_problem: w.kill_switch_problem,
        }
    }
}

/// Headless-compatible mirror of `mavi::ssh::MaviProbeKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeMaviProbeKind {
    Ok,
    AuthFailed,
    HostKey,
    Unreachable,
    NoSuchDir,
    AgentMissing,
    NotARepo,
    Timeout,
    SshMissing,
    Failed,
}

/// Headless-compatible mirror of `mavi::ssh::MaviProbe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeMaviProbe {
    pub kind: BridgeMaviProbeKind,
    pub message: String,
    pub root: Option<String>,
    pub millis: u64,
}

/// Request sent from the Tauri desktop app to local `wayloded`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BridgeRequest {
    Handshake {
        client_version: String,
        client_pid: u32,
    },
    Ping,
    RunnerStatus,
    RunnerSessions {
        #[serde(default)]
        repo_path: Option<String>,
    },
    MachineSnapshots,
    RefreshLiveness,
    TriggerTick,
    MaviSshProbe {
        host: String,
        dir: String,
    },
    MaviSshRunRemote {
        host: String,
        remote_script: String,
        deadline_ms: u64,
        max_bytes: usize,
    },
    TakeoverPtyd(TakeoverPtydRequest),
    DesktopDisconnected,
    Shutdown,
}

/// Reply returned by local `wayloded` for a [`BridgeRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BridgeResponse {
    Handshake {
        protocol: u32,
        daemon_version: String,
        daemon_pid: u32,
        relay_active: bool,
        version_match: bool,
    },
    Pong {
        uptime_ms: u64,
        relay_active: bool,
    },
    RunnerStatus {
        status: RunnerStatusWire,
        machines: Vec<MachineStatusSnapshot>,
    },
    RunnerSessions {
        sessions: Vec<RunnerSession>,
        machines: Vec<MachineStatusSnapshot>,
    },
    MachineSnapshots {
        machines: Vec<MachineStatusSnapshot>,
    },
    RefreshLiveness {
        refreshed: usize,
        machines: Vec<MachineStatusSnapshot>,
    },
    TickReport {
        stopped: usize,
        pending: usize,
        unusable: Option<String>,
    },
    MaviSshProbe {
        probe: BridgeMaviProbe,
    },
    MaviSshRunRemote {
        ok: bool,
        stdout_b64: String,
        truncated: bool,
    },
    TakeoverPtyd(TakeoverAck),
    Ack,
    Error {
        code: String,
        message: String,
    },
}
