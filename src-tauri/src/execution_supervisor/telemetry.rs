//! Normalized asynchronous, non-blocking telemetry channel for all agent runtimes.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Capacity of the bounded telemetry channel. Large enough to absorb bursts
/// across 24 orchestrated children + Mavi/ACP sessions without blocking readers.
pub const TELEMETRY_CHANNEL_CAPACITY: usize = 4096;

/// Interactive approval / lifecycle phase of a supervised session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalState {
    /// Actively executing a turn or background work; eligible for stall detection.
    Active,
    /// Waiting on interactive human approval (`MaviPhase::Approval` or ACP
    /// pending permission). Exempt from silent-stall cancellation.
    WaitingApproval,
    /// Between turns / idle at prompt. Exempt from silent-stall cancellation.
    Idle,
    /// Paused by a guardrail trip until the user approves an override.
    Paused,
    /// Session has exited.
    Ended,
}

/// Normalized telemetry event reported by Mavi, Codex, ACP, orchestrated PTYs,
/// and managed runs.
#[derive(Debug, Clone, PartialEq)]
pub enum TelemetryEvent {
    /// Activity heartbeat (stdout line, PTY bytes, ACP update, managed run poll).
    Heartbeat {
        session_id: String,
        at_ms: u64,
        bytes: usize,
    },
    /// Tool invocation observed, with a deterministic hash of tool name + input.
    ToolCall {
        session_id: String,
        tool_name: String,
        tool_hash: String,
        at_ms: u64,
    },
    /// A new turn started.
    TurnStarted {
        session_id: String,
        turn: Option<u32>,
        at_ms: u64,
    },
    /// A turn completed, optionally carrying a cost delta or cumulative total cost.
    TurnCompleted {
        session_id: String,
        turn: Option<u32>,
        cost_delta_usd: Option<f64>,
        total_cost_usd: Option<f64>,
        at_ms: u64,
    },
    /// Standalone cost delta or cumulative total USD update.
    CostDelta {
        session_id: String,
        delta_usd: f64,
        total_cost_usd: Option<f64>,
        at_ms: u64,
    },
    /// Session entered or left interactive approval (`MaviPhase::Approval` or ACP permission).
    ApprovalStateChanged {
        session_id: String,
        waiting_approval: bool,
        at_ms: u64,
    },
    /// Session ended cleanly or abnormally.
    SessionEnded { session_id: String, at_ms: u64 },
}

/// Non-blocking sender handle shared across stdout readers, ACP event loops,
/// and PTY readers. Never blocks the caller when the supervisor queue is full.
#[derive(Clone)]
pub struct TelemetrySender {
    tx: SyncSender<TelemetryEvent>,
    dropped: Arc<AtomicU64>,
}

impl TelemetrySender {
    pub fn new(capacity: usize) -> (Self, Receiver<TelemetryEvent>) {
        let (tx, rx) = mpsc::sync_channel(capacity.max(1));
        (
            Self {
                tx,
                dropped: Arc::new(AtomicU64::new(0)),
            },
            rx,
        )
    }

    /// Sends `event` without ever blocking. Returns `true` if queued, `false`
    /// if dropped due to backpressure or closed receiver.
    pub fn try_emit(&self, event: TelemetryEvent) -> bool {
        match self.tx.try_send(event) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// Total number of telemetry events dropped due to backpressure.
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Current wall-clock timestamp in milliseconds since UNIX epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Computes a deterministic SHA-256 hex digest of a tool call's name and
/// canonical JSON input so repeated identical tool calls are detected reliably.
pub fn hash_tool_call(tool_name: &str, input: &serde_json::Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tool_name.trim().to_ascii_lowercase().as_bytes());
    hasher.update(b"\x00");
    let canonical = canonical_json(input);
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".into(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    let k_json = serde_json::to_string(k).unwrap_or_default();
                    let v_json = canonical_json(&map[k]);
                    format!("{k_json}:{v_json}")
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// Extracts `(tool_name, tool_hash)` entries from a Mavi / Claude stream-json
/// payload (`assistant` message `tool_use` blocks or `control_request` `can_use_tool`).
pub fn extract_mavi_tool_calls(value: &serde_json::Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let kind = value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();

    if kind == "assistant" {
        if let Some(blocks) = value
            .pointer("/message/content")
            .and_then(serde_json::Value::as_array)
        {
            for block in blocks {
                if block.get("type").and_then(serde_json::Value::as_str) == Some("tool_use") {
                    if let Some(name) = block.get("name").and_then(serde_json::Value::as_str) {
                        let input = block.get("input").unwrap_or(&serde_json::Value::Null);
                        out.push((name.to_owned(), hash_tool_call(name, input)));
                    }
                }
            }
        }
    } else if kind == "control_request"
        && value
            .pointer("/request/subtype")
            .and_then(serde_json::Value::as_str)
            == Some("can_use_tool")
    {
        if let Some(name) = value
            .pointer("/request/tool_name")
            .and_then(serde_json::Value::as_str)
        {
            let input = value
                .pointer("/request/input")
                .unwrap_or(&serde_json::Value::Null);
            out.push((name.to_owned(), hash_tool_call(name, input)));
        }
    }
    out
}
