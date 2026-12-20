// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Direct Rust command & event bridge for Stage 2 of the GPUI migration.
//!
//! Covers the **Diagnostics, Health & Platform** command family (12 commands)
//! plus two typed event channels (`gitpulse-accessibility-display` and
//! `host-load-pulse`), matching the exact wire shapes verified by
//! `scripts/check-coverage-types.mjs`.
//!
//! Design goals:
//! - Rust callers and GPUI views invoke [`DirectBridge::dispatch`] directly with
//!   strongly typed [`BridgeCommand`] / [`BridgeResponse`] enums — zero Tauri
//!   `generate_handler![]` macro expansion and zero JSON round-trip.
//! - The hosted Svelte frontend communicates over `wry`'s IPC handler via
//!   [`DirectBridge::dispatch_wry_ipc`] and receives typed events pushed via
//!   [`format_event_push_script`], surfaced through `window.__WAYLODE_GPUI_BRIDGE__`.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum lines retained in the in-memory diagnostic ring buffer.
pub const MAX_RING_LINES: usize = 2_000;
/// Default tail length when the caller omits `maxLines`.
pub const DEFAULT_TAIL_LINES: usize = 200;
/// Maximum forwarded frontend log entries accepted per call (matches `MAX_FORWARD_BATCH`).
pub const MAX_FORWARD_BATCH: usize = 50;
/// Retained log window in days (matches `LOG_RETENTION_DAYS`).
pub const LOG_RETENTION_DAYS: u32 = 7;

/// Event channel emitted when the system Reduce Transparency setting changes.
pub const ACCESSIBILITY_EVENT: &str = "gitpulse-accessibility-display";
/// Event channel emitted on each host-load sampler tick.
pub const HOST_LOAD_PULSE_EVENT: &str = "host-load-pulse";

/// The 12 Diagnostics, Health & Platform commands handled by this Stage 2 bridge.
pub const BRIDGED_COMMANDS: &[&str] = &[
    "cmd_host_platform",
    "cmd_get_accessibility_display",
    "cmd_diagnostic_log_tail",
    "cmd_diagnostic_persisted_log",
    "cmd_diagnostic_log_files",
    "cmd_diagnostic_log_forward",
    "cmd_diagnostic_set_detailed",
    "cmd_degraded_subsystems",
    "cmd_daemon_status",
    "cmd_crash_safe_mode_status",
    "cmd_idle_memory_settings",
    "cmd_idle_memory_settings_save",
];

/// The typed event channels bridged by this Stage 2 shell.
pub const BRIDGED_EVENTS: &[&str] = &[ACCESSIBILITY_EVENT, HOST_LOAD_PULSE_EVENT];

/// Mirrors `HostPlatform` in `src-tauri/src/host_platform.rs` and `src/lib/platform.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPlatform {
    pub os: String,
    pub dock_hiding: bool,
    pub browser_sessions: bool,
    pub native_material: bool,
    pub liquid_glass: bool,
    pub high_refresh: bool,
}

impl HostPlatform {
    /// Detects compile-time host platform capabilities for the GPUI shell binary.
    #[must_use]
    pub fn detect() -> Self {
        let is_macos = cfg!(target_os = "macos");
        Self {
            os: std::env::consts::OS.to_owned(),
            dock_hiding: is_macos,
            browser_sessions: is_macos,
            native_material: is_macos,
            liquid_glass: is_macos,
            high_refresh: is_macos,
        }
    }
}

/// Mirrors `Transparency` in `src-tauri/src/desktop/accessibility.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transparency {
    Reduced,
    Standard,
    Unknown,
}

/// Mirrors `AccessibilityDisplay` in `src-tauri/src/desktop/accessibility.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilityDisplay {
    pub reduce_transparency: Transparency,
    pub reason: Option<String>,
    pub seq: u64,
}

/// Mirrors `PersistedLog` in `src-tauri/src/logging.rs` and `src/lib/diagnostics/types.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedLog {
    pub path: String,
    pub lines: Vec<String>,
    pub degraded: Option<String>,
}

/// Mirrors `LogFileInfo` in `src-tauri/src/logging/retention.rs` and `src/lib/diagnostics/logFiles.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogFileInfo {
    pub name: String,
    pub path: String,
    pub bytes: u64,
    pub modified_utc: String,
    pub live: bool,
}

/// Mirrors `LogPruneSummary` in `src-tauri/src/logging/retention.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogPruneSummary {
    pub at_utc: String,
    pub removed_files: u64,
    pub removed_bytes: u64,
    pub errors: Vec<String>,
}

/// Mirrors `LogFilesReport` in `src-tauri/src/logging/retention.rs` and `src/lib/diagnostics/logFiles.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogFilesReport {
    pub dir: String,
    pub dir_display: String,
    pub home_dir: String,
    pub retention_days: u32,
    pub max_total_bytes: u64,
    pub total_bytes: u64,
    pub files: Vec<LogFileInfo>,
    pub oldest_retained_utc: Option<String>,
    pub capped_short: bool,
    pub detailed: bool,
    pub last_prune: Option<LogPruneSummary>,
    pub degraded: Option<String>,
}

/// Mirrors `FrontendLogEntry` in `src-tauri/src/logging/forward.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontendLogEntry {
    pub level: String,
    pub source: String,
    pub message: String,
    pub at_ms: u64,
}

/// Mirrors `ForwardOutcome` in `src-tauri/src/logging/forward.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardOutcome {
    pub accepted: u64,
    pub dropped: u64,
}

/// Mirrors `Degraded` in `src-tauri/src/supervisor.rs` and `src/lib/diagnostics/types.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Degraded {
    pub subsystem: String,
    pub reason: String,
    pub since_unix: u64,
    pub panics: u64,
    pub stopped: bool,
}

/// Mirrors `DaemonStatus` in `src-tauri/src/daemon_lock.rs` and `src/lib/diagnostics/types.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub version: Option<String>,
    pub app_version: String,
    pub mismatch: bool,
    pub error: Option<String>,
}

/// Mirrors `SafeModeStatus` in `src-tauri/src/logging/crash.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafeModeStatus {
    pub active: bool,
    pub reason: Option<String>,
}

/// Mirrors `IdleMemoryMode` in `src-tauri/src/tool_config.rs`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleMemoryMode {
    Off,
    #[default]
    Balanced,
    Aggressive,
}

/// Mirrors `IdleMemorySettings` in `src-tauri/src/tool_config.rs`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleMemorySettings {
    #[serde(default)]
    pub mode: IdleMemoryMode,
}

/// Compact typed payload for the `host-load-pulse` event channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostLoadPulseEvent {
    pub state: String,
    pub pressure: String,
    pub level: Option<String>,
    pub age_ms: Option<u64>,
    pub enabled: bool,
    pub compressor_thrash: bool,
    pub cpu_pct: Option<f64>,
    pub mem_used_bytes: Option<u64>,
    pub mem_total_bytes: Option<u64>,
    pub seq: u64,
}

/// Strongly typed command enum dispatched directly in Rust without Tauri's
/// `generate_handler![]` macro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeCommand {
    HostPlatform,
    GetAccessibilityDisplay,
    DiagnosticLogTail { max_lines: Option<usize> },
    DiagnosticPersistedLog { max_lines: Option<usize> },
    DiagnosticLogFiles,
    DiagnosticLogForward { entries: Vec<FrontendLogEntry> },
    DiagnosticSetDetailed { enabled: bool },
    DegradedSubsystems,
    DaemonStatus,
    CrashSafeModeStatus,
    IdleMemorySettings,
    IdleMemorySettingsSave { settings: IdleMemorySettings },
}

/// Strongly typed response enum returned by [`DirectBridge::dispatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BridgeResponse {
    HostPlatform(HostPlatform),
    AccessibilityDisplay(AccessibilityDisplay),
    LogTail(Vec<String>),
    PersistedLog(PersistedLog),
    LogFiles(LogFilesReport),
    ForwardOutcome(ForwardOutcome),
    DetailedLogging(bool),
    DegradedSubsystems(Vec<Degraded>),
    DaemonStatus(DaemonStatus),
    SafeModeStatus(SafeModeStatus),
    IdleMemorySettings(IdleMemorySettings),
}

/// Typed events pushed from Rust to the hosted webview or native GPUI subscribers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BridgeEvent {
    AccessibilityDisplayChanged(AccessibilityDisplay),
    HostLoadPulse(HostLoadPulseEvent),
}

impl BridgeEvent {
    /// Returns the wire event channel name matching the frontend listeners.
    #[must_use]
    pub const fn channel(&self) -> &'static str {
        match self {
            Self::AccessibilityDisplayChanged(_) => ACCESSIBILITY_EVENT,
            Self::HostLoadPulse(_) => HOST_LOAD_PULSE_EVENT,
        }
    }

    /// Serializes only the event payload for delivery into the webview.
    pub fn payload_json(&self) -> Result<String, serde_json::Error> {
        match self {
            Self::AccessibilityDisplayChanged(payload) => serde_json::to_string(payload),
            Self::HostLoadPulse(payload) => serde_json::to_string(payload),
        }
    }
}

/// Structured error returned by the direct bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeError {
    pub kind: &'static str,
    pub message: String,
}

impl BridgeError {
    #[must_use]
    pub fn unknown_command(cmd: &str) -> Self {
        Self {
            kind: "unclassified",
            message: format!("command `{cmd}` is not registered in the Stage 2 GPUI bridge"),
        }
    }

    #[must_use]
    pub fn invalid_args(cmd: &str, detail: impl Into<String>) -> Self {
        Self {
            kind: "unclassified",
            message: format!("invalid arguments for `{cmd}`: {}", detail.into()),
        }
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for BridgeError {}

/// Subscriber callback invoked synchronously on typed event publication.
pub type EventListener = Arc<dyn Fn(&BridgeEvent) + Send + Sync>;

struct BridgeState {
    ring: VecDeque<String>,
    detailed_logging: bool,
    degraded: Vec<Degraded>,
    safe_mode: SafeModeStatus,
    idle_memory: IdleMemorySettings,
    accessibility: Transparency,
    log_dir: String,
    home_dir: String,
    listeners: Vec<(u64, EventListener)>,
    dispatched_events: u64,
}

impl Default for BridgeState {
    fn default() -> Self {
        Self {
            ring: VecDeque::with_capacity(256),
            detailed_logging: false,
            degraded: Vec::new(),
            safe_mode: SafeModeStatus {
                active: false,
                reason: None,
            },
            idle_memory: IdleMemorySettings::default(),
            accessibility: Transparency::Standard,
            log_dir: String::new(),
            home_dir: std::env::var("HOME").unwrap_or_default(),
            listeners: Vec::new(),
            dispatched_events: 0,
        }
    }
}

/// In-process direct Rust command and event bridge.
///
/// Cloneable (`Arc`-backed) so both GPUI views and `wry`'s IPC callback share
/// the exact same backend state with zero JSON intermediary on native paths.
#[derive(Clone)]
pub struct DirectBridge {
    state: Arc<Mutex<BridgeState>>,
    seq: Arc<AtomicU64>,
    next_listener_id: Arc<AtomicU64>,
    app_version: &'static str,
}

impl Default for DirectBridge {
    fn default() -> Self {
        Self::new(env!("CARGO_PKG_VERSION"))
    }
}

impl DirectBridge {
    /// Creates a new bridge tagged with `app_version`.
    #[must_use]
    pub fn new(app_version: &'static str) -> Self {
        Self {
            state: Arc::new(Mutex::new(BridgeState::default())),
            seq: Arc::new(AtomicU64::new(1)),
            next_listener_id: Arc::new(AtomicU64::new(1)),
            app_version,
        }
    }

    /// Dispatches a typed [`BridgeCommand`] directly in Rust without JSON
    /// serialization or Tauri's `generate_handler![]` runtime.
    pub fn dispatch(&self, command: BridgeCommand) -> Result<BridgeResponse, BridgeError> {
        match command {
            BridgeCommand::HostPlatform => Ok(BridgeResponse::HostPlatform(HostPlatform::detect())),
            BridgeCommand::GetAccessibilityDisplay => {
                let state = self.lock_state();
                let seq = self.seq.fetch_add(1, Ordering::Relaxed);
                Ok(BridgeResponse::AccessibilityDisplay(AccessibilityDisplay {
                    reduce_transparency: state.accessibility,
                    reason: None,
                    seq,
                }))
            }
            BridgeCommand::DiagnosticLogTail { max_lines } => {
                let limit = max_lines.unwrap_or(DEFAULT_TAIL_LINES);
                let state = self.lock_state();
                let skip = state.ring.len().saturating_sub(limit);
                let lines = state.ring.iter().skip(skip).cloned().collect();
                Ok(BridgeResponse::LogTail(lines))
            }
            BridgeCommand::DiagnosticPersistedLog { max_lines } => {
                let limit = max_lines.unwrap_or(DEFAULT_TAIL_LINES);
                let state = self.lock_state();
                let skip = state.ring.len().saturating_sub(limit);
                let lines = state.ring.iter().skip(skip).cloned().collect();
                let path = if state.log_dir.is_empty() {
                    String::new()
                } else {
                    format!("{}/waylode-gpui-shell.log", state.log_dir)
                };
                Ok(BridgeResponse::PersistedLog(PersistedLog {
                    path,
                    lines,
                    degraded: None,
                }))
            }
            BridgeCommand::DiagnosticLogFiles => {
                let state = self.lock_state();
                let dir_display = if state.log_dir.is_empty() {
                    String::new()
                } else if !state.home_dir.is_empty() && state.log_dir.starts_with(&state.home_dir) {
                    format!("~{}", &state.log_dir[state.home_dir.len()..])
                } else {
                    state.log_dir.clone()
                };
                Ok(BridgeResponse::LogFiles(LogFilesReport {
                    dir: state.log_dir.clone(),
                    dir_display,
                    home_dir: state.home_dir.clone(),
                    retention_days: LOG_RETENTION_DAYS,
                    max_total_bytes: 25 * 1024 * 1024,
                    total_bytes: 0,
                    files: Vec::new(),
                    oldest_retained_utc: None,
                    capped_short: false,
                    detailed: state.detailed_logging,
                    last_prune: None,
                    degraded: None,
                }))
            }
            BridgeCommand::DiagnosticLogForward { entries } => {
                let mut state = self.lock_state();
                let mut accepted = 0_u64;
                let mut dropped = 0_u64;
                for entry in entries {
                    if accepted as usize >= MAX_FORWARD_BATCH {
                        dropped += 1;
                        continue;
                    }
                    let line = format!(
                        "[{}] frontend:{}: {}",
                        entry.level.to_ascii_uppercase(),
                        entry.source,
                        sanitize_log_line(&entry.message)
                    );
                    if state.ring.len() >= MAX_RING_LINES {
                        state.ring.pop_front();
                    }
                    state.ring.push_back(line);
                    accepted += 1;
                }
                Ok(BridgeResponse::ForwardOutcome(ForwardOutcome {
                    accepted,
                    dropped,
                }))
            }
            BridgeCommand::DiagnosticSetDetailed { enabled } => {
                let mut state = self.lock_state();
                state.detailed_logging = enabled;
                Ok(BridgeResponse::DetailedLogging(state.detailed_logging))
            }
            BridgeCommand::DegradedSubsystems => {
                let state = self.lock_state();
                Ok(BridgeResponse::DegradedSubsystems(state.degraded.clone()))
            }
            BridgeCommand::DaemonStatus => Ok(BridgeResponse::DaemonStatus(DaemonStatus {
                running: false,
                pid: None,
                version: None,
                app_version: self.app_version.to_owned(),
                mismatch: false,
                error: None,
            })),
            BridgeCommand::CrashSafeModeStatus => {
                let state = self.lock_state();
                Ok(BridgeResponse::SafeModeStatus(state.safe_mode.clone()))
            }
            BridgeCommand::IdleMemorySettings => {
                let state = self.lock_state();
                Ok(BridgeResponse::IdleMemorySettings(state.idle_memory))
            }
            BridgeCommand::IdleMemorySettingsSave { settings } => {
                let mut state = self.lock_state();
                state.idle_memory = settings;
                Ok(BridgeResponse::IdleMemorySettings(state.idle_memory))
            }
        }
    }

    /// Registers a typed event subscriber and returns its subscription id.
    pub fn subscribe(&self, listener: EventListener) -> u64 {
        let id = self.next_listener_id.fetch_add(1, Ordering::Relaxed);
        let mut state = self.lock_state();
        state.listeners.push((id, listener));
        id
    }

    /// Unregisters a previously subscribed event listener.
    pub fn unsubscribe(&self, id: u64) -> bool {
        let mut state = self.lock_state();
        let before = state.listeners.len();
        state.listeners.retain(|(existing, _)| *existing != id);
        state.listeners.len() < before
    }

    /// Pushes a typed [`BridgeEvent`] to all registered subscribers directly in
    /// Rust without JSON framing.
    pub fn emit(&self, event: &BridgeEvent) -> usize {
        let listeners: Vec<EventListener> = {
            let mut state = self.lock_state();
            state.dispatched_events += 1;
            if let BridgeEvent::AccessibilityDisplayChanged(display) = event {
                state.accessibility = display.reduce_transparency;
            }
            state
                .listeners
                .iter()
                .map(|(_, cb)| Arc::clone(cb))
                .collect()
        };
        for listener in &listeners {
            listener(event);
        }
        listeners.len()
    }

    /// Records a degraded subsystem entry (used by tests and shell supervision).
    pub fn record_degraded(&self, degraded: Degraded) {
        let mut state = self.lock_state();
        state.degraded.push(degraded);
    }

    /// Total events emitted over the lifetime of this bridge instance.
    #[must_use]
    pub fn emitted_event_count(&self) -> u64 {
        self.lock_state().dispatched_events
    }

    /// Handles a `wry` webview IPC request envelope (`{ id, cmd, args }`) and
    /// returns the response envelope (`{ id, ok, data | error }`) as JSON.
    #[must_use]
    pub fn dispatch_wry_ipc(&self, raw_request: &str) -> String {
        #[derive(Deserialize)]
        struct WryIpcRequest {
            id: u64,
            cmd: String,
            #[serde(default)]
            args: serde_json::Value,
        }

        #[derive(Serialize)]
        struct WryIpcOk {
            id: u64,
            ok: bool,
            data: BridgeResponse,
        }

        #[derive(Serialize)]
        struct WryIpcErr {
            id: u64,
            ok: bool,
            error: BridgeError,
        }

        let req: WryIpcRequest = match serde_json::from_str(raw_request) {
            Ok(parsed) => parsed,
            Err(err) => {
                let envelope = WryIpcErr {
                    id: 0,
                    ok: false,
                    error: BridgeError::invalid_args("<envelope>", err.to_string()),
                };
                return serde_json::to_string(&envelope).unwrap_or_else(|_| {
                    r#"{"id":0,"ok":false,"error":{"kind":"unclassified","message":"serialization error"}}"#
                        .to_owned()
                });
            }
        };

        match parse_command(&req.cmd, req.args).and_then(|command| self.dispatch(command)) {
            Ok(data) => serde_json::to_string(&WryIpcOk {
                id: req.id,
                ok: true,
                data,
            })
            .unwrap_or_else(|_| {
                format!(
                    r#"{{"id":{},"ok":false,"error":{{"kind":"unclassified","message":"response serialization error"}}}}"#,
                    req.id
                )
            }),
            Err(error) => serde_json::to_string(&WryIpcErr {
                id: req.id,
                ok: false,
                error,
            })
            .unwrap_or_else(|_| {
                format!(
                    r#"{{"id":{},"ok":false,"error":{{"kind":"unclassified","message":"error serialization error"}}}}"#,
                    req.id
                )
            }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, BridgeState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Parses a wire command name + JSON arguments into a strongly typed [`BridgeCommand`].
pub fn parse_command(cmd: &str, args: serde_json::Value) -> Result<BridgeCommand, BridgeError> {
    match cmd {
        "cmd_host_platform" => Ok(BridgeCommand::HostPlatform),
        "cmd_get_accessibility_display" => Ok(BridgeCommand::GetAccessibilityDisplay),
        "cmd_diagnostic_log_tail" => {
            #[derive(Deserialize, Default)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                max_lines: Option<usize>,
            }
            let parsed: Args = if args.is_null() {
                Args::default()
            } else {
                serde_json::from_value(args)
                    .map_err(|err| BridgeError::invalid_args(cmd, err.to_string()))?
            };
            Ok(BridgeCommand::DiagnosticLogTail {
                max_lines: parsed.max_lines,
            })
        }
        "cmd_diagnostic_persisted_log" => {
            #[derive(Deserialize, Default)]
            #[serde(rename_all = "camelCase")]
            struct Args {
                max_lines: Option<usize>,
            }
            let parsed: Args = if args.is_null() {
                Args::default()
            } else {
                serde_json::from_value(args)
                    .map_err(|err| BridgeError::invalid_args(cmd, err.to_string()))?
            };
            Ok(BridgeCommand::DiagnosticPersistedLog {
                max_lines: parsed.max_lines,
            })
        }
        "cmd_diagnostic_log_files" => Ok(BridgeCommand::DiagnosticLogFiles),
        "cmd_diagnostic_log_forward" => {
            #[derive(Deserialize)]
            struct Args {
                entries: Vec<FrontendLogEntry>,
            }
            let parsed: Args = serde_json::from_value(args)
                .map_err(|err| BridgeError::invalid_args(cmd, err.to_string()))?;
            Ok(BridgeCommand::DiagnosticLogForward {
                entries: parsed.entries,
            })
        }
        "cmd_diagnostic_set_detailed" => {
            #[derive(Deserialize)]
            struct Args {
                enabled: bool,
            }
            let parsed: Args = serde_json::from_value(args)
                .map_err(|err| BridgeError::invalid_args(cmd, err.to_string()))?;
            Ok(BridgeCommand::DiagnosticSetDetailed {
                enabled: parsed.enabled,
            })
        }
        "cmd_degraded_subsystems" => Ok(BridgeCommand::DegradedSubsystems),
        "cmd_daemon_status" => Ok(BridgeCommand::DaemonStatus),
        "cmd_crash_safe_mode_status" => Ok(BridgeCommand::CrashSafeModeStatus),
        "cmd_idle_memory_settings" => Ok(BridgeCommand::IdleMemorySettings),
        "cmd_idle_memory_settings_save" => {
            #[derive(Deserialize)]
            struct Args {
                settings: IdleMemorySettings,
            }
            let parsed: Args = serde_json::from_value(args)
                .map_err(|err| BridgeError::invalid_args(cmd, err.to_string()))?;
            Ok(BridgeCommand::IdleMemorySettingsSave {
                settings: parsed.settings,
            })
        }
        other => Err(BridgeError::unknown_command(other)),
    }
}

/// Formats the JavaScript call evaluated on the `wry` webview using an
/// already-serialized JSON event payload so callers do not serialize the
/// payload twice.
pub fn format_event_push_script_from_json(
    channel: &str,
    payload_json: &str,
) -> Result<String, serde_json::Error> {
    let channel = serde_json::to_string(channel)?;
    Ok(format!(
        "window.__WAYLODE_GPUI_BRIDGE__&&window.__WAYLODE_GPUI_BRIDGE__.__emit({channel},{payload_json});"
    ))
}

/// Formats the JavaScript call evaluated on the `wry` webview to deliver a typed
/// [`BridgeEvent`] to `window.__WAYLODE_GPUI_BRIDGE__.__emit`.
pub fn format_event_push_script(event: &BridgeEvent) -> Result<String, serde_json::Error> {
    let payload = event.payload_json()?;
    format_event_push_script_from_json(event.channel(), &payload)
}

/// Formats the JavaScript call evaluated on the `wry` webview to settle a
/// pending `window.__WAYLODE_GPUI_BRIDGE__.dispatch` promise with the JSON
/// envelope returned by [`DirectBridge::dispatch_wry_ipc`].
///
/// Validates that `reply_json` is syntactically valid JSON before embedding it
/// so malformed payloads are rejected rather than evaluated as arbitrary script.
pub fn format_ipc_reply_script(reply_json: &str) -> Result<String, serde_json::Error> {
    let _ = serde_json::from_str::<serde::de::IgnoredAny>(reply_json)?;
    Ok(format!(
        "window.__WAYLODE_GPUI_BRIDGE__&&window.__WAYLODE_GPUI_BRIDGE__.__resolve({reply_json});"
    ))
}

/// Initialization script injected into the `wry` webview before the Svelte bundle
/// loads. Exposes `window.__WAYLODE_GPUI_BRIDGE__` so `src/lib/ipc/gpuiBridge.ts`
/// transparently routes bridged commands and events without Tauri globals.
#[must_use]
pub fn init_script() -> String {
    let commands_json =
        serde_json::to_string(BRIDGED_COMMANDS).expect("static command list serializes");
    let events_json = serde_json::to_string(BRIDGED_EVENTS).expect("static event list serializes");
    format!(
        r#"(function(){{
  if (window.__WAYLODE_GPUI_BRIDGE__) return;
  let nextId = 1;
  const pending = new Map();
  const listeners = new Map();
  const commands = new Set({commands_json});
  const events = new Set({events_json});
  window.__WAYLODE_GPUI_BRIDGE__ = {{
    version: "stage2-v1",
    commands: Array.from(commands),
    events: Array.from(events),
    supportsCommand(cmd) {{ return commands.has(cmd); }},
    supportsEvent(event) {{ return events.has(event); }},
    dispatch(cmd, args) {{
      return new Promise((resolve, reject) => {{
        const id = nextId++;
        pending.set(id, {{ resolve, reject }});
        if (!window.ipc || typeof window.ipc.postMessage !== "function") {{
          pending.delete(id);
          reject({{ kind: "unclassified", message: "wry IPC transport unavailable" }});
          return;
        }}
        window.ipc.postMessage(JSON.stringify({{ id, cmd, args: args ?? null }}));
      }});
    }},
    listen(event, handler) {{
      let set = listeners.get(event);
      if (!set) {{ set = new Set(); listeners.set(event, set); }}
      set.add(handler);
      return Promise.resolve(() => {{
        const current = listeners.get(event);
        if (current) {{
          current.delete(handler);
          if (current.size === 0) listeners.delete(event);
        }}
      }});
    }},
    __resolve(envelope) {{
      const entry = pending.get(envelope.id);
      if (!entry) return;
      pending.delete(envelope.id);
      if (envelope.ok) entry.resolve(envelope.data);
      else entry.reject(envelope.error);
    }},
    __emit(event, payload) {{
      const set = listeners.get(event);
      if (!set) return;
      for (const handler of Array.from(set)) {{
        try {{ handler({{ event, payload }}); }} catch (_) {{}}
      }}
    }}
  }};
}})();"#
    )
}

fn sanitize_log_line(input: &str) -> String {
    input
        .chars()
        .filter(|ch| !ch.is_control() || *ch == ' ')
        .take(512)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn dispatches_all_twelve_diagnostics_and_platform_commands() {
        let bridge = DirectBridge::default();

        let platform = bridge
            .dispatch(BridgeCommand::HostPlatform)
            .expect("host platform");
        assert!(
            matches!(platform, BridgeResponse::HostPlatform(p) if p.os == std::env::consts::OS)
        );

        let a11y = bridge
            .dispatch(BridgeCommand::GetAccessibilityDisplay)
            .expect("accessibility");
        assert!(matches!(
            a11y,
            BridgeResponse::AccessibilityDisplay(AccessibilityDisplay {
                reduce_transparency: Transparency::Standard,
                seq: 1,
                ..
            })
        ));

        let detailed = bridge
            .dispatch(BridgeCommand::DiagnosticSetDetailed { enabled: true })
            .expect("set detailed");
        assert_eq!(detailed, BridgeResponse::DetailedLogging(true));

        let forward = bridge
            .dispatch(BridgeCommand::DiagnosticLogForward {
                entries: vec![FrontendLogEntry {
                    level: "info".to_owned(),
                    source: "ui".to_owned(),
                    message: "gpui shell booted".to_owned(),
                    at_ms: 1_700_000_000_000,
                }],
            })
            .expect("forward logs");
        assert_eq!(
            forward,
            BridgeResponse::ForwardOutcome(ForwardOutcome {
                accepted: 1,
                dropped: 0,
            })
        );

        let tail = bridge
            .dispatch(BridgeCommand::DiagnosticLogTail {
                max_lines: Some(10),
            })
            .expect("log tail");
        match tail {
            BridgeResponse::LogTail(lines) => {
                assert_eq!(lines.len(), 1);
                assert!(lines[0].contains("gpui shell booted"));
            }
            other => panic!("unexpected response: {other:?}"),
        }

        let persisted = bridge
            .dispatch(BridgeCommand::DiagnosticPersistedLog { max_lines: Some(5) })
            .expect("persisted log");
        assert!(matches!(persisted, BridgeResponse::PersistedLog(p) if p.lines.len() == 1));

        let files = bridge
            .dispatch(BridgeCommand::DiagnosticLogFiles)
            .expect("log files");
        assert!(
            matches!(files, BridgeResponse::LogFiles(f) if f.detailed && f.retention_days == 7)
        );

        let degraded = bridge
            .dispatch(BridgeCommand::DegradedSubsystems)
            .expect("degraded");
        assert_eq!(degraded, BridgeResponse::DegradedSubsystems(Vec::new()));

        let daemon = bridge
            .dispatch(BridgeCommand::DaemonStatus)
            .expect("daemon");
        assert!(matches!(daemon, BridgeResponse::DaemonStatus(d) if !d.running && !d.mismatch));

        let safe_mode = bridge
            .dispatch(BridgeCommand::CrashSafeModeStatus)
            .expect("safe mode");
        assert_eq!(
            safe_mode,
            BridgeResponse::SafeModeStatus(SafeModeStatus {
                active: false,
                reason: None,
            })
        );

        let idle_before = bridge
            .dispatch(BridgeCommand::IdleMemorySettings)
            .expect("idle settings");
        assert_eq!(
            idle_before,
            BridgeResponse::IdleMemorySettings(IdleMemorySettings {
                mode: IdleMemoryMode::Balanced,
            })
        );

        let idle_after = bridge
            .dispatch(BridgeCommand::IdleMemorySettingsSave {
                settings: IdleMemorySettings {
                    mode: IdleMemoryMode::Aggressive,
                },
            })
            .expect("save idle settings");
        assert_eq!(
            idle_after,
            BridgeResponse::IdleMemorySettings(IdleMemorySettings {
                mode: IdleMemoryMode::Aggressive,
            })
        );
    }

    #[test]
    fn emits_typed_events_and_formats_webview_push_script() {
        let bridge = DirectBridge::default();
        let seen = Arc::new(AtomicUsize::new(0));
        let seen_clone = Arc::clone(&seen);
        let sub_id = bridge.subscribe(Arc::new(move |event| {
            if matches!(event, BridgeEvent::HostLoadPulse(_)) {
                seen_clone.fetch_add(1, Ordering::Relaxed);
            }
        }));

        let pulse = BridgeEvent::HostLoadPulse(HostLoadPulseEvent {
            state: "fresh".to_owned(),
            pressure: "normal".to_owned(),
            level: Some("normal".to_owned()),
            age_ms: Some(12),
            enabled: true,
            compressor_thrash: false,
            cpu_pct: Some(14.5),
            mem_used_bytes: Some(4_000_000_000),
            mem_total_bytes: Some(16_000_000_000),
            seq: 1,
        });
        assert_eq!(bridge.emit(&pulse), 1);
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        assert_eq!(bridge.emitted_event_count(), 1);

        let script = format_event_push_script(&pulse).expect("push script");
        assert!(script.contains("window.__WAYLODE_GPUI_BRIDGE__.__emit(\"host-load-pulse\""));

        assert!(bridge.unsubscribe(sub_id));
        assert_eq!(bridge.emit(&pulse), 0);
    }

    #[test]
    fn wry_ipc_round_trip_and_unknown_command_error() {
        let bridge = DirectBridge::default();
        let ok_reply = bridge.dispatch_wry_ipc(r#"{"id":7,"cmd":"cmd_host_platform","args":null}"#);
        let parsed: serde_json::Value = serde_json::from_str(&ok_reply).expect("valid json");
        assert_eq!(parsed["id"], 7);
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["data"]["os"], std::env::consts::OS);

        let err_reply = bridge.dispatch_wry_ipc(r#"{"id":8,"cmd":"cmd_unknown_foo","args":{}}"#);
        let err_parsed: serde_json::Value = serde_json::from_str(&err_reply).expect("valid json");
        assert_eq!(err_parsed["id"], 8);
        assert_eq!(err_parsed["ok"], false);
        assert_eq!(err_parsed["error"]["kind"], "unclassified");
    }

    #[test]
    fn init_script_advertises_all_bridged_commands_and_events() {
        let script = init_script();
        for cmd in BRIDGED_COMMANDS {
            assert!(script.contains(cmd), "init_script missing command {cmd}");
        }
        for event in BRIDGED_EVENTS {
            assert!(script.contains(event), "init_script missing event {event}");
        }
    }

    #[test]
    fn formats_ipc_reply_script_for_ok_and_error_envelopes_and_rejects_malformed_json() {
        let bridge = DirectBridge::default();
        let ok_reply =
            bridge.dispatch_wry_ipc(r#"{"id":11,"cmd":"cmd_host_platform","args":null}"#);
        let ok_script = format_ipc_reply_script(&ok_reply).expect("valid ok reply script");
        assert_eq!(
            ok_script,
            format!(
                "window.__WAYLODE_GPUI_BRIDGE__&&window.__WAYLODE_GPUI_BRIDGE__.__resolve({ok_reply});"
            )
        );

        let err_reply = bridge.dispatch_wry_ipc(r#"{"id":12,"cmd":"cmd_unknown","args":{}}"#);
        let err_script = format_ipc_reply_script(&err_reply).expect("valid err reply script");
        assert!(err_script.starts_with(
            "window.__WAYLODE_GPUI_BRIDGE__&&window.__WAYLODE_GPUI_BRIDGE__.__resolve("
        ));
        assert!(err_script.contains(r#""id":12"#));
        assert!(err_script.contains(r#""ok":false"#));

        let malformed_err = format_ipc_reply_script("{not-json");
        assert!(
            malformed_err.is_err(),
            "malformed JSON must be rejected before script formatting"
        );
    }
}
