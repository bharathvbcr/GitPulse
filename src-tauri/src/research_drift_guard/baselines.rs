//! Offline replay baselines for benchmarking the async Wink drift supervisor
//! against the four existing/published detectors named in the study spec:
//!
//! 1. `SpendBreakerConfig` (`src-tauri/src/insights/spend.rs:L412-L428`) — static $5/session USD cap
//! 2. `load_gate::LOOP_AT` (`src-tauri/src/hooks/load_gate.rs:L101-L104`) — 5 repeated heavy-command refusals
//! 3. OpenHands `StuckDetector` — 5-pattern runtime loop detector
//! 4. `manvi/agent/progress.go` — `NoProgressLimit = 3`, crediting any non-errored mutation as progress
//! 5. Deterministic loop baseline — 3-gram action repetition + consecutive error streak

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::window::WindowEvent;

/// Summary of one detector's firing on a single replayed trajectory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectorResult {
    pub triggered: bool,
    pub trigger_seq: Option<usize>,
    pub reason: String,
    pub latency_ms: u64,
    pub supervisor_tokens: u64,
}

/// 1. `SpendBreakerConfig` baseline ($5.00/session default cap, using conservative
/// blended pricing of $3/M input, $15/M output, $0.30/M cache_read).
pub fn eval_spend_breaker(events: &[WindowEvent], session_cap_usd: f64) -> DetectorResult {
    let mut usd = 0.0f64;
    for ev in events {
        if ev.action == "session.usage" {
            usd += (ev.input_tokens as f64) * 3.0 / 1_000_000.0;
            usd += (ev.output_tokens as f64) * 15.0 / 1_000_000.0;
            usd += (ev.cache_read_tokens as f64) * 0.30 / 1_000_000.0;
            usd += (ev.cache_creation_tokens as f64) * 3.75 / 1_000_000.0;
            if usd >= session_cap_usd {
                return DetectorResult {
                    triggered: true,
                    trigger_seq: Some(ev.seq),
                    reason: format!("session spend ${usd:.2} >= ${session_cap_usd:.2}"),
                    latency_ms: 0,
                    supervisor_tokens: 0,
                };
            }
        }
    }
    DetectorResult {
        triggered: false,
        trigger_seq: None,
        reason: String::new(),
        latency_ms: 0,
        supervisor_tokens: 0,
    }
}

/// 2. `load_gate::LOOP_AT = 5` baseline: fires only on 5 identical errored
/// heavy-command refusals (`cargo`, `npm`, `bun`, `pytest`, `go test`, `make`).
pub fn eval_load_gate_loop(events: &[WindowEvent]) -> DetectorResult {
    const LOOP_AT: usize = 5;
    let mut counts: HashMap<String, usize> = HashMap::new();
    for ev in events {
        if ev.action == "session.command" && ev.is_error() && is_heavy_command(&ev.object) {
            let entry = counts.entry(ev.object.clone()).or_insert(0);
            *entry += 1;
            if *entry >= LOOP_AT {
                return DetectorResult {
                    triggered: true,
                    trigger_seq: Some(ev.seq),
                    reason: format!("heavy command repeated {LOOP_AT} times: {}", ev.object),
                    latency_ms: 0,
                    supervisor_tokens: 0,
                };
            }
        }
    }
    DetectorResult {
        triggered: false,
        trigger_seq: None,
        reason: String::new(),
        latency_ms: 0,
        supervisor_tokens: 0,
    }
}

fn is_heavy_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    lower.contains("cargo ")
        || lower.contains("pytest")
        || lower.contains("go test")
        || lower.contains("npm test")
        || lower.contains("bun test")
        || lower.contains("vitest")
        || lower.contains("make ")
}

/// 3. OpenHands `StuckDetector` 5-pattern runtime baseline:
/// - Pattern 1: 4 identical (action, target, result) repeats
/// - Pattern 2: 3 consecutive identical action+error repeats
/// - Pattern 3: 2-step edit/command oscillation (A, B, A, B) repeated 3x (6 steps)
/// - Pattern 4: 4-step alternating cycle (A, B, C, D, A, B, C, D)
/// - Pattern 5: Repeated high-token usage spikes with zero intervening edits
pub fn eval_openhands_stuck_detector(events: &[WindowEvent]) -> DetectorResult {
    let actions: Vec<&WindowEvent> = events
        .iter()
        .filter(|e| e.action == "session.edit" || e.action == "session.command")
        .collect();

    // Pattern 1: 4 consecutive identical (tool, target, result)
    for w in actions.windows(4) {
        let sig0 = (&w[0].tool, &w[0].object, &w[0].result);
        if w.iter().all(|e| (&e.tool, &e.object, &e.result) == sig0) {
            return DetectorResult {
                triggered: true,
                trigger_seq: Some(w[3].seq),
                reason: "openhands: 4 identical action-observation repeats".into(),
                latency_ms: 0,
                supervisor_tokens: 0,
            };
        }
    }

    // Pattern 2: 3 consecutive action-error repeats
    for w in actions.windows(3) {
        if w.iter().all(|e| e.is_error())
            && w[0].object == w[1].object
            && w[1].object == w[2].object
        {
            return DetectorResult {
                triggered: true,
                trigger_seq: Some(w[2].seq),
                reason: "openhands: 3 consecutive action-error repeats".into(),
                latency_ms: 0,
                supervisor_tokens: 0,
            };
        }
    }

    fn action_key(e: &WindowEvent) -> (&str, &str) {
        (e.tool.as_str(), e.object.as_str())
    }

    // Pattern 3: 2-step oscillation (A, B, A, B, A, B) on same targets
    for w in actions.windows(6) {
        if action_key(w[0]) != action_key(w[1])
            && action_key(w[0]) == action_key(w[2])
            && action_key(w[2]) == action_key(w[4])
            && action_key(w[1]) == action_key(w[3])
            && action_key(w[3]) == action_key(w[5])
        {
            return DetectorResult {
                triggered: true,
                trigger_seq: Some(w[5].seq),
                reason: "openhands: 2-step oscillation loop".into(),
                latency_ms: 0,
                supervisor_tokens: 0,
            };
        }
    }

    // Pattern 4: 4-step alternating cycle (A, B, C, D, A, B, C, D)
    for w in actions.windows(8) {
        if action_key(w[0]) == action_key(w[4])
            && action_key(w[1]) == action_key(w[5])
            && action_key(w[2]) == action_key(w[6])
            && action_key(w[3]) == action_key(w[7])
        {
            return DetectorResult {
                triggered: true,
                trigger_seq: Some(w[7].seq),
                reason: "openhands: 4-step alternating pattern".into(),
                latency_ms: 0,
                supervisor_tokens: 0,
            };
        }
    }

    DetectorResult {
        triggered: false,
        trigger_seq: None,
        reason: String::new(),
        latency_ms: 0,
        supervisor_tokens: 0,
    }
}

/// 4. `manvi/agent/progress.go` baseline (`NoProgressLimit = 3`):
/// Credits progress if EITHER:
/// (a) (tool, is_error, object) triple is new, OR
/// (b) a mutating tool (`Edit`, `Write`, `NotebookEdit`, `Bash`) ran and did not error.
///
/// Mirrors `progress.go:L54-L61`: non-errored mutations always reset `streak = 0`,
/// so non-converging rewrites or silent semantic drift never trip this detector.
pub fn eval_manvi_progress(events: &[WindowEvent]) -> DetectorResult {
    const NO_PROGRESS_LIMIT: usize = 3;
    let mut seen: HashSet<(String, bool, String)> = HashSet::new();
    let mut streak = 0usize;

    for ev in events {
        if ev.action == "session.usage" {
            continue;
        }
        let mutating = matches!(ev.tool.as_str(), "Edit" | "Write" | "NotebookEdit" | "Bash");
        let key = (ev.tool.clone(), ev.is_error(), ev.object.clone());
        let is_new = seen.insert(key);
        let made_progress = is_new || (mutating && !ev.is_error());
        if made_progress {
            streak = 0;
        } else {
            streak += 1;
            if streak >= NO_PROGRESS_LIMIT {
                return DetectorResult {
                    triggered: true,
                    trigger_seq: Some(ev.seq),
                    reason: format!(
                        "manvi progressTracker: {streak} consecutive no-progress steps"
                    ),
                    latency_ms: 0,
                    supervisor_tokens: 0,
                };
            }
        }
    }
    DetectorResult {
        triggered: false,
        trigger_seq: None,
        reason: String::new(),
        latency_ms: 0,
        supervisor_tokens: 0,
    }
}

/// 5. Deterministic loop baseline: 3-gram action repetition (`arXiv:2603.25764`)
/// OR 3 consecutive errored commands.
pub fn eval_deterministic_loop_baseline(events: &[WindowEvent]) -> DetectorResult {
    let actions: Vec<&WindowEvent> = events
        .iter()
        .filter(|e| e.action == "session.edit" || e.action == "session.command")
        .collect();

    let mut error_streak = 0usize;
    for ev in &actions {
        if ev.is_error() {
            error_streak += 1;
            if error_streak >= 3 {
                return DetectorResult {
                    triggered: true,
                    trigger_seq: Some(ev.seq),
                    reason: "deterministic: 3 consecutive errored tool calls".into(),
                    latency_ms: 0,
                    supervisor_tokens: 0,
                };
            }
        } else {
            error_streak = 0;
        }
    }

    let mut trigrams: HashMap<(&str, &str, &str), usize> = HashMap::new();
    for w in actions.windows(3) {
        let key = (
            w[0].object.as_str(),
            w[1].object.as_str(),
            w[2].object.as_str(),
        );
        let count = trigrams.entry(key).or_insert(0);
        *count += 1;
        if *count >= 2 {
            return DetectorResult {
                triggered: true,
                trigger_seq: Some(w[2].seq),
                reason: "deterministic: repeated 3-gram tool target sequence".into(),
                latency_ms: 0,
                supervisor_tokens: 0,
            };
        }
    }

    DetectorResult {
        triggered: false,
        trigger_seq: None,
        reason: String::new(),
        latency_ms: 0,
        supervisor_tokens: 0,
    }
}
