//! Decoupled background Wink drift supervisor with cooldown throttling,
//! supervisor token caps, telemetry logging, and asynchronous delivery via
//! `crate::agent_mailbox::Mailbox` -> `hooks::run_peer_inbox`.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::agent_mailbox::EnvelopeProvenance;

use super::classifier::{ClassificationOutcome, ClassifierError, DriftClassifier};
use super::window::SlidingWindow;
use super::{
    truncate_chars, DriftGuardConfig, DriftVerdict, MailboxSink, SupervisorTelemetryEvent,
};

#[derive(Debug, Default)]
struct SessionSupervisorState {
    last_checked_event_seq: usize,
    last_checked_at: Option<Instant>,
    last_nudge_event_seq: usize,
    last_nudge_at: Option<Instant>,
    cumulative_supervisor_tokens: u64,
    nudges_sent: u64,
}

/// Result of evaluating one session's sliding window.
#[derive(Debug, Clone)]
pub struct EvaluationReport {
    pub telemetry: SupervisorTelemetryEvent,
    pub request_id: Option<String>,
}

/// Asynchronous Wink supervisor that evaluates sliding transcript windows and
/// deposits concise course-correction nudges into `agent_mailbox`.
///
/// Never runs inside `waylode-hook`. All classifier or mailbox failures degrade
/// silently so active agent execution is never blocked or slowed.
pub struct DriftSupervisor<C: DriftClassifier> {
    config: DriftGuardConfig,
    classifier: C,
    mailbox: Option<MailboxSink>,
    sessions: HashMap<String, SessionSupervisorState>,
    telemetry_log: Vec<SupervisorTelemetryEvent>,
    /// Optional explicit override for runtime enablement (tests set `Some(true)`
    /// without mutating process-wide env vars).
    runtime_enabled_override: Option<bool>,
}

impl<C: DriftClassifier> DriftSupervisor<C> {
    pub fn new(config: DriftGuardConfig, classifier: C, mailbox: Option<MailboxSink>) -> Self {
        Self {
            config,
            classifier,
            mailbox,
            sessions: HashMap::new(),
            telemetry_log: Vec::new(),
            runtime_enabled_override: None,
        }
    }

    /// Overrides the `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1` check for deterministic
    /// tests and offline replay runs.
    pub fn with_runtime_enabled(mut self, enabled: bool) -> Self {
        self.runtime_enabled_override = Some(enabled);
        self
    }

    pub fn is_enabled(&self) -> bool {
        self.runtime_enabled_override
            .unwrap_or_else(super::is_runtime_enabled)
    }

    pub fn telemetry(&self) -> &[SupervisorTelemetryEvent] {
        &self.telemetry_log
    }

    pub fn cumulative_supervisor_tokens(&self, session_id: &str) -> u64 {
        self.sessions
            .get(session_id)
            .map(|s| s.cumulative_supervisor_tokens)
            .unwrap_or(0)
    }

    /// Evaluates `window` if enabled, rate limits permit, and token cap is not
    /// exhausted. Returns `None` when skipped due to runtime gate, insufficient
    /// new events, or rate limit.
    pub fn evaluate_window(&mut self, window: &SlidingWindow) -> Option<EvaluationReport> {
        self.evaluate_window_at(window, Instant::now(), SystemTime::now())
    }

    /// Deterministic-clock variant for unit and integration tests.
    pub fn evaluate_window_at(
        &mut self,
        window: &SlidingWindow,
        now_mono: Instant,
        now_wall: SystemTime,
    ) -> Option<EvaluationReport> {
        if !self.is_enabled() {
            return None;
        }
        if window.session_id.is_empty() || window.is_empty() {
            return None;
        }

        let state = self.sessions.entry(window.session_id.clone()).or_default();

        let new_events = window
            .total_events
            .saturating_sub(state.last_checked_event_seq);
        if new_events < self.config.min_events_between_checks {
            return None;
        }

        if let Some(last_at) = state.last_checked_at {
            if now_mono.saturating_duration_since(last_at) < self.config.min_classify_interval {
                return None;
            }
        }

        // Enforce per-session supervisor token cap so supervisor inference never
        // inflates total session spend unboundedly.
        if state.cumulative_supervisor_tokens >= self.config.max_supervisor_tokens_per_session {
            let telemetry = SupervisorTelemetryEvent {
                ts_ms: unix_ms(now_wall),
                session_id: window.session_id.clone(),
                window_events: window.len(),
                total_session_events: window.total_events,
                verdict: DriftVerdict::OnTrack,
                confidence: 0.0,
                trigger_reason: "supervisor_token_cap_reached".to_string(),
                classifier_latency_ms: 0,
                supervisor_prompt_tokens: 0,
                supervisor_completion_tokens: 0,
                cumulative_supervisor_tokens: state.cumulative_supervisor_tokens,
                agent_tokens_observed: window.cumulative_usage.total(),
                nudge_enqueued: false,
                cooldown_suppressed: false,
                delivery_lag_ms: None,
                degraded_reason: Some("token_cap_exhausted".to_string()),
            };
            self.telemetry_log.push(telemetry.clone());
            return Some(EvaluationReport {
                telemetry,
                request_id: None,
            });
        }

        state.last_checked_event_seq = window.total_events;
        state.last_checked_at = Some(now_mono);

        let outcome = match self.classifier.classify(window) {
            Ok(outcome) => outcome,
            Err(err) => {
                // Graceful silent degradation: record telemetry and never affect agent.
                let degraded_reason = match err {
                    ClassifierError::Unavailable(msg) => format!("unavailable: {msg}"),
                    ClassifierError::EndpointRefused(msg) => format!("endpoint_refused: {msg}"),
                };
                let telemetry = SupervisorTelemetryEvent {
                    ts_ms: unix_ms(now_wall),
                    session_id: window.session_id.clone(),
                    window_events: window.len(),
                    total_session_events: window.total_events,
                    verdict: DriftVerdict::OnTrack,
                    confidence: 0.0,
                    trigger_reason: "classifier_degraded".to_string(),
                    classifier_latency_ms: 0,
                    supervisor_prompt_tokens: 0,
                    supervisor_completion_tokens: 0,
                    cumulative_supervisor_tokens: state.cumulative_supervisor_tokens,
                    agent_tokens_observed: window.cumulative_usage.total(),
                    nudge_enqueued: false,
                    cooldown_suppressed: false,
                    delivery_lag_ms: None,
                    degraded_reason: Some(truncate_chars(&degraded_reason, 180)),
                };
                self.telemetry_log.push(telemetry.clone());
                return Some(EvaluationReport {
                    telemetry,
                    request_id: None,
                });
            }
        };

        state.cumulative_supervisor_tokens = state
            .cumulative_supervisor_tokens
            .saturating_add(outcome.total_tokens());

        let should_nudge =
            outcome.verdict.is_drift() && outcome.confidence >= self.config.min_confidence;

        let mut nudge_enqueued = false;
        let mut cooldown_suppressed = false;
        let mut request_id = None;
        let mut degraded_reason = None;
        let mut delivery_lag_ms = None;

        if should_nudge {
            let in_time_cooldown = state
                .last_nudge_at
                .map(|t| now_mono.saturating_duration_since(t) < self.config.nudge_cooldown)
                .unwrap_or(false);
            let in_event_cooldown = state.nudges_sent > 0
                && window
                    .total_events
                    .saturating_sub(state.last_nudge_event_seq)
                    < self.config.nudge_cooldown_events;

            if in_time_cooldown || in_event_cooldown {
                cooldown_suppressed = true;
            } else {
                let deposit_started = Instant::now();
                let req_id = format!(
                    "wink-drift-{}-{}",
                    state.nudges_sent + 1,
                    window.total_events
                );
                let nudge_text = build_nudge_message(&outcome);

                if let Some(mailbox) = &self.mailbox {
                    let provenance = EnvelopeProvenance::SystemSteward {
                        msg_id: req_id.clone(),
                        model: self.config.model.clone(),
                        mode: "research-wink-drift-guard".to_string(),
                        tier: outcome.verdict.as_str().to_string(),
                        binding: "transcript-sliding-window".to_string(),
                        repo_root: self.config.repo_root.clone(),
                        bus_seq: window.total_events as u64,
                    };
                    match mailbox.inner.deposit_with_provenance(
                        &window.session_id,
                        &req_id,
                        &nudge_text,
                        provenance,
                        now_wall,
                    ) {
                        Ok(_) => {
                            nudge_enqueued = true;
                            request_id = Some(req_id);
                            state.last_nudge_at = Some(now_mono);
                            state.last_nudge_event_seq = window.total_events;
                            state.nudges_sent += 1;
                            delivery_lag_ms = Some(outcome.latency_ms.saturating_add(
                                u64::try_from(deposit_started.elapsed().as_millis()).unwrap_or(0),
                            ));
                        }
                        Err(err) => {
                            // Mailbox I/O error degrades silently.
                            degraded_reason = Some(format!("mailbox_deposit_failed: {err}"));
                        }
                    }
                } else {
                    // Offline replay mode (no mailbox attached): still record that a nudge fired.
                    nudge_enqueued = true;
                    request_id = Some(req_id);
                    state.last_nudge_at = Some(now_mono);
                    state.last_nudge_event_seq = window.total_events;
                    state.nudges_sent += 1;
                    delivery_lag_ms = Some(outcome.latency_ms);
                }
            }
        }

        let telemetry = SupervisorTelemetryEvent {
            ts_ms: unix_ms(now_wall),
            session_id: window.session_id.clone(),
            window_events: window.len(),
            total_session_events: window.total_events,
            verdict: outcome.verdict,
            confidence: outcome.confidence,
            trigger_reason: outcome.reason,
            classifier_latency_ms: outcome.latency_ms,
            supervisor_prompt_tokens: outcome.prompt_tokens,
            supervisor_completion_tokens: outcome.completion_tokens,
            cumulative_supervisor_tokens: state.cumulative_supervisor_tokens,
            agent_tokens_observed: window.cumulative_usage.total(),
            nudge_enqueued,
            cooldown_suppressed,
            delivery_lag_ms,
            degraded_reason,
        };
        self.telemetry_log.push(telemetry.clone());

        Some(EvaluationReport {
            telemetry,
            request_id,
        })
    }
}

fn build_nudge_message(outcome: &ClassificationOutcome) -> String {
    let body = outcome
        .suggested_nudge
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Re-check the original user request and verify your recent edits directly advance that specification before making further changes.");
    format!(
        "[Wink drift supervisor · {} (confidence {:.2})]\nReason: {}\nCourse correction: {}",
        outcome.verdict.as_str(),
        outcome.confidence,
        if outcome.reason.is_empty() {
            "trajectory diverged from initial prompt"
        } else {
            &outcome.reason
        },
        body
    )
}

fn unix_ms(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}
