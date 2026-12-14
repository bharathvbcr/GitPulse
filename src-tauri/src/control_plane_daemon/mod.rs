//! Unified local control-plane daemon hosted by `wayloded`.
//!
//! Owns `control-plane.lock`, `approval-broker.sock` (`ApprovalBrokerServer` +
//! `InProcessControlPlane`), and `control-plane.sock` on macOS, Linux, and
//! Windows via [`crate::local_ipc`].
//!
//! `waylode-mcp`, `waylode-hook`, and Waylode Desktop all talk to this single
//! local endpoint:
//! - A2A delivery (`AgentDeliver`: kickoff spawn, managed peer follow-up,
//!   teardown, hosted peer wake),
//! - Terminal orchestration (`TerminalOrchestrate`),
//! - Agent session binding & live file-follow (`AgentSessionMeta`,
//!   `AgentTouchedFile`),
//! - Hook helpers (`GateCommand`, `CollisionScan`, `InsightsRead`,
//!   `RecordGitOp`, `RecordTurnCheckpoint`),
//! - Browser & Keep Awake requests (`Browse`, `AwakeStatus`, `AwakeSession`),
//! - UI event streaming (`AttachUiClient` -> `UiEvent`s pushed to an attached
//!   Desktop window).
//!
//! Security invariant (Opus P0-3 / #15): neither `control-plane.sock` nor
//! `approval-broker.sock` ever accepts approval resolution or
//! `record_human_issuance` RPCs; unknown/forbidden ops are rejected with
//! `forbidden_socket_op`.

pub mod client;
pub mod protocol;
pub mod server;

pub use protocol::{
    ControlPlaneRequest, ControlPlaneResponse, UiEvent, CONTROL_PLANE_SOCKET_NAME, MAX_FRAME_BYTES,
    OP_RECORD_DEADLINE, PROTOCOL_VERSION,
};
pub use server::{ControlPlaneDaemon, DaemonConfig, StartOutcome};

#[cfg(test)]
mod tests;
