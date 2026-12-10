//! GitPulse's own AI features: commit messages, commit explanations, branch
//! names, health plans and coverage reports.
//!
//! Manvi's own config decides what they run on (`manvi use`: cloud, meaning
//! Claude through the Anthropic API, or a local model server), and in either
//! mode they go through Manvi's `work.assist.complete` op as a
//! [`Route::Manvi`]. That route never sweeps, probes or touches loopback from
//! this process. GitPulse's own loopback client ([`Route::Local`]) is the
//! fallback for a Manvi that is not installed, lacks the op, or has no chosen
//! mode (its built-in default, cloud, is not a choice anyone made), and a
//! request never goes both ways. Commit messages are classified from the staged
//! patch first (`commit_brief`); a model only phrases that classification, and
//! the classified text is the message when no model can be reached. The pieces
//! are split three ways, and the split is the point:
//!
//! * `discovery` and `http` find the server and carry the request. Loopback
//!   only — the transport itself refuses any other address, so a diff cannot
//!   leave the machine through a mistyped setting. They are the fallback
//!   path. When Manvi is on its cloud mode the request goes to the Claude API
//!   through Manvi: that is the one deliberate way a diff leaves the machine.
//!   It takes a saved choice of cloud (or `MANVI_*` environment or a flag), not
//!   just Manvi's answer: an unset Manvi config reports cloud with
//!   `provider_from: default`, which GitPulse reads as `not_chosen` and routes
//!   to the loopback client behind its consent dialog instead.
//! * The MANVI harness answers the questions a host cannot answer for itself:
//!   how large this model's context really is and where that number came from
//!   (`capability.probe`), whether the assembled request fits (`chat.prepare`),
//!   and what the reply actually contains once thinking tags and unparsed tool
//!   calls are separated out (`chat.settle`).
//! * `prompt` decides what to send and reads the answer back.
//!
//! ## What is and is not covered by tests
//!
//! `generate_commit_message` is exercised here against a loopback server, against
//! a server that refuses the connection, and against a reply that invents an
//! issue number. The other entry points (`explain_commit`, `suggest_branch_name`,
//! `fix_health`, `coverage_report`) still need a model server; the live check
//! for a real one is `tests/local_ai_live.rs`, gated behind `GITPULSE_LIVE_AI=1`.
//!
//! What the model server can do to this application is covered without it.
//! `http` is tested against adversarial servers — including one that dribbles
//! bytes forever, to prove the overall deadline holds — and against every
//! refusal the transport makes, in `tests/ai_transport_integration.rs`.
//! `prompt` parses replies as pure functions. So the untrusted half is
//! exercised; what is not is the orchestration between them.
//!
//! With no harness installed the features still work, on a declared context
//! window and a local reply parser, and every result says which of the two it
//! was — `AiGeneration::warnings` carries the difference rather than hiding it.

pub mod apple;
pub mod commit_brief;
pub mod discovery;
pub mod http;
pub mod prompt;

use crate::ipc_error::CommandError;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::git_cli::{git_bytes_capped, git_text_capped, validate_repo};
use crate::engine::GitReader;
use crate::harness::protocol::{
    PrepareResult, ProbeResult, SettleResult, OP_CAPABILITY_PROBE, OP_CHAT_PREPARE, OP_CHAT_SETTLE,
    OP_LOCAL_SCAN,
};
use crate::harness::sidecar;
use crate::harness::HarnessStatus;

/// Context window assumed when nothing better is known. Matches the harness's
/// own declared fallback, so the two do not disagree about an unprobed server.
const FALLBACK_CONTEXT_WINDOW: i64 = 32_768;
/// Tokens held back from the window for the system prompt, the instructions
/// and the reply itself.
const RESERVED_TOKENS: i64 = 2_048;
/// Cap on concise replies such as commit messages and branch names.
const MAX_OUTPUT_TOKENS: i64 = 1_024;
/// Coverage and dependency reports can make thinking-capable models consume
/// the concise cap before reaching their visible answer. Keep those advisory
/// replies bounded too, but leave enough room for reasoning plus the requested
/// plan. The visible answer is still required and reasoning is never promoted.
const MAX_ADVISORY_OUTPUT_TOKENS: i64 = 4_096;
/// A local model on a laptop can take a while on first token: the model may
/// have to be loaded into memory before it generates anything.
const COMPLETION_TIMEOUT: Duration = Duration::from_secs(180);
const PROBE_TIMEOUT_MS: i64 = 6_000;

/// One AI feature's selected endpoint and model.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AiSelection {
    pub base_url: String,
    pub model: String,
}

/// The Manvi op that carries every Manvi-routed request, in both modes.
pub const OP_ASSIST_COMPLETE: &str = "work.assist.complete";
/// Manvi's own bounds on `work.assist.complete` input, mirrored so an oversized
/// request is refused here instead of by the worker.
const ASSIST_MAX_SYSTEM_BYTES: usize = 32_768;
const ASSIST_MAX_USER_BYTES: usize = 2_097_152;
/// What the user reads when Manvi predates the op.
pub const OLD_MANVI_MESSAGE: &str = "This Manvi does not offer work.assist.complete. Update Manvi to run Waylode's AI features through it.";

/// Manvi's `work.assist.complete` code for a credential the provider refused
/// (Anthropic: HTTP 401, a wrong, revoked or disabled key). Read as data, never
/// from the message.
pub const MANVI_PROVIDER_AUTH: &str = "E_PROVIDER_AUTH";

/// What the user reads when the provider refused the key Manvi sent.
pub const REJECTED_KEY_MESSAGE: &str = "Anthropic rejected the API key Manvi used: it is wrong, revoked or disabled. Replace the Claude key in Waylode settings, or fix the account in ~/.anthropic-accounts when you use one.";

/// A failed `work.assist.complete` call: the worker's code, message, and
/// wire `retryable` flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManviError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl ManviError {
    /// The sentence shown to the user. A worker that does not serve the op gets
    /// the one clear update instruction instead of a transport message.
    fn user_message(&self) -> String {
        if self.code == "unsupported_operation" {
            OLD_MANVI_MESSAGE.to_string()
        } else if self.code == "E_BUSY" {
            "Manvi is busy with two other AI requests; try again.".to_string()
        } else if self.code == MANVI_PROVIDER_AUTH {
            REJECTED_KEY_MESSAGE.to_string()
        } else {
            format!("Manvi: {}", self.message)
        }
    }
}

/// How a Manvi-routed request reaches Manvi. The app wires the profile worker
/// in; a test wires a fake, so this module is testable without Manvi.
pub type ManviComplete = Arc<dyn Fn(Value) -> Result<Value, ManviError> + Send + Sync>;

/// The Manvi route: what Manvi runs the request on, and the way to call it.
#[derive(Clone)]
pub struct ManviRoute {
    /// The model id the request is for.
    pub model: String,
    /// The provider Manvi must answer from: `anthropic` or `local`. A reply
    /// from any other is refused rather than shown as this model's.
    pub provider: &'static str,
    /// Where a generation says it went ("Claude API via Manvi").
    pub destination: String,
    pub complete: ManviComplete,
}

impl std::fmt::Debug for ManviRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManviRoute")
            .field("model", &self.model)
            .field("provider", &self.provider)
            .finish_non_exhaustive()
    }
}

/// Where one request goes. One value decides it, so no code path can choose
/// both Manvi and the loopback client.
#[derive(Debug, Clone)]
pub enum Route {
    /// GitPulse's own loopback client. Only the fallback for a Manvi that is
    /// not installed, lacks `work.assist.complete`, or has no chosen mode;
    /// `None` means nothing was chosen and the consent gate
    /// ([`resolve_target`]) applies.
    Local(Option<AiSelection>),
    /// Manvi's `work.assist.complete`, on whatever Manvi is set to run on.
    Manvi(ManviRoute),
}

impl From<Option<AiSelection>> for Route {
    fn from(selection: Option<AiSelection>) -> Self {
        Route::Local(selection)
    }
}

impl From<ManviRoute> for Route {
    fn from(cloud: ManviRoute) -> Self {
        Route::Manvi(cloud)
    }
}

/// What the AI panel shows: what is installed, what is running, what it serves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiStatus {
    pub harness: HarnessStatus,
    pub endpoints: Vec<discovery::DiscoveredEndpoint>,
    pub selected: Option<AiSelection>,
    /// The selected model's dimensions, when the harness could probe them.
    pub model_info: Option<ProbeResult>,
    /// Why there is no model info, when there is none.
    pub model_detail: String,
    /// True when a request could be made right now.
    pub ready: bool,
    pub detail: String,
    /// What Manvi itself is set to run on (`manvi use`), which decides where
    /// GitPulse's own AI features go. Independent of the loopback discovery
    /// above, which is what applies when Manvi cannot be used.
    pub manvi: crate::harness::manvi_use::ManviStatus,
}

/// The token budget a request went out under.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BudgetReport {
    /// True when the harness planned the budget; false when it was estimated
    /// here because the harness could not be reached.
    pub planned_by_harness: bool,
    pub before_tokens: i64,
    pub threshold_tokens: i64,
    /// True when the request exceeded the threshold and could not be shrunk
    /// further — the reply may be truncated by the server's window.
    pub insufficient: bool,
    pub calibration_samples: i64,
}

/// One completed generation, with the provenance of every number in it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiGeneration {
    pub text: String,
    /// Thinking the harness separated out, kept for display but never used as
    /// the answer.
    pub reasoning: String,
    pub model: String,
    pub base_url: String,
    pub context_window: i64,
    /// Where the context window came from: a server endpoint, or a default.
    pub context_source: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    /// True when the server stopped the reply at the output cap.
    pub truncated: bool,
    pub diff_truncated: bool,
    pub diff_used_bytes: i64,
    pub diff_total_bytes: i64,
    pub budget: BudgetReport,
    /// Everything the user should know that is not the answer itself.
    pub warnings: Vec<String>,
    pub elapsed_ms: u64,
}

/// Which feature is asking. Also scopes the harness's calibration ledger, so
/// commit messages and explanations calibrate separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    CommitMessage,
    ExplainCommit,
    BranchName,
    HealthFix,
    /// Its own feature rather than a HealthFix mode: the calibration ledger is
    /// keyed per feature, so coverage analyses calibrate on their report shape
    /// instead of inheriting dependency-plan estimates.
    CoverageReport,
    SessionSummary,
    PreReview,
}

impl Feature {
    fn slug(self) -> &'static str {
        match self {
            Feature::CommitMessage => "commit-message",
            Feature::ExplainCommit => "explain-commit",
            Feature::BranchName => "branch-name",
            Feature::HealthFix => "health-fix",
            Feature::CoverageReport => "coverage-report",
            Feature::SessionSummary => "session-summary",
            Feature::PreReview => "pre-review",
        }
    }

    fn max_output_tokens(self) -> i64 {
        match self {
            Feature::HealthFix | Feature::CoverageReport | Feature::PreReview => {
                MAX_ADVISORY_OUTPUT_TOKENS
            }
            Feature::CommitMessage
            | Feature::ExplainCommit
            | Feature::BranchName
            | Feature::SessionSummary => MAX_OUTPUT_TOKENS,
        }
    }
}

/// What diff source an on-demand pre-review inspects.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreReviewTarget {
    WorkingTree,
    CommitId { commit_id: String },
    RawPatch { patch: String },
}

/// Structured result of an on-demand AI pre-review pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreReviewResult {
    pub findings: Vec<prompt::PreReviewFinding>,
    pub generation: AiGeneration,
    pub skipped_files: usize,
    pub skipped_file_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_warning: Option<String>,
    pub downgraded_count: usize,
}

/// Upper bound on tracked calibration sessions. Session ids pair a feature
/// with a repo path, so a long-lived instance opened over hundreds of
/// repositories would otherwise grow the map without limit; oldest-inserted
/// eviction keeps it bounded and deterministic (same pattern as the churn
/// cache in engine/git_reader.rs).
const OBSERVED_TOKENS_CAPACITY: usize = 512;

/// Prompt tokens the server reported for the previous request in a session.
///
/// This is what makes the harness's estimator self-correcting: it runs high
/// against a real tokenizer, and feeding back the server's own count is how it
/// converges. Keyed by session id, so each feature calibrates on its own shape
/// of request. Bounded at [`OBSERVED_TOKENS_CAPACITY`] entries; eviction is
/// oldest-inserted, and re-observing a session refreshes its recency.
struct ObservedTokens {
    map: HashMap<String, i64>,
    order: VecDeque<String>,
}

impl ObservedTokens {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, key: &str) -> Option<i64> {
        self.map.get(key).copied()
    }

    fn insert(&mut self, key: String, value: i64) {
        if self.map.insert(key.clone(), value).is_some() {
            self.order.retain(|existing| existing != &key);
        }
        self.order.push_back(key);
        while self.order.len() > OBSERVED_TOKENS_CAPACITY {
            if let Some(evicted) = self.order.pop_front() {
                self.map.remove(&evicted);
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.order.len()
    }
}

fn observed_tokens() -> &'static Mutex<ObservedTokens> {
    static OBSERVED: OnceLock<Mutex<ObservedTokens>> = OnceLock::new();
    OBSERVED.get_or_init(|| Mutex::new(ObservedTokens::new()))
}

fn session_id(feature: Feature, repo_path: &str) -> String {
    format!("gitpulse:{}:{}", feature.slug(), repo_path)
}

/// Positive probes live a minute; negative ones only ten seconds, so a model
/// server that was still starting up is asked again soon rather than locked
/// out by its own earlier absence.
const PROBE_CACHE_TTL: Duration = Duration::from_secs(60);
const PROBE_CACHE_NEGATIVE_TTL: Duration = Duration::from_secs(10);

/// One capability probe, kept until its TTL runs out.
#[derive(Clone)]
struct CachedProbe {
    fetched_at: Instant,
    outcome: Result<ProbeResult, String>,
}

impl CachedProbe {
    fn fresh(&self) -> bool {
        let ttl = if self.outcome.is_ok() {
            PROBE_CACHE_TTL
        } else {
            PROBE_CACHE_NEGATIVE_TTL
        };
        self.fetched_at.elapsed() < ttl
    }
}

fn probe_cache() -> &'static Mutex<HashMap<(String, String), CachedProbe>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, String), CachedProbe>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Asks the harness for a model's real dimensions, memoized per
/// (base_url, model).
///
/// `status` polls and every generation used to re-run the probe — up to ten
/// seconds each — for dimensions that rarely change within a session. A hit
/// inside the TTL answers instantly; expired entries and unknown endpoints
/// re-probe, and a failed probe is remembered only briefly so a server that
/// comes back is noticed quickly.
fn probe_model(base_url: &str, model: &str) -> Result<ProbeResult, String> {
    let key = (base_url.to_string(), model.to_string());
    if let Some(hit) = probe_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(&key).filter(|entry| entry.fresh()).cloned())
    {
        return hit.outcome;
    }
    // One probe per (url, model), however many callers ask while it runs: a
    // status poll and a generation arriving together used to run it twice,
    // each up to ten seconds.
    static FLIGHTS: OnceLock<
        crate::singleflight::SingleFlight<(String, String), Result<ProbeResult, String>>,
    > = OnceLock::new();
    FLIGHTS.get_or_init(Default::default).run(key.clone(), || {
        let outcome = fetch_probe(base_url, model);
        if let Ok(mut cache) = probe_cache().lock() {
            // Entries for (url, model) pairs nobody asks about anymore
            // would otherwise accumulate one per selection ever made.
            cache.retain(|_, entry| entry.fresh());
            cache.insert(
                key.clone(),
                CachedProbe {
                    fetched_at: Instant::now(),
                    outcome: outcome.clone(),
                },
            );
        }
        outcome
    })
}

/// The uncached probe: one harness `capability.probe` round trip.
fn fetch_probe(base_url: &str, model: &str) -> Result<ProbeResult, String> {
    #[cfg(test)]
    if let Some(outcome) = test_probe_override(base_url, model) {
        return outcome;
    }
    // The harness connects to `base_url` itself, out of reach of the transport's
    // own check, so the listener's owner is confirmed first.
    http::verify_listener(&http::parse_base_url(base_url)?, Duration::from_secs(2))?;
    let params = serde_json::json!({
        "base_url": base_url,
        "model": model,
        "declared_context_window": FALLBACK_CONTEXT_WINDOW,
        "max_output_tokens": MAX_ADVISORY_OUTPUT_TOKENS,
        "timeout_ms": PROBE_TIMEOUT_MS,
    });
    sidecar::call_typed::<ProbeResult>(
        OP_CAPABILITY_PROBE,
        params,
        Duration::from_millis(PROBE_TIMEOUT_MS as u64 + 4_000),
    )
    .map_err(|e| e.message())
}

/// Test seam standing in for the harness's `capability.probe`, so cache
/// behavior is testable without a sidecar. Exists only in test builds.
#[cfg(test)]
type FakeProbe = std::sync::Arc<dyn Fn(&str, &str) -> Result<ProbeResult, String> + Send + Sync>;

#[cfg(test)]
static FAKE_PROBE: Mutex<Option<FakeProbe>> = Mutex::new(None);

#[cfg(test)]
fn test_probe_override(base_url: &str, model: &str) -> Option<Result<ProbeResult, String>> {
    let fake = FAKE_PROBE.lock().ok().and_then(|slot| slot.clone())?;
    Some(fake(base_url, model))
}

/// Discovers what is available, without sending a prompt anywhere.
///
/// When Manvi is on its local mode with a server GitPulse can use, that server
/// and model are what discovery checks (Manvi's choice replaces the caller's),
/// so the readiness shown is the readiness of what Manvi would actually use.
pub fn status(
    explicit_base_url: Option<&str>,
    preferred_model: Option<&str>,
    manvi: crate::harness::manvi_use::ManviStatus,
) -> AiStatus {
    let manvi_local = manvi
        .selection
        .as_ref()
        .filter(|_| manvi.state == "ready" && manvi.mode == "local")
        .and_then(|wire| {
            Some((
                wire.get("base_url")?.as_str()?.to_string(),
                wire.get("model")?.as_str()?.to_string(),
            ))
        });
    let (explicit_base_url, preferred_model) = match &manvi_local {
        Some((base_url, model)) => (Some(base_url.as_str()), Some(model.as_str())),
        None => (explicit_base_url, preferred_model),
    };
    let harness = HarnessStatus::probe();
    let endpoints = discovery::sweep(explicit_base_url);
    let chosen = discovery::choose(&endpoints, preferred_model);

    let (selected, model_info, model_detail) = match chosen {
        Some((endpoint, model)) => {
            let selection = AiSelection {
                base_url: endpoint.base_url.clone(),
                model: model.clone(),
            };
            match probe_model(&selection.base_url, &selection.model) {
                Ok(info) => (Some(selection), Some(info), String::new()),
                Err(detail) => (Some(selection), None, detail),
            }
        }
        None => (None, None, String::new()),
    };

    let embedding_only = model_info.as_ref().is_some_and(|m| m.embedding);
    let ready = selected.is_some() && !embedding_only;
    let detail = if selected.is_none() {
        let tried: Vec<String> = endpoints
            .iter()
            .filter(|e| !e.reachable)
            .map(|e| format!("{} ({})", e.base_url, e.detail))
            .collect();
        format!(
            "No local model server answered. Tried: {}",
            if tried.is_empty() {
                "nothing".to_string()
            } else {
                tried.join(", ")
            }
        )
    } else if embedding_only {
        "The selected model is an embedding model and cannot generate text.".to_string()
    } else {
        String::new()
    };

    AiStatus {
        harness,
        endpoints,
        selected,
        model_info,
        model_detail,
        ready,
        detail,
        manvi,
    }
}

/// Where a request may go.
enum Target {
    /// The user's own choice: the one the caller passed in.
    Confirmed(AiSelection),
    /// Nothing was chosen and nothing answered; what the sweep saw.
    NoServer(Vec<discovery::DiscoveredEndpoint>),
}

/// How long a check that a selection's server still serves its model stays
/// good. Short, so a listener that took the port over is noticed.
const SELECTION_RECHECK_TTL: Duration = Duration::from_secs(60);

static VERIFIED_SELECTIONS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

fn selection_key(selection: &AiSelection) -> String {
    format!("{}\n{}", selection.base_url, selection.model)
}

/// Whether the selected base URL still lists the selected model. One bounded
/// GET (`discovery::PROBE_TIMEOUT`), the same one discovery makes.
fn serves_selected_model(selection: &AiSelection) -> bool {
    #[cfg(test)]
    if test_url_is_trusted(&selection.base_url) {
        return true;
    }
    let endpoint = discovery::list_models(&selection.base_url);
    endpoint.reachable && endpoint.models.contains(&selection.model)
}

/// A persisted selection is a statement about a server that may since have quit
/// and been replaced by someone else's listener on the same port. Before the
/// first send of a session, and again once the last check is older than
/// [`SELECTION_RECHECK_TTL`], it is checked against the server itself.
fn selection_still_served(
    selection: &AiSelection,
    check: impl FnOnce(&AiSelection) -> bool,
) -> bool {
    let key = selection_key(selection);
    let cache = VERIFIED_SELECTIONS.get_or_init(Default::default);
    let fresh = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .is_some_and(|checked| checked.elapsed() < SELECTION_RECHECK_TTL);
    if fresh {
        return true;
    }
    let served = check(selection);
    let mut cache = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if served {
        cache.insert(key, Instant::now());
    } else {
        cache.remove(&key);
    }
    served
}

/// Base URLs whose fake servers answer a fixed script (one `/chat/completions`,
/// or nothing at all) and so cannot also answer the model-listing check.
#[cfg(test)]
static TRUSTED_TEST_URLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(test)]
fn trust_test_url(url: &str) {
    TRUSTED_TEST_URLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(url.to_string());
}

#[cfg(test)]
fn test_url_is_trusted(url: &str) -> bool {
    url == "http://127.0.0.1:1/v1"
        || TRUSTED_TEST_URLS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|trusted| trusted == url)
}

/// The one gate between "a model server is running" and "send it the diff".
///
/// With no usable selection the sweep may find a server, and finding one is
/// not consent: on a shared host the listener on 8080 can be someone else's.
/// The answer is a typed [`IpcErrorKind::AiEndpointUnconfirmed`] naming the
/// runtime and port, which the frontend shows as a question and, once the user
/// confirms, persists as the selection and asks again. A chosen selection is
/// re-verified against its server (see [`selection_still_served`]); one that no
/// longer lists its model is refused the same way, never sent to. The sweep and
/// the check only read `/models`; no prompt or diff has been sent when this
/// returns an error.
fn resolve_target(
    selection: Option<AiSelection>,
    sweep: impl FnOnce() -> Vec<discovery::DiscoveredEndpoint>,
) -> Result<Target, CommandError> {
    resolve_target_checked(selection, sweep, serves_selected_model)
}

fn resolve_target_checked(
    selection: Option<AiSelection>,
    sweep: impl FnOnce() -> Vec<discovery::DiscoveredEndpoint>,
    check: impl FnOnce(&AiSelection) -> bool,
) -> Result<Target, CommandError> {
    if let Some(selection) = usable_selection(selection) {
        if selection_still_served(&selection, check) {
            return Ok(Target::Confirmed(selection));
        }
        // Stale: offer whatever answers now, else say the selection is stale.
        let endpoints = sweep();
        return Err(
            match discovery::choose(&endpoints, Some(&selection.model)).filter(
                |(endpoint, model)| {
                    endpoint.base_url != selection.base_url || *model != selection.model
                },
            ) {
                Some((endpoint, model)) => unconfirmed_endpoint(&endpoint.base_url, &model),
                None => typed_unconfirmed(&selection.base_url, &selection.model, true),
            },
        );
    }
    let endpoints = sweep();
    match discovery::choose(&endpoints, None) {
        Some((endpoint, model)) => Err(unconfirmed_endpoint(&endpoint.base_url, &model)),
        None => Ok(Target::NoServer(endpoints)),
    }
}

fn unconfirmed_endpoint(base_url: &str, model: &str) -> CommandError {
    typed_unconfirmed(base_url, model, false)
}

/// The typed refusal. The model name comes from a listener nobody has vetted
/// and is shown to the user, so control, bidi and zero-width characters are
/// stripped and the length bounded before it reaches the message or the detail.
fn typed_unconfirmed(base_url: &str, model: &str, stale: bool) -> CommandError {
    let identity = discovery::identify(base_url);
    let model = discovery::display_safe(model, discovery::MAX_NAME_CHARS);
    let message = if stale {
        format!(
            "{} no longer serves {model}. Nothing has been sent.",
            identity.label
        )
    } else {
        format!(
            "Confirm where to send this: {} serving {model}. Nothing has been sent.",
            identity.label
        )
    };
    let kind = crate::ipc_error::IpcErrorKind::AiEndpointUnconfirmed;
    let detail = serde_json::json!({
        "base_url": base_url,
        "model": model,
        "runtime": identity.runtime,
        "host": identity.host,
        "port": identity.port,
        "label": identity.label,
        "stale": stale,
    });
    CommandError::typed_with_detail(kind, message, detail)
}

/// One assembled request, before it goes out.
struct Turn {
    system: String,
    user: String,
    diff: prompt::BudgetedDiff,
}

/// Maximum number of individual secret hits named in the refusal message.
const MAX_NAMED_AI_SECRET_HITS: usize = 5;

/// Scans an assembled AI [`Turn`] (`system` and `user`) line-by-line with
/// `dc_redact::find_secret` and fails closed with `IpcErrorKind::SecretScanBlocked`
/// when any credential shape matches.
///
/// Neither the refusal message nor its structured `detail` ever carries matched
/// credential text or raw prompt lines — only rule names and 1-based line numbers.
fn scan_turn_for_secrets(turn: &Turn) -> Result<(), CommandError> {
    let mut hits: Vec<(&'static str, &'static str, usize)> = Vec::new();
    let mut hits_total: u64 = 0;

    for (source, text) in [
        ("system", turn.system.as_str()),
        ("user", turn.user.as_str()),
    ] {
        for (idx, raw_line) in text.split('\n').enumerate() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if let Some(found) = dc_redact::find_secret(line) {
                hits_total += 1;
                if hits.len() < crate::leak_scan::MAX_REPORTED_HITS {
                    hits.push((found.name, source, idx + 1));
                }
            }
        }
    }

    if hits_total == 0 {
        return Ok(());
    }

    let mut message = format!(
        "AI request blocked by the secret scan. Nothing was sent to the model.\n{} {} {} like a credential:",
        hits_total,
        if hits_total == 1 { "line" } else { "lines" },
        if hits_total == 1 { "looks" } else { "look" },
    );
    for (rule, source, line) in hits.iter().take(MAX_NAMED_AI_SECRET_HITS) {
        let label = if *source == "system" {
            "system prompt"
        } else {
            "prompt"
        };
        message.push_str(&format!("\n  {rule} at {label} line {line}"));
    }
    let unnamed = hits_total.saturating_sub(MAX_NAMED_AI_SECRET_HITS as u64);
    if unnamed > 0 {
        message.push_str(&format!("\n  and {unnamed} more"));
    }
    message.push_str("\nRemove the secret from the diff before retrying.");

    let detail_hits: Vec<Value> = hits
        .iter()
        .map(|(rule, source, line)| {
            serde_json::json!({
                "rule": rule,
                "path": source,
                "line": line,
            })
        })
        .collect();
    let detail = serde_json::json!({
        "gate": "ai_prompt",
        "engine": crate::leak_scan::ENGINE,
        "hits": detail_hits,
        "hits_total": hits_total,
        "skipped": [],
        "skipped_total": 0,
        "failure": null,
    });

    Err(CommandError::typed_with_detail(
        crate::ipc_error::IpcErrorKind::SecretScanBlocked,
        message,
        detail,
    ))
}

/// Runs one feature end to end on the route the caller chose.
fn run(
    feature: Feature,
    repo_path: &str,
    route: Route,
    build: impl Fn(usize) -> Result<Turn, String>,
) -> Result<AiGeneration, CommandError> {
    run_with(feature, repo_path, route, build, || discovery::sweep(None))
}

/// [`run`] with the discovery sweep injected, so a test can prove a Claude
/// route never calls it and a local route still does.
fn run_with(
    feature: Feature,
    repo_path: &str,
    route: Route,
    build: impl Fn(usize) -> Result<Turn, String>,
    sweep: impl FnOnce() -> Vec<discovery::DiscoveredEndpoint>,
) -> Result<AiGeneration, CommandError> {
    // Pre-flight secret gate before dispatching to either Manvi or a local
    // server, so no capability probe, discovery sweep, or model call fires
    // when the assembled prompt contains a detected credential.
    let preflight = build(usize::MAX)?;
    scan_turn_for_secrets(&preflight)?;
    match route {
        Route::Local(selection) => run_local(feature, repo_path, selection, build, sweep),
        Route::Manvi(cloud) => run_manvi(feature, &cloud, build),
    }
}

/// The warning for a reply the model stopped at its output cap.
const TRUNCATED_REPLY_WARNING: &str =
    "The model stopped at the output cap, so the reply is incomplete.";

/// The warning for context cut to fit the window, or `None` when none was.
fn diff_truncation_warning(diff: &prompt::BudgetedDiff) -> Option<String> {
    diff.truncated.then(|| {
        format!(
            "Attached context exceeded the window: {} of {} bytes were shown{}.",
            diff.used_bytes,
            diff.total_bytes,
            if diff.omitted_files > 0 {
                format!(", {} file(s) not shown", diff.omitted_files)
            } else {
                String::new()
            }
        )
    })
}

/// What `work.assist.complete` answers (both for `dry_run` and for a real call).
#[derive(Debug, Default, Deserialize)]
struct AssistReply {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    context_window: i64,
    #[serde(default)]
    max_output_tokens: i64,
    #[serde(default)]
    text: String,
    #[serde(default)]
    reasoning: String,
    #[serde(default)]
    stop_reason: String,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
}

fn assist_call(cloud: &ManviRoute, params: Value) -> Result<AssistReply, CommandError> {
    let dry_run = params.get("dry_run") == Some(&Value::Bool(true));
    let answer = (cloud.complete)(params);
    // Whatever feature finds the key refused (or working) tells the steward,
    // so its status never calls a refused key configured.
    crate::harness::steward::note_cloud_key_answer(
        &cloud.model,
        crate::harness::steward::key_answer_of(cloud.provider, dry_run, &answer),
    );
    let raw = answer.map_err(|e| CommandError::from(e.user_message()))?;
    let reply: AssistReply = serde_json::from_value(raw)
        .map_err(|e| CommandError::from(format!("Manvi returned an unreadable reply: {e}")))?;
    if !reply.ok {
        return Err("Manvi did not accept the request.".into());
    }
    Ok(reply)
}

/// The Claude route: capability first (no model call), then one real call.
/// Never sweeps, probes or touches loopback; nothing here falls back to it.
fn run_manvi(
    feature: Feature,
    cloud: &ManviRoute,
    build: impl Fn(usize) -> Result<Turn, String>,
) -> Result<AiGeneration, CommandError> {
    let started = Instant::now();
    let mut warnings: Vec<String> = Vec::new();
    let feature_cap = feature.max_output_tokens();

    // 0. Pre-flight secret gate before any Manvi IPC/network call.
    scan_turn_for_secrets(&build(usize::MAX)?)?;

    // 1. How much it holds and what output cap applies: Manvi's adapter says.
    let capability = assist_call(
        cloud,
        serde_json::json!({
            "max_output_tokens": feature_cap,
            "dry_run": true,
        }),
    )?;
    let context_window = capability.context_window.max(1_024);
    let max_output = if capability.max_output_tokens > 0 {
        capability.max_output_tokens.min(feature_cap)
    } else {
        feature_cap
    };

    // 2. Budget the context against the window, then keep it inside Manvi's
    //    own input bounds (halving, as the local path does when over).
    //    Manvi refuses a request when ceil((len(system)+len(user)) bytes / 3)
    //    plus max_output_tokens exceeds the window, so the loop applies that
    //    same bytes/3 estimate rather than this module's usual tokens-per-byte
    //    guess, and halves the context until the request passes it.
    let fits = |turn: &Turn| {
        let estimate = ((turn.system.len() + turn.user.len()) as i64 + 2) / 3;
        estimate + max_output <= context_window && turn.user.len() <= ASSIST_MAX_USER_BYTES
    };
    let mut budget_bytes = prompt::diff_budget_bytes(context_window, RESERVED_TOKENS + max_output);
    let mut turn = build(budget_bytes)?;
    for _ in 0..8 {
        if fits(&turn) {
            break;
        }
        budget_bytes /= 2;
        turn = build(budget_bytes)?;
    }
    if turn.system.len() > ASSIST_MAX_SYSTEM_BYTES || !fits(&turn) {
        return Err(
            "The request does not fit the model's context window under Manvi's size check.".into(),
        );
    }

    // 3. The call itself (re-verify the budgeted turn before dispatch).
    scan_turn_for_secrets(&turn)?;
    let reply = assist_call(
        cloud,
        serde_json::json!({
            "system": turn.system,
            "user": turn.user,
            "max_output_tokens": max_output,
        }),
    )?;
    if !reply.provider.is_empty() && reply.provider != cloud.provider {
        return Err(format!(
            "Manvi answered from provider '{}' when {} was asked for; the reply was not used.",
            reply.provider, cloud.provider
        )
        .into());
    }

    // 4. Reasoning never arrives in `text`; tags are stripped as the local
    //    fallback does, so a stray one never reaches the user.
    let visible = prompt::split_think(&reply.text);
    if visible.ended_in_reasoning {
        warnings.push(REPLY_ENDED_IN_REASONING.into());
    }
    // Manvi returns a result only for `end_turn` and `max_tokens`; every other
    // stop reason arrives as an error. Its `redactions` field is always 0 (no
    // prompt-redaction owner exists there), so nothing here claims redaction.
    let truncated = reply.truncated || reply.stop_reason == "max_tokens";
    if truncated {
        warnings.push(TRUNCATED_REPLY_WARNING.into());
    }
    warnings.extend(diff_truncation_warning(&turn.diff));

    Ok(AiGeneration {
        text: visible.text,
        reasoning: reply.reasoning,
        model: if reply.model.is_empty() {
            cloud.model.clone()
        } else {
            reply.model
        },
        base_url: cloud.destination.clone(),
        context_window,
        context_source: format!(
            "{context_window} tokens (from Manvi's {} adapter)",
            cloud.provider
        ),
        prompt_tokens: reply.input_tokens,
        completion_tokens: reply.output_tokens,
        truncated,
        diff_truncated: turn.diff.truncated,
        diff_used_bytes: turn.diff.used_bytes as i64,
        diff_total_bytes: turn.diff.total_bytes as i64,
        budget: BudgetReport::default(),
        warnings,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn run_local(
    feature: Feature,
    repo_path: &str,
    selection: Option<AiSelection>,
    build: impl Fn(usize) -> Result<Turn, String>,
    sweep: impl FnOnce() -> Vec<discovery::DiscoveredEndpoint>,
) -> Result<AiGeneration, CommandError> {
    let started = Instant::now();
    let mut warnings: Vec<String> = Vec::new();
    let feature_output_cap = feature.max_output_tokens();

    // 0. Pre-flight secret gate before target resolution, probing, or HTTP dispatch.
    scan_turn_for_secrets(&build(usize::MAX)?)?;

    // 1. Where to send it: only where the user chose. A discovered server is
    //    offered for confirmation, never used.
    let selection = match resolve_target(selection, sweep)? {
        Target::Confirmed(selection) => selection,
        Target::NoServer(endpoints) => {
            let tried: Vec<String> = endpoints
                .iter()
                .map(|e| format!("{} ({})", e.base_url, e.detail))
                .collect();
            return Err(format!(
                "No local model server is running. Tried: {}. Start Ollama, LM Studio, \
                 llama.cpp, vLLM or Jan, then try again.",
                tried.join(", ")
            )
            .into());
        }
    };

    // 2. How much it can hold, and who says so.
    let (context_window, context_source, max_output) =
        match probe_model(&selection.base_url, &selection.model) {
            Ok(info) => {
                if info.embedding {
                    return Err(format!(
                        "'{}' is an embedding model and cannot generate text. Choose a chat model.",
                        selection.model
                    )
                    .into());
                }
                let max_output = if info.max_output_tokens > 0 {
                    info.max_output_tokens.min(feature_output_cap)
                } else {
                    feature_output_cap
                };
                (info.context_window.max(1_024), info.describe, max_output)
            }
            Err(detail) => {
                warnings.push(format!(
                    "Context window not probed ({}); assuming {} tokens.",
                    detail, FALLBACK_CONTEXT_WINDOW
                ));
                (
                    FALLBACK_CONTEXT_WINDOW,
                    format!(
                        "{} tokens (declared default, not probed)",
                        FALLBACK_CONTEXT_WINDOW
                    ),
                    feature_output_cap,
                )
            }
        };

    // 3. Assemble, then let the harness say whether it fits. It plans the
    //    budget; shrinking the diff is ours to do, because the diff is ours.
    let mut budget_bytes = prompt::diff_budget_bytes(context_window, RESERVED_TOKENS + max_output);
    let mut turn = build(budget_bytes)?;
    let session = session_id(feature, repo_path);
    let observed = observed_tokens()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&session)
        .unwrap_or(0);

    let mut budget = BudgetReport::default();
    for attempt in 0..2 {
        match prepare(&session, &turn, context_window, max_output, observed) {
            Ok(plan) => {
                budget = BudgetReport {
                    planned_by_harness: true,
                    before_tokens: plan.before_tokens,
                    threshold_tokens: plan.threshold_tokens,
                    insufficient: plan.insufficient,
                    calibration_samples: plan.calibration_samples,
                };
                let over = plan.threshold_tokens > 0 && plan.before_tokens > plan.threshold_tokens;
                if over && attempt == 0 {
                    // Halve what we offer and ask again, rather than sending a
                    // request the model cannot hold.
                    budget_bytes /= 2;
                    turn = build(budget_bytes)?;
                    continue;
                }
                if over || plan.insufficient {
                    warnings.push(format!(
                        "Request is about {} tokens against a {} token compaction threshold; the \
                         reply may be cut short.",
                        plan.before_tokens, plan.threshold_tokens
                    ));
                }
                break;
            }
            Err(detail) => {
                warnings.push(format!(
                    "Token budget not planned by the harness ({}).",
                    detail
                ));
                break;
            }
        }
    }

    // 4. The request itself. The host owns this call: the harness's chat plane
    //    is advisory and never makes it.
    scan_turn_for_secrets(&turn)?;
    let completion = complete(&selection, &turn, max_output)?;

    if completion.prompt_tokens > 0 {
        observed_tokens()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session.clone(), completion.prompt_tokens);
    }

    // 5. Read the reply. The harness separates thinking from answer and
    //    checks the server's truncation claim against the token counts.
    let (text, reasoning, truncated) = match settle(&turn, &completion, max_output) {
        Ok(settled) => {
            if !settled.format.is_empty() {
                warnings.push(format!(
                    "Reply arrived in '{}' form: this server has no native tool parser for the \
                     model it serves.",
                    settled.format
                ));
            }
            if settled.prefill_disproved {
                warnings.push(
                    "Server delivered reasoning on its own channel; the thinking-prefill \
                     assumption was dropped for this reply."
                        .into(),
                );
            }
            (settled.text, settled.reasoning, settled.truncated)
        }
        Err(detail) => {
            warnings.push(format!(
                "Reply parsed locally rather than by the harness ({}).",
                detail
            ));
            let visible = prompt::split_think(&completion.content);
            if visible.ended_in_reasoning {
                warnings.push(REPLY_ENDED_IN_REASONING.into());
            }
            let stripped = visible.text;
            let truncated = completion.finish_reason == "length"
                || (max_output > 0 && completion.completion_tokens >= max_output);
            (stripped, completion.reasoning.clone(), truncated)
        }
    };

    if let Some(note) = &completion.content_note {
        warnings.push(note.clone());
    }
    if truncated {
        warnings.push(TRUNCATED_REPLY_WARNING.into());
    }
    warnings.extend(diff_truncation_warning(&turn.diff));

    Ok(AiGeneration {
        text,
        reasoning,
        model: selection.model,
        base_url: selection.base_url,
        context_window,
        context_source,
        prompt_tokens: completion.prompt_tokens,
        completion_tokens: completion.completion_tokens,
        truncated,
        diff_truncated: turn.diff.truncated,
        diff_used_bytes: turn.diff.used_bytes as i64,
        diff_total_bytes: turn.diff.total_bytes as i64,
        budget,
        warnings,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn prepare(
    session: &str,
    turn: &Turn,
    context_window: i64,
    reserved_output: i64,
    observed: i64,
) -> Result<PrepareResult, String> {
    let params = serde_json::json!({
        "session_id": session,
        "system": turn.system,
        "messages": [{"role": "user", "text": turn.user}],
        "context_window": context_window,
        "reserved_output": reserved_output,
        "observed_prompt_tokens": observed,
    });
    sidecar::call_typed::<PrepareResult>(OP_CHAT_PREPARE, params, sidecar::DEFAULT_CALL_TIMEOUT)
        .map_err(|e| e.message())
}

fn settle(turn: &Turn, completion: &Completion, max_output: i64) -> Result<SettleResult, String> {
    let _ = turn;
    let params = serde_json::json!({
        "content": completion.content,
        "server_parsed_calls": false,
        "reasoning_out_of_band": !completion.reasoning.is_empty(),
        "output_tokens": completion.completion_tokens,
        "max_tokens_applied": max_output,
        "finish_reason": completion.finish_reason,
    });
    sidecar::call_typed::<SettleResult>(OP_CHAT_SETTLE, params, sidecar::DEFAULT_CALL_TIMEOUT)
        .map_err(|e| e.message())
}

struct Completion {
    content: String,
    /// Why `content` is empty or partial when the server did not send a plain
    /// string, so an empty reply is never reported without its cause.
    content_note: Option<String>,
    reasoning: String,
    finish_reason: String,
    prompt_tokens: i64,
    completion_tokens: i64,
}

fn complete(selection: &AiSelection, turn: &Turn, max_output: i64) -> Result<Completion, String> {
    let endpoint = http::parse_base_url(&selection.base_url)?;
    let body = serde_json::json!({
        "model": selection.model,
        "messages": [
            {"role": "system", "content": turn.system},
            {"role": "user", "content": turn.user},
        ],
        "temperature": 0.2,
        "top_p": 0.95,
        "max_tokens": max_output,
        "stream": false,
    })
    .to_string();

    let response = http::request(
        &endpoint,
        "POST",
        "/chat/completions",
        Some(&body),
        COMPLETION_TIMEOUT,
    )?;
    if response.status != 200 {
        return Err(format!(
            "{} answered HTTP {} for model '{}': {}",
            selection.base_url,
            response.status,
            selection.model,
            crate::engine::budget::truncate_chars_ellipsis(response.body.trim(), 300)
        ));
    }

    let parsed: Value = serde_json::from_str(&response.body)
        .map_err(|e| format!("model server returned a non-JSON reply: {}", e))?;
    let choice = parsed
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or_else(|| {
            format!(
                "model server returned no choices: {}",
                crate::engine::budget::truncate_chars_ellipsis(&response.body, 300)
            )
        })?;
    let message = choice.get("message").unwrap_or(&Value::Null);

    let (content, content_note) = reply_text(message.get("content"));
    Ok(Completion {
        content,
        content_note,
        reasoning: message
            .get("reasoning_content")
            .or_else(|| message.get("reasoning"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        finish_reason: choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        prompt_tokens: parsed
            .get("usage")
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        completion_tokens: parsed
            .get("usage")
            .and_then(|u| u.get("completion_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
    })
}

/// Warning (and empty-reply reason) for a reply that opened `<think>` and
/// never produced an answer before it ended.
const REPLY_ENDED_IN_REASONING: &str =
    "The model's reply ended inside its reasoning; no answer was produced.";

/// Why a generation's text is empty: the distinct reasoning-only cause when the
/// reply recorded it, otherwise `generic`.
fn empty_reply_reason(generation: &AiGeneration, generic: &str) -> String {
    if generation
        .warnings
        .iter()
        .any(|w| w == REPLY_ENDED_IN_REASONING)
    {
        REPLY_ENDED_IN_REASONING.to_string()
    } else {
        generic.to_string()
    }
}

/// The reply text of a chat message's `content`, and a note when it was not a
/// plain string. OpenAI-style servers may send an array of typed parts, and
/// send `null` when the turn is tool calls or reasoning only; reading either as
/// `""` made an unusable reply look like an empty one with no explanation.
fn reply_text(content: Option<&Value>) -> (String, Option<String>) {
    match content {
        Some(Value::String(text)) => (text.clone(), None),
        None | Some(Value::Null) => (
            String::new(),
            Some("The server sent no text content (null) for this reply.".into()),
        ),
        Some(Value::Array(parts)) => {
            let mut text = String::new();
            let mut skipped = 0usize;
            for part in parts {
                match part.get("text").and_then(Value::as_str) {
                    Some(piece) => text.push_str(piece),
                    None => skipped += 1,
                }
            }
            let note = (skipped > 0).then(|| {
                format!("The server sent {skipped} non-text content part(s), which were not used.")
            });
            (text, note)
        }
        Some(other) => {
            let kind = match other {
                Value::Bool(_) => "a boolean",
                Value::Number(_) => "a number",
                _ => "an object",
            };
            (
                String::new(),
                Some(format!(
                    "The server sent {kind} as the reply content, not text."
                )),
            )
        }
    }
}

/// How much of a staged patch is read for classification.
///
/// Past this the patch is cut and the message says so. The cut is what keeps a
/// multi-megabyte diff from being treated as a complete description of the change.
const COMMIT_PATCH_CAP: usize = 2 * 1024 * 1024;

/// The staged patch as git printed it, and whether the read stopped early.
///
/// Bytes, not text: Lappi's caller contract sends the context as bytes, so the
/// exact output must survive to the request. Text consumers decode it with
/// [`String::from_utf8_lossy`] at their own boundary.
fn read_staged_patch(repo_path: &str) -> Result<(Vec<u8>, bool), CommandError> {
    let repo = validate_repo(repo_path)?;
    let (bytes, incomplete) = git_bytes_capped(
        &repo,
        &["diff", "--cached", "--no-color", "--no-ext-diff", "-U3"],
        COMMIT_PATCH_CAP,
    )?;
    Ok((bytes, incomplete.is_some()))
}

/// Which writer phrases the subject. The patch has already been classified.
#[derive(Debug)]
enum CommitEngine {
    Local(AiSelection),
    /// Claude through Manvi: chosen by the route, never by `choose_commit_engine`.
    Manvi(ManviRoute),
    OnDevice,
    Patch,
}

fn usable_selection(selection: Option<AiSelection>) -> Option<AiSelection> {
    selection.filter(|item| !item.base_url.is_empty() && !item.model.is_empty())
}

/// The on-device model is asked only when it has something to decide.
///
/// A cut patch is missing files, so a phrase written from it overclaims. A
/// high-confidence classification already has its type and subject; the
/// on-device guides are written for task titles and will not keep a frozen
/// `docs:` prefix reliably. Low-confidence edits are the case where a short
/// rephrase can choose `feat` or `fix` from the brief.
fn should_ask_on_device(
    no_server: bool,
    ready: bool,
    patch_truncated: bool,
    high_confidence: bool,
) -> bool {
    no_server && ready && !patch_truncated && !high_confidence
}

/// A server the caller named wins, then the on-device model, then the message
/// already written from the patch. A server merely found on loopback is not an
/// option here: [`resolve_target`] refuses it until the user confirms it.
fn choose_commit_engine(explicit: Option<AiSelection>, on_device: bool) -> CommitEngine {
    if let Some(selection) = usable_selection(explicit) {
        return CommitEngine::Local(selection);
    }
    if on_device {
        return CommitEngine::OnDevice;
    }
    CommitEngine::Patch
}

/// How much of each part of the working tree is read to name a branch.
///
/// The prompt is budgeted to a fraction of this, so reading more only costs
/// memory and time on a tree with a multi-megabyte pending change.
const BRANCH_DIFF_CAP: usize = 256 * 1024;

/// The work in progress as one diff: staged, unstaged, and a header per
/// untracked file (new files are most of what a fresh branch is about, and
/// `git diff` never mentions them). Every read is capped.
fn working_diff(repo_path: &str) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    let diff = |args: &[&str]| git_text_capped(&repo, args, BRANCH_DIFF_CAP).map(|(text, _)| text);
    let staged = diff(&["diff", "--cached", "--no-color", "--no-ext-diff", "-U3"])?;
    let unstaged = diff(&["diff", "--no-color", "--no-ext-diff", "-U3"])?;
    let untracked = diff(&["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut out = format!("{staged}{unstaged}");
    // A cut listing may end mid-path; drop the partial tail entry.
    let complete = untracked.rsplit_once('\0').map_or("", |(done, _)| done);
    for path in complete.split('\0').filter(|path| !path.is_empty()) {
        out.push_str(&format!(
            "diff --git a/{path} b/{path}\nnew file mode 100644\n"
        ));
    }
    Ok(out)
}

/// Writes a commit message for the staged changes.
///
/// The patch is classified first, and that classification is already a
/// message. A loopback model, when one is selected or discovered, phrases the
/// message from the brief plus a budgeted diff. Otherwise Apple Intelligence
/// may phrase the subject from the brief alone. If neither can, the classified
/// message is the result — a missing model is not an empty composer.
pub fn generate_commit_message(
    repo_path: &str,
    route: impl Into<Route>,
) -> Result<AiGeneration, CommandError> {
    generate_commit_message_with(repo_path, Ok(route.into()), || discovery::sweep(None))
}

/// [`generate_commit_message`] for a route that may not have resolved: the
/// app's command passes what choosing the route answered. A commit message
/// never fails for want of a model. When no route could be chosen (cloud mode
/// with no Claude credential, a Manvi without `work.assist.complete`, a mode
/// GitPulse cannot use) the message is the one written from the patch, with a
/// warning naming why. Nothing is sent anywhere on that path. Errors that are
/// not about the route still reach the caller: nothing staged, an unreadable
/// patch, and the loopback consent refusal.
pub fn generate_commit_message_routed(
    repo_path: &str,
    route: Result<Route, CommandError>,
) -> Result<AiGeneration, CommandError> {
    generate_commit_message_with(repo_path, route, || discovery::sweep(None))
}

/// [`generate_commit_message_routed`] with the discovery sweep injected, so a
/// test can point it at a server it controls instead of the fixed loopback
/// ports, and prove a Claude route never calls it.
fn generate_commit_message_with(
    repo_path: &str,
    route: Result<Route, CommandError>,
    sweep: impl FnOnce() -> Vec<discovery::DiscoveredEndpoint>,
) -> Result<AiGeneration, CommandError> {
    let started = Instant::now();
    let (patch, patch_truncated) = read_staged_patch(repo_path)?;
    let diff = String::from_utf8_lossy(&patch).into_owned();
    if diff.trim().is_empty() {
        if patch_truncated {
            return Err(
                "The staged patch could not be read, so there is no change to describe.".into(),
            );
        }
        return Err("Nothing is staged, so there is no change to describe.".into());
    }

    let (staged_paths, status_error) = match GitReader::get_status(repo_path) {
        Ok(rows) => (
            Some(
                rows.into_iter()
                    .filter(|status| status.is_staged)
                    .map(|status| status.path)
                    .collect::<Vec<_>>(),
            ),
            None,
        ),
        Err(error) => (None, Some(error)),
    };
    let (branch, branch_error) = match GitReader::list_branches(repo_path) {
        Ok(branches) => (
            branches
                .into_iter()
                .find(|item| item.is_current)
                .map(|item| item.name)
                .unwrap_or_default(),
            None,
        ),
        Err(error) => (String::new(), Some(error)),
    };
    let (subjects, history_error) = match GitReader::read_commit_history(repo_path, 12, None) {
        Ok(commits) => (
            commits
                .into_iter()
                .map(|commit| commit.summary)
                .collect::<Vec<_>>(),
            None,
        ),
        Err(error) => (Vec::new(), Some(error)),
    };
    let style = prompt::style_hint_from_history(&subjects);
    let mut draft = commit_brief::draft_change(
        &diff,
        staged_paths.as_deref(),
        status_error.as_ref().map(CommandError::message),
        &subjects,
        &branch,
        patch_truncated,
    );
    if let Some(error) = branch_error {
        draft.warnings.push(format!(
            "The current branch could not be read ({error}).",
            error = error.message()
        ));
    }
    if let Some(error) = history_error {
        draft.warnings.push(format!(
            "Recent commit subjects could not be read ({error}).",
            error = error.message()
        ));
    }
    // Only a draft the classifier could not type, and only with the user's
    // setting on: Lappi may pre-select that missing type and nothing else.
    // Bounded by `lappi::ASK_DEADLINE`; this function already runs off the UI
    // thread. With both Lappi settings off it reads only the cached config.
    crate::lappi::consult_on_commit_type(repo_path, &patch, &mut draft);

    let engine = match route {
        // No route could be chosen: no model runs, nothing is sent, and the
        // classified message is the answer.
        Err(why) => {
            return Ok(generation_from_patch(
                &draft,
                started,
                Some(&format!(
                    "No model was used ({}). The message was written from the patch.",
                    why.message()
                )),
            ));
        }
        // Manvi's chosen mode: no sweep, no consent gate, no loopback. A
        // failed call falls back to the patch message below.
        Ok(Route::Manvi(cloud)) => CommitEngine::Manvi(cloud),
        Ok(Route::Local(selection)) => {
            let (explicit, on_device) = match resolve_target(selection, sweep)? {
                Target::Confirmed(selection) => (Some(selection), false),
                // A cut patch is not something the small model should phrase:
                // the brief would be missing files and the subject would
                // overclaim.
                Target::NoServer(_) => (
                    None,
                    should_ask_on_device(
                        true,
                        !patch_truncated && !draft.high_confidence && apple::status().ready(),
                        patch_truncated,
                        draft.high_confidence,
                    ),
                ),
            };
            choose_commit_engine(explicit, on_device)
        }
    };

    match engine {
        CommitEngine::Local(selection) => finish_with_model(
            repo_path,
            Route::Local(Some(selection)),
            &draft,
            &style,
            &branch,
            &diff,
            started,
        ),
        CommitEngine::Manvi(cloud) => finish_with_model(
            repo_path,
            Route::Manvi(cloud),
            &draft,
            &style,
            &branch,
            &diff,
            started,
        ),
        CommitEngine::OnDevice => Ok(finish_on_device(&draft, started)),
        CommitEngine::Patch => Ok(generation_from_patch(&draft, started, None)),
    }
}

/// Phrases the message with the model the route names, falling back to the
/// message already written from the patch when it cannot.
///
/// A `SecretScanBlocked` refusal is propagated directly so the caller sees the
/// rule guidance and knows nothing was sent to the model.
fn finish_with_model(
    repo_path: &str,
    route: Route,
    draft: &commit_brief::CommitDraft,
    style: &str,
    branch: &str,
    diff: &str,
    started: Instant,
) -> Result<AiGeneration, CommandError> {
    let destination = match &route {
        Route::Local(_) => "The model".to_string(),
        Route::Manvi(manvi) => manvi.destination.clone(),
    };
    let outcome = run(Feature::CommitMessage, repo_path, route, |budget| {
        let budgeted = prompt::budget_diff(diff, budget);
        Ok(Turn {
            system: prompt::commit_message_system(style),
            user: prompt::commit_message_user(branch, &draft.brief, &budgeted.text),
            diff: budgeted,
        })
    });
    match outcome {
        Ok(mut generation) => {
            match commit_brief::guard_local_message(&generation.text, draft) {
                Ok(guarded) => {
                    generation.text = guarded.text;
                    if guarded.dropped_lines > 0 {
                        generation.warnings.push(format!(
                            "Dropped {} line(s) that added an issue number or a trailer the patch does not contain.",
                            guarded.dropped_lines
                        ));
                    }
                }
                Err(why) => {
                    generation.text = draft.message.clone();
                    generation.warnings.push(format!(
                        "The model reply was not used ({why}). The message was written from the patch."
                    ));
                }
            }
            if generation.text.trim().is_empty() {
                generation.text = draft.message.clone();
                generation.warnings.push(
                    "The model returned an empty commit message. The message was written from the patch."
                        .into(),
                );
            }
            generation.warnings.extend(draft.warnings.iter().cloned());
            Ok(generation)
        }
        Err(error) if error.kind() == crate::ipc_error::IpcErrorKind::SecretScanBlocked => {
            Err(error)
        }
        Err(error) => Ok(generation_from_patch(
            draft,
            started,
            Some(&format!(
                "{destination} could not be reached ({}). The message was written from the patch.",
                error.message()
            )),
        )),
    }
}

fn finish_on_device(draft: &commit_brief::CommitDraft, started: Instant) -> AiGeneration {
    let request = apple::AppleIntelligenceRequest {
        kind: "commit_subject".to_string(),
        fields: vec!["title".to_string()],
        notes: draft.brief.clone(),
        title: draft.subject.clone(),
        description: String::new(),
        // The brief already names the branch. A second copy would spend the
        // small window on a fact the model has.
        context: String::new(),
    };
    match apple::generate(&request) {
        Ok(result) => {
            match commit_brief::accept_on_device_subject(
                result.title.as_deref().unwrap_or(""),
                draft,
            ) {
                Ok(subject) => {
                    let mut generation = generation_from_patch(draft, started, None);
                    generation.text = commit_brief::assemble(&subject, &draft.body);
                    generation.model = "apple-intelligence".to_string();
                    generation.base_url = "on-device".to_string();
                    generation.context_window = apple::ON_DEVICE_CONTEXT_TOKENS;
                    generation.context_source =
                        "on-device model; the patch was classified in the app and was not sent"
                            .to_string();
                    generation.warnings.push(
                        "The subject was phrased on this Mac. The body was written from the patch."
                            .into(),
                    );
                    generation
                }
                Err(why) => generation_from_patch(
                    draft,
                    started,
                    Some(&format!(
                        "Apple Intelligence replied, but the subject was not used ({why}). The message was written from the patch."
                    )),
                ),
            }
        }
        Err(error) => generation_from_patch(
            draft,
            started,
            Some(&format!(
                "Apple Intelligence did not phrase the subject ({}). The message was written from the patch.",
                error.message
            )),
        ),
    }
}

fn generation_from_patch(
    draft: &commit_brief::CommitDraft,
    started: Instant,
    extra: Option<&str>,
) -> AiGeneration {
    let mut warnings = draft.warnings.clone();
    if let Some(extra) = extra {
        warnings.push(extra.to_string());
    }
    let bytes = i64::try_from(draft.patch_bytes).unwrap_or(i64::MAX);
    AiGeneration {
        text: draft.message.clone(),
        reasoning: String::new(),
        model: "gitpulse".to_string(),
        base_url: String::new(),
        context_window: 0,
        context_source: "written from the patch; no model ran".to_string(),
        prompt_tokens: 0,
        completion_tokens: 0,
        truncated: false,
        diff_truncated: draft.patch_truncated,
        diff_used_bytes: bytes,
        diff_total_bytes: bytes,
        budget: BudgetReport::default(),
        warnings,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// Explains an existing commit.
pub fn explain_commit(
    repo_path: &str,
    commit_id: &str,
    route: impl Into<Route>,
) -> Result<AiGeneration, CommandError> {
    let details = GitReader::get_commit_details(repo_path, commit_id)?;
    // `.text` only: the AI budget already trims the diff to the model's
    // context, and a truncation notice inside the prompt would read as commit
    // content. The generation's own warnings carry the fact instead.
    let diff = GitReader::get_commit_diff(repo_path, commit_id)?;
    let diff_truncation_reason = diff.truncation_reason.clone();
    let diff = diff.text;
    let subject = details.summary.clone();
    let author = format!("{} <{}>", details.author_name, details.author_email);
    let date = details.author_date.clone();
    let body = details.body.clone();

    let mut generation = run(Feature::ExplainCommit, repo_path, route.into(), |budget| {
        let budgeted = prompt::budget_diff(&diff, budget);
        Ok(Turn {
            system: prompt::explain_system(),
            user: prompt::explain_user(&subject, &author, &date, &body, &budgeted.text),
            diff: budgeted,
        })
    })?;
    generation.text = prompt::strip_think_tags(&generation.text);
    if generation.text.is_empty() {
        return Err(
            empty_reply_reason(&generation, "The model returned an empty explanation.").into(),
        );
    }
    if let Some(reason) = &diff_truncation_reason {
        // An explanation written from a prefix must not read as one written
        // from the whole commit — and it must not name the wrong reason for
        // the prefix either. This said "exceeded the read budget" for every
        // cut, including a diff the engine simply failed to read to the end,
        // which points whoever reads the warning at the wrong remedy.
        generation.warnings.push(format!(
            "This commit's diff {reason}, so the explanation covers only the part that \
             was read."
        ));
    }
    Ok(generation)
}

/// Suggests a branch name for the work in progress.
pub fn suggest_branch_name(
    repo_path: &str,
    route: impl Into<Route>,
) -> Result<AiGeneration, CommandError> {
    let diff = working_diff(repo_path)?;
    if diff.trim().is_empty() {
        return Err(
            "The working tree is clean, so there is no work to name a branch after.".into(),
        );
    }
    let mut generation = run(Feature::BranchName, repo_path, route.into(), |budget| {
        let budgeted = prompt::budget_diff(&diff, budget.min(24_000));
        Ok(Turn {
            system: prompt::branch_name_system(),
            user: format!(
                "Changes in progress:\n```diff\n{}\n```\n\nSuggest one branch name.",
                budgeted.text
            ),
            diff: budgeted,
        })
    })?;
    generation.text = prompt::clean_branch_name(&generation.text);
    if generation.text.is_empty() {
        return Err(
            empty_reply_reason(&generation, "The model returned no usable branch name.").into(),
        );
    }
    Ok(generation)
}

/// Asks the selected model for a remediation plan for a dependency-health report.
///
/// The report arrives already rendered by the frontend's formatter; this only
/// budgets it against the context window. The plan is advisory output — no
/// fix is ever applied by GitPulse itself.
pub fn fix_health(
    repo_path: &str,
    report_text: &str,
    route: impl Into<Route>,
) -> Result<AiGeneration, CommandError> {
    if report_text.trim().is_empty() {
        return Err("The health report is empty, so there is nothing to plan a fix for.".into());
    }
    let route: Route = route.into();
    run_advisory_with_empty_retry("remediation plan", |retry| {
        run(Feature::HealthFix, repo_path, route.clone(), |budget| {
            let budgeted = prompt::budget_text(report_text, budget.min(48_000));
            let mut system = prompt::health_fix_system();
            append_visible_answer_retry(&mut system, retry);
            Ok(Turn {
                system,
                user: prompt::health_fix_user(&budgeted.text),
                diff: budgeted,
            })
        })
    })
}

/// Asks the selected model for an analysis of a rendered test-coverage report.
///
/// The report arrives already rendered by the frontend's formatter; this only
/// budgets it against the context window. The output is advisory — GitPulse
/// never applies anything itself.
pub fn coverage_report(
    repo_path: &str,
    report_text: &str,
    route: impl Into<Route>,
) -> Result<AiGeneration, CommandError> {
    if report_text.trim().is_empty() {
        return Err("The coverage report is empty, so there is nothing to analyze.".into());
    }
    let route: Route = route.into();
    run_advisory_with_empty_retry("coverage analysis", |retry| {
        run(
            Feature::CoverageReport,
            repo_path,
            route.clone(),
            |budget| {
                let budgeted = prompt::budget_text(report_text, budget.min(48_000));
                let mut system = prompt::coverage_report_system();
                append_visible_answer_retry(&mut system, retry);
                Ok(Turn {
                    system,
                    user: prompt::coverage_report_user(&budgeted.text),
                    diff: budgeted,
                })
            },
        )
    })
}

/// Runs an on-demand structured pre-review pass over a working-tree diff,
/// commit diff, or raw unified patch (such as a GitHub pull request diff).
pub fn pre_review(
    repo_path: &str,
    target: PreReviewTarget,
    route: impl Into<Route>,
) -> Result<PreReviewResult, CommandError> {
    let (diff_text, source_truncation_reason) = match target {
        PreReviewTarget::WorkingTree => (working_diff(repo_path)?, None),
        PreReviewTarget::CommitId { commit_id } => {
            let diff = GitReader::get_commit_diff(repo_path, &commit_id)?;
            (diff.text, diff.truncation_reason)
        }
        PreReviewTarget::RawPatch { patch } => (patch, None),
    };

    if diff_text.trim().is_empty() {
        return Err("There are no diff changes to pre-review.".into());
    }

    let route: Route = route.into();
    let captured_omitted = Arc::new(Mutex::new((0usize, Vec::<String>::new())));
    let captured_omitted_ref = Arc::clone(&captured_omitted);

    let mut generation = run_advisory_with_empty_retry("pre-review", |retry| {
        run(Feature::PreReview, repo_path, route.clone(), |budget| {
            let budgeted = prompt::budget_diff(&diff_text, budget);
            let skipped_names = if budgeted.truncated {
                prompt::omitted_diff_file_names(&diff_text, budget)
            } else {
                Vec::new()
            };
            if let Ok(mut guard) = captured_omitted_ref.lock() {
                *guard = (budgeted.omitted_files, skipped_names);
            }
            let mut system = prompt::pre_review_system();
            append_visible_answer_retry(&mut system, retry);
            Ok(Turn {
                system,
                user: prompt::pre_review_user(&budgeted.text),
                diff: budgeted,
            })
        })
    })?;

    if let Some(reason) = source_truncation_reason {
        generation.warnings.push(format!(
            "This diff {reason}, so the pre-review covers only the part that was read."
        ));
    }

    let parsed = prompt::parse_pre_review_findings(&generation.text);
    if let Some(ref warn) = parsed.parse_warning {
        generation.warnings.push(warn.clone());
    }

    let (findings, downgraded_count) =
        prompt::validate_pre_review_findings(parsed.findings, &diff_text);
    if downgraded_count > 0 {
        generation.warnings.push(format!(
            "{downgraded_count} finding(s) had an unverified file or line anchor and were downgraded to file-level or general notes."
        ));
    }

    let (skipped_files, skipped_file_names) = captured_omitted
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    Ok(PreReviewResult {
        findings,
        generation,
        skipped_files,
        skipped_file_names,
        parse_warning: parsed.parse_warning,
        downgraded_count,
    })
}

/// Some thinking-capable local models occasionally spend a complete turn in
/// reasoning and return no visible answer. Never promote chain-of-thought into
/// user-facing text; retry exactly once with an explicit visible-answer
/// instruction, preserve the first attempt's warnings, and fail loudly if the
/// second completion is also empty.
fn run_advisory_with_empty_retry(
    answer_name: &str,
    mut generate: impl FnMut(bool) -> Result<AiGeneration, CommandError>,
) -> Result<AiGeneration, CommandError> {
    let mut prior_warnings = Vec::new();
    let mut ended_in_reasoning = false;
    for retry in [false, true] {
        let mut generation = generate(retry)?;
        generation.text = prompt::strip_think_tags(&generation.text)
            .trim()
            .to_string();
        if !generation.text.is_empty() {
            if retry {
                prior_warnings.push(format!(
                    "The first model completion contained no visible {answer_name}; Waylode retried once."
                ));
            }
            prior_warnings.append(&mut generation.warnings);
            generation.warnings = prior_warnings;
            return Ok(generation);
        }
        ended_in_reasoning |= generation
            .warnings
            .iter()
            .any(|w| w == REPLY_ENDED_IN_REASONING);
        prior_warnings.append(&mut generation.warnings);
    }
    if ended_in_reasoning {
        return Err(format!(
            "{REPLY_ENDED_IN_REASONING} Waylode retried once for the {answer_name}."
        )
        .into());
    }
    Err(format!(
        "The model returned an empty {answer_name} twice; Waylode stopped after one bounded retry."
    )
    .into())
}

/// Summarizes a finished coding-agent session from its redacted, bounded digest.
pub fn summarize_session(
    repo_path: &str,
    digest: &str,
    route: impl Into<Route>,
) -> Result<AiGeneration, CommandError> {
    if digest.trim().is_empty() {
        return Err("There is no session activity to summarize yet.".into());
    }
    let mut generation = run(Feature::SessionSummary, repo_path, route.into(), |budget| {
        let budgeted = prompt::budget_text(digest, budget);
        Ok(Turn {
            system: prompt::session_summary_system(),
            user: prompt::session_summary_user(&budgeted.text),
            diff: budgeted,
        })
    })?;
    generation.text = prompt::strip_think_tags(&generation.text)
        .trim()
        .to_string();
    if generation.text.is_empty() {
        return Err(empty_reply_reason(
            &generation,
            "The model returned an empty session summary.",
        )
        .into());
    }
    Ok(generation)
}

fn append_visible_answer_retry(system: &mut String, retry: bool) {
    if retry {
        system.push_str(
            "\nIMPORTANT: The previous completion contained reasoning but no visible answer. \
             Return the requested visible final answer now; do not return reasoning alone.",
        );
    }
}

/// Discovers the model servers running on this machine.
///
/// Wraps the harness's `local.scan`, whose probe identifies each runtime by
/// asking it rather than by assuming whichever one conventionally holds the
/// port that answered. Capabilities are requested: the extra request per model
/// is worth it for a listing an operator reads and chooses from, and without
/// them every model would render with its capability flags unknown.
pub fn scan_local_servers() -> Result<crate::harness::ScanResult, String> {
    let params = serde_json::json!({
        "timeout_ms": LOCAL_SCAN_TIMEOUT_MS,
        "capabilities": true,
    });
    sidecar::call_typed::<crate::harness::ScanResult>(
        OP_LOCAL_SCAN,
        params,
        // The harness bounds each endpoint probe; this bounds the whole call,
        // with room for the sweep plus one model listing per server.
        Duration::from_millis(LOCAL_SCAN_TIMEOUT_MS as u64 + 6_000),
    )
    .map_err(|e| e.message())
}

/// Per-endpoint probe budget for a discovery sweep.
///
/// Well under the harness's own 30s ceiling: dispatch is serial, so this is
/// how long a scan may hold a policy verdict behind it, and a mutation waiting
/// on model discovery is the wrong trade.
const LOCAL_SCAN_TIMEOUT_MS: i64 = 1_500;

#[cfg(test)]
mod tests {
    use super::*;

    mod consent_adversarial_tests;
    mod manvi_route_tests;
    use crate::procguard::LockedSpawn;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Serializes the tests below: they swap the fake probe and share the
    /// process-wide cache.
    static PROBE_TEST_LOCK: Mutex<()> = Mutex::new(());

    type Hits = Arc<AtomicUsize>;

    /// Installs a fake uncached probe that counts every call, so a test can
    /// assert exactly how many probes a sequence of `probe_model` calls ran.
    fn install_fake_probe(outcome: Result<ProbeResult, String>) -> Hits {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let per_call = outcome;
        *FAKE_PROBE.lock().expect("fake probe registry") = Some(Arc::new(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            per_call.clone()
        }));
        hits
    }

    struct ClearFakeProbe;
    impl Drop for ClearFakeProbe {
        fn drop(&mut self) {
            *FAKE_PROBE.lock().expect("fake probe registry") = None;
        }
    }

    /// A loopback model server that answers one `/chat/completions` and hands
    /// the request body back, so a test can assert what was actually sent.
    ///
    /// Real socket, real HTTP, real JSON: the transport is part of what these
    /// tests exist to cover, and a mocked `complete()` would prove nothing
    /// about the request the model server receives.
    fn fake_model_server(content: &str) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        trust_test_url(&format!("http://127.0.0.1:{port}/v1"));
        let (tx, rx) = std::sync::mpsc::channel();
        let body = serde_json::json!({
            "choices": [{
                "message": { "content": content },
                "finish_reason": "stop",
            }],
            "usage": { "prompt_tokens": 11, "completion_tokens": 7 },
        })
        .to_string();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // Read headers, then exactly Content-Length bytes of body.
            let mut raw = Vec::new();
            let mut byte = [0u8; 1];
            while !raw.ends_with(b"\r\n\r\n") {
                match stream.read(&mut byte) {
                    Ok(1) => raw.push(byte[0]),
                    _ => return,
                }
            }
            let head = String::from_utf8_lossy(&raw).to_string();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            let mut payload = vec![0u8; length];
            if stream.read_exact(&mut payload).is_err() {
                return;
            }
            let _ = tx.send(String::from_utf8_lossy(&payload).to_string());
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (format!("http://127.0.0.1:{port}/v1"), rx)
    }

    /// Runs `body` with `tools.json` bound to an empty file in a temp directory,
    /// so a commit-message test reads defaults (both Lappi switches off) and
    /// can never take the user's "Record Lappi caller data" setting into a
    /// held-out caller-record store, whatever the process environment says.
    fn with_isolated_tools_config<T>(body: impl FnOnce() -> T) -> T {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("config dir");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                dir.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        body()
    }

    /// A repository with one staged change, which is what the commit-message
    /// feature requires before it will say anything at all.
    fn repo_with_staged_change() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@e")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@e")
                .output_locked()
                .expect("git runs");
        };
        run(&["init", "-b", "main"]);
        std::fs::write(dir.path().join("seed.txt"), "seed\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "chore: seed"]);
        std::fs::write(dir.path().join("README.md"), "# hello\n").unwrap();
        run(&["add", "README.md"]);
        crate::test_support::trust_repo(dir.path());
        dir
    }

    fn probing_selection(base_url: String) -> (AiSelection, Hits) {
        let hits = install_fake_probe(Ok(ProbeResult {
            context_window: 8192,
            describe: "fake probe".into(),
            ..Default::default()
        }));
        (
            AiSelection {
                base_url,
                model: "test-model".into(),
            },
            hits,
        )
    }

    /// The whole pipeline with NO harness installed — which is the ordinary
    /// case for a user who has never run MANVI, and was covered by nothing:
    /// `local_ai_live.rs` needs a real model server and is opt-in, so in CI
    /// every one of these five entry points was exercised by no test at all.
    #[test]
    fn generate_commit_message_runs_end_to_end_and_admits_the_harness_did_not() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;
        let _no_harness = NoHarness::install();

        let repo = repo_with_staged_change();
        let (base_url, requests) = fake_model_server("feat: add a readme");
        let (selection, _hits) = probing_selection(base_url);

        let generation = with_isolated_tools_config(|| {
            generate_commit_message(&repo.path().to_string_lossy(), Some(selection))
        })
        .expect("generation succeeds without a harness");

        assert_eq!(generation.text, "feat: add a readme");
        assert_eq!(generation.prompt_tokens, 11);
        assert_eq!(generation.completion_tokens, 7);

        // The harness could not be asked. Degrading is correct; degrading
        // SILENTLY is not — an unparsed reply must never read like a parsed
        // one, so the absence has to reach the caller as a warning.
        assert!(
            generation
                .warnings
                .iter()
                .any(|w| w.contains("parsed locally rather than by the harness")),
            "no warning that the harness never ran: {:?}",
            generation.warnings
        );

        // The staged change must actually reach the model, or the feature is
        // describing nothing.
        let sent = requests.recv_timeout(TEST_WAIT).expect("request captured");
        assert!(sent.contains("README.md"), "diff not sent: {sent}");
        assert!(
            sent.contains("Factual brief") || sent.contains("Classified staged change"),
            "classified brief not sent: {sent}"
        );
        assert!(sent.contains("test-model"), "model not sent: {sent}");
    }

    /// The Lappi caller contract sends the staged patch as bytes. A lossy UTF-8
    /// decode on the way in would put U+FFFD where git printed 0xff while
    /// `context_len` still matched what was sent.
    #[test]
    fn the_staged_patch_is_git_s_exact_bytes_even_when_not_utf8() {
        let repo = repo_with_staged_change();
        std::fs::write(repo.path().join("latin1.txt"), b"caf\xe9 \xff\xfe\n").unwrap();
        std::process::Command::new("git")
            .args(["add", "latin1.txt"])
            .current_dir(repo.path())
            .output_locked()
            .expect("git add");

        let (patch, truncated) =
            read_staged_patch(&repo.path().to_string_lossy()).expect("staged patch");
        let expected = std::process::Command::new("git")
            .args(["diff", "--cached", "--no-color", "--no-ext-diff", "-U3"])
            .current_dir(repo.path())
            .output_locked()
            .expect("git diff")
            .stdout;

        assert!(!truncated);
        assert!(expected.windows(2).any(|pair| pair == b"\xff\xfe"));
        assert_eq!(patch, expected, "the patch was re-encoded on the way in");
    }

    /// Gap check for the held-out caller-record store: the tests in this module
    /// resolve both `tools.json` and the caller-record directory under the
    /// per-process hermetic root, never under the developer's real home, and a
    /// bound config directory wins over both.
    #[test]
    fn ai_tests_resolve_config_and_caller_records_under_the_hermetic_root() {
        let serial = crate::test_support::env::env_serial();
        let root = crate::test_support::env::hermetic::root();
        let config = crate::tool_config::config_path().expect("config path");
        let records = crate::lappi::record::Store::default_dir().expect("store dir");
        assert!(config.starts_with(&root), "{config:?} escapes {root:?}");
        assert!(records.starts_with(&root), "{records:?} escapes {root:?}");
        assert!(
            !crate::test_support::env::hermetic::reaches_real_home(&config)
                && !crate::test_support::env::hermetic::reaches_real_home(&records),
            "{config:?} or {records:?} reaches the developer's home"
        );

        let dir = tempfile::TempDir::new().expect("config dir");
        let bound = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &bound)
            .invalidating(crate::tool_config::invalidate_cache);
        assert_eq!(crate::tool_config::config_path(), Ok(bound));
        assert_eq!(
            crate::tool_config::lappi_settings(),
            crate::tool_config::LappiSettings::default()
        );
    }

    #[test]
    fn commit_message_refuses_to_invent_one_for_an_empty_stage() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;

        // Nothing staged: the feature must refuse rather than ask a model to
        // describe a change that does not exist.
        let dir = tempfile::TempDir::new().expect("tempdir");
        std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git init");
        crate::test_support::trust_repo(dir.path());
        let error = generate_commit_message(
            &dir.path().to_string_lossy(),
            Some(AiSelection {
                base_url: "http://127.0.0.1:1/v1".into(),
                model: "unused".into(),
            }),
        )
        .expect_err("empty stage must refuse");
        assert!(
            error.contains("Nothing is staged"),
            "{error}",
            error = error.message()
        );
    }

    /// A loopback server that answers every request, listing one model on GET
    /// and counting what else arrives. Returns its base URL and the counters
    /// `(gets, posts)`.
    fn counting_model_server() -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let gets = std::sync::Arc::new(AtomicUsize::new(0));
        let posts = std::sync::Arc::new(AtomicUsize::new(0));
        let (g, p) = (gets.clone(), posts.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                if head.starts_with("POST") {
                    p.fetch_add(1, Ordering::SeqCst);
                } else {
                    g.fetch_add(1, Ordering::SeqCst);
                }
                let body = r#"{"data":[{"id":"m"}]}"#;
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        (format!("http://127.0.0.1:{port}/v1"), gets, posts)
    }

    #[test]
    fn a_discovered_server_gets_nothing_until_the_user_confirms_it() {
        use std::sync::atomic::Ordering;
        let _clear = ClearFakeProbe;
        let _no_harness = NoHarness::install();
        let (url, gets, posts) = counting_model_server();
        let repo = repo_with_staged_change();
        let sweep = || vec![discovery::list_models(&url)];

        let error = crate::ipc_error::run_command(|| {
            with_isolated_tools_config(|| {
                generate_commit_message_with(
                    &repo.path().to_string_lossy(),
                    Ok(Route::Local(None)),
                    sweep,
                )
            })
        })
        .expect_err("no preferred selection: the first send needs confirmation");

        assert_eq!(
            error.kind,
            crate::ipc_error::IpcErrorKind::AiEndpointUnconfirmed
        );
        let detail = error.detail.expect("the confirmation carries its subject");
        assert_eq!(detail["base_url"], url.as_str());
        assert_eq!(detail["model"], "m");
        let port = url.rsplit_once(':').unwrap().1.split('/').next().unwrap();
        assert_eq!(
            detail["label"],
            format!("Local model server on 127.0.0.1:{port}").as_str()
        );
        assert!(gets.load(Ordering::SeqCst) >= 1, "the sweep itself ran");
        assert_eq!(
            posts.load(Ordering::SeqCst),
            0,
            "a diff was sent unconfirmed"
        );
    }

    #[test]
    fn every_ai_action_refuses_a_discovered_server_the_same_way() {
        use std::sync::atomic::Ordering;
        let (url, _gets, posts) = counting_model_server();
        let found = vec![discovery::list_models(&url)];
        assert!(matches!(
            resolve_target(None, || found.clone()),
            Err(message) if message.contains("Nothing has been sent")
        ));
        // An empty selection is no selection.
        assert!(resolve_target(Some(AiSelection::default()), || found.clone()).is_err());
        // A chosen one is used as given, and the sweep is never consulted.
        let chosen = AiSelection {
            base_url: url.clone(),
            model: "m".into(),
        };
        assert!(matches!(
            resolve_target(Some(chosen), || panic!("swept despite a chosen endpoint")),
            Ok(Target::Confirmed(_))
        ));
        // Nothing found is a plain "no server", not a confirmation.
        assert!(matches!(
            resolve_target(None, Vec::new),
            Ok(Target::NoServer(_))
        ));
        assert_eq!(posts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn commit_engine_prefers_a_named_server_then_on_device() {
        let named = AiSelection {
            base_url: "http://127.0.0.1:9/v1".into(),
            model: "named".into(),
        };
        match choose_commit_engine(Some(named), true) {
            CommitEngine::Local(selection) => assert_eq!(selection.model, "named"),
            other => panic!("a named server must win: {other:?}"),
        }
        assert!(matches!(
            choose_commit_engine(None, true),
            CommitEngine::OnDevice
        ));
        assert!(matches!(
            choose_commit_engine(None, false),
            CommitEngine::Patch
        ));
        // An empty selection is "none", not a server with a blank name.
        assert!(matches!(
            choose_commit_engine(Some(AiSelection::default()), false),
            CommitEngine::Patch
        ));
    }

    #[test]
    fn the_on_device_model_is_asked_only_when_the_patch_left_the_type_open() {
        assert!(should_ask_on_device(true, true, false, false));
        assert!(
            !should_ask_on_device(false, true, false, false),
            "a server wins"
        );
        assert!(
            !should_ask_on_device(true, false, false, false),
            "not ready"
        );
        assert!(
            !should_ask_on_device(true, true, true, false),
            "a cut patch must not be phrased"
        );
        assert!(
            !should_ask_on_device(true, true, false, true),
            "a settled classification must not be rephrased"
        );
    }

    /// A staged change is enough to describe. A model server that cannot be
    /// reached must not be the reason the composer stays empty.
    #[test]
    fn a_dead_model_still_describes_the_staged_diff() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;
        let _no_harness = NoHarness::install();

        let repo = repo_with_staged_change();
        let generation = with_isolated_tools_config(|| {
            generate_commit_message(
                &repo.path().to_string_lossy(),
                Some(AiSelection {
                    base_url: "http://127.0.0.1:1/v1".into(),
                    model: "unused".into(),
                }),
            )
        })
        .expect("a staged change still has a message");

        assert_eq!(generation.text, "docs: add readme");
        assert!(
            generation
                .warnings
                .iter()
                .any(|warning| warning.to_ascii_lowercase().contains("patch")),
            "the fallback must say the message came from the patch: {:?}",
            generation.warnings
        );
        assert_ne!(generation.model, "unused");
    }

    /// The model may phrase the subject. It may not attach an issue or a
    /// co-author the patch does not contain.
    #[test]
    fn an_invented_issue_number_is_not_kept() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;
        let _no_harness = NoHarness::install();

        let repo = repo_with_staged_change();
        let (base_url, _requests) = fake_model_server(
            "feat: add a readme\n\nFixes #404\n\nCo-authored-by: Mallory <m@example.com>\n",
        );
        let (selection, _hits) = probing_selection(base_url);
        let generation = with_isolated_tools_config(|| {
            generate_commit_message(&repo.path().to_string_lossy(), Some(selection))
        })
        .expect("generation succeeds");

        assert!(
            generation.text.starts_with("feat: add a readme"),
            "subject was discarded: {}",
            generation.text
        );
        assert!(
            !generation.text.contains("404"),
            "invented issue survived: {}",
            generation.text
        );
        assert!(
            !generation
                .text
                .to_ascii_lowercase()
                .contains("co-authored-by"),
            "invented trailer survived: {}",
            generation.text
        );
        assert!(
            generation.warnings.iter().any(|warning| {
                let lower = warning.to_ascii_lowercase();
                lower.contains("issue") || lower.contains("trailer") || lower.contains("co-author")
            }),
            "no warning that a line was dropped: {:?}",
            generation.warnings
        );
    }

    #[test]
    fn working_diff_names_untracked_files_and_caps_every_read() {
        let repo = repo_with_staged_change();
        std::fs::write(repo.path().join("brand_new.rs"), "fn main() {}\n").unwrap();
        std::fs::write(
            repo.path().join("tracked-now.txt"),
            "x".repeat(2 * BRANCH_DIFF_CAP),
        )
        .unwrap();
        std::process::Command::new("git")
            .args(["add", "tracked-now.txt"])
            .current_dir(repo.path())
            .output_locked()
            .expect("git add");

        let diff = working_diff(&repo.path().to_string_lossy()).expect("working diff");

        assert!(
            diff.contains("diff --git a/brand_new.rs b/brand_new.rs"),
            "{diff}"
        );
        assert!(
            diff.len() < BRANCH_DIFF_CAP + 4096,
            "an oversized pending change was read whole: {} bytes",
            diff.len()
        );
    }

    #[test]
    fn a_non_text_reply_content_says_why_it_is_empty() {
        let (text, note) = reply_text(Some(&serde_json::json!("hi")));
        assert_eq!((text.as_str(), note), ("hi", None));
        let (text, note) = reply_text(Some(&serde_json::Value::Null));
        assert!(text.is_empty() && note.unwrap().contains("null"));
        let (text, note) = reply_text(None);
        assert!(text.is_empty() && note.is_some());
        let parts = serde_json::json!([
            {"type": "text", "text": "feat: "},
            {"type": "image_url", "image_url": {}},
            {"type": "text", "text": "x"},
        ]);
        let (text, note) = reply_text(Some(&parts));
        assert_eq!(text, "feat: x");
        assert!(note.unwrap().contains("1 non-text"));
        let (text, note) = reply_text(Some(&serde_json::json!(7)));
        assert!(text.is_empty() && note.unwrap().contains("number"));
    }

    #[test]
    fn suggest_branch_name_and_explain_commit_reach_the_model() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;
        let _no_harness = NoHarness::install();

        let repo = repo_with_staged_change();
        let root = repo.path().to_string_lossy().to_string();

        let (base_url, requests) = fake_model_server("add-readme");
        let (selection, _hits) = probing_selection(base_url);
        let branch =
            suggest_branch_name(&root, Some(selection)).expect("branch suggestion succeeds");
        assert!(!branch.text.is_empty(), "empty branch name");
        let sent = requests.recv_timeout(TEST_WAIT).expect("request captured");
        // `working_diff` folds staged and unstaged together, so the change in
        // flight has to reach the model or the name describes nothing.
        assert!(sent.contains("README.md"), "diff not sent: {sent}");

        let head = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(repo.path())
                .output_locked()
                .expect("rev-parse runs")
                .stdout,
        )
        .expect("utf8 oid")
        .trim()
        .to_string();
        let (base_url, requests) = fake_model_server("This commit seeds the repository.");
        let (selection, _hits) = probing_selection(base_url);
        let explained = explain_commit(&root, &head, Some(selection)).expect("explain succeeds");
        assert!(explained.text.contains("seeds the repository"));
        assert!(requests.recv_timeout(TEST_WAIT).is_ok(), "no request sent");
    }

    #[test]
    fn a_reply_that_ends_inside_its_reasoning_names_that_reason() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;
        let _no_harness = NoHarness::install();

        let repo = repo_with_staged_change();
        let root = repo.path().to_string_lossy().to_string();
        let head = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(repo.path())
                .output_locked()
                .expect("rev-parse runs")
                .stdout,
        )
        .expect("utf8 oid")
        .trim()
        .to_string();
        let (base_url, _requests) = fake_model_server("<think>weighing the options");
        let (selection, _hits) = probing_selection(base_url);
        let err = explain_commit(&root, &head, Some(selection)).expect_err("no answer exists");
        assert_eq!(err, REPLY_ENDED_IN_REASONING);

        // The same cause survives the advisory retry's own empty-reply error.
        let err = run_advisory_with_empty_retry("coverage analysis", |_| {
            let mut generation = empty_generation();
            generation.warnings.push(REPLY_ENDED_IN_REASONING.into());
            Ok(generation)
        })
        .expect_err("both attempts are reasoning only");
        assert!(
            err.message().starts_with(REPLY_ENDED_IN_REASONING),
            "{err}",
            err = err.message()
        );
        // A plainly empty reply keeps the generic reason.
        let err = run_advisory_with_empty_retry("coverage analysis", |_| Ok(empty_generation()))
            .expect_err("both attempts are empty");
        assert!(
            err.contains("empty coverage analysis twice"),
            "{err}",
            err = err.message()
        );
    }

    fn empty_generation() -> AiGeneration {
        AiGeneration {
            text: String::new(),
            reasoning: String::new(),
            model: "test-model".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            context_window: 8_192,
            context_source: "test".into(),
            prompt_tokens: 0,
            completion_tokens: 0,
            truncated: false,
            diff_truncated: false,
            diff_used_bytes: 0,
            diff_total_bytes: 0,
            budget: BudgetReport::default(),
            warnings: Vec::new(),
            elapsed_ms: 1,
        }
    }

    /// Generous: it bounds a hang, it does not measure speed.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

    /// Forces "no harness installed" for the duration of a test.
    ///
    /// Without this the outcome depends on whether a real `manvi` happens to
    /// be on the developer's PATH: on this machine one is, so the first run of
    /// these tests silently exercised the harness-present path and asserted
    /// nothing about the degraded one. A test whose meaning changes with the
    /// machine is the same defect as a check that quietly does not run.
    struct NoHarness(
        // Field order is drop order: the override is removed while the serial
        // guard is still held.
        crate::harness::sidecar::TestBinaryBinding,
        #[allow(dead_code)] crate::harness::sidecar::SidecarTestGuard,
    );
    impl NoHarness {
        fn install() -> Self {
            let guard = crate::harness::sidecar::test_serial();
            let binary = crate::harness::sidecar::bind_test_binary(
                &guard,
                "/nonexistent/gitpulse-test/manvi",
            );
            Self(binary, guard)
        }
    }

    #[test]
    fn positive_probe_is_served_from_cache_within_ttl() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;

        let info = ProbeResult {
            context_window: 131_072,
            describe: "probed once".into(),
            ..Default::default()
        };
        let hits = install_fake_probe(Ok(info));

        let first = probe_model("http://127.0.0.1:9", "cache-hit").expect("first probe");
        let second = probe_model("http://127.0.0.1:9", "cache-hit").expect("cached probe");

        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "two probes inside the TTL must reach the harness once"
        );
        assert_eq!(first.context_window, second.context_window);
        assert_eq!(first.describe, second.describe);
    }

    /// The defect: concurrent callers for one (url, model) each ran the probe,
    /// up to ten seconds apiece. They now share one run.
    #[test]
    fn concurrent_probes_for_one_key_reach_the_harness_once() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        *FAKE_PROBE.lock().expect("fake probe registry") = Some(Arc::new(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(300));
            Ok(ProbeResult {
                context_window: 4_096,
                ..Default::default()
            })
        }));
        let callers: Vec<_> = (0..6)
            .map(|_| std::thread::spawn(|| probe_model("http://127.0.0.1:9", "single-flight")))
            .collect();
        for caller in callers {
            assert_eq!(caller.join().unwrap().expect("probe").context_window, 4_096);
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "the probe ran once per caller"
        );
    }

    #[test]
    fn expired_probe_entry_is_refetched() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;

        let info = ProbeResult {
            context_window: 8_192,
            ..Default::default()
        };
        let hits = install_fake_probe(Ok(info));

        let key = ("http://127.0.0.1:9".to_string(), "cache-expiry".to_string());
        probe_model(&key.0, &key.1).expect("first probe");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Age the cache entry past its TTL, then ask again.
        let stale = Instant::now()
            .checked_sub(PROBE_CACHE_TTL + Duration::from_secs(1))
            .expect("representable timestamp");
        probe_cache()
            .lock()
            .expect("probe cache")
            .get_mut(&key)
            .expect("entry cached")
            .fetched_at = stale;

        probe_model(&key.0, &key.1).expect("refetched probe");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "an expired entry must re-run the probe"
        );
    }

    #[test]
    fn negative_probe_is_cached_without_a_second_hit() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;

        let hits = install_fake_probe(Err("model server unreachable".into()));

        let first_err =
            probe_model("http://127.0.0.1:9", "cache-negative").expect_err("server is down");
        let second_err =
            probe_model("http://127.0.0.1:9", "cache-negative").expect_err("still cached as down");

        assert_eq!(first_err, second_err);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "a quick retry after a failure must be served from the negative cache"
        );

        // But only briefly: the negative TTL must be shorter than the
        // positive one, so a recovering server is not locked out.
        assert!(PROBE_CACHE_NEGATIVE_TTL < PROBE_CACHE_TTL);

        // Once the (short) negative TTL lapses, the harness is asked again.
        let key = (
            "http://127.0.0.1:9".to_string(),
            "cache-negative".to_string(),
        );
        let stale = Instant::now()
            .checked_sub(PROBE_CACHE_NEGATIVE_TTL + Duration::from_secs(1))
            .expect("representable timestamp");
        probe_cache()
            .lock()
            .expect("probe cache")
            .get_mut(&key)
            .expect("negative entry cached")
            .fetched_at = stale;

        probe_model(&key.0, &key.1).expect_err("server is still down");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "a lapsed negative entry must re-run the probe"
        );
    }

    /// The calibration ledger must stay bounded: inserting past the capacity
    /// evicts oldest-inserted sessions deterministically, re-observing a
    /// session refreshes its recency, and the map never grows past the cap.
    #[test]
    fn observed_tokens_cap_evicts_oldest_inserted() {
        let mut store = ObservedTokens::new();
        let key = |i: usize| format!("session-{i}");

        for i in 0..OBSERVED_TOKENS_CAPACITY {
            store.insert(key(i), i as i64);
        }
        assert_eq!(store.len(), OBSERVED_TOKENS_CAPACITY);
        assert_eq!(store.get(&key(0)), Some(0), "cap boundary not yet crossed");

        // One past the cap: session 0 is evicted, everything else survives.
        store.insert(key(OBSERVED_TOKENS_CAPACITY), 999);
        assert_eq!(store.len(), OBSERVED_TOKENS_CAPACITY, "cap is hard");
        assert_eq!(store.get(&key(0)), None, "oldest-inserted must be evicted");
        assert_eq!(
            store.get(&key(OBSERVED_TOKENS_CAPACITY)),
            Some(999),
            "newest insert must survive"
        );

        // Re-observing refreshes recency: bumping session 1 keeps it alive
        // through the next eviction, which takes session 2 instead.
        store.insert(key(1), 1111);
        store.insert("session-extra".to_string(), 42);
        assert_eq!(
            store.get(&key(1)),
            Some(1111),
            "refreshed entry must survive"
        );
        assert_eq!(
            store.get(&key(2)),
            None,
            "un-refreshed oldest must be evicted"
        );
    }

    /// The empty-report guard sits before `run` in coverage_report's control
    /// flow, so a whitespace-only report must fail locally — no endpoint
    /// discovery, no sidecar, no HTTP — with the coverage-specific error.
    #[test]
    fn coverage_report_rejects_a_whitespace_only_report_without_a_server() {
        let err = coverage_report(
            "/definitely/not/a/repository",
            "   \n\t ",
            None::<AiSelection>,
        )
        .unwrap_err();
        assert_eq!(
            err,
            "The coverage report is empty, so there is nothing to analyze."
        );
    }

    #[test]
    fn advisory_features_have_a_larger_but_bounded_output_budget() {
        assert_eq!(Feature::CommitMessage.max_output_tokens(), 1_024);
        assert_eq!(Feature::ExplainCommit.max_output_tokens(), 1_024);
        assert_eq!(Feature::BranchName.max_output_tokens(), 1_024);
        assert_eq!(Feature::HealthFix.max_output_tokens(), 4_096);
        assert_eq!(Feature::CoverageReport.max_output_tokens(), 4_096);
    }

    #[test]
    fn advisory_retry_recovers_an_empty_first_visible_reply_without_exposing_reasoning() {
        let mut attempts = 0;
        let generation = run_advisory_with_empty_retry("coverage analysis", |retry| {
            attempts += 1;
            assert_eq!(retry, attempts == 2);
            Ok(AiGeneration {
                text: if retry {
                    "Visible plan"
                } else {
                    "<think>private"
                }
                .into(),
                reasoning: "private reasoning".into(),
                model: "test-model".into(),
                base_url: "http://127.0.0.1:1/v1".into(),
                context_window: 8_192,
                context_source: "test".into(),
                prompt_tokens: 10,
                completion_tokens: 5,
                truncated: false,
                diff_truncated: false,
                diff_used_bytes: 0,
                diff_total_bytes: 0,
                budget: BudgetReport::default(),
                warnings: vec![format!("attempt {attempts}")],
                elapsed_ms: 1,
            })
        })
        .expect("second visible answer");

        assert_eq!(attempts, 2);
        assert_eq!(generation.text, "Visible plan");
        assert_eq!(generation.reasoning, "private reasoning");
        assert!(generation
            .warnings
            .iter()
            .any(|warning| warning.contains("retried once")));
        assert_eq!(
            generation
                .warnings
                .iter()
                .filter(|warning| warning.starts_with("attempt "))
                .count(),
            2
        );
    }

    fn selection_for(url: &str, model: &str) -> AiSelection {
        AiSelection {
            base_url: url.into(),
            model: model.into(),
        }
    }

    #[test]
    fn a_selection_is_rechecked_once_then_trusted_for_the_ttl() {
        let sel = selection_for("http://127.0.0.1:9/v1", "ttl-model");
        let mut checks = 0;
        for _ in 0..3 {
            let target = resolve_target_checked(Some(sel.clone()), Vec::new, |_| {
                checks += 1;
                true
            });
            assert!(matches!(target, Ok(Target::Confirmed(_))));
        }
        assert_eq!(checks, 1, "the check is cached inside the TTL");
    }

    #[test]
    fn a_selection_its_server_no_longer_serves_is_refused_as_stale() {
        let sel = selection_for("http://127.0.0.1:9/v1", "gone-model");
        let error = crate::ipc_error::run_command(|| {
            resolve_target_checked(Some(sel.clone()), Vec::new, |_| false).map(|_| ())
        })
        .expect_err("a stale selection must not be used");
        assert_eq!(
            error.kind,
            crate::ipc_error::IpcErrorKind::AiEndpointUnconfirmed
        );
        let detail = error.detail.expect("detail");
        assert_eq!(detail["stale"], true);
        assert_eq!(detail["model"], "gone-model");
    }

    #[test]
    fn a_hostile_model_name_is_never_offered_for_confirmation() {
        let hostile = discovery::DiscoveredEndpoint {
            base_url: "http://127.0.0.1:8080/v1".into(),
            models: vec!["bad\u{202e}name".into(), "good".into()],
            reachable: true,
            detail: String::new(),
        };
        let found = vec![hostile];
        let (_, model) = discovery::choose(&found, None).expect("one safe name");
        assert_eq!(model, "good");
        assert_eq!(discovery::display_safe("a\nb\u{200b}c", 10), "abc");
        assert_eq!(
            discovery::display_safe(&"x".repeat(500), 120)
                .chars()
                .count(),
            121
        );
    }

    fn test_secret_token() -> String {
        // Synthesized at runtime so the literal never trips static secret scanners.
        format!("ghp_{}", "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6q7r8")
    }

    #[test]
    fn run_manvi_blocks_secrets_without_invoking_assist_call_or_echoing_secret() {
        let secret = test_secret_token();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_seen = Arc::clone(&calls);
        let cloud = ManviRoute {
            provider: "claude",
            model: "claude-sonnet-4-6".into(),
            destination: "Claude via Manvi".into(),
            complete: Arc::new(move |_| {
                calls_seen.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!({ "ok": true, "text": "should never run" }))
            }),
        };

        let user_prompt = format!("line 1\n+const TOKEN = \"{secret}\";\nline 3");
        let err = run_with(
            Feature::ExplainCommit,
            "/tmp/repo",
            Route::Manvi(cloud.clone()),
            |_| {
                Ok(Turn {
                    system: "Explain the commit.".into(),
                    user: user_prompt.clone(),
                    diff: prompt::budget_diff(&user_prompt, 4096),
                })
            },
            Vec::new,
        )
        .expect_err("secret in Turn.user must be blocked");

        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "assist_call must never run"
        );
        assert_eq!(
            err.kind(),
            crate::ipc_error::IpcErrorKind::SecretScanBlocked
        );
        assert!(
            err.message().contains("github personal access token"),
            "missing rule name: {}",
            err.message()
        );
        assert!(
            err.message().contains("line 2"),
            "missing line number: {}",
            err.message()
        );
        assert!(
            !err.message().contains(&secret),
            "refusal message echoed the secret: {}",
            err.message()
        );
        let wire = crate::ipc_error::run_command(|| Err::<(), _>(err.clone())).unwrap_err();
        let serialized = serde_json::to_string(&wire).unwrap();
        assert!(
            !serialized.contains(&secret),
            "serialized IPC error echoed the secret"
        );

        // Direct run_manvi call with a secret in Turn.system is also blocked.
        let system_prompt = format!("System line 1\nkey={secret}");
        let sys_err = run_manvi(Feature::ExplainCommit, &cloud, |_| {
            Ok(Turn {
                system: system_prompt.clone(),
                user: "clean user prompt".into(),
                diff: prompt::budget_diff("", 4096),
            })
        })
        .expect_err("secret in Turn.system must be blocked");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "assist_call must never run"
        );
        assert_eq!(
            sys_err.kind(),
            crate::ipc_error::IpcErrorKind::SecretScanBlocked
        );
        assert!(sys_err.message().contains("system prompt line 2"));
        assert!(!sys_err.message().contains(&secret));
    }

    #[test]
    fn run_local_blocks_secrets_without_invoking_complete_or_echoing_secret() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;
        let _no_harness = NoHarness::install();

        let secret = test_secret_token();
        let (base_url, requests) = fake_model_server("should never be reached");
        let (selection, probe_hits) = probing_selection(base_url);
        let sweep_calls = Arc::new(AtomicUsize::new(0));
        let sweep_seen = Arc::clone(&sweep_calls);
        let user_prompt = format!("diff --git a/a.rs b/a.rs\n+let k = \"{secret}\";\n");

        let err = run_with(
            Feature::BranchName,
            "/tmp/repo",
            Route::Local(Some(selection.clone())),
            |_| {
                Ok(Turn {
                    system: "Suggest a branch name.".into(),
                    user: user_prompt.clone(),
                    diff: prompt::budget_diff(&user_prompt, 4096),
                })
            },
            move || {
                sweep_seen.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            },
        )
        .expect_err("secret in Turn.user must be blocked on local route");

        assert_eq!(
            err.kind(),
            crate::ipc_error::IpcErrorKind::SecretScanBlocked
        );
        assert!(err.message().contains("github personal access token"));
        assert!(err.message().contains("line 2"));
        assert!(!err.message().contains(&secret));
        assert_eq!(sweep_calls.load(Ordering::SeqCst), 0, "sweep must not run");
        assert_eq!(probe_hits.load(Ordering::SeqCst), 0, "probe must not run");
        assert!(
            requests.try_recv().is_err(),
            "local model server must never receive a secret prompt"
        );

        // Direct run_local call is also gated.
        let direct_err = run_local(
            Feature::BranchName,
            "/tmp/repo",
            Some(selection),
            |_| {
                Ok(Turn {
                    system: "Suggest a branch name.".into(),
                    user: user_prompt.clone(),
                    diff: prompt::budget_diff(&user_prompt, 4096),
                })
            },
            Vec::new,
        )
        .expect_err("direct run_local must block secrets");
        assert_eq!(
            direct_err.kind(),
            crate::ipc_error::IpcErrorKind::SecretScanBlocked
        );
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn generate_commit_message_blocks_staged_secret_without_calling_model() {
        let _serial = PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearFakeProbe;
        let _no_harness = NoHarness::install();

        let repo = repo_with_staged_change();
        let secret = test_secret_token();
        std::fs::write(
            repo.path().join("creds.env"),
            format!("GITHUB_TOKEN={secret}\n"),
        )
        .unwrap();
        std::process::Command::new("git")
            .args(["add", "creds.env"])
            .current_dir(repo.path())
            .output_locked()
            .expect("git add");

        let (base_url, requests) = fake_model_server("chore: add creds");
        let (selection, _hits) = probing_selection(base_url);
        let err = with_isolated_tools_config(|| {
            generate_commit_message(&repo.path().to_string_lossy(), Some(selection))
        })
        .expect_err("commit message generation must block staged secrets");

        assert_eq!(
            err.kind(),
            crate::ipc_error::IpcErrorKind::SecretScanBlocked
        );
        assert!(err.message().contains("github personal access token"));
        assert!(!err.message().contains(&secret));
        assert!(
            requests.try_recv().is_err(),
            "staged secret must never be transmitted to the model"
        );
    }

    #[test]
    fn pre_review_feature_has_expected_slug_and_advisory_token_cap() {
        assert_eq!(Feature::PreReview.slug(), "pre-review");
        assert_eq!(
            Feature::PreReview.max_output_tokens(),
            MAX_ADVISORY_OUTPUT_TOKENS
        );
    }

    #[test]
    fn pre_review_validates_findings_and_handles_malformed_json_gracefully() {
        let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,3 @@
 fn ok() {}
+fn risky() { unwrap(); }
 fn done() {}
";
        let valid_route = ManviRoute {
            model: "fake-model".to_string(),
            provider: "local",
            destination: "local via Manvi".to_string(),
            complete: Arc::new(|params| {
                if params.get("dry_run") == Some(&Value::Bool(true)) {
                    return Ok(serde_json::json!({
                        "ok": true,
                        "provider": "local",
                        "model": "fake-model",
                        "context_window": 32768,
                        "max_output_tokens": 4096
                    }));
                }
                Ok(serde_json::json!({
                    "ok": true,
                    "provider": "local",
                    "model": "fake-model",
                    "context_window": 32768,
                    "max_output_tokens": 4096,
                    "text": "<think>checking</think>{\"findings\":[{\"file_path\":\"src/lib.rs\",\"start_line\":2,\"end_line\":2,\"side\":\"new\",\"severity\":\"high\",\"category\":\"bug\",\"title\":\"Unwrap can panic\",\"body\":\"Avoid unwrap in production code.\"}]}",
                    "input_tokens": 50,
                    "output_tokens": 40
                }))
            }),
        };

        let result = pre_review(
            "/tmp/fake-repo",
            PreReviewTarget::RawPatch {
                patch: patch.to_string(),
            },
            valid_route,
        )
        .expect("pre_review should succeed");
        assert!(result.parse_warning.is_none());
        assert_eq!(result.downgraded_count, 0);
        assert_eq!(result.findings.len(), 1);
        assert_eq!(result.findings[0].file_path, "src/lib.rs");
        assert_eq!(result.findings[0].start_line, Some(2));
        assert_eq!(
            result.findings[0].anchor_status,
            prompt::PreReviewAnchorStatus::Line
        );

        let malformed_route = ManviRoute {
            model: "fake-model".to_string(),
            provider: "local",
            destination: "local via Manvi".to_string(),
            complete: Arc::new(|params| {
                if params.get("dry_run") == Some(&Value::Bool(true)) {
                    return Ok(serde_json::json!({
                        "ok": true,
                        "provider": "local",
                        "model": "fake-model",
                        "context_window": 32768,
                        "max_output_tokens": 4096
                    }));
                }
                Ok(serde_json::json!({
                    "ok": true,
                    "provider": "local",
                    "model": "fake-model",
                    "context_window": 32768,
                    "max_output_tokens": 4096,
                    "text": "Not valid JSON at all",
                    "input_tokens": 50,
                    "output_tokens": 10
                }))
            }),
        };

        let fallback = pre_review(
            "/tmp/fake-repo",
            PreReviewTarget::RawPatch {
                patch: patch.to_string(),
            },
            malformed_route,
        )
        .expect("malformed JSON should fall back gracefully");
        assert!(fallback.findings.is_empty());
        assert!(fallback.parse_warning.is_some());
        assert!(!fallback.generation.warnings.is_empty());
    }
}
