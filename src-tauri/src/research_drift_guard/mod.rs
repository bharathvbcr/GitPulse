//! Opt-in research prototype: asynchronous local-model Wink course-correction
//! supervisor over the Waylode transcript ledger stream.
//!
//! Compiled strictly behind `--features research-loop-drift-guard` and gated at
//! runtime behind `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1`. Default builds compile
//! zero code from this module, and `waylode-hook` never invokes this module on
//! its synchronous critical path; recovery nudges are deposited out-of-band into
//! `crate::agent_mailbox::Mailbox` and delivered asynchronously by the existing
//! `hooks::run_peer_inbox` boundary hook.

pub mod baselines;
pub mod classifier;
pub mod supervisor;
pub mod window;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// Opaque handle around `crate::agent_mailbox::Mailbox` so external binaries
/// and integration tests can target a custom or default mailbox directory
/// without widening `agent_mailbox` module visibility.
#[derive(Clone)]
pub struct MailboxSink {
    pub(crate) inner: crate::agent_mailbox::Mailbox,
}

impl MailboxSink {
    /// Opens a mailbox rooted at `dir`.
    pub fn at_dir(dir: PathBuf) -> Self {
        Self {
            inner: crate::agent_mailbox::Mailbox::new(dir),
        }
    }

    /// Opens the process's default Waylode mailbox directory (`Mailbox::at_default`).
    pub fn at_default() -> Option<Self> {
        crate::agent_mailbox::Mailbox::at_default()
            .ok()
            .map(|inner| Self { inner })
    }

    /// Returns the number of currently pending envelopes for `session_id`.
    pub fn pending_count(&self, session_id: &str) -> usize {
        self.inner
            .peek_pending(session_id, 64, std::time::SystemTime::now())
            .map(|items| items.len())
            .unwrap_or(0)
    }
}

/// Runtime opt-in environment flag required to activate the supervisor loop.
pub const RUNTIME_ENABLE_ENV: &str = "WAYLODE_RESEARCH_LOOP_DRIFT_GUARD";

/// Optional classifier HTTP endpoint (OpenAI-compatible `/v1/chat/completions`
/// or Ollama `/api/chat`). Must be loopback unless [`ALLOW_REMOTE_ENV`] is `"1"`.
pub const CLASSIFIER_URL_ENV: &str = "WAYLODE_DRIFT_CLASSIFIER_URL";

/// Optional model identifier sent to the local classifier endpoint.
pub const CLASSIFIER_MODEL_ENV: &str = "WAYLODE_DRIFT_CLASSIFIER_MODEL";

/// Explicit opt-in required before sending window summaries to a non-loopback
/// classifier endpoint. Disabled by default so private repository paths/commands
/// are never sent to unconfigured remote hosts.
pub const ALLOW_REMOTE_ENV: &str = "WAYLODE_DRIFT_ALLOW_REMOTE";

/// Returns `true` iff `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1` is set in the environment.
pub fn is_runtime_enabled() -> bool {
    std::env::var(RUNTIME_ENABLE_ENV)
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
}

/// Configuration for the decoupled drift supervisor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftGuardConfig {
    /// Maximum number of transcript events retained in each session's sliding window.
    pub window_size: usize,
    /// Minimum new events required before invoking the classifier again.
    pub min_events_between_checks: usize,
    /// Minimum wall-clock interval between classifier calls for the same session.
    pub min_classify_interval: Duration,
    /// Minimum wall-clock cooldown between enqueued recovery nudges per session.
    pub nudge_cooldown: Duration,
    /// Minimum new events between enqueued recovery nudges per session.
    pub nudge_cooldown_events: usize,
    /// Hard cap on total supervisor tokens (prompt + completion) per session.
    pub max_supervisor_tokens_per_session: u64,
    /// Minimum classifier confidence in `[0.0, 1.0]` required to enqueue a nudge.
    pub min_confidence: f32,
    /// HTTP timeout for each classifier inference request.
    pub classifier_timeout: Duration,
    /// Model identifier forwarded to the local classifier endpoint.
    pub model: String,
    /// Repository root attached to `SystemSteward` mailbox provenance.
    pub repo_root: String,
    /// Explicit opt-in to allow non-loopback classifier URLs.
    pub allow_remote_endpoint: bool,
}

impl Default for DriftGuardConfig {
    fn default() -> Self {
        Self {
            window_size: 12,
            min_events_between_checks: 4,
            min_classify_interval: Duration::from_secs(10),
            nudge_cooldown: Duration::from_secs(120),
            nudge_cooldown_events: 8,
            max_supervisor_tokens_per_session: 4_000,
            min_confidence: 0.72,
            classifier_timeout: Duration::from_millis(2_000),
            model: std::env::var(CLASSIFIER_MODEL_ENV)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "qwen2.5-coder:3b".to_string()),
            repo_root: String::new(),
            allow_remote_endpoint: std::env::var(ALLOW_REMOTE_ENV)
                .map(|v| v.trim() == "1")
                .unwrap_or(false),
        }
    }
}

/// Wink + silent-semantic-drift classification taxonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftVerdict {
    /// Trajectory aligns with the initial prompt and makes observable progress.
    OnTrack,
    /// Agent is solving the wrong subproblem or modifying out-of-spec targets (`arXiv:2602.17037`).
    SpecificationDrift,
    /// Agent is stuck in a reasoning misconception or non-converging rework (`arXiv:2602.17037`).
    ReasoningProblem,
    /// Agent writes plausible, non-erroring changes that diverge silently from the task (`arXiv:2603.25764`).
    SilentSemanticDrift,
}

impl DriftVerdict {
    /// Returns `true` when the verdict indicates actionable drift requiring a nudge.
    pub fn is_drift(self) -> bool {
        !matches!(self, Self::OnTrack)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OnTrack => "on_track",
            Self::SpecificationDrift => "specification_drift",
            Self::ReasoningProblem => "reasoning_problem",
            Self::SilentSemanticDrift => "silent_semantic_drift",
        }
    }
}

/// Structured NDJSON telemetry emitted for every supervisor evaluation tick so
/// benchmarks measure true net token cost, latency, and delivery lag.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorTelemetryEvent {
    pub ts_ms: u64,
    pub session_id: String,
    pub window_events: usize,
    pub total_session_events: usize,
    pub verdict: DriftVerdict,
    pub confidence: f32,
    pub trigger_reason: String,
    pub classifier_latency_ms: u64,
    pub supervisor_prompt_tokens: u64,
    pub supervisor_completion_tokens: u64,
    pub cumulative_supervisor_tokens: u64,
    pub agent_tokens_observed: u64,
    pub nudge_enqueued: bool,
    pub cooldown_suppressed: bool,
    pub delivery_lag_ms: Option<u64>,
    pub degraded_reason: Option<String>,
}

/// Validates that `endpoint_url` targets a loopback host (`localhost`, `127.0.0.1`,
/// or `::1`) unless `allow_remote` is explicitly enabled.
pub fn validate_endpoint_url(endpoint_url: &str, allow_remote: bool) -> Result<url::Url, String> {
    let parsed = url::Url::parse(endpoint_url)
        .map_err(|e| format!("invalid classifier URL `{endpoint_url}`: {e}"))?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!("unsupported classifier URL scheme `{scheme}`"));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "classifier URL is missing a host".to_string())?;
    let is_loopback = matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]");
    if !is_loopback && !allow_remote {
        return Err(format!(
            "refusing non-loopback classifier host `{host}` without {ALLOW_REMOTE_ENV}=1"
        ));
    }
    Ok(parsed)
}

/// Truncates a string to at most `max_chars` Unicode scalar values without ever
/// splitting a multi-byte UTF-8 sequence.
pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}
