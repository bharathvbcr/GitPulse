//! Unified host supervision adapter for local Mavi sessions (Claude, Codex, ACP).
//!
//! Responsibilities:
//! - Binds each local Mavi session to [`HostBudgetAuthority`] for pre-flight
//!   `budget.reserve` checks, turn-end `budget.settle` ledger persistence, and
//!   aborted-turn `budget.retain` / `budget.transport_result` cleanup.
//! - Mints a scoped Mavi session identifier and high-entropy broker token for
//!   local child processes so `waylode-hook` can run PreToolUse spend refusals
//!   and record observed file claims without inheriting parent terminal creds.
//! - Provides host-side turn-boundary claim recording and cross-worktree
//!   overlap classification via `insights::entity_collision::try_classify_overlapping_path`
//!   when `waylode-hook` is unavailable or when Codex/ACP edits occur.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::harness::budget_rpc::{global_authority, HostBudgetAuthority};
use crate::harness::protocol::{
    HostBudgetReserveParams, HostBudgetRetainParams, HostBudgetSettleParams, HostBudgetTokenUsage,
    HostBudgetTransportResultParams, ERR_CODE_BUDGET_EXHAUSTED,
};
use crate::insights::{try_classify_overlapping_path, EntityCollisionVerdict};

use super::session::MaviBackend;

/// Scoped Mavi session identifier injected into local Mavi child processes.
pub const MAVI_SESSION_ENV: &str = "WAYLODE_MAVI_SESSION_ID";
/// Scoped local broker token injected into local Mavi child processes (never SSH).
pub const MAVI_BROKER_TOKEN_ENV: &str = "WAYLODE_MAVI_BROKER_TOKEN";

const NANO_PER_USD: f64 = 1_000_000_000.0;

/// Live pre-flight budget status surfaced on `MaviSummary`.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct MaviBudgetSummary {
    pub gate_active: bool,
    pub daily_spent_usd: f64,
    pub daily_cap_usd: Option<f64>,
    pub session_spent_usd: f64,
    pub session_cap_usd: Option<f64>,
    pub exhausted: bool,
    /// `false` when `waylode-hook` is not on `PATH` and Mavi is using host-side
    /// turn-boundary fallback checks.
    pub hook_available: bool,
}

/// One worktree participating in a cross-worktree overlap.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MaviOverlapParty {
    pub path: String,
    pub branch: Option<String>,
    pub agent_kind: String,
}

/// Classified cross-worktree overlap for one file touched by this Mavi session.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MaviOverlapItem {
    pub path: String,
    pub worktrees: Vec<MaviOverlapParty>,
    pub verdict: EntityCollisionVerdict,
}

enum AuthorityHandle {
    Global,
    Owned(Arc<HostBudgetAuthority>),
}

impl AuthorityHandle {
    fn get(&self) -> &HostBudgetAuthority {
        match self {
            Self::Global => global_authority(),
            Self::Owned(auth) => auth.as_ref(),
        }
    }
}

/// Host supervision state bound to one local Mavi session.
pub(crate) struct MaviSupervisionAdapter {
    pub session_id: String,
    pub broker_token: String,
    pub repo_root: String,
    pub provider: String,
    pub default_model: String,
    pub hook_available: bool,
    authority: AuthorityHandle,
    active_attempt: Mutex<Option<u64>>,
    last_settled_total_usd: Mutex<f64>,
    exhausted: AtomicBool,
}

fn generate_broker_token() -> String {
    let mut bytes = [0u8; 24];
    if getrandom::fill(&mut bytes).is_err() {
        let now = super::session::now_ms();
        return format!("mavi_tok_fallback_{now:016x}");
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("mavi_tok_{hex}")
}

fn default_provider_and_model(backend: MaviBackend, model: Option<&str>) -> (String, String) {
    let clean_model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    match backend {
        MaviBackend::Claude => (
            "anthropic".to_string(),
            clean_model.unwrap_or_else(|| "claude-sonnet-4-6".to_string()),
        ),
        MaviBackend::Codex => (
            "openai".to_string(),
            clean_model.unwrap_or_else(|| "gpt-5.4".to_string()),
        ),
        MaviBackend::Acp => (
            "acp".to_string(),
            clean_model.unwrap_or_else(|| "claude-sonnet-4-6".to_string()),
        ),
    }
}

/// Returns `true` when `waylode-hook` is resolvable on `PATH`.
pub fn hook_binary_on_path() -> bool {
    super::resolve("waylode-hook").is_ok()
}

impl MaviSupervisionAdapter {
    /// Creates a supervision adapter bound to the process-wide [`HostBudgetAuthority`].
    pub(crate) fn for_local_session(
        mavi_id: &str,
        backend: MaviBackend,
        repo_root: &str,
        model: Option<&str>,
    ) -> Arc<Self> {
        let session_id = format!("mavi-{}", mavi_id.trim());
        let broker_token = generate_broker_token();
        let (provider, default_model) = default_provider_and_model(backend, model);
        let hook_available = hook_binary_on_path();
        global_authority().register_session_repo(&session_id, repo_root);
        Arc::new(Self {
            session_id,
            broker_token,
            repo_root: repo_root.to_string(),
            provider,
            default_model,
            hook_available,
            authority: AuthorityHandle::Global,
            active_attempt: Mutex::new(None),
            last_settled_total_usd: Mutex::new(0.0),
            exhausted: AtomicBool::new(false),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_authority(
        mavi_id: &str,
        backend: MaviBackend,
        repo_root: &str,
        model: Option<&str>,
        authority: Arc<HostBudgetAuthority>,
        hook_available: bool,
    ) -> Arc<Self> {
        let session_id = format!("mavi-{}", mavi_id.trim());
        let broker_token = generate_broker_token();
        let (provider, default_model) = default_provider_and_model(backend, model);
        authority.register_session_repo(&session_id, repo_root);
        Arc::new(Self {
            session_id,
            broker_token,
            repo_root: repo_root.to_string(),
            provider,
            default_model,
            hook_available,
            authority: AuthorityHandle::Owned(authority),
            active_attempt: Mutex::new(None),
            last_settled_total_usd: Mutex::new(0.0),
            exhausted: AtomicBool::new(false),
        })
    }

    /// Scoped identity variables injected into local Mavi child processes so
    /// `waylode-hook` can identify the session and enforce spend/claim gates.
    pub(crate) fn env_pairs(&self) -> [(&'static str, String); 3] {
        [
            (MAVI_SESSION_ENV, self.session_id.clone()),
            (MAVI_BROKER_TOKEN_ENV, self.broker_token.clone()),
            (
                crate::terminal::TERMINAL_SESSION_ENV,
                self.session_id.clone(),
            ),
        ]
    }

    /// Applies scoped Mavi identity variables to a local child `Command`.
    /// Must NEVER be called for SSH commands.
    pub(crate) fn apply_to_command(&self, command: &mut Command) {
        for (key, value) in self.env_pairs() {
            command.env(key, value);
        }
    }

    /// Applies scoped Mavi identity variables to a local launcher env map
    /// (used by Codex and ACP spawns).
    pub(crate) fn apply_to_env_map(&self, env: &mut BTreeMap<String, String>) {
        for (key, value) in self.env_pairs() {
            env.insert(key.to_string(), value);
        }
    }

    /// Pre-flight `budget.reserve` check before dispatching a Mavi turn.
    pub(crate) fn pre_flight_reserve(
        &self,
        prompt_text: &str,
        model_override: Option<&str>,
    ) -> Result<u64, String> {
        let model = model_override
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or(&self.default_model)
            .to_string();
        let est_prompt_tokens = ((prompt_text.len() as i64) / 4).max(256);
        let est_output_tokens = 512;
        match self.authority.get().reserve(HostBudgetReserveParams {
            provider: self.provider.clone(),
            model,
            prompt_tokens: est_prompt_tokens,
            output_tokens: est_output_tokens,
            max_searches: 0,
            amount_nano_usd: 0,
            session_id: self.session_id.clone(),
            repo_path: Some(self.repo_root.clone()),
        }) {
            Ok(res) => {
                self.exhausted.store(false, Ordering::Release);
                *self
                    .active_attempt
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(res.attempt_id);
                Ok(res.attempt_id)
            }
            Err(err) => {
                if err.code == ERR_CODE_BUDGET_EXHAUSTED {
                    self.exhausted.store(true, Ordering::Release);
                }
                Err(format!("{}: {}", err.code, err.message))
            }
        }
    }

    /// Refunds an active pre-flight reservation when turn delivery failed before egress.
    pub(crate) fn refund_active_attempt(&self) {
        let attempt_id = self
            .active_attempt
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(id) = attempt_id {
            let _ = self
                .authority
                .get()
                .transport_result(HostBudgetTransportResultParams {
                    attempt_id: id,
                    state: "unsent".to_string(),
                    status: 0,
                    refund: true,
                });
        }
    }

    /// Settles completed turn usage into [`HostBudgetAuthority`] and `crate::ledger`.
    pub(crate) fn settle_turn(
        &self,
        model_override: Option<&str>,
        usage: Option<HostBudgetTokenUsage>,
        cumulative_cost_usd: Option<f64>,
    ) {
        let attempt_id = self
            .active_attempt
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .unwrap_or(0);
        let model = model_override
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or(&self.default_model)
            .to_string();
        let token_usage = usage.unwrap_or_default();
        let has_tokens = token_usage.input > 0
            || token_usage.output > 0
            || token_usage.cache_read > 0
            || token_usage.cache_creation > 0
            || token_usage.reasoning > 0;

        let delta_nano =
            if let Some(total) = cumulative_cost_usd.filter(|c| c.is_finite() && *c > 0.0) {
                let mut last = self
                    .last_settled_total_usd
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let delta = (total - *last).max(0.0);
                if total > *last {
                    *last = total;
                }
                (delta * NANO_PER_USD).round().clamp(0.0, i64::MAX as f64) as i64
            } else {
                0
            };

        if !has_tokens && delta_nano == 0 && attempt_id == 0 {
            return;
        }

        let _ = self.authority.get().settle(HostBudgetSettleParams {
            attempt_id,
            provider: self.provider.clone(),
            model,
            usage: token_usage,
            charge_nano_usd: delta_nano,
            session_id: self.session_id.clone(),
            repo_path: Some(self.repo_root.clone()),
        });
    }

    /// Retains any unsettled reservation when a session exits mid-turn.
    pub(crate) fn retain_active_attempt(&self) {
        let attempt_id = self
            .active_attempt
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(id) = attempt_id {
            let _ = self.authority.get().retain(HostBudgetRetainParams {
                attempt_id: id,
                provider: self.provider.clone(),
                model: self.default_model.clone(),
                bound_nano_usd: 0,
                partial_usage: None,
                output_tokens: 0,
                max_searches: 0,
                session_id: self.session_id.clone(),
                repo_path: Some(self.repo_root.clone()),
            });
        }
    }

    /// Returns a fast live budget summary for `MaviSummary`.
    pub(crate) fn budget_summary(&self) -> MaviBudgetSummary {
        let snap = self
            .authority
            .get()
            .snapshot(&self.session_id, Some(&self.repo_root));
        MaviBudgetSummary {
            gate_active: snap.gate_active,
            daily_spent_usd: snap.daily_spent_usd,
            daily_cap_usd: snap.daily_cap_usd,
            session_spent_usd: snap.session_spent_usd,
            session_cap_usd: snap.session_cap_usd,
            exhausted: snap.exhausted || self.exhausted.load(Ordering::Acquire),
            hook_available: self.hook_available,
        }
    }

    /// Host-side observed claim recording fallback (used when `waylode-hook` is
    /// absent on `PATH` or when Codex/ACP reports a file edit).
    pub(crate) fn record_host_observed_claim(&self, rel_path: &str) {
        let cleaned = rel_path.trim();
        if cleaned.is_empty() {
            return;
        }
        let _ = crate::insights::claims::record_observed_with(
            Path::new(&self.repo_root),
            &self.session_id,
            cleaned,
            &self.repo_root,
            crate::insights::claims::now_ms(),
            false,
        );
    }

    /// Scans cross-worktree overlaps for this repository and classifies each
    /// overlapping path using `insights::entity_collision::try_classify_overlapping_path`.
    pub(crate) fn classify_worktree_overlaps(&self) -> Vec<MaviOverlapItem> {
        classify_overlaps_in_repo(&self.repo_root)
    }
}

/// Scans `repo_root` for cross-worktree overlapping files and classifies each
/// with [`try_classify_overlapping_path`].
pub fn classify_overlaps_in_repo(repo_root: &str) -> Vec<MaviOverlapItem> {
    let risk = crate::insights::collision_risk(repo_root);
    let mut out = Vec::new();
    for item in &risk.items {
        if let Ok(verdict) = try_classify_overlapping_path(item) {
            out.push(MaviOverlapItem {
                path: item.path.clone(),
                worktrees: item
                    .worktrees
                    .iter()
                    .map(|p| MaviOverlapParty {
                        path: p.path.clone(),
                        branch: p.branch.clone(),
                        agent_kind: p.agent_kind.clone(),
                    })
                    .collect(),
                verdict,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::spend::{
        save_breaker_config_in_dir, spend_summary_in_dir, SpendBreakerConfig,
    };

    #[test]
    fn supervision_adapter_reserves_settles_and_blocks_when_cap_reached() {
        let cfg_dir = tempfile::TempDir::new().unwrap();
        let repo = tempfile::TempDir::new().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        save_breaker_config_in_dir(
            cfg_dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(5.0),
                session_cap_usd: Some(1.0),
            },
        )
        .unwrap();

        let auth = Arc::new(HostBudgetAuthority::with_config_dir(
            cfg_dir.path().to_path_buf(),
        ));
        let sup = MaviSupervisionAdapter::with_authority(
            "t-1",
            MaviBackend::Claude,
            &repo_str,
            Some("claude-sonnet-4-6"),
            Arc::clone(&auth),
            true,
        );

        assert!(sup.broker_token.starts_with("mavi_tok_"));
        assert_eq!(sup.session_id, "mavi-t-1");

        // Pre-flight reserve succeeds under cap.
        let attempt = sup
            .pre_flight_reserve("Refactor spend ledger", None)
            .expect("first turn allowed");
        assert!(attempt > 0);

        // Settle $1.20 worth of tokens -> persists to ledger and trips $1.00 session cap.
        sup.settle_turn(
            Some("claude-sonnet-4-6"),
            Some(HostBudgetTokenUsage {
                input: 400_000,
                output: 0,
                ..Default::default()
            }),
            None,
        );

        let summary = spend_summary_in_dir(&repo_str, Some(cfg_dir.path()), None, None).unwrap();
        assert_eq!(summary.today_cost_nano_usd, 1_200_000_000);

        // Next turn is blocked pre-flight with E_BUDGET_EXHAUSTED.
        let err = sup
            .pre_flight_reserve("Another step", None)
            .expect_err("second turn must be blocked by E_BUDGET_EXHAUSTED");
        assert!(err.contains(ERR_CODE_BUDGET_EXHAUSTED), "{err}");
        assert!(sup.budget_summary().exhausted);
    }
}
