//! Centralized in-process SpendGovernor with live streaming token/cost tracking,
//! cached ledger summaries, timed override evaluation, and a bounded local IPC
//! socket for out-of-process binaries (`waylode-hook`, `waylode-mcp`).
//!
//! Privacy & edition invariants (Waylode Primary):
//! - 100% local, sign-in-free, zero network access.
//! - Fail-closed when spend circuit breakers are armed and config or ledger
//!   verification fails.

use super::spend::{
    compute_cost_nano_usd, effective_caps_at, effective_config_dir, evaluate_breakers_at,
    hook_refusal_for_target_in_dir, load_breaker_config_strict_in_dir, load_pricing_catalog,
    nano_to_usd, now_utc_ms, resolve_git_root_from_path, resolve_model_pricing,
    spend_summary_in_dir, SessionSpendRow, SpendSummary, TokenUsage,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const SPEND_GOVERNOR_SOCKET: &str = "spend-governor.sock";
const SUMMARY_CACHE_TTL: Duration = Duration::from_secs(2);
/// Strictly bounded under 500ms so `waylode-hook` stays well inside `BUDGET` (5s).
pub const IPC_QUERY_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_IPC_LINE_BYTES: usize = 8 * 1024;
const MAX_LIVE_SESSIONS: usize = 256;
const NANO_PER_USD: f64 = 1_000_000_000.0;

/// Single verdict returned by [`SpendGovernor::check_budget`] and over local IPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetVerdict {
    pub allowed: bool,
    pub tripped: bool,
    pub daily_tripped: bool,
    pub session_tripped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub today_cost_usd: f64,
    pub session_cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_daily_cap_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_session_cap_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_override_expires_at_utc: Option<String>,
}

impl BudgetVerdict {
    pub fn refusal_message(&self) -> String {
        if let Some(reason) = self
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if reason.starts_with("spend_breaker_tripped:") {
                return reason.to_string();
            }
            return format!(
                "spend_breaker_tripped: {reason} Grant a timed override in the spend HUD or adjust caps in Settings -> Agents to resume."
            );
        }
        "spend_breaker_tripped: AI spend circuit breaker cap reached. Grant a timed override in the spend HUD or adjust caps in Settings -> Agents to resume."
            .to_string()
    }

    fn denied(reason: String) -> Self {
        Self {
            allowed: false,
            tripped: true,
            daily_tripped: false,
            session_tripped: false,
            reason: Some(reason),
            today_cost_usd: 0.0,
            session_cost_usd: 0.0,
            effective_daily_cap_usd: None,
            effective_session_cap_usd: None,
            active_override_expires_at_utc: None,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedRepoSummary {
    fetched_at: Instant,
    summary: SpendSummary,
}

#[derive(Debug, Clone)]
struct LiveSessionUsage {
    agent_kind: String,
    model: String,
    usage: TokenUsage,
    cost_nano_usd: u64,
    updated_at: Instant,
}

/// Stateful in-process spend governor caching ledger totals and merging live
/// streaming usage from Mavi and ACP sessions.
pub struct SpendGovernor {
    config_dir_override: Option<PathBuf>,
    cache: Mutex<HashMap<String, CachedRepoSummary>>,
    live: Mutex<HashMap<(String, String), LiveSessionUsage>>,
}

static GLOBAL_GOVERNOR: OnceLock<SpendGovernor> = OnceLock::new();

impl SpendGovernor {
    pub fn global() -> &'static Self {
        GLOBAL_GOVERNOR.get_or_init(|| Self {
            config_dir_override: None,
            cache: Mutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
        })
    }

    /// Creates an isolated governor bound to an explicit `config_dir` (for tests).
    pub fn new_in_dir(config_dir: Option<PathBuf>) -> Self {
        Self {
            config_dir_override: config_dir,
            cache: Mutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
        }
    }

    fn config_dir(&self) -> Option<PathBuf> {
        self.config_dir_override
            .clone()
            .or_else(effective_config_dir)
    }

    fn normalize_repo_key(repo_path: &str) -> String {
        let trimmed = repo_path.trim();
        let candidate = resolve_git_root_from_path(trimmed).unwrap_or_else(|| trimmed.to_string());
        std::fs::canonicalize(&candidate)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(candidate)
    }

    /// Returns repository paths currently known to the governor (cached or live).
    pub fn known_repos(&self) -> Vec<String> {
        let mut set = HashSet::new();
        {
            let cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            for k in cache.keys() {
                set.insert(k.clone());
            }
        }
        {
            let live = self.live.lock().unwrap_or_else(|p| p.into_inner());
            for (repo, _) in live.keys() {
                set.insert(repo.clone());
            }
        }
        let mut out: Vec<String> = set.into_iter().collect();
        out.sort();
        out
    }

    /// Clears all cached ledger summaries (e.g. after saving caps or overrides).
    pub fn invalidate_all(&self) {
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        cache.clear();
    }

    /// Clears cached ledger summary for one repository.
    pub fn invalidate_repo(&self, repo_path: &str) {
        let key = Self::normalize_repo_key(repo_path);
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        cache.remove(&key);
    }

    /// Records live in-flight token deltas and/or cumulative reported USD cost
    /// from streaming `mavi` or `acp` turns before end-of-turn ledger flush.
    pub fn record_live_usage(
        &self,
        repo_path: &str,
        session_id: &str,
        agent_kind: &str,
        model: Option<&str>,
        usage_delta: Option<TokenUsage>,
        reported_total_cost_usd: Option<f64>,
    ) {
        let sid = session_id.trim();
        let repo = repo_path.trim();
        if sid.is_empty() || repo.is_empty() {
            return;
        }
        let repo_key = Self::normalize_repo_key(repo);
        let cfg_dir = self.config_dir();
        let (catalog, _) = load_pricing_catalog(cfg_dir.as_deref());
        let pricing = resolve_model_pricing(&catalog, model, agent_kind);
        let delta_nano = usage_delta.map_or(0, |u| compute_cost_nano_usd(u, pricing));
        let reported_nano = reported_total_cost_usd
            .filter(|usd| usd.is_finite() && *usd > 0.0)
            .map(|usd| (usd * NANO_PER_USD).round().clamp(0.0, u64::MAX as f64) as u64)
            .unwrap_or(0);

        let mut live = self.live.lock().unwrap_or_else(|p| p.into_inner());
        if !live.contains_key(&(repo_key.clone(), sid.to_string()))
            && live.len() >= MAX_LIVE_SESSIONS
        {
            if let Some(oldest_key) = live
                .iter()
                .min_by_key(|(_, v)| v.updated_at)
                .map(|(k, _)| k.clone())
            {
                live.remove(&oldest_key);
            }
        }
        let entry = live
            .entry((repo_key, sid.to_string()))
            .or_insert_with(|| LiveSessionUsage {
                agent_kind: agent_kind.trim().to_string(),
                model: model
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| pricing.model_id.clone()),
                usage: TokenUsage::default(),
                cost_nano_usd: 0,
                updated_at: Instant::now(),
            });
        if let Some(u) = usage_delta {
            entry.usage.input = entry.usage.input.saturating_add(u.input);
            entry.usage.output = entry.usage.output.saturating_add(u.output);
            entry.usage.cache_read = entry.usage.cache_read.saturating_add(u.cache_read);
            entry.usage.cache_creation =
                entry.usage.cache_creation.saturating_add(u.cache_creation);
            entry.cost_nano_usd = entry.cost_nano_usd.saturating_add(delta_nano);
        }
        if reported_nano > entry.cost_nano_usd {
            entry.cost_nano_usd = reported_nano;
        }
        if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
            entry.model = m.to_string();
        }
        entry.updated_at = Instant::now();
    }

    /// Removes live tracking for an ended session.
    pub fn clear_live_session(&self, repo_path: &str, session_id: &str) {
        let sid = session_id.trim();
        let repo = repo_path.trim();
        if sid.is_empty() || repo.is_empty() {
            return;
        }
        let repo_key = Self::normalize_repo_key(repo);
        let mut live = self.live.lock().unwrap_or_else(|p| p.into_inner());
        live.remove(&(repo_key, sid.to_string()));
    }

    fn cached_or_load_summary(&self, repo_root: &str) -> Result<SpendSummary, CommandError> {
        let key = Self::normalize_repo_key(repo_root);
        let now = Instant::now();
        {
            let cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(hit) = cache.get(&key) {
                if now.duration_since(hit.fetched_at) < SUMMARY_CACHE_TTL {
                    return Ok(hit.summary.clone());
                }
            }
        }
        let cfg_dir = self.config_dir();
        let fresh = spend_summary_in_dir(&key, cfg_dir.as_deref(), None, None)?;
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        cache.insert(
            key,
            CachedRepoSummary {
                fetched_at: Instant::now(),
                summary: fresh.clone(),
            },
        );
        Ok(fresh)
    }

    /// Returns a [`SpendSummary`] combining ledger spend and live in-flight
    /// session usage, evaluated at the current UTC timestamp.
    pub fn summary_with_live(&self, repo_path: &str) -> Result<SpendSummary, CommandError> {
        let key = Self::normalize_repo_key(repo_path);
        let mut summary = self.cached_or_load_summary(&key)?;
        let live_rows: Vec<(String, LiveSessionUsage)> = {
            let live = self.live.lock().unwrap_or_else(|p| p.into_inner());
            live.iter()
                .filter(|((r, _), _)| r == &key)
                .map(|((_, sid), usage)| (sid.clone(), usage.clone()))
                .collect()
        };

        let mut added_nano: u64 = 0;
        for (sid, live_usage) in live_rows {
            if let Some(existing) = summary.sessions.iter_mut().find(|r| r.session_id == sid) {
                let extra_nano = live_usage
                    .cost_nano_usd
                    .saturating_sub(existing.cost_nano_usd);
                if extra_nano > 0 {
                    existing.cost_nano_usd = live_usage.cost_nano_usd;
                    existing.cost_usd = nano_to_usd(existing.cost_nano_usd);
                    added_nano = added_nano.saturating_add(extra_nano);
                }
                let extra_in = live_usage.usage.input.saturating_sub(existing.input_tokens);
                let extra_out = live_usage
                    .usage
                    .output
                    .saturating_sub(existing.output_tokens);
                let extra_cr = live_usage
                    .usage
                    .cache_read
                    .saturating_sub(existing.cache_read_tokens);
                let extra_cc = live_usage
                    .usage
                    .cache_creation
                    .saturating_sub(existing.cache_creation_tokens);
                existing.input_tokens = existing.input_tokens.saturating_add(extra_in);
                existing.output_tokens = existing.output_tokens.saturating_add(extra_out);
                existing.cache_read_tokens = existing.cache_read_tokens.saturating_add(extra_cr);
                existing.cache_creation_tokens =
                    existing.cache_creation_tokens.saturating_add(extra_cc);
                summary.total_input_tokens = summary.total_input_tokens.saturating_add(extra_in);
                summary.total_output_tokens = summary.total_output_tokens.saturating_add(extra_out);
                summary.total_cache_read_tokens =
                    summary.total_cache_read_tokens.saturating_add(extra_cr);
                summary.total_cache_creation_tokens =
                    summary.total_cache_creation_tokens.saturating_add(extra_cc);
                existing.active_today = true;
            } else if live_usage.cost_nano_usd > 0
                || live_usage.usage.input > 0
                || live_usage.usage.output > 0
            {
                added_nano = added_nano.saturating_add(live_usage.cost_nano_usd);
                summary.total_input_tokens = summary
                    .total_input_tokens
                    .saturating_add(live_usage.usage.input);
                summary.total_output_tokens = summary
                    .total_output_tokens
                    .saturating_add(live_usage.usage.output);
                summary.total_cache_read_tokens = summary
                    .total_cache_read_tokens
                    .saturating_add(live_usage.usage.cache_read);
                summary.total_cache_creation_tokens = summary
                    .total_cache_creation_tokens
                    .saturating_add(live_usage.usage.cache_creation);
                summary.sessions.push(SessionSpendRow {
                    session_id: sid,
                    agent_kind: live_usage.agent_kind,
                    model: live_usage.model,
                    input_tokens: live_usage.usage.input,
                    output_tokens: live_usage.usage.output,
                    cache_read_tokens: live_usage.usage.cache_read,
                    cache_creation_tokens: live_usage.usage.cache_creation,
                    cost_usd: nano_to_usd(live_usage.cost_nano_usd),
                    cost_nano_usd: live_usage.cost_nano_usd,
                    tripped: false,
                    active_today: true,
                });
            }
        }

        if added_nano > 0 {
            summary.today_cost_nano_usd = summary.today_cost_nano_usd.saturating_add(added_nano);
            summary.today_cost_usd = nano_to_usd(summary.today_cost_nano_usd);
            summary.month_cost_nano_usd = summary.month_cost_nano_usd.saturating_add(added_nano);
            summary.month_cost_usd = nano_to_usd(summary.month_cost_nano_usd);
        }

        let now_ms = now_utc_ms();
        for row in &mut summary.sessions {
            let (_, eff_cap) = if summary.breakers.enabled {
                effective_caps_at(&summary.breakers, Some(&row.session_id), now_ms)
            } else {
                (None, None)
            };
            row.tripped =
                row.active_today && eff_cap.is_some_and(|cap| cap > 0.0 && row.cost_usd >= cap);
        }
        summary.sessions.sort_by(|a, b| {
            b.cost_nano_usd
                .cmp(&a.cost_nano_usd)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        summary.breaker_status = evaluate_breakers_at(
            &summary.breakers,
            summary.today_cost_usd,
            &summary.sessions,
            None,
            now_ms,
        );
        Ok(summary)
    }

    /// Evaluates whether an agent action in `repo_path` (optionally scoped to
    /// `session_id`) is permitted under combined ledger + live spend and active
    /// timed overrides. Fails closed when armed and config/ledger lookup fails.
    pub fn check_budget(&self, repo_path: &str, session_id: Option<&str>) -> BudgetVerdict {
        self.check_budget_at(repo_path, session_id, now_utc_ms())
    }

    pub fn check_budget_at(
        &self,
        repo_path: &str,
        session_id: Option<&str>,
        now_ms: u64,
    ) -> BudgetVerdict {
        let cfg_dir = self.config_dir();
        let breakers = match load_breaker_config_strict_in_dir(cfg_dir.as_deref()) {
            Ok(cfg) => cfg,
            Err(e) => {
                return BudgetVerdict::denied(format!(
                    "spend_breaker_tripped: Could not read spend breaker configuration ({e}). Failing closed until spend-breakers.json is fixed."
                ));
            }
        };
        if !breakers.enabled {
            return BudgetVerdict {
                allowed: true,
                tripped: false,
                daily_tripped: false,
                session_tripped: false,
                reason: None,
                today_cost_usd: 0.0,
                session_cost_usd: 0.0,
                effective_daily_cap_usd: None,
                effective_session_cap_usd: None,
                active_override_expires_at_utc: None,
            };
        }
        let Some(repo_root) = resolve_git_root_from_path(repo_path) else {
            return BudgetVerdict::denied(
                "spend_breaker_tripped: Could not resolve Git repository root to verify spend budget. Failing closed while spend circuit breaker is armed."
                    .to_string(),
            );
        };
        let summary = match self.summary_with_live(&repo_root) {
            Ok(s) => s,
            Err(e) => {
                if e.contains("REPOSITORY_TRUST_REQUIRED") {
                    return BudgetVerdict {
                        allowed: true,
                        tripped: false,
                        daily_tripped: false,
                        session_tripped: false,
                        reason: None,
                        today_cost_usd: 0.0,
                        session_cost_usd: 0.0,
                        effective_daily_cap_usd: breakers.daily_cap_usd,
                        effective_session_cap_usd: breakers.session_cap_usd,
                        active_override_expires_at_utc: None,
                    };
                }
                return BudgetVerdict::denied(format!(
                    "spend_breaker_tripped: Could not verify spend ledger ({}). Failing closed while spend circuit breaker is armed.",
                    e.message()
                ));
            }
        };
        let target_sid = session_id.map(str::trim).filter(|s| !s.is_empty());
        let status = evaluate_breakers_at(
            &breakers,
            summary.today_cost_usd,
            &summary.sessions,
            target_sid,
            now_ms,
        );
        let session_cost_usd = target_sid
            .and_then(|sid| summary.sessions.iter().find(|r| r.session_id == sid))
            .map(|r| r.cost_usd)
            .unwrap_or(0.0);
        let session_tripped =
            target_sid.is_some_and(|sid| status.tripped_sessions.iter().any(|s| s == sid));
        let tripped = status.daily_tripped || session_tripped;
        let reason = if status.daily_tripped {
            status.reason.clone()
        } else if session_tripped {
            let sid = target_sid.unwrap_or("session");
            let cap = status
                .effective_session_cap_usd
                .or(breakers.session_cap_usd)
                .unwrap_or(0.0);
            Some(format!(
                "Session {sid} reached the ${cap:.2} per-session AI spend cap (${session_cost_usd:.2} / ${cap:.2})."
            ))
        } else {
            None
        };
        let active_override_expires_at_utc = status
            .active_overrides
            .iter()
            .filter(|o| match (o.session_id.as_deref(), target_sid) {
                (None, _) => true,
                (Some(scope), Some(sid)) => scope.trim() == sid,
                (Some(_), None) => true,
            })
            .map(|o| o.expires_at_utc.clone())
            .max();

        BudgetVerdict {
            allowed: !tripped,
            tripped,
            daily_tripped: status.daily_tripped,
            session_tripped,
            reason,
            today_cost_usd: summary.today_cost_usd,
            session_cost_usd,
            effective_daily_cap_usd: status.effective_daily_cap_usd,
            effective_session_cap_usd: status.effective_session_cap_usd,
            active_override_expires_at_utc,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct IpcBudgetRequest {
    repo_path: String,
    #[serde(default)]
    session_id: Option<String>,
}

/// Starts the local Unix domain socket IPC server for `SpendGovernor::global()`
/// in the effective configuration directory. Safe to call once on app startup.
#[cfg(unix)]
pub fn start_ipc_server() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let Some(dir) = effective_config_dir() else {
            return;
        };
        let _ = start_ipc_server_in_dir(&dir, None);
    });
}

#[cfg(not(unix))]
pub fn start_ipc_server() {}

/// Binds a local Unix domain socket server in `config_dir` serving `governor`
/// (or `SpendGovernor::global()` when `None`). Returns the socket path.
#[cfg(unix)]
pub fn start_ipc_server_in_dir(
    config_dir: &Path,
    governor: Option<Arc<SpendGovernor>>,
) -> Result<PathBuf, String> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;

    let sock_path = config_dir.join(SPEND_GOVERNOR_SOCKET);
    let listener = crate::local_socket::bind_private(&sock_path, "spend governor socket")?;
    let _ = listener.set_nonblocking(false);

    let my_uid = unsafe { libc::geteuid() };
    let handle_conn = move |mut stream: UnixStream| {
        let _ = stream.set_read_timeout(Some(IPC_QUERY_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IPC_QUERY_TIMEOUT));
        let Some(peer) = crate::local_socket::peer_uid(&stream) else {
            return;
        };
        if peer != my_uid {
            return;
        }
        let mut line = String::new();
        {
            let mut reader = BufReader::new((&stream).take(MAX_IPC_LINE_BYTES as u64));
            if reader.read_line(&mut line).is_err() {
                return;
            }
        }
        let Ok(req) = serde_json::from_str::<IpcBudgetRequest>(line.trim()) else {
            return;
        };
        let verdict = match &governor {
            Some(g) => g.check_budget(&req.repo_path, req.session_id.as_deref()),
            None => SpendGovernor::global().check_budget(&req.repo_path, req.session_id.as_deref()),
        };
        if let Ok(mut payload) = serde_json::to_vec(&verdict) {
            payload.push(b'\n');
            let _ = stream.write_all(&payload);
            let _ = stream.flush();
        }
    };

    std::thread::Builder::new()
        .name("spend-governor-ipc".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else {
                    continue;
                };
                handle_conn(stream);
            }
        })
        .map_err(|e| format!("Could not spawn spend-governor-ipc thread: {e}"))?;

    Ok(sock_path)
}

/// Queries the running app's local `SpendGovernor` IPC socket with a strict
/// timeout (bounded under 500ms). Returns `None` if the socket is unavailable.
#[cfg(unix)]
pub fn query_ipc_in_dir(
    config_dir: &Path,
    repo_path: &str,
    session_id: Option<&str>,
    timeout: Duration,
) -> Option<BudgetVerdict> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;

    let bounded = timeout.min(Duration::from_millis(450));
    let sock_path = config_dir.join(SPEND_GOVERNOR_SOCKET);
    if !sock_path.exists() {
        return None;
    }
    let mut stream = UnixStream::connect(&sock_path).ok()?;
    let _ = stream.set_read_timeout(Some(bounded));
    let _ = stream.set_write_timeout(Some(bounded));
    let req = IpcBudgetRequest {
        repo_path: repo_path.to_string(),
        session_id: session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    let mut bytes = serde_json::to_vec(&req).ok()?;
    bytes.push(b'\n');
    stream.write_all(&bytes).ok()?;
    stream.flush().ok()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);

    let mut resp = String::new();
    let mut reader = BufReader::new((&stream).take(MAX_IPC_LINE_BYTES as u64));
    reader.read_line(&mut resp).ok()?;
    serde_json::from_str::<BudgetVerdict>(resp.trim()).ok()
}

#[cfg(not(unix))]
pub fn query_ipc_in_dir(
    _config_dir: &Path,
    _repo_path: &str,
    _session_id: Option<&str>,
    _timeout: Duration,
) -> Option<BudgetVerdict> {
    None
}

/// Out-of-process budget gate for `waylode-hook`: queries the running app's
/// local `SpendGovernor` IPC socket (bounded < 500ms) and falls back to
/// fail-closed local ledger evaluation if the socket is unavailable.
pub fn check_hook_budget_in_dir(
    cwd: &str,
    file_path: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Option<String> {
    let target_repo = resolve_git_root_from_path(cwd).or_else(|| {
        let raw = file_path.trim();
        if raw.is_empty() {
            return None;
        }
        let target = Path::new(raw);
        let candidate = if target.is_absolute() || cwd.trim().is_empty() {
            target.to_path_buf()
        } else {
            Path::new(cwd.trim()).join(target)
        };
        resolve_git_root_from_path(&candidate.to_string_lossy())
    });

    if let (Some(dir), Some(repo)) = (config_dir, target_repo.as_deref()) {
        if let Some(verdict) = query_ipc_in_dir(
            dir,
            repo,
            Some(session_id).filter(|s| !s.trim().is_empty()),
            IPC_QUERY_TIMEOUT,
        ) {
            return if verdict.allowed {
                None
            } else {
                Some(verdict.refusal_message())
            };
        }
    }

    hook_refusal_for_target_in_dir(cwd, file_path, session_id, config_dir)
}

/// Production `waylode-hook` entry point reading `effective_config_dir()`.
pub fn check_hook_budget(cwd: &str, file_path: &str, session_id: &str) -> Option<String> {
    check_hook_budget_in_dir(
        cwd,
        file_path,
        session_id,
        effective_config_dir().as_deref(),
    )
}

/// Out-of-process budget gate for `waylode-mcp`: queries the running app's
/// local `SpendGovernor` IPC socket (bounded < 500ms) and falls back to
/// fail-closed local ledger evaluation if the socket is unavailable.
pub fn check_mcp_budget_in_dir(
    repo_path: &str,
    session_id: Option<&str>,
    config_dir: Option<&Path>,
) -> Option<String> {
    let sid = session_id.unwrap_or("");
    check_hook_budget_in_dir(repo_path, "", sid, config_dir)
}

/// Production `waylode-mcp` entry point reading `effective_config_dir()`.
pub fn check_mcp_budget(repo_path: &str, session_id: Option<&str>) -> Option<String> {
    check_mcp_budget_in_dir(repo_path, session_id, effective_config_dir().as_deref())
}

/// Extracts token usage from a Claude / ACP / Codex JSON `usage` object.
pub fn parse_live_token_usage(usage_val: &serde_json::Value) -> Option<TokenUsage> {
    let u = usage_val.get("usage").unwrap_or(usage_val);
    let get_u64 = |keys: &[&str]| -> u64 {
        for key in keys {
            if let Some(v) = u.get(*key) {
                if let Some(n) = v.as_u64() {
                    return n;
                }
                if let Some(f) = v.as_f64() {
                    if f.is_finite() && f > 0.0 {
                        return f.ceil().clamp(0.0, u64::MAX as f64) as u64;
                    }
                }
            }
        }
        0
    };
    let usage = TokenUsage {
        input: get_u64(&["input_tokens", "input", "prompt_tokens"]),
        output: get_u64(&["output_tokens", "output", "completion_tokens"]),
        cache_read: get_u64(&["cache_read_input_tokens", "cache_read"]),
        cache_creation: get_u64(&["cache_creation_input_tokens", "cache_creation"]),
    };
    if usage.input == 0 && usage.output == 0 && usage.cache_read == 0 && usage.cache_creation == 0 {
        None
    } else {
        Some(usage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::spend::{
        save_breaker_config_in_dir, save_breaker_config_in_dir_with_audit, SpendBreakerConfig,
        SpendOverrideLease, SPEND_BREAKERS_FILE,
    };
    use crate::ledger::{append, query_readonly_page, ActorKind, Draft, EventQuery, Outcome};

    fn init_repo() -> (tempfile::TempDir, String) {
        let repo = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        (repo, repo_str)
    }

    #[test]
    fn live_streaming_usage_trips_mid_turn_before_ledger_flush() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let (_repo, repo_str) = init_repo();
        save_breaker_config_in_dir(
            cfg_dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(1.0),
                overrides: Vec::new(),
            },
        )
        .unwrap();

        let gov = SpendGovernor::new_in_dir(Some(cfg_dir.path().to_path_buf()));
        let before = gov.check_budget(&repo_str, Some("sess-live"));
        assert!(before.allowed, "{before:?}");

        // Stream 100k output tokens on claude-sonnet-4-6 ($15/M = $1.50 > $1.00 cap)
        gov.record_live_usage(
            &repo_str,
            "sess-live",
            "claude",
            Some("claude-sonnet-4-6"),
            Some(TokenUsage {
                input: 10_000,
                output: 100_000,
                cache_read: 0,
                cache_creation: 0,
            }),
            None,
        );

        let after = gov.check_budget(&repo_str, Some("sess-live"));
        assert!(!after.allowed, "live streaming burn must trip session cap");
        assert!(after.session_tripped);
        assert!(after.session_cost_usd >= 1.5);
        assert!(after.refusal_message().contains("spend_breaker_tripped"));

        // Another session on the same day is still allowed while under daily cap.
        let other = gov.check_budget(&repo_str, Some("sess-other"));
        assert!(
            other.allowed,
            "other session must not be blocked: {other:?}"
        );
    }

    #[test]
    fn timed_override_unblocks_immediately_and_rearms_after_expiry() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let (_repo, repo_str) = init_repo();
        let gov = SpendGovernor::new_in_dir(Some(cfg_dir.path().to_path_buf()));

        save_breaker_config_in_dir(
            cfg_dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(1.0),
                session_cap_usd: Some(1.0),
                overrides: Vec::new(),
            },
        )
        .unwrap();

        gov.record_live_usage(
            &repo_str,
            "sess-boost",
            "claude",
            Some("claude-sonnet-4-6"),
            None,
            Some(2.0),
        );

        let now_ms = now_utc_ms();
        let tripped = gov.check_budget_at(&repo_str, Some("sess-boost"), now_ms);
        assert!(!tripped.allowed);

        // Grant +$5 override expiring 30 minutes from now, and audit it.
        let exp_ms = now_ms + 30 * 60 * 1000;
        let exp_iso = crate::ledger::ids::iso8601_utc(exp_ms);
        let cfg_with_override = SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(1.0),
            session_cap_usd: Some(1.0),
            overrides: vec![SpendOverrideLease {
                id: "ovr-1".into(),
                expires_at_utc: exp_iso,
                extra_daily_usd: 5.0,
                extra_session_usd: 5.0,
                session_id: Some("sess-boost".into()),
                reason: Some("Finish complex refactor".into()),
            }],
        };
        save_breaker_config_in_dir_with_audit(
            cfg_dir.path(),
            &cfg_with_override,
            std::slice::from_ref(&repo_str),
        )
        .unwrap();
        gov.invalidate_all();

        let unblocked = gov.check_budget_at(&repo_str, Some("sess-boost"), now_ms);
        assert!(
            unblocked.allowed,
            "active override must unblock: {unblocked:?}"
        );
        assert_eq!(unblocked.effective_session_cap_usd, Some(6.0));

        // Once expiry passes, default cap re-arms automatically.
        let expired = gov.check_budget_at(&repo_str, Some("sess-boost"), exp_ms + 1_000);
        assert!(
            !expired.allowed,
            "expired override must re-block automatically"
        );
        assert_eq!(expired.effective_session_cap_usd, Some(1.0));

        // Verify audit ledger recorded spend.override_granted.
        let page = query_readonly_page(
            &repo_str,
            &EventQuery {
                action: Some("spend.override_granted".into()),
                limit: 10,
                ..Default::default()
            },
            1024 * 1024,
        )
        .unwrap()
        .unwrap();
        assert_eq!(page.events.len(), 1);
    }

    #[test]
    fn fails_closed_on_corrupt_config_or_missing_repo() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let (_repo, repo_str) = init_repo();
        std::fs::write(cfg_dir.path().join(SPEND_BREAKERS_FILE), "{not valid json").unwrap();

        let gov = SpendGovernor::new_in_dir(Some(cfg_dir.path().to_path_buf()));
        let verdict = gov.check_budget(&repo_str, Some("s1"));
        assert!(!verdict.allowed, "corrupt config must fail closed");
        assert!(verdict.refusal_message().contains("spend_breaker_tripped"));

        let clean_cfg = tempfile::tempdir().unwrap();
        let gov_clean = SpendGovernor::new_in_dir(Some(clean_cfg.path().to_path_buf()));
        let outside = tempfile::tempdir().unwrap();
        let no_repo = gov_clean.check_budget(&outside.path().to_string_lossy(), Some("s1"));
        assert!(
            !no_repo.allowed,
            "non-repo path while armed must fail closed"
        );
    }

    #[test]
    fn historical_over_cap_session_never_latches_new_day() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let (_repo, repo_str) = init_repo();
        save_breaker_config_in_dir(
            cfg_dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(1.0),
                overrides: Vec::new(),
            },
        )
        .unwrap();

        // Append a session usage event today, then query summary for a *future* day
        // in the same month so the session is historical (not active_today).
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-yesterday".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": { "input": 100_000, "output": 100_000, "cache_read": 0, "cache_creation": 0 }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        let now_iso = crate::ledger::ids::iso8601_utc(now_utc_ms());
        let period = &now_iso[0..7];
        let other_day = if &now_iso[8..10] == "01" {
            format!("{period}-02")
        } else {
            format!("{period}-01")
        };

        let summary = spend_summary_in_dir(
            &repo_str,
            Some(cfg_dir.path()),
            Some(&other_day),
            Some(period),
        )
        .unwrap();
        assert!(
            !summary.breaker_status.tripped,
            "historical over-cap session must not latch breaker on another day: {:?}",
            summary.breaker_status
        );
        assert!(summary.breaker_status.tripped_sessions.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn ipc_socket_serves_live_verdict_under_budget() {
        let cfg_dir = tempfile::tempdir().unwrap();
        let (_repo, repo_str) = init_repo();
        save_breaker_config_in_dir(
            cfg_dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(0.50),
                overrides: Vec::new(),
            },
        )
        .unwrap();

        let gov = Arc::new(SpendGovernor::new_in_dir(Some(
            cfg_dir.path().to_path_buf(),
        )));
        gov.record_live_usage(
            &repo_str,
            "sess-ipc",
            "claude",
            Some("claude-sonnet-4-6"),
            None,
            Some(1.0),
        );

        let _sock = start_ipc_server_in_dir(cfg_dir.path(), Some(Arc::clone(&gov))).unwrap();
        let started = Instant::now();
        let refusal = check_hook_budget_in_dir(&repo_str, "", "sess-ipc", Some(cfg_dir.path()));
        assert!(started.elapsed() < Duration::from_millis(500));
        let msg = refusal.expect("IPC server must report tripped live session");
        assert!(msg.contains("spend_breaker_tripped"), "{msg}");
    }
}
