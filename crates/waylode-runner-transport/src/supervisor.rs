//! Per-machine SSH reconnect supervisor with anti-fail2ban auth backoff,
//! silent-line heartbeat byte watchdog, and interactive `ControlMaster`
//! sign-in helper command builder.
//!
//! # Key invariants
//!
//! - **Typed state machine:** `Connecting`, `Connected`, `NeedsLogin`,
//!   `NeedsUpdate`, `Unreachable`.
//! - **Smart backoff:**
//!   - Network drop: **immediate fast retry once** (`0ms`), then exponential
//!     `250ms -> 500ms -> 1s -> 2s -> 4s -> 8s -> 16s -> 30s` (capped at `30s`).
//!   - Auth failure (`Permission denied` / `Too many authentication failures`):
//!     **anti-fail2ban ladder `2m -> 5m -> 10m`** (never fast-retries!).
//! - **Silent-line heartbeat byte watchdog:** tracks observed inbound bytes and
//!   transitions a silent line to dead after `silence_timeout_ms` (default 60s).
//! - **ControlMaster separation:** background probe/reconnect lines explicitly
//!   force `ControlMaster=no` + `BatchMode=yes` so background reconnect loops
//!   NEVER create lingering `ControlMaster` sockets. Interactive sign-in uses
//!   [`build_interactive_signin_command`] (`BatchMode=no`, `ControlMaster=yes`,
//!   `ControlPersist=600` on a verified `0700` private socket directory).

use crate::ssh_policy::{
    control_dir_in, format_known_hosts_option, scrubbed_env_names_from, valid_ssh_destination,
    RefusalCode, RemotePosture, TransportRefusal, HARD_SSH_OPTIONS, KEEPALIVE_SSH_OPTIONS,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Initial exponential backoff after the one immediate fast retry is spent.
pub const NETWORK_BACKOFF_INITIAL: Duration = Duration::from_millis(250);

/// Maximum exponential backoff for network drops.
pub const NETWORK_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Anti-fail2ban auth backoff ladder: 2m -> 5m -> 10m.
pub const AUTH_BACKOFF_LADDER: [Duration; 3] = [
    Duration::from_secs(2 * 60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(10 * 60),
];

/// Default heartbeat keepalive probe cadence (15s).
pub const DEFAULT_HEARTBEAT_PROBE_MS: u64 = 15_000;

/// Default silent-line deadline (60s, matching `ServerAliveInterval=15 * 4`).
pub const DEFAULT_SILENCE_TIMEOUT_MS: u64 = 60_000;

/// ControlPersist duration (in seconds) for interactive sign-in helper sessions.
pub const INTERACTIVE_CONTROL_PERSIST_SECS: u32 = 600;

/// Per-machine connection lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineConnectionState {
    Connecting,
    Connected,
    NeedsLogin,
    NeedsUpdate,
    Unreachable,
}

/// Cause of a disconnect or failed connect attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisconnectCause {
    NetworkDrop,
    SilentLineTimeout,
    AuthDenied,
    TooManyAuthFailures,
    HostKeyRejected,
    ProtocolMismatch,
}

/// Classifies OpenSSH exit/stderr output into a [`DisconnectCause`].
pub fn classify_disconnect(stderr: &str, exit_code: Option<i32>) -> DisconnectCause {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("too many authentication failures") {
        return DisconnectCause::TooManyAuthFailures;
    }
    if lower.contains("permission denied") || lower.contains("authentication failed") {
        return DisconnectCause::AuthDenied;
    }
    if lower.contains("remote host identification has changed")
        || lower.contains("host key verification failed")
        || lower.contains("no matching host key")
    {
        return DisconnectCause::HostKeyRejected;
    }
    if lower.contains("protocol mismatch") || lower.contains("incompatible waylode-ptyd") {
        return DisconnectCause::ProtocolMismatch;
    }
    let _ = exit_code;
    DisconnectCause::NetworkDrop
}

/// Decision returned by [`MachineSupervisor::on_disconnect`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconnectDecision {
    pub state: MachineConnectionState,
    pub cause: DisconnectCause,
    /// Delay before the next automatic retry, or `None` when manual user action
    /// (consent/update or host-key verification) is required.
    pub next_retry_in: Option<Duration>,
    /// True when the single immediate fast retry was used.
    pub fast_retry: bool,
    /// True when the user should run interactive sign-in (`NeedsLogin`).
    pub suggest_interactive_signin: bool,
}

/// Heartbeat watchdog verdict from [`HeartbeatWatchdog::check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeartbeatVerdict {
    Healthy,
    SendKeepalive,
    SilentLineDead { silent_for_ms: u64 },
}

/// Silent-line byte watchdog tracking inbound traffic on an active stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatWatchdog {
    total_rx_bytes: u64,
    last_rx_at_ms: u64,
    last_probe_sent_at_ms: Option<u64>,
    probe_interval_ms: u64,
    silence_timeout_ms: u64,
}

impl HeartbeatWatchdog {
    pub fn new(now_ms: u64) -> Self {
        Self::with_timeouts(
            now_ms,
            DEFAULT_HEARTBEAT_PROBE_MS,
            DEFAULT_SILENCE_TIMEOUT_MS,
        )
    }

    pub fn with_timeouts(now_ms: u64, probe_interval_ms: u64, silence_timeout_ms: u64) -> Self {
        Self {
            total_rx_bytes: 0,
            last_rx_at_ms: now_ms,
            last_probe_sent_at_ms: None,
            probe_interval_ms: probe_interval_ms.max(1),
            silence_timeout_ms: silence_timeout_ms.max(probe_interval_ms.max(1)),
        }
    }

    /// Resets the watchdog upon establishing a fresh connection.
    pub fn reset(&mut self, now_ms: u64) {
        self.last_rx_at_ms = now_ms;
        self.last_probe_sent_at_ms = None;
    }

    /// Records inbound bytes received on the connection. Zero-byte reads do not
    /// refresh the liveness timestamp.
    pub fn observe_bytes(&mut self, bytes_received: u64, now_ms: u64) {
        if bytes_received > 0 {
            self.total_rx_bytes = self.total_rx_bytes.saturating_add(bytes_received);
            self.last_rx_at_ms = now_ms;
            self.last_probe_sent_at_ms = None;
        }
    }

    /// Evaluates connection liveness at monotonic timestamp `now_ms`.
    pub fn check(&mut self, now_ms: u64) -> HeartbeatVerdict {
        let silent_for = now_ms.saturating_sub(self.last_rx_at_ms);
        if silent_for >= self.silence_timeout_ms {
            return HeartbeatVerdict::SilentLineDead {
                silent_for_ms: silent_for,
            };
        }
        if silent_for >= self.probe_interval_ms {
            let probe_due = self
                .last_probe_sent_at_ms
                .is_none_or(|sent| now_ms.saturating_sub(sent) >= self.probe_interval_ms);
            if probe_due {
                self.last_probe_sent_at_ms = Some(now_ms);
                return HeartbeatVerdict::SendKeepalive;
            }
        }
        HeartbeatVerdict::Healthy
    }

    /// Exact timestamp (ms) when the next watchdog event (`SendKeepalive` or
    /// `SilentLineDead`) becomes due.
    pub fn next_deadline_ms(&self) -> u64 {
        let silence_deadline = self.last_rx_at_ms.saturating_add(self.silence_timeout_ms);
        let probe_deadline = match self.last_probe_sent_at_ms {
            Some(sent) => sent.saturating_add(self.probe_interval_ms),
            None => self.last_rx_at_ms.saturating_add(self.probe_interval_ms),
        };
        silence_deadline.min(probe_deadline)
    }

    pub fn total_rx_bytes(&self) -> u64 {
        self.total_rx_bytes
    }

    pub fn last_rx_at_ms(&self) -> u64 {
        self.last_rx_at_ms
    }
}

/// Serializable status snapshot exposed to the UI / `runner` surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineStatusSnapshot {
    pub machine_id: String,
    pub state: MachineConnectionState,
    pub posture: RemotePosture,
    pub posture_badge: String,
    pub consecutive_network_failures: u32,
    pub consecutive_auth_failures: u32,
    pub next_retry_after_ms: Option<u64>,
    pub last_disconnect_cause: Option<DisconnectCause>,
    pub total_rx_bytes: u64,
}

/// Per-machine reconnect supervisor holding state, backoff counters, posture,
/// and heartbeat byte watchdog.
#[derive(Debug, Clone)]
pub struct MachineSupervisor {
    machine_id: String,
    state: MachineConnectionState,
    posture: RemotePosture,
    fast_retry_used: bool,
    network_failures: u32,
    auth_failures: u32,
    next_retry_at_ms: Option<u64>,
    last_cause: Option<DisconnectCause>,
    heartbeat: HeartbeatWatchdog,
}

impl MachineSupervisor {
    pub fn new(machine_id: impl Into<String>, posture: RemotePosture, now_ms: u64) -> Self {
        Self {
            machine_id: machine_id.into(),
            state: MachineConnectionState::Connecting,
            posture,
            fast_retry_used: false,
            network_failures: 0,
            auth_failures: 0,
            next_retry_at_ms: None,
            last_cause: None,
            heartbeat: HeartbeatWatchdog::new(now_ms),
        }
    }

    pub fn state(&self) -> MachineConnectionState {
        self.state
    }

    pub fn posture(&self) -> RemotePosture {
        self.posture
    }

    pub fn set_posture(&mut self, posture: RemotePosture) {
        self.posture = posture;
    }

    /// Exact scheduled retry timestamp (ms), or `None` when connected or halted.
    pub fn next_retry_at_ms(&self) -> Option<u64> {
        self.next_retry_at_ms
    }

    /// Exact next heartbeat watchdog deadline (ms) while connected.
    pub fn next_heartbeat_deadline_ms(&self) -> Option<u64> {
        (self.state == MachineConnectionState::Connected).then(|| self.heartbeat.next_deadline_ms())
    }

    /// Marks the machine as connecting at `now_ms`.
    pub fn begin_connect(&mut self, now_ms: u64) {
        self.state = MachineConnectionState::Connecting;
        self.next_retry_at_ms = None;
        self.heartbeat.reset(now_ms);
    }

    /// Marks the machine as connected and resets all backoff ladders.
    pub fn on_connected(&mut self, now_ms: u64) {
        self.state = MachineConnectionState::Connected;
        self.fast_retry_used = false;
        self.network_failures = 0;
        self.auth_failures = 0;
        self.next_retry_at_ms = None;
        self.last_cause = None;
        self.heartbeat.reset(now_ms);
    }

    /// Resets auth backoff after an interactive sign-in PTY completes so the
    /// machine actor immediately resumes connection attempts.
    pub fn on_interactive_signin_completed(&mut self, now_ms: u64) {
        self.auth_failures = 0;
        self.fast_retry_used = false;
        self.last_cause = None;
        self.state = MachineConnectionState::Connecting;
        self.next_retry_at_ms = Some(now_ms);
        self.heartbeat.reset(now_ms);
    }

    /// Records inbound traffic bytes to keep the silent-line watchdog alive.
    pub fn observe_rx_bytes(&mut self, bytes: u64, now_ms: u64) {
        self.heartbeat.observe_bytes(bytes, now_ms);
    }

    /// Polls the silent-line watchdog; if dead while connected, transitions
    /// through [`Self::on_disconnect`] with [`DisconnectCause::SilentLineTimeout`].
    pub fn poll_heartbeat(&mut self, now_ms: u64) -> (HeartbeatVerdict, Option<ReconnectDecision>) {
        if self.state != MachineConnectionState::Connected {
            return (HeartbeatVerdict::Healthy, None);
        }
        let verdict = self.heartbeat.check(now_ms);
        if matches!(verdict, HeartbeatVerdict::SilentLineDead { .. }) {
            let decision = self.on_disconnect(DisconnectCause::SilentLineTimeout, now_ms);
            return (verdict, Some(decision));
        }
        (verdict, None)
    }

    /// Processes a connection failure or disconnect and returns the exact
    /// transition and backoff delay.
    pub fn on_disconnect(&mut self, cause: DisconnectCause, now_ms: u64) -> ReconnectDecision {
        self.last_cause = Some(cause);
        match cause {
            DisconnectCause::NetworkDrop | DisconnectCause::SilentLineTimeout => {
                self.state = MachineConnectionState::Unreachable;
                let (delay, fast_retry) = if !self.fast_retry_used {
                    self.fast_retry_used = true;
                    (Duration::ZERO, true)
                } else {
                    let delay = network_backoff_delay(self.network_failures);
                    self.network_failures = self.network_failures.saturating_add(1);
                    (delay, false)
                };
                self.next_retry_at_ms = Some(now_ms.saturating_add(delay.as_millis() as u64));
                ReconnectDecision {
                    state: self.state,
                    cause,
                    next_retry_in: Some(delay),
                    fast_retry,
                    suggest_interactive_signin: false,
                }
            }
            DisconnectCause::AuthDenied | DisconnectCause::TooManyAuthFailures => {
                self.state = MachineConnectionState::NeedsLogin;
                // Anti-fail2ban: never fast-retry auth failures.
                let delay = auth_backoff_delay(self.auth_failures);
                self.auth_failures = self.auth_failures.saturating_add(1);
                self.next_retry_at_ms = Some(now_ms.saturating_add(delay.as_millis() as u64));
                ReconnectDecision {
                    state: self.state,
                    cause,
                    next_retry_in: Some(delay),
                    fast_retry: false,
                    suggest_interactive_signin: true,
                }
            }
            DisconnectCause::ProtocolMismatch => {
                self.state = MachineConnectionState::NeedsUpdate;
                self.next_retry_at_ms = None;
                ReconnectDecision {
                    state: self.state,
                    cause,
                    next_retry_in: None,
                    fast_retry: false,
                    suggest_interactive_signin: false,
                }
            }
            DisconnectCause::HostKeyRejected => {
                self.state = MachineConnectionState::Unreachable;
                self.next_retry_at_ms = None;
                ReconnectDecision {
                    state: self.state,
                    cause,
                    next_retry_in: None,
                    fast_retry: false,
                    suggest_interactive_signin: false,
                }
            }
        }
    }

    /// Whether a scheduled automatic reconnect is due at `now_ms`.
    pub fn retry_due(&self, now_ms: u64) -> bool {
        self.next_retry_at_ms.is_some_and(|at| now_ms >= at)
    }

    /// Produces a UI/IPC-ready snapshot of this machine's connection state and
    /// remote posture badge (`"Remote · Ungated"` / `"Remote · Gated"`).
    pub fn snapshot(&self, now_ms: u64) -> MachineStatusSnapshot {
        MachineStatusSnapshot {
            machine_id: self.machine_id.clone(),
            state: self.state,
            posture: self.posture,
            posture_badge: self.posture.badge_label().to_string(),
            consecutive_network_failures: self.network_failures,
            consecutive_auth_failures: self.auth_failures,
            next_retry_after_ms: self.next_retry_at_ms.map(|at| at.saturating_sub(now_ms)),
            last_disconnect_cause: self.last_cause,
            total_rx_bytes: self.heartbeat.total_rx_bytes(),
        }
    }
}

/// Exponential backoff `250ms -> 500ms -> 1s -> 2s -> 4s -> 8s -> 16s -> 30s`.
pub fn network_backoff_delay(step: u32) -> Duration {
    let shift = step.min(10);
    let ms = (NETWORK_BACKOFF_INITIAL.as_millis() as u64).saturating_mul(1u64 << shift);
    Duration::from_millis(ms).min(NETWORK_BACKOFF_MAX)
}

/// Anti-fail2ban auth backoff `2m -> 5m -> 10m` (capped at `10m`).
pub fn auth_backoff_delay(step: u32) -> Duration {
    let idx = (step as usize).min(AUTH_BACKOFF_LADDER.len() - 1);
    AUTH_BACKOFF_LADDER[idx]
}

/// Multi-machine supervisor registry keyed by canonical machine ID (host-key
/// fingerprint or runner ID).
#[derive(Debug, Default, Clone)]
pub struct MachineSupervisorRegistry {
    machines: BTreeMap<String, MachineSupervisor>,
}

impl MachineSupervisorRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ensure_machine(
        &mut self,
        machine_id: &str,
        posture: RemotePosture,
        now_ms: u64,
    ) -> &mut MachineSupervisor {
        self.machines
            .entry(machine_id.to_string())
            .or_insert_with(|| MachineSupervisor::new(machine_id, posture, now_ms))
    }

    pub fn get(&self, machine_id: &str) -> Option<&MachineSupervisor> {
        self.machines.get(machine_id)
    }

    pub fn get_mut(&mut self, machine_id: &str) -> Option<&mut MachineSupervisor> {
        self.machines.get_mut(machine_id)
    }

    pub fn snapshot(&self, machine_id: &str, now_ms: u64) -> Option<MachineStatusSnapshot> {
        self.machines.get(machine_id).map(|s| s.snapshot(now_ms))
    }

    pub fn all_snapshots(&self, now_ms: u64) -> Vec<MachineStatusSnapshot> {
        self.machines.values().map(|s| s.snapshot(now_ms)).collect()
    }
}

// ---------------------------------------------------------------------------
// Interactive ControlMaster sign-in vs non-master background lines
// ---------------------------------------------------------------------------

/// Specification for an interactive user sign-in SSH command that establishes
/// a `ControlMaster` on a private `0700` control socket (`ControlPersist=600`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveSignInSpec {
    pub ssh_program: PathBuf,
    pub argv: Vec<String>,
    pub control_path_pattern: String,
    pub scrubbed_env: Vec<String>,
}

/// Builds the interactive `ControlMaster` sign-in helper command (`BatchMode=no`,
/// `ControlMaster=yes`, `ControlPersist=600`) after verifying that
/// `control_dir_base` yields a private `0700` directory short enough for
/// `sun_path`.
///
/// Only intended for explicit interactive sign-in tabs/prompts — NEVER call
/// this for background reconnect loops!
pub fn build_interactive_signin_command(
    ssh_program: &Path,
    destination: &str,
    control_dir_base: &Path,
    config_file: Option<&Path>,
    known_hosts_file: Option<&Path>,
) -> Result<InteractiveSignInSpec, TransportRefusal> {
    if !valid_ssh_destination(destination) {
        return Err(TransportRefusal::new(
            RefusalCode::InvalidConfig,
            "Invalid SSH destination for interactive sign-in.",
        ));
    }
    let verified_dir = control_dir_in(control_dir_base)
        .map_err(|why| TransportRefusal::new(RefusalCode::InvalidConfig, why))?;
    let control_path_pattern = format!("{}/%C", verified_dir.display());

    let mut argv: Vec<String> = Vec::new();
    if let Some(cfg) = config_file {
        argv.push("-F".into());
        argv.push(cfg.to_string_lossy().into_owned());
    }
    if let Some(kh) = known_hosts_file {
        argv.push("-o".into());
        argv.push(format_known_hosts_option(kh)?);
    }
    for opt in HARD_SSH_OPTIONS {
        argv.push("-o".into());
        argv.push(opt.into());
    }
    for opt in KEEPALIVE_SSH_OPTIONS {
        argv.push("-o".into());
        argv.push(opt.into());
    }
    for opt in [
        "BatchMode=no".to_string(),
        "ControlMaster=yes".to_string(),
        format!("ControlPath={control_path_pattern}"),
        format!("ControlPersist={INTERACTIVE_CONTROL_PERSIST_SECS}"),
    ] {
        argv.push("-o".into());
        argv.push(opt);
    }
    argv.push("-N".into());
    argv.push("--".into());
    argv.push(destination.to_string());

    Ok(InteractiveSignInSpec {
        ssh_program: ssh_program.to_path_buf(),
        argv,
        control_path_pattern,
        scrubbed_env: scrubbed_env_names_from(std::env::vars_os().map(|(k, _)| k)),
    })
}

/// Builds a background supervisor probe/reconnect argv that explicitly forces
/// `BatchMode=yes` and `ControlMaster=no` so background lines NEVER create a
/// `ControlMaster` socket (they may only reuse an existing `ControlPath` if
/// one is supplied, or connect cleanly without spawning a master).
pub fn build_background_line_argv(
    destination: &str,
    remote_command: &str,
    existing_control_dir: Option<&Path>,
    config_file: Option<&Path>,
    known_hosts_file: Option<&Path>,
) -> Result<Vec<String>, TransportRefusal> {
    if !valid_ssh_destination(destination) {
        return Err(TransportRefusal::new(
            RefusalCode::InvalidConfig,
            "Invalid SSH destination for background reconnect line.",
        ));
    }
    let mut argv: Vec<String> = Vec::new();
    if let Some(cfg) = config_file {
        argv.push("-F".into());
        argv.push(cfg.to_string_lossy().into_owned());
    }
    if let Some(kh) = known_hosts_file {
        argv.push("-o".into());
        argv.push(format_known_hosts_option(kh)?);
    }
    for opt in HARD_SSH_OPTIONS {
        argv.push("-o".into());
        argv.push(opt.into());
    }
    for opt in KEEPALIVE_SSH_OPTIONS {
        argv.push("-o".into());
        argv.push(opt.into());
    }
    argv.push("-o".into());
    argv.push("BatchMode=yes".into());
    // Hard invariant: background lines NEVER create a ControlMaster.
    argv.push("-o".into());
    argv.push("ControlMaster=no".into());
    if let Some(dir) = existing_control_dir {
        argv.push("-o".into());
        argv.push(format!("ControlPath={}/%C", dir.display()));
    }
    argv.push("-T".into());
    argv.push("--".into());
    argv.push(destination.to_string());
    argv.push(remote_command.to_string());
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_backoff_does_immediate_fast_retry_once_then_exponential_to_30s() {
        let mut sup = MachineSupervisor::new("m1", RemotePosture::Ungated, 1_000);
        sup.on_connected(1_000);
        assert_eq!(sup.state(), MachineConnectionState::Connected);

        let d0 = sup.on_disconnect(DisconnectCause::NetworkDrop, 2_000);
        assert_eq!(d0.state, MachineConnectionState::Unreachable);
        assert!(d0.fast_retry);
        assert_eq!(d0.next_retry_in, Some(Duration::ZERO));
        assert!(sup.retry_due(2_000));

        let expected_ms = [250, 500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000];
        let mut now = 2_000u64;
        for &ms in &expected_ms {
            let d = sup.on_disconnect(DisconnectCause::NetworkDrop, now);
            assert!(!d.fast_retry);
            assert_eq!(d.next_retry_in, Some(Duration::from_millis(ms)));
            now += ms;
        }

        // Reconnect resets fast retry and backoff ladder.
        sup.on_connected(now);
        let after = sup.on_disconnect(DisconnectCause::NetworkDrop, now + 100);
        assert!(after.fast_retry);
        assert_eq!(after.next_retry_in, Some(Duration::ZERO));
    }

    #[test]
    fn auth_failure_uses_anti_fail2ban_ladder_and_never_fast_retries() {
        let mut sup = MachineSupervisor::new("m2", RemotePosture::Ungated, 0);
        let d1 = sup.on_disconnect(DisconnectCause::AuthDenied, 10_000);
        assert_eq!(d1.state, MachineConnectionState::NeedsLogin);
        assert!(!d1.fast_retry);
        assert!(d1.suggest_interactive_signin);
        assert_eq!(d1.next_retry_in, Some(Duration::from_secs(120)));

        let d2 = sup.on_disconnect(DisconnectCause::TooManyAuthFailures, 130_000);
        assert_eq!(d2.state, MachineConnectionState::NeedsLogin);
        assert_eq!(d2.next_retry_in, Some(Duration::from_secs(300)));

        let d3 = sup.on_disconnect(DisconnectCause::AuthDenied, 430_000);
        assert_eq!(d3.next_retry_in, Some(Duration::from_secs(600)));

        let d4 = sup.on_disconnect(DisconnectCause::AuthDenied, 1_030_000);
        assert_eq!(d4.next_retry_in, Some(Duration::from_secs(600)));
    }

    #[test]
    fn protocol_mismatch_moves_to_needs_update_with_no_auto_retry() {
        let mut sup = MachineSupervisor::new("m3", RemotePosture::Ungated, 0);
        let d = sup.on_disconnect(DisconnectCause::ProtocolMismatch, 500);
        assert_eq!(d.state, MachineConnectionState::NeedsUpdate);
        assert_eq!(d.next_retry_in, None);
        assert!(!sup.retry_due(u64::MAX));
    }

    #[test]
    fn heartbeat_watchdog_detects_silent_line_and_triggers_reconnect() {
        let mut sup = MachineSupervisor::new("m4", RemotePosture::Ungated, 1_000);
        sup.on_connected(1_000);

        let (v, dec) = sup.poll_heartbeat(10_000);
        assert_eq!(v, HeartbeatVerdict::Healthy);
        assert!(dec.is_none());

        let (v, dec) = sup.poll_heartbeat(16_000);
        assert_eq!(v, HeartbeatVerdict::SendKeepalive);
        assert!(dec.is_none());

        sup.observe_rx_bytes(42, 20_000);
        let (v, dec) = sup.poll_heartbeat(30_000);
        assert_eq!(v, HeartbeatVerdict::Healthy);
        assert!(dec.is_none());

        sup.observe_rx_bytes(0, 75_000);
        let (v, dec) = sup.poll_heartbeat(80_000);
        assert_eq!(
            v,
            HeartbeatVerdict::SilentLineDead {
                silent_for_ms: 60_000
            }
        );
        let dec = dec.expect("dead line triggers reconnect decision");
        assert_eq!(dec.cause, DisconnectCause::SilentLineTimeout);
        assert_eq!(dec.state, MachineConnectionState::Unreachable);
        assert!(dec.fast_retry);
    }

    #[cfg(unix)]
    #[test]
    fn interactive_signin_uses_0700_control_master_while_background_never_does() {
        let base = tempfile::Builder::new()
            .prefix("gp")
            .tempdir_in("/tmp")
            .unwrap();
        let spec = build_interactive_signin_command(
            Path::new("/usr/bin/ssh"),
            "devbox",
            base.path(),
            None,
            None,
        )
        .unwrap();
        let has_opt =
            |argv: &[String], opt: &str| argv.windows(2).any(|w| w[0] == "-o" && w[1] == opt);
        assert!(has_opt(&spec.argv, "BatchMode=no"));
        assert!(has_opt(&spec.argv, "ControlMaster=yes"));
        assert!(has_opt(&spec.argv, "ControlPersist=600"));
        assert!(has_opt(&spec.argv, "StrictHostKeyChecking=yes"));
        assert!(spec.argv.contains(&"-N".to_string()));

        let bg =
            build_background_line_argv("devbox", "'true'", Some(base.path()), None, None).unwrap();
        assert!(has_opt(&bg, "BatchMode=yes"));
        assert!(has_opt(&bg, "ControlMaster=no"));
        assert!(!has_opt(&bg, "ControlMaster=yes"));
        assert!(!has_opt(&bg, "ControlMaster=auto"));
        assert!(!bg.iter().any(|a| a.starts_with("ControlPersist=")));
    }

    #[test]
    fn classify_disconnect_distinguishes_auth_hostkey_protocol_and_network() {
        assert_eq!(
            classify_disconnect("user@h: Permission denied (publickey).", Some(255)),
            DisconnectCause::AuthDenied
        );
        assert_eq!(
            classify_disconnect(
                "Received disconnect: Too many authentication failures",
                Some(255)
            ),
            DisconnectCause::TooManyAuthFailures
        );
        assert_eq!(
            classify_disconnect("Host key verification failed.", Some(255)),
            DisconnectCause::HostKeyRejected
        );
        assert_eq!(
            classify_disconnect("incompatible waylode-ptyd version 1", Some(1)),
            DisconnectCause::ProtocolMismatch
        );
        assert_eq!(
            classify_disconnect("ssh: connect to host x: Connection timed out", Some(255)),
            DisconnectCause::NetworkDrop
        );
    }

    #[test]
    fn registry_exposes_remote_ungated_badge_snapshot() {
        let mut reg = MachineSupervisorRegistry::new();
        reg.ensure_machine("SHA256:abc", RemotePosture::Ungated, 100);
        let snap = reg.snapshot("SHA256:abc", 100).unwrap();
        assert_eq!(snap.posture, RemotePosture::Ungated);
        assert_eq!(snap.posture_badge, "Remote · Ungated");
        assert_eq!(snap.state, MachineConnectionState::Connecting);
    }
}
