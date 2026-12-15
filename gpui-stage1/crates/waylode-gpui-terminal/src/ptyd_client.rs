//! Headless `waylode-ptyd` transport bridge for Stage 1 evaluation.
//!
//! In the shipping Tauri shell, PTY output crosses a JSON/IPC boundary between
//! `waylode-ptyd` and xterm.js in the webview. Stage 1 evaluates feeding raw
//! PTY byte chunks straight into `waylode_vt::VtCore` in Rust.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// Transport abstraction for sending terminal input bytes to a headless
/// `waylode-ptyd` session and receiving raw PTY output bytes.
pub trait PtydTransport {
    /// Writes raw UTF-8/VT input bytes to the PTY session.
    fn write_input(&mut self, bytes: &[u8]);

    /// Drains any pending raw PTY output bytes ready to feed into `VtCore`.
    fn drain_output(&mut self) -> Vec<u8>;
}

/// In-memory loopback transport used by Stage 1 probes and benchmarks to
/// exercise the zero-JSON byte path cleanly without spawning a shell.
#[derive(Default, Debug)]
pub struct LoopbackPtydTransport {
    written_input: Vec<Vec<u8>>,
    pending_output: Vec<u8>,
}

impl LoopbackPtydTransport {
    /// Creates an empty loopback transport.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues raw PTY output bytes as if received from `waylode-ptyd`.
    pub fn push_pty_output(&mut self, bytes: &[u8]) {
        self.pending_output.extend_from_slice(bytes);
    }

    /// Returns all input chunks written by the terminal pane.
    pub fn written_input(&self) -> &[Vec<u8>] {
        &self.written_input
    }
}

impl PtydTransport for LoopbackPtydTransport {
    fn write_input(&mut self, bytes: &[u8]) {
        self.written_input.push(bytes.to_vec());
    }

    fn drain_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending_output)
    }
}

/// Result of probing a local headless `waylode-ptyd` binary (`--version`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtydProbeInfo {
    pub binary_path: Option<PathBuf>,
    pub version_output: Option<String>,
    pub reachable: bool,
}

/// Probes a headless `waylode-ptyd` binary if present at `candidate_path` or in
/// `PATH`, verifying that the headless daemon stays intact and runnable.
pub fn probe_waylode_ptyd(candidate_path: Option<&Path>) -> PtydProbeInfo {
    let binary = candidate_path
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("waylode-ptyd"));
    match Command::new(&binary).arg("--version").output() {
        Ok(out) if out.status.success() => PtydProbeInfo {
            binary_path: Some(binary),
            version_output: Some(String::from_utf8_lossy(&out.stdout).trim().to_string()),
            reachable: true,
        },
        _ => PtydProbeInfo {
            binary_path: candidate_path.map(PathBuf::from),
            version_output: None,
            reachable: false,
        },
    }
}
