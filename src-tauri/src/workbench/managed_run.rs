// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native authority for managed coding sessions. The renderer supplies only a
//! saved attempt identity; checkout and process evidence come from this host.

use super::{process_birth, query, terminal_launch, WorkbenchError, WorkbenchState};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchInput {
    id: String,
    #[serde(default)]
    max_continuations: Option<u32>,
}

/// Managed-run identities are shorter than the general record identifier.
const MAX_MANAGED_ID_BYTES: usize = 100;

/// Upper bound on multi-turn continuations, matching Manvi's `codingagent.MaxContinuations`.
pub(crate) const MAX_MANAGED_CONTINUATIONS: u32 = 8;

fn valid_id(value: &str) -> bool {
    super::is_record_id_within(value, MAX_MANAGED_ID_BYTES)
}

fn parse(input: &str) -> Result<String, WorkbenchError> {
    if input.len() > 1024 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Managed control exceeds 1 KiB.",
        ));
    }
    let input: Identity = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    if !valid_id(&input.id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Select a saved managed attempt.",
        ));
    }
    Ok(input.id)
}

fn parse_launch(input: &str) -> Result<(String, Option<u32>), WorkbenchError> {
    if input.len() > 1024 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Managed control exceeds 1 KiB.",
        ));
    }
    let parsed: LaunchInput = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    if !valid_id(&parsed.id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Select a saved managed attempt.",
        ));
    }
    let max_continuations = match parsed.max_continuations {
        None | Some(0) => None,
        Some(n) if n <= MAX_MANAGED_CONTINUATIONS => Some(n),
        Some(_) => {
            return Err(WorkbenchError::new(
                "invalid_input",
                format!("Managed follow-ups may be at most {MAX_MANAGED_CONTINUATIONS} turns."),
            ))
        }
    };
    Ok((parsed.id, max_continuations))
}

/// Parameters sent to `work.runs.managed.prepare`, kept in one function so
/// `scripts/serve-ops-contract.test.ts` checks them against `ManagedPrepareParams`.
pub(crate) fn prepare_params(
    id: &str,
    max_continuations: Option<u32>,
    isolation: Option<&crate::isolation::policy::IsolationPolicy>,
    git_hooks_path: Option<&str>,
) -> Value {
    let request_id = format!("managed_launch_{id}");
    let expected_revision = terminal_launch::PREPARED_REVISION;
    let mut params = json!({
        "id": id,
        "request_id": request_id,
        "expected_revision": expected_revision,
    });
    if let Some(n) = max_continuations.filter(|n| *n > 0) {
        params["max_continuations"] = json!(n);
    }
    if let Some(policy) =
        isolation.filter(|p| p.posture != crate::isolation::policy::IsolationPosture::Native)
    {
        params["isolation"] = json!(policy);
    }
    if let Some(hooks_path) = git_hooks_path.map(str::trim).filter(|s| !s.is_empty()) {
        params["git_hooks_path"] = json!(hooks_path);
    }
    params
}

fn saved(state: &WorkbenchState, id: &str) -> Result<Value, WorkbenchError> {
    let row = state.with_store(|store| query(store, "runs.get", &json!({"id":id}).to_string()))?;
    let managed = row["item"]["provider"]
        .as_str()
        .is_some_and(super::terminal_command::is_managed_provider);
    if row["item"]["kind"] != "managed" || !managed {
        return Err(WorkbenchError::new(
            "run_kind_mismatch",
            "This attempt belongs to another execution adapter.",
        ));
    }
    Ok(row)
}

/// Manvi's answer to `work.runs.managed.prepare`. Manvi updates on its own and may
/// add fields, so an unknown one is ignored, as in `harness::protocol`. What has to
/// be right (version, phase, identity, isolation) is checked by name.
#[derive(Deserialize)]
struct Prepared {
    protocol_version: u32,
    id: String,
    owner_id: String,
    session_id: String,
    process_id: u32,
    phase: String,
    #[serde(default)]
    effective_isolation: Option<crate::isolation::policy::EffectiveIsolation>,
    #[serde(default)]
    #[allow(dead_code)]
    harness_digest: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    harness_recovery: Option<String>,
}

/// Fail-closed verification of the `EffectiveIsolation` receipt returned by
/// Manvi's `work.runs.managed.prepare` when Waylode delegates a non-Native
/// isolation policy.
fn verify_managed_isolation_receipt(
    requested: &crate::isolation::policy::IsolationPolicy,
    effective: Option<&crate::isolation::policy::EffectiveIsolation>,
) -> Result<(), WorkbenchError> {
    use crate::isolation::policy::{EgressMode, IsolationPosture, SandboxOwner};

    if requested.posture == IsolationPosture::Native {
        return Ok(());
    }
    let Some(eff) = effective else {
        return Err(WorkbenchError::new(
            "isolation_unverified",
            format!(
                "Fail-closed: Manvi did not return an effective_isolation receipt for requested '{}' posture; update Manvi or switch to Native posture.",
                requested.posture.as_str()
            ),
        ));
    };
    if let Some(reason) = eff
        .degraded_reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        return Err(WorkbenchError::new(
            "isolation_degraded",
            format!(
                "Fail-closed: Manvi reported degraded isolation for '{}' posture: {reason}",
                requested.posture.as_str()
            ),
        ));
    }
    if eff.posture.rank() < requested.posture.rank() {
        return Err(WorkbenchError::new(
            "isolation_downgraded",
            format!(
                "Fail-closed: Manvi returned '{}' posture which is weaker than requested '{}' posture.",
                eff.posture.as_str(),
                requested.posture.as_str()
            ),
        ));
    }
    if eff.owner == SandboxOwner::None {
        return Err(WorkbenchError::new(
            "isolation_unverified",
            format!(
                "Fail-closed: Manvi returned sandbox owner 'none' for requested '{}' posture.",
                requested.posture.as_str()
            ),
        ));
    }
    if requested.posture == IsolationPosture::Container && !eff.owner.is_container() {
        return Err(WorkbenchError::new(
            "isolation_downgraded",
            format!(
                "Fail-closed: Manvi returned non-container sandbox owner '{}' for requested 'container' posture.",
                eff.owner.as_str()
            ),
        ));
    }
    let egress_weakened = match requested.egress.mode {
        EgressMode::Open => false,
        EgressMode::Allowlist => eff.egress_mode == EgressMode::Open,
        EgressMode::DenyAll => eff.egress_mode != EgressMode::DenyAll,
    };
    if egress_weakened {
        return Err(WorkbenchError::new(
            "isolation_egress_weakened",
            format!(
                "Fail-closed: Manvi returned egress mode '{}' which weakens requested '{}'.",
                eff.egress_mode.as_str(),
                requested.egress.mode.as_str()
            ),
        ));
    }
    Ok(())
}

pub(super) fn launch(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    // Refused rather than waited for: a managed launch blocks for the
    // provider's whole startup, and the caller can retry.
    let (id, _) = parse_launch(input)?;
    let _launch = state.0.managed_launches.try_enter(&id)?;
    launch_with(
        state,
        input,
        |op, params| state.worker_call_current(op, params),
        process_birth::read,
    )
}

/// Hands back the repository when a preparation died before the harness took
/// ownership, and says why in terms that are true.
///
/// A refused preparation used to leave the stored attempt sitting at
/// `prepared`. Nothing ever moved it: the harness had not claimed it, so the
/// harness would never finish it, and the store counts a prepared attempt as
/// occupying the repository's single run slot until its five-minute expiry. So
/// one failed launch locked the repository out of *every* further attempt —
/// and then the row stayed on screen as "Prepared" forever, a phantom the
/// panel had stopped polling because it had expired.
///
/// Only an unclaimed row is cancelled. Once `owner_id` is set the live Manvi
/// session owns that attempt and its own failure path resolves it; cancelling
/// underneath it would race a process that is still holding a provider.
fn release_unclaimed(state: &WorkbenchState, id: &str, error: WorkbenchError) -> WorkbenchError {
    let error = attribute(state, error);
    let Ok(row) = saved(state, id) else {
        return error;
    };
    if row["item"]["state"] != "prepared" || !row["item"]["owner_id"].is_null() {
        return error;
    }
    let Some(revision) = row["item"]["revision"].as_i64() else {
        return error;
    };
    let cancel = json!({
        "id": id,
        "request_id": format!("managed_release_{id}"),
        "expected_revision": revision,
    });
    match state.with_store(|store| query(store, "runs.cancel", &cancel.to_string())) {
        Ok(_) => {
            terminal_launch::release_declared_lane_claim(&row["item"]);
            error
        }
        // The attempt is still real and still holds the slot. Saying so beats
        // a clean-looking error that leaves the reader wondering why the next
        // launch is refused as "repository busy".
        Err(cancel) => WorkbenchError::new(
            &error.code,
            format!(
                "{} The prepared attempt could not be released either ({}), so this repository \
                 stays busy until it expires; use Cancel preparation on the run below.",
                error.message, cancel.message
            ),
        ),
    }
}

/// Names what GitPulse could and could not check about this harness.
///
/// A build that never published its adapter set cannot be asked which
/// providers it drives, so a refusal from it may be about the provider rather
/// than the attempt — and its wording will describe whichever providers that
/// build happens to ship. Without this note the reader is handed a sentence
/// about Codex for a Claude launch and no way to tell that the real answer is
/// "this harness is too old to say".
fn attribute(state: &WorkbenchState, error: WorkbenchError) -> WorkbenchError {
    use crate::harness::protocol::ManagedAdapter;
    let unknown = matches!(
        state
            .worker_handshake()
            .map(|hello| hello.managed_adapter("")),
        Ok(ManagedAdapter::Unknown { .. })
    );
    if !unknown {
        return error;
    }
    WorkbenchError::new(
        &error.code,
        format!(
            "{} This Manvi build does not report which managed adapters it has, so Waylode \
             could not check the provider before launching; the wording above may describe a \
             different provider than the one you chose. Updating Manvi is the usual fix.",
            error.message
        ),
    )
}

const MANAGED_CAP_GIT_HOOKS_PATH: &str = "git_hooks_path";

fn collision_hooks_path(env: &[(String, String)]) -> Option<&str> {
    env.iter()
        .find(|(k, _)| k == super::terminal_command::COLLISION_HOOKS_PATH_ENV)
        .map(|(_, v)| v.as_str().trim())
        .filter(|v| !v.is_empty())
}

fn launch_with(
    state: &WorkbenchState,
    input: &str,
    call: impl FnMut(&str, Value) -> Result<Value, WorkbenchError>,
    observe: impl FnOnce(u32) -> Result<String, String>,
) -> Result<Value, WorkbenchError> {
    let isolation_policy = crate::isolation::effective::effective_isolation_policy();
    let supports_git_hooks_path = state
        .worker_handshake()
        .ok()
        .is_some_and(|hello| hello.supports_managed_capability(MANAGED_CAP_GIT_HOOKS_PATH));
    launch_with_policy_and_caps(
        state,
        input,
        isolation_policy,
        supports_git_hooks_path,
        call,
        observe,
    )
}

/// Applies provider collision-gate setup (resolving `waylode-hook` and
/// materializing the runtime shim directory under `path_layout::runtime_dir()`
/// when required by the provider) for a managed run row before
/// `work.runs.managed.prepare`.
pub(crate) fn apply_managed_collision_gate(item: &Value) -> Vec<(String, String)> {
    let Some(provider) = item["provider"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Vec::new();
    };
    let Some(cwd) = item["cwd"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Vec::new();
    };
    let git_root = crate::engine::git_cli::find_git_root(std::path::Path::new(cwd))
        .unwrap_or_else(|| std::path::PathBuf::from(cwd));
    let trusted_repo = match crate::repository_trust::TrustedRepoRoot::require(&git_root) {
        Ok(trusted) => trusted,
        Err(err) => {
            log::warn!(
                target: "workbench",
                "skipping managed collision gate for {provider} in untrusted repository {cwd}: {}",
                err.message()
            );
            return Vec::new();
        }
    };
    let collision_hook = super::claude_hook::for_collision_guard(provider);
    super::terminal_command::apply_provider_collision_gate(
        provider,
        &trusted_repo,
        collision_hook.binary(),
    )
}

#[cfg(test)]
fn launch_with_policy(
    state: &WorkbenchState,
    input: &str,
    isolation_policy: Result<crate::isolation::policy::IsolationPolicy, String>,
    call: impl FnMut(&str, Value) -> Result<Value, WorkbenchError>,
    observe: impl FnOnce(u32) -> Result<String, String>,
) -> Result<Value, WorkbenchError> {
    launch_with_policy_and_caps(state, input, isolation_policy, true, call, observe)
}

fn launch_with_policy_and_caps(
    state: &WorkbenchState,
    input: &str,
    isolation_policy: Result<crate::isolation::policy::IsolationPolicy, String>,
    supports_git_hooks_path: bool,
    mut call: impl FnMut(&str, Value) -> Result<Value, WorkbenchError>,
    observe: impl FnOnce(u32) -> Result<String, String>,
) -> Result<Value, WorkbenchError> {
    let (id, max_continuations) = parse_launch(input)?;
    let row = saved(state, &id)?;
    if row["item"]["state"] != "prepared" && row["item"]["state"] != "starting" {
        // Retrying a lost result reads the same attempt; it never starts another.
        return Ok(row);
    }
    // A refusal here, before Manvi is asked, hands the repository back like
    // any other: left at `prepared`, the row would hold it until expiry.
    terminal_launch::revalidate(&row).map_err(|error| release_unclaimed(state, &id, error))?;
    let isolation_policy = isolation_policy.map_err(|msg| {
        release_unclaimed(state, &id, WorkbenchError::new("isolation_error", msg))
    })?;
    let delegated_isolation = (isolation_policy.posture
        != crate::isolation::policy::IsolationPosture::Native)
        .then(|| {
            let cwd = row["item"]["cwd"].as_str().unwrap_or_default();
            crate::isolation::repo_env::for_manvi(&isolation_policy, std::path::Path::new(cwd))
        });
    let collision_env = apply_managed_collision_gate(&row["item"]);
    let git_hooks_path = supports_git_hooks_path
        .then(|| collision_hooks_path(&collision_env))
        .flatten();
    // Stable for this attempt across UI reloads. The store forbids repeating a
    // consumed claim; only the owning live Manvi session can recover this call.
    let prepared = match call(
        "work.runs.managed.prepare",
        prepare_params(
            &id,
            max_continuations,
            delegated_isolation.as_ref(),
            git_hooks_path,
        ),
    ) {
        Ok(prepared) => prepared,
        Err(error) => return Err(release_unclaimed(state, &id, error)),
    };
    let activation = (|| {
        let prepared: Prepared = serde_json::from_value(prepared)
            .map_err(|e| WorkbenchError::new("protocol_error", e.to_string()))?;
        if prepared.protocol_version != 2
            || prepared.id != id
            || !valid_id(&prepared.owner_id)
            || !valid_id(&prepared.session_id)
            || prepared.process_id == 0
            || prepared.phase != "awaiting_activation"
        {
            return Err(WorkbenchError::new(
                "protocol_error",
                "The managed provider returned an unexpected preparation receipt.",
            ));
        }
        verify_managed_isolation_receipt(&isolation_policy, prepared.effective_isolation.as_ref())?;
        let current = saved(state, &id)?;
        if current["item"]["state"] != "starting"
            || current["item"]["owner_id"] != prepared.owner_id
            || current["item"]["session_id"] != prepared.session_id
        {
            return Err(WorkbenchError::new(
                "revision_conflict",
                "Managed ownership changed before activation.",
            ));
        }
        terminal_launch::revalidate(&current)?;
        let birth = observe(prepared.process_id)
            .map_err(|e| WorkbenchError::new("process_unavailable", e))?;
        let activate_reply = call(
            "work.runs.managed.activate",
            json!({"id":id,"owner_id":prepared.owner_id,"session_id":prepared.session_id,"process_id":prepared.process_id,"process_start":birth}),
        )?;
        Ok((saved(state, &id)?, prepared.process_id, activate_reply))
    })();
    match activation {
        Ok((result, process_id, activate_reply)) => {
            let activate_thread_sid = activate_reply
                .get("provider_thread_id")
                .or_else(|| activate_reply.pointer("/item/provider_thread_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let had_thread_sid = sync_peer_from_run_item(
                &result["item"],
                Some(process_id),
                activate_thread_sid.as_deref(),
            );
            // Manvi's `go r.drive()` may report `provider_state: "ready"` with
            // `provider_thread_id` asynchronously after activate returns. Watch
            // briefly in the background so `peers.json` receives the real
            // `provider_session_id` without waiting for a manual poll.
            if !had_thread_sid {
                let bg_state = state.clone();
                let bg_id = id.clone();
                let _ = crate::supervisor::spawn_one_of_many(
                    "managed-peer-sync",
                    "managed-peer-sync",
                    move || {
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(15);
                        while std::time::Instant::now() < deadline {
                            std::thread::sleep(std::time::Duration::from_millis(250));
                            let Ok(row) = saved(&bg_state, &bg_id) else {
                                break;
                            };
                            if sync_peer_from_run_item(&row["item"], Some(process_id), None) {
                                break;
                            }
                            let run_state = row["item"]["state"].as_str().unwrap_or_default();
                            if !matches!(run_state, "starting" | "running") {
                                break;
                            }
                        }
                    },
                );
            }
            Ok(result)
        }
        Err(error) => {
            // Preparation started a helper. A failed native observation must
            // close that exact session, never leave an unactivated model host.
            match call("work.runs.managed.stop", json!({"id":id})) {
                Ok(_) => Err(error),
                Err(stop) => Err(WorkbenchError::new(
                    "outcome_uncertain",
                    format!(
                        "{} Stopping the prepared process also failed: {}",
                        error.message, stop.message
                    ),
                )),
            }
        }
    }
}

/// Upserts a live managed run into `<git-common-dir>/gitpulse/lanes/peers.json`,
/// returning `true` once a non-empty `provider_thread_id` was recorded on the peer.
pub(crate) fn sync_peer_from_run_item(
    item: &Value,
    pid_override: Option<u32>,
    thread_sid_override: Option<&str>,
) -> bool {
    if item["kind"] != "managed" {
        return false;
    }
    let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(cwd) = item["cwd"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(provider) = item["provider"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let state = item["state"].as_str().unwrap_or("running");
    let turn_state = match state {
        "starting" | "running" => "running",
        _ => "exited",
    };
    let thread_sid = item["provider_thread_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| thread_sid_override.filter(|s| !s.is_empty()))
        .map(str::to_owned);
    let pid = pid_override.or_else(|| {
        item["process_id"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .filter(|p| *p > 0)
    });
    let stamp = pid.and_then(process_birth::stamp);
    let _ = crate::engine::agent_bus::upsert_peer(
        cwd,
        crate::engine::agent_bus::PeerUpsert {
            peer_id: None,
            provider: provider.to_owned(),
            surface: "managed".to_owned(),
            provider_session_id: thread_sid.clone(),
            terminal_session_id: None,
            run_id: Some(id.to_owned()),
            worktree_path: cwd.to_owned(),
            branch: None,
            role: None,
            turn_state: Some(turn_state.to_owned()),
            auto_wake: Some(true),
            pid,
            proc_start_ns: stamp.as_ref().map(|stamp| stamp.start_ns),
            proc_identity: stamp.map(|stamp| stamp.identity),
            transcript_path: None,
            ..Default::default()
        },
    );
    thread_sid.is_some()
}

pub(super) fn stop(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    let id = parse(input)?;
    let row = saved(state, &id)?;
    if !["starting", "running", "unresolved"]
        .iter()
        .any(|s| row["item"]["state"] == *s)
    {
        return Err(WorkbenchError::new(
            "invalid_state",
            "This managed attempt has no active process to stop.",
        ));
    }
    let res = state.worker_call_current("work.runs.managed.stop", json!({"id":id}))?;
    terminal_launch::release_declared_lane_claim(&row["item"]);
    if let Some(cwd) = row["item"]["cwd"].as_str().filter(|s| !s.is_empty()) {
        let _ = crate::engine::agent_bus::deregister_peer(cwd, &id);
    }
    Ok(res)
}

/// Refuses a run that is not `requesting_repo`'s, for what an agent trusted in one
/// repository asks of a run by its id alone. A linked worktree is its repository's,
/// so both are compared by the Git directory they share. Nothing to compare refuses.
fn require_run_in_repository(item: &Value, requesting_repo: &str) -> Result<(), WorkbenchError> {
    use std::path::{Path, PathBuf};
    let canonical = |path: PathBuf| path.canonicalize().unwrap_or(path);
    let common_dir_of = |checkout: &str| {
        crate::engine::git_cli::resolve_git_common_dir(Path::new(checkout))
            .ok()
            .map(canonical)
    };
    let recorded = item["git_common_dir"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|common| canonical(PathBuf::from(common)))
        .or_else(|| item["cwd"].as_str().and_then(common_dir_of));
    if recorded.is_some() && recorded == common_dir_of(requesting_repo) {
        return Ok(());
    }
    Err(WorkbenchError::new(
        "forbidden",
        "This managed attempt belongs to a different repository.",
    ))
}

/// [`stop`] for a teardown an agent asks for in `requesting_repo`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn stop_in_repository(
    state: &WorkbenchState,
    requesting_repo: &str,
    id: &str,
) -> Result<Value, WorkbenchError> {
    let input = json!({ "id": id }).to_string();
    let row = saved(state, &parse(&input)?)?;
    require_run_in_repository(&row["item"], requesting_repo)?;
    state.request("runs.stop_managed", &input)
}

/// The op Manvi serves for another turn of a managed run.
pub(crate) const OP_CONTINUE: &str = "work.runs.managed.continue";

/// What `work.runs.managed.continue` takes: the run, and for a follow-up the
/// request id (so a retry never sends twice) and the message. Without a message
/// it is a status read. Kept as the one place these keys are written, so
/// `scripts/serve-ops-contract.test.ts` can hold them to
/// `contracts/serve.ops.schema.json`.
pub(crate) fn continue_params(id: &str, request_id: Option<&str>, message: Option<&str>) -> Value {
    let mut params = json!({"id": id});
    if let Some(request_id) = request_id {
        params["request_id"] = json!(request_id);
    }
    if let Some(message) = message {
        params["message"] = json!(message);
    }
    params
}

/// Builds `work.runs.managed.continue` params for mid-turn A2A delivery with
/// `queue_if_busy: true` so Manvi queues the peer message instead of failing
/// with `E_TURN_IN_FLIGHT` while a turn is running.
pub(crate) fn continue_params_queued(id: &str, request_id: &str, message: &str) -> Value {
    let mut params = continue_params(id, Some(request_id), Some(message));
    params["queue_if_busy"] = json!(true);
    params
}

/// Manvi's refusals that a retry can cure and that wrote nothing: a turn is
/// still in flight, or follow-ups came too fast.
const RETRYABLE: [&str; 2] = ["E_TURN_IN_FLIGHT", "E_CONTINUE_RATE"];

/// What an unresolved delivery is said to be, whether Manvi reported it as an
/// error (`E_CONTINUE_UNRESOLVED`) or as the run's state.
pub(crate) const UNRESOLVED_REASON: &str = "Manvi cannot tell whether this follow-up reached the agent, and it will not be sent again. The run is recorded as unresolved.";

/// The codes `docs/WORKBENCH.md` on Manvi's `work.runs.managed.continue` documents as
/// writing nothing to the provider, so that a refusal with one of them is a
/// definite "not sent". `E_CONTINUE_UNSUPPORTED` is the seventh, handled as its
/// own state. A code outside this list is not claimed to have written nothing:
/// see [`follow_up_answer`].
pub(crate) const WROTE_NOTHING: [&str; 6] = [
    "E_TURN_IN_FLIGHT",
    "E_CONTINUE_RATE",
    "E_CONTINUE_LIMIT",
    "E_RUN_ENDED",
    "E_DEPENDENCY",
    "E_BAD_REQUEST",
];

/// Every state a run can report between turns (including `"queued"` when
/// `queue_if_busy: true` accepted a mid-turn follow-up).
const FOLLOW_UP_STATES: [&str; 6] = [
    "delivered",
    "queued",
    "parked",
    "running",
    "unresolved",
    "ended",
];

/// A follow-up's answer, as the renderer reads it.
///
/// Kinds of answer that are a result and not an error, because none of them
/// says anything is wrong with the run: Manvi answered (`ok: true`, its
/// `state`), Manvi cannot take follow-ups here (`state: "unsupported"`, with
/// `cause`), Manvi refused this one with a code documented as writing nothing
/// (`state: "refused"`, with its `code` and whether a retry can help), or the
/// outcome is not known: `pending` (ask again with the same request id),
/// `unresolved` (never resent) and `unconfirmed` (a code this build does not
/// know). Those last three are never reported as "nothing was sent". A call that did not reach an answer — Manvi down,
/// a timeout — stays an error: it is not evidence about the run.
pub(crate) fn follow_up_answer(
    outcome: Result<Value, WorkbenchError>,
) -> Result<Value, WorkbenchError> {
    match outcome {
        Ok(result) => {
            let state = result["state"].as_str().unwrap_or_default();
            let whole = |key: &str| result[key].as_i64().filter(|n| *n >= 0);
            if !FOLLOW_UP_STATES.contains(&state)
                || whole("turn").is_none()
                || whole("max_turns").is_none()
            {
                return Err(WorkbenchError::new(
                    "protocol_error",
                    "Manvi answered a follow-up with a state Waylode does not know.",
                ));
            }
            let mut answer = json!({
                "ok": true,
                "state": state,
                "turn": result["turn"],
                "max_turns": result["max_turns"],
            });
            if let Some(request_id) = result["request_id"].as_str() {
                answer["request_id"] = json!(request_id);
            }
            if let Some(deadline) = whole("idle_deadline") {
                answer["idle_deadline"] = json!(deadline);
            }
            Ok(answer)
        }
        // Manvi did not advertise the op: an older build. Said as what it is.
        Err(error) if error.code == "unsupported_operation" => Ok(json!({
            "ok": false,
            "state": "unsupported",
            "cause": "manvi_too_old",
            "reason": "This Manvi version cannot take follow-ups. Update Manvi to send one to a running managed agent.",
            "retryable": false,
        })),
        Err(error) if error.code == "E_CONTINUE_UNSUPPORTED" => Ok(json!({
            "ok": false,
            "state": "unsupported",
            "cause": "not_prepared",
            "reason": format!("This run cannot take follow-ups: {}", error.message),
            "retryable": false,
        })),
        // Manvi did not learn the outcome in time. Not a refusal: the message
        // may have been written. Asking again with the same request id returns
        // the first answer and never sends twice.
        Err(error) if error.code == "E_CONTINUE_PENDING" => Ok(json!({
            "ok": false,
            "state": "pending",
            "code": error.code,
            "reason": "Manvi has not yet said whether this follow-up reached the agent, so it may have. Pressing Confirm again with the same request id asks Manvi again and never sends it twice.",
            "retryable": true,
        })),
        // The delivery cannot be told from a lost one; Manvi will not resend it.
        Err(error) if error.code == "E_CONTINUE_UNRESOLVED" => Ok(json!({
            "ok": false,
            "state": "unresolved",
            "code": error.code,
            "reason": UNRESOLVED_REASON,
            "retryable": false,
        })),
        Err(error) if WROTE_NOTHING.contains(&error.code.as_str()) => Ok(json!({
            "ok": false,
            "state": "refused",
            "code": error.code,
            "reason": error.message,
            "retryable": RETRYABLE.contains(&error.code.as_str()),
        })),
        // An `E_` code this build does not know. Manvi documents which codes
        // write nothing; this is not one of them, so it is not called "nothing
        // was sent".
        Err(error) if error.code.starts_with("E_") => Ok(json!({
            "ok": false,
            "state": "unconfirmed",
            "code": error.code,
            "reason": format!(
                "Manvi answered with an error Waylode does not recognise ({}): {}. If a follow-up was being sent, it is not known whether it reached the agent.",
                error.code, error.message
            ),
            "retryable": false,
        })),
        Err(error) => Err(error),
    }
}

/// Reads a live managed run's follow-up state, or delivers one follow-up to it,
/// through `call` (the profile worker's `work.runs.managed.continue`; a test's
/// stand-in for it). `message: None` is the status read and sends nothing.
/// `send_to_agent` is the one caller: it owns the route this belongs to.
pub(super) fn follow_up_with(
    state: &WorkbenchState,
    id: &str,
    request_id: Option<&str>,
    message: Option<&str>,
    call: impl FnOnce(&str, Value) -> Result<Value, WorkbenchError>,
) -> Result<Value, WorkbenchError> {
    if !valid_id(id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Select a saved managed attempt.",
        ));
    }
    if message.is_some() != request_id.is_some() {
        return Err(WorkbenchError::new(
            "invalid_input",
            "A follow-up names its request id, and a status read names none.",
        ));
    }
    if let Some(request_id) = request_id {
        if !valid_id(request_id) {
            return Err(WorkbenchError::new(
                "invalid_input",
                "A request id is letters, digits, - or _.",
            ));
        }
    }
    if let Some(message) = message {
        crate::agent_mailbox::validate_message(message)
            .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    }
    let row = saved(state, id)?;
    if !["starting", "running"]
        .iter()
        .any(|s| row["item"]["state"] == *s)
    {
        return Err(WorkbenchError::new(
            "invalid_state",
            "This managed attempt has no running process to send a follow-up to.",
        ));
    }
    let spend_notice = match message {
        Some(_) => spend_gate(&row["item"], crate::insights::spend::gate_app_start_fresh)?,
        None => None,
    };
    let mut answer = follow_up_answer(call(OP_CONTINUE, continue_params(id, request_id, message)))?;
    if let Some(why) = spend_notice {
        answer["spend_notice"] = json!(why);
    }
    Ok(answer)
}

/// The spend caps for one more turn of `item`'s run: its repository, and the
/// provider session its usage is recorded under.
fn spend_gate(
    item: &Value,
    gate: impl FnOnce(&str, &str) -> Result<Option<String>, crate::insights::spend::Refusal>,
) -> Result<Option<String>, WorkbenchError> {
    let field = |key: &str| item[key].as_str().unwrap_or_default();
    Ok(gate(field("cwd"), field("provider_thread_id"))?)
}

/// Delivers an A2A peer message to a live managed run when it is parked between
/// turns — or queues it for the end of the current turn via `queue_if_busy: true`
/// when a turn is in flight (`Request::AgentDeliver`). The run must be one of
/// `requesting_repo`'s: a peer there may have registered with any run id.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn deliver_peer_follow_up(
    state: &WorkbenchState,
    requesting_repo: &str,
    id: &str,
    request_id: &str,
    message: &str,
) -> Result<Value, WorkbenchError> {
    deliver_peer_follow_up_with(
        state,
        requesting_repo,
        id,
        request_id,
        message,
        |op, params| state.worker_call_current(op, params),
    )
}

fn deliver_peer_follow_up_with(
    state: &WorkbenchState,
    requesting_repo: &str,
    id: &str,
    request_id: &str,
    message: &str,
    call: impl FnOnce(&str, Value) -> Result<Value, WorkbenchError>,
) -> Result<Value, WorkbenchError> {
    if !valid_id(id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Select a saved managed attempt.",
        ));
    }
    if !valid_id(request_id) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "A request id is letters, digits, - or _.",
        ));
    }
    crate::agent_mailbox::validate_message(message)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    let row = saved(state, id)?;
    require_run_in_repository(&row["item"], requesting_repo)?;
    if row["item"]["provider_thread_id"]
        .as_str()
        .is_some_and(|s| !s.is_empty())
    {
        let _ = sync_peer_from_run_item(&row["item"], None, None);
    }
    if !["starting", "running"]
        .iter()
        .any(|s| row["item"]["state"] == *s)
    {
        return Err(WorkbenchError::new(
            "invalid_state",
            "This managed attempt has no running process to send a follow-up to.",
        ));
    }
    // The sender waits on a deadline, so this one does not catch up first.
    spend_gate(&row["item"], crate::insights::spend::gate_app_start)?;
    follow_up_answer(call(
        OP_CONTINUE,
        continue_params_queued(id, request_id, message),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_global;
    use std::sync::Arc;

    #[cfg(unix)]
    #[test]
    #[ignore = "requires explicit built Manvi/dcstore and installed Codex; sends one read-only model turn"]
    fn installed_managed_codex_crosses_native_host_and_store_without_accepting_task() {
        installed_managed_provider_crosses_native_host_and_store("codex");
    }

    /// The same crossing for Claude Code.
    ///
    /// A separate `#[ignore]`d test rather than a loop inside one, because the
    /// two need different binaries present and each should be runnable — and
    /// reportable — on its own. Both call the same body, so the assertions
    /// about what a managed run must never do cannot drift apart.
    #[cfg(unix)]
    #[test]
    #[ignore = "requires explicit built Manvi/dcstore and installed Claude Code; sends one read-only model turn"]
    fn installed_managed_claude_crosses_native_host_and_store_without_accepting_task() {
        installed_managed_provider_crosses_native_host_and_store("claude");
    }

    #[cfg(unix)]
    fn installed_managed_provider_crosses_native_host_and_store(provider: &str) {
        use crate::harness::sidecar::{bind_test_binary, test_serial};
        use std::os::unix::fs::PermissionsExt;
        let serial = test_serial();
        let binary = std::fs::canonicalize(
            std::env::var("GITPULSE_WORKBENCH_TEST_MANVI").expect("Supply Manvi"),
        )
        .unwrap();
        let store = std::fs::canonicalize(
            std::env::var("GITPULSE_WORKBENCH_TEST_DCSTORE").expect("Supply dcstore"),
        )
        .unwrap();
        let (variable, supply) = match provider {
            "codex" => ("GITPULSE_WORKBENCH_TEST_CODEX", "MANVI_CODEX_BINARY"),
            "claude" => ("GITPULSE_WORKBENCH_TEST_CLAUDE", "MANVI_CLAUDE_BINARY"),
            "agy" => ("GITPULSE_WORKBENCH_TEST_AGY", "MANVI_AGY_BINARY"),
            other => panic!("no managed adapter for {other}"),
        };
        let agent = std::fs::canonicalize(
            std::env::var(variable).unwrap_or_else(|_| panic!("Supply {provider} via {variable}")),
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let quote =
            |p: &std::path::Path| format!("'{}'", p.to_str().unwrap().replace('\'', "'\\''"));
        let wrapper = dir.path().join("managed-manvi");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport MANVI_STORE_BINARY={}\nexport {supply}={}\nexec {} \"$@\"\n",
                quote(&store),
                quote(&agent),
                quote(&binary)
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _binary = bind_test_binary(&serial, wrapper.to_str().unwrap());
        let host = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(dir.path().join("profile.sqlite")),
            ..Default::default()
        }));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let root = dir.path().join("checkout");
            git_global(&["init", root.to_str().unwrap()]).unwrap();
            crate::test_support::trust_repo(&root);
            host.register(root.to_str().unwrap(), "repo", "register")
                .unwrap();
            host.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Verify the managed response path","description":"Reply with MANVI_NATIVE_RUN_OK only. Do not call tools or change files.","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
            host.request("runs.prepare_managed", &json!({"id":"run","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":provider,"permission_mode":"inspect","repo_path":root}).to_string()).unwrap();
            let active = host
                .request("runs.launch_managed", r#"{"id":"run"}"#)
                .unwrap();
            assert_eq!(active["item"]["state"], "running");
            let session = active["item"]["session_id"].clone();
            assert!(active["item"]["process_start"]
                .as_str()
                .is_some_and(|v| !v.is_empty()));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(55);
            let result = loop {
                let row = host.request("runs.get", r#"{"id":"run"}"#).unwrap();
                if row["item"]["state"] != "running" {
                    break row;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "managed run did not finish"
                );
                std::thread::sleep(std::time::Duration::from_millis(100));
            };
            assert_eq!(
                result["item"]["state"], "exited",
                "{}",
                result["item"]["reason"]
            );
            assert_eq!(
                result["item"]["provider_state"], "completed",
                "{}",
                result["item"]
            );
            assert_eq!(result["item"]["session_id"], session);
            assert!(result["item"]["output"]
                .as_str()
                .unwrap()
                .contains("MANVI_NATIVE_RUN_OK"));
            // The configuration the adapter verified, not one it assumed. The
            // build identity can only have come from the provider's own
            // handshake, so this is what separates "a model answered" from "a
            // fixture answered"; the sandbox line is here because Claude Code
            // has none and a managed run must not imply otherwise.
            let configuration = result["item"]["effective_configuration"]
                .as_str()
                .expect("the run recorded no effective configuration");
            let configuration: Value = serde_json::from_str(configuration).unwrap();
            // Symlink-resolved, because the adapter resolves the checkout
            // before handing it to the provider and reports what it resolved.
            let resolved = std::fs::canonicalize(&root).unwrap();
            assert_eq!(configuration["cwd"], resolved.to_str().unwrap());
            let agent = configuration["provider_user_agent"].as_str().unwrap();
            match provider {
                "claude" => {
                    assert!(
                        agent.starts_with("claude-code/") && agent.len() > "claude-code/".len(),
                        "provider identity was {agent}"
                    );
                    assert_eq!(configuration["approvalPolicy"], "plan");
                    // Claude Code has no OS sandbox. `inspect` is enforced by
                    // its `plan` permission mode, and this record must not
                    // imply a confinement that does not exist.
                    assert_eq!(configuration["sandbox"]["type"], "none");
                    assert_eq!(configuration["sandbox"]["networkAccess"], true);
                    // Empty on purpose, and this asserts the limit rather than
                    // hiding it: the CLI names its model only on a frame that
                    // exists once a turn is running, which is after this record
                    // is written and the store has made it immutable. What the
                    // record carries is what could be verified beforehand.
                    assert_eq!(configuration["model"], "");
                }
                _ => {
                    assert!(!agent.is_empty());
                    assert_eq!(configuration["sandbox"]["type"], "readOnly");
                }
            }
            assert_eq!(
                host.request("runs.launch_managed", r#"{"id":"run"}"#)
                    .unwrap(),
                result
            );
            let task = host.request("items.get", r#"{"id":"task"}"#).unwrap();
            assert_eq!(task["item"]["revision"], 1);
            assert_eq!(task["item"]["status"], "backlog");
            assert_eq!(
                std::fs::read_dir(root).unwrap().count(),
                1,
                "provider changed the empty checkout"
            );
        }));
        host.shutdown();
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    /// Every provider with a managed adapter reaches launch, and one without
    /// is refused as belonging to another adapter.
    ///
    /// Parameterised rather than written for one provider, because `saved` is
    /// the gate that decides which stored attempts this native host will drive
    /// — and a gate named after a single provider is exactly how the lane
    /// stayed shut for the other one.
    #[test]
    fn managed_controls_accept_every_provider_with_an_adapter_and_refuse_the_rest() {
        for (provider, kind, expected) in [
            // Every managed adapter must get past `saved` and be refused only
            // because the attempt has no process running yet.
            ("codex", "managed", "invalid_state"),
            ("claude", "managed", "invalid_state"),
            ("agy", "managed", "invalid_state"),
            // A terminal attempt belongs to a different adapter whichever
            // provider it names, and must never reach the managed controls.
            ("claude", "external_terminal", "run_kind_mismatch"),
            ("agy", "external_terminal", "run_kind_mismatch"),
            ("grok", "external_terminal", "run_kind_mismatch"),
        ] {
            let label = format!("{provider}/{kind}");
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("repo");
            git_global(&["init", root.to_str().unwrap()]).unwrap();
            crate::test_support::trust_repo(&root);
            let state = WorkbenchState(Arc::new(super::super::Inner {
                path: Some(dir.path().join("profile.sqlite")),
                ..Default::default()
            }));
            state
                .register(root.to_str().unwrap(), "repo", "register")
                .unwrap();
            state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Inspect repository","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
            let method = if kind == "managed" {
                "runs.prepare_managed"
            } else {
                "runs.prepare_terminal"
            };
            state.request(method, &json!({"id":"run","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":provider,"permission_mode":"inspect","repo_path":root}).to_string()).unwrap_or_else(|e| panic!("{label}: {} {}", e.code, e.message));
            // `runs.stop_managed` and not `runs.launch_managed`: both read the
            // same `saved` gate, but only stop reaches its verdict without
            // asking the harness to start a model session — which, on a
            // machine that has one installed, a gate test would really do.
            let error = state
                .request("runs.stop_managed", r#"{"id":"run"}"#)
                .err()
                .unwrap_or_else(|| panic!("{label}: stop reported success"));
            assert_eq!(error.code, expected, "{label}: {}", error.message);
        }
    }

    #[test]
    fn managed_launch_uses_native_birth_and_retries_without_another_activation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        git_global(&["init", root.to_str().unwrap()]).unwrap();
        crate::test_support::trust_repo(&root);
        let state = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(dir.path().join("profile.sqlite")),
            ..Default::default()
        }));
        state
            .register(root.to_str().unwrap(), "repo", "register")
            .unwrap();
        state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Inspect repository","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
        let prepare = json!({"id":"run","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"codex","permission_mode":"inspect","repo_path":root});
        let ready = state
            .request("runs.prepare_managed", &prepare.to_string())
            .unwrap();
        assert_eq!(ready["item"]["kind"], "managed");
        let pid = std::process::id();
        let birth = process_birth::read(pid).unwrap();
        let mut activations = 0;
        let result = launch_with(&state, r#"{"id":"run"}"#, |op, params| {
            match op {
                "work.runs.managed.prepare" => {
                    assert_eq!(params["request_id"], "managed_launch_run");
                    state.with_store(|store| query(store, "runs.claim", &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string()))?;
                    Ok(json!({"protocol_version":2,"id":"run","owner_id":"owner","session_id":"session","process_id":pid,"phase":"awaiting_activation"}))
                }
                "work.runs.managed.activate" => {
                    activations += 1;
                    assert_eq!(params["process_start"], birth);
                    state.with_store(|store| query(store, "runs.started", &json!({"id":"run","request_id":"started","expected_revision":2,"owner_id":"owner","session_id":"session","process_id":params["process_id"],"process_start":params["process_start"]}).to_string()))
                }
                _ => panic!("unexpected operation {op}"),
            }
        }, process_birth::read).unwrap();
        assert_eq!(result["item"]["state"], "running");
        assert_eq!(activations, 1);
        let replay = launch_with(
            &state,
            r#"{"id":"run"}"#,
            |_, _| panic!("retry started a provider"),
            |_| panic!("retry observed another process"),
        )
        .unwrap();
        assert_eq!(result, replay);
        assert_eq!(
            state.request("items.get", r#"{"id":"task"}"#).unwrap()["item"]["status"],
            "backlog"
        );
    }

    /// Manvi updates on its own: a field it adds to the receipt must not fail
    /// every managed launch, and must not excuse a receipt that is wrong.
    #[test]
    fn a_receipt_with_fields_waylode_does_not_know_still_launches() {
        let pid = std::process::id();
        for (version, launches) in [(2, true), (99, false)] {
            let dir = tempfile::tempdir().unwrap();
            let (state, _) = prepared_attempt(dir.path(), "codex");
            let mut activations = 0;
            let result = launch_with(
                &state,
                r#"{"id":"run"}"#,
                |op, params| match op {
                    "work.runs.managed.prepare" => {
                        state.with_store(|store| {
                            query(
                                store,
                                "runs.claim",
                                &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string(),
                            )
                        })?;
                        Ok(json!({
                            "protocol_version": version,
                            "id": "run",
                            "owner_id": "owner",
                            "session_id": "session",
                            "process_id": pid,
                            "phase": "awaiting_activation",
                            "added_later": {"nested": ["a", 1]},
                            "added_later_and_empty": null,
                        }))
                    }
                    "work.runs.managed.activate" => {
                        activations += 1;
                        state.with_store(|store| {
                            query(
                                store,
                                "runs.started",
                                &json!({"id":"run","request_id":"started","expected_revision":2,"owner_id":"owner","session_id":"session","process_id":params["process_id"],"process_start":params["process_start"]}).to_string(),
                            )
                        })
                    }
                    "work.runs.managed.stop" if !launches => Ok(json!({"ok": true})),
                    _ => panic!("unexpected operation {op}"),
                },
                process_birth::read,
            );
            assert_eq!(result.is_ok(), launches, "version {version}: {result:?}");
            assert_eq!(activations, usize::from(launches), "version {version}");
            if let Ok(row) = result {
                assert_eq!(row["item"]["state"], "running");
            }
        }
    }

    #[test]
    fn managed_launch_registers_peer_in_peers_json() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = prepared_attempt(dir.path(), "agy");
        let thread_id = "77777777-7777-4777-8777-777777777777";
        let pid = std::process::id();
        let birth = process_birth::read(pid).unwrap();
        let canonical_root = std::fs::canonicalize(&root).unwrap();
        let eff_cfg = json!({"cwd": canonical_root, "sandbox": {"type": "none"}}).to_string();
        let result = launch_with(
            &state,
            r#"{"id":"run"}"#,
            |op, params| match op {
                "work.runs.managed.prepare" => {
                    state.with_store(|store| {
                        query(
                            store,
                            "runs.claim",
                            &json!({
                                "id": "run",
                                "request_id": "claim",
                                "expected_revision": 1,
                                "kind": "managed",
                                "owner_id": "owner",
                                "session_id": "session"
                            })
                            .to_string(),
                        )
                    })?;
                    Ok(json!({
                        "protocol_version": 2,
                        "id": "run",
                        "owner_id": "owner",
                        "session_id": "session",
                        "process_id": pid,
                        "phase": "awaiting_activation"
                    }))
                }
                "work.runs.managed.activate" => state.with_store(|store| {
                    query(
                        store,
                        "runs.started",
                        &json!({
                            "id": "run",
                            "request_id": "started",
                            "expected_revision": 2,
                            "owner_id": "owner",
                            "session_id": "session",
                            "process_id": params["process_id"],
                            "process_start": params["process_start"]
                        })
                        .to_string(),
                    )?;
                    query(
                        store,
                        "runs.protocol",
                        &json!({
                            "id": "run",
                            "request_id": "ready",
                            "expected_revision": 3,
                            "owner_id": "owner",
                            "session_id": "session",
                            "provider_state": "ready",
                            "provider_thread_id": thread_id,
                            "effective_configuration": eff_cfg,
                            "output": "",
                            "output_truncated": false
                        })
                        .to_string(),
                    )
                }),
                _ => panic!("unexpected operation {op}: {birth}"),
            },
            process_birth::read,
        )
        .unwrap();
        assert_eq!(result["item"]["state"], "running");

        let peers = crate::engine::agent_bus::list_reconciled_peers(root.to_str().unwrap())
            .expect("reconcile peers after managed launch");
        let managed = peers
            .iter()
            .find(|p| p.record.run_id.as_deref() == Some("run"))
            .unwrap_or_else(|| panic!("managed run missing from peers.json: {peers:?}"));
        assert_eq!(managed.record.provider, "agy");
        assert_eq!(managed.record.surface, "managed");
        assert_eq!(
            managed.record.provider_session_id.as_deref(),
            Some(thread_id)
        );
        assert!(managed.record.auto_wake);
        assert_eq!(managed.record.pid, Some(pid));
    }

    /// Builds a registered repository, a task, and one prepared managed
    /// attempt — the state a reader is in the instant before a launch.
    fn prepared_attempt(
        dir: &std::path::Path,
        provider: &str,
    ) -> (WorkbenchState, std::path::PathBuf) {
        let root = dir.join("repo");
        git_global(&["init", root.to_str().unwrap()]).unwrap();
        crate::test_support::trust_repo(&root);
        let state = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(dir.join("profile.sqlite")),
            ..Default::default()
        }));
        state
            .register(root.to_str().unwrap(), "repo", "register")
            .unwrap();
        state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Inspect repository","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
        state.request("runs.prepare_managed", &json!({"id":"run","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":provider,"permission_mode":"inspect","repo_path":root}).to_string()).unwrap();
        (state, root)
    }

    /// A preparation the harness refuses must hand the repository back.
    ///
    /// It did not. The attempt was stored before the harness was asked, the
    /// refusal returned straight to the caller, and the row stayed at
    /// `prepared` — which the store counts as occupying this repository's
    /// single run slot until a five-minute expiry. Nothing would ever move it:
    /// the harness had not claimed it, so the harness would never finish it.
    /// One refused launch therefore locked the repository out of *every*
    /// further attempt, including the corrected one the reader was about to
    /// make, and answered them all with "this repository already has a
    /// prepared, active or unresolved run".
    ///
    /// The assertion that matters is the last one: not merely that the row
    /// changed state, but that a *new* attempt can be prepared straight away.
    #[test]
    fn a_refused_preparation_hands_the_repository_back_instead_of_holding_it() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = prepared_attempt(dir.path(), "claude");
        let refusal = launch_with(
            &state,
            r#"{"id":"run"}"#,
            |op, _| {
                assert_eq!(op, "work.runs.managed.prepare");
                Err(WorkbenchError::new(
                    "unsupported_operation",
                    "a managed attempt must name a provider with a managed adapter",
                ))
            },
            |_| panic!("a refused preparation observed a process"),
        )
        .expect_err("a refused preparation reported success");
        assert_eq!(refusal.code, "unsupported_operation");

        let row = state.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(
            row["item"]["state"], "cancelled",
            "an unclaimed attempt survived its own refusal: {row}"
        );

        // The point of all of it: the next attempt is not refused as busy.
        state.request("runs.prepare_managed", &json!({"id":"run2","request_id":"prepare2","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"claude","permission_mode":"inspect","repo_path":root}).to_string())
            .expect("the repository was still held by a refused preparation");
    }

    /// A checkout that moved before launch hands the repository back too.
    ///
    /// The re-check ahead of Manvi returned its refusal with a bare `?`, so
    /// the row stayed `prepared` and held the slot until it expired; the
    /// retry sweep never touches `prepared`, and every re-preparation in that
    /// checkout was refused as busy — the lock-out the refusal path above
    /// was written to end, reached by another door.
    #[test]
    fn a_checkout_that_moved_before_launch_hands_the_repository_back() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = prepared_attempt(dir.path(), "claude");
        git_global(&[
            "-C",
            root.to_str().unwrap(),
            "symbolic-ref",
            "HEAD",
            "refs/heads/elsewhere",
        ])
        .unwrap();
        let refusal = launch_with(
            &state,
            r#"{"id":"run"}"#,
            |_, _| panic!("a moved checkout reached Manvi"),
            |_| panic!("a moved checkout observed a process"),
        )
        .expect_err("a moved checkout launched");
        assert_eq!(refusal.code, "checkout_changed");
        let row = state.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(
            row["item"]["state"], "cancelled",
            "a refused launch kept holding the checkout: {row}"
        );
    }

    #[test]
    fn a_managed_launch_does_not_start_on_a_branch_that_is_being_restacked() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = prepared_attempt(dir.path(), "claude");
        let root = root.to_str().unwrap();
        let _hold =
            crate::engine::agent_bus::restack_hold::take(root, "elsewhere", Some(root)).unwrap();
        let refusal = launch_with(
            &state,
            r#"{"id":"run"}"#,
            |_, _| panic!("a held checkout reached Manvi"),
            |_| panic!("a held checkout observed a process"),
        )
        .expect_err("an agent started on a branch that is being rewritten");
        assert_eq!(refusal.code, "branch_held", "{}", refusal.message);
    }

    /// Only an *unclaimed* attempt is released.
    ///
    /// Once the harness sets `owner_id` there is a live Manvi session holding
    /// a provider against that row, and its own failure path resolves it.
    /// Cancelling underneath it would race a running process and turn a
    /// recoverable attempt into a lost one, so a failure after the claim
    /// leaves the row exactly where its owner can still find it.
    #[test]
    fn an_attempt_already_claimed_is_left_to_the_session_that_owns_it() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _) = prepared_attempt(dir.path(), "codex");
        let failure = launch_with(
            &state,
            r#"{"id":"run"}"#,
            |op, _| {
                assert_eq!(op, "work.runs.managed.prepare");
                // Claims, then dies — a provider that started and failed.
                state.with_store(|store| query(store, "runs.claim", &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string()))?;
                Err(WorkbenchError::new("process_unavailable", "the provider exited during startup"))
            },
            |_| panic!("a failed preparation observed a process"),
        )
        .expect_err("a failed preparation reported success");
        assert_eq!(failure.code, "process_unavailable");
        assert_eq!(
            state.request("runs.get", r#"{"id":"run"}"#).unwrap()["item"]["state"],
            "starting",
            "a claimed attempt was cancelled out from under its owning session"
        );
    }

    #[test]
    fn incompatible_or_unobservable_preparation_is_stopped_without_activation() {
        for case in ["old-host", "future-host", "wrong-phase", "missing-process"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("repo");
            git_global(&["init", root.to_str().unwrap()]).unwrap();
            crate::test_support::trust_repo(&root);
            let state = WorkbenchState(Arc::new(super::super::Inner {
                path: Some(dir.path().join("profile.sqlite")),
                ..Default::default()
            }));
            state
                .register(root.to_str().unwrap(), "repo", "register")
                .unwrap();
            state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Inspect repository","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
            state.request("runs.prepare_managed", &json!({"id":"run","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"codex","permission_mode":"inspect","repo_path":root}).to_string()).unwrap();
            let pid = std::process::id();
            let mut stopped = 0;
            let error = launch_with(&state, r#"{"id":"run"}"#, |op, params| match op {
                "work.runs.managed.prepare" => {
                    state.with_store(|store| query(store, "runs.claim", &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string()))?;
                    let mut receipt = json!({"protocol_version":2,"id":"run","owner_id":"owner","session_id":"session","process_id":pid,"phase":"awaiting_activation"});
                    match case {
                        "old-host" => {
                            receipt.as_object_mut().unwrap().remove("protocol_version");
                            receipt["phase"] = json!("ready");
                        }
                        "future-host" => receipt["protocol_version"] = json!(3),
                        "wrong-phase" => receipt["phase"] = json!("ready"),
                        _ => (),
                    }
                    Ok(receipt)
                }
                "work.runs.managed.stop" => {
                    stopped += 1;
                    assert_eq!(params, json!({"id":"run"}));
                    Ok(json!({"ok":true}))
                }
                _ => panic!("unsafe activation for {case}: {op}"),
            }, |observed| {
                if case == "old-host" { return Ok("fixture-birth".into()); }
                assert_eq!(case, "missing-process", "incompatible host reached process observation");
                assert_eq!(observed,pid);
                Err("Process no longer exists".into())
            }).unwrap_err();
            assert_eq!(stopped, 1, "unactivated helper was not stopped for {case}");
            assert_eq!(
                error.code,
                if case == "missing-process" {
                    "process_unavailable"
                } else {
                    "protocol_error"
                }
            );
            assert_eq!(saved(&state, "run").unwrap()["item"]["state"], "starting");
        }
    }

    #[test]
    fn managed_controls_reject_renderer_process_identity_before_any_storage_or_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent/profile.sqlite");
        let state = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(path.clone()),
            ..Default::default()
        }));
        for input in [
            "null",
            "{}",
            r#"{"id":"run","process_id":123}"#,
            r#"{"id":"run","id":"other"}"#,
            r#"{"id":"run","skip_permissions":true}"#,
        ] {
            for method in ["runs.launch_managed", "runs.stop_managed"] {
                assert_eq!(
                    state.request(method, input).unwrap_err().code,
                    "invalid_input"
                );
            }
        }
        assert!(!path.parent().unwrap().exists());
        assert!(state.0.worker.lock().unwrap().is_none());
    }

    fn refused(code: &str) -> Result<Value, WorkbenchError> {
        Err(WorkbenchError::new(code, "Manvi said no"))
    }

    #[test]
    fn manvi_answers_become_results_the_panel_can_read() {
        let delivered = follow_up_answer(Ok(json!({
            "state": "delivered", "request_id": "r1", "turn": 2, "max_turns": 3, "idle_deadline": 1_700_000_600_i64,
            "future_field": "ignored",
        })))
        .unwrap();
        assert_eq!(
            delivered,
            json!({"ok": true, "state": "delivered", "request_id": "r1", "turn": 2, "max_turns": 3, "idle_deadline": 1_700_000_600_i64})
        );
        let parked =
            follow_up_answer(Ok(json!({"state": "parked", "turn": 1, "max_turns": 3}))).unwrap();
        assert_eq!(parked["state"], "parked");
        assert!(parked.get("request_id").is_none() && parked.get("idle_deadline").is_none());
        for state in ["running", "unresolved", "ended"] {
            let answer =
                follow_up_answer(Ok(json!({"state": state, "turn": 0, "max_turns": 1}))).unwrap();
            assert_eq!(answer["ok"], true, "{state}");
        }
    }

    #[test]
    fn an_answer_that_is_not_one_manvi_gives_is_a_protocol_error_not_a_result() {
        for bad in [
            json!({}),
            json!({"state": "parked"}),
            json!({"state": "parked", "turn": -1, "max_turns": 2}),
            json!({"state": "parked", "turn": "1", "max_turns": 2}),
            json!({"state": "flying", "turn": 1, "max_turns": 2}),
            json!(null),
        ] {
            let error = follow_up_answer(Ok(bad.clone())).expect_err(&bad.to_string());
            assert_eq!(error.code, "protocol_error", "{bad}");
        }
    }

    /// The case this exists for: an installed Manvi that predates the op.
    /// `ProfileConnection` refuses a call the handshake did not list with
    /// `unsupported_operation`; that is a fact about Manvi, not a failed run.
    #[test]
    fn a_manvi_without_the_op_is_a_truthful_unsupported_state_and_not_an_error() {
        let answer = follow_up_answer(refused("unsupported_operation")).unwrap();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["state"], "unsupported");
        assert_eq!(answer["cause"], "manvi_too_old");
        assert_eq!(answer["retryable"], false);
        assert!(answer["reason"]
            .as_str()
            .unwrap()
            .contains("Manvi version cannot take follow-ups"));
        // A run prepared without `max_continuations` is a different truth.
        let unprepared = follow_up_answer(refused("E_CONTINUE_UNSUPPORTED")).unwrap();
        assert_eq!(unprepared["state"], "unsupported");
        assert_eq!(unprepared["cause"], "not_prepared");
        assert_ne!(unprepared["reason"], answer["reason"]);
    }

    #[test]
    fn only_the_two_curable_refusals_are_retryable_and_all_say_nothing_was_written() {
        for code in ["E_TURN_IN_FLIGHT", "E_CONTINUE_RATE"] {
            let answer = follow_up_answer(refused(code)).unwrap();
            assert_eq!(
                (answer["state"].as_str(), answer["retryable"].clone()),
                (Some("refused"), json!(true)),
                "{code}"
            );
            assert_eq!(answer["code"], code);
        }
        for code in [
            "E_RUN_ENDED",
            "E_DEPENDENCY",
            "E_CONTINUE_LIMIT",
            "E_BAD_REQUEST",
        ] {
            let answer = follow_up_answer(refused(code)).unwrap();
            assert_eq!(
                (answer["state"].as_str(), answer["retryable"].clone()),
                (Some("refused"), json!(false)),
                "{code}"
            );
        }
    }

    /// `E_CONTINUE_PENDING` is "the wait for the outcome ran out": the message
    /// may have been written. It is not a refusal, so it is not `refused` (the
    /// state the panel reads as "nothing was sent"), and it can be asked again
    /// with the same request id.
    #[test]
    fn a_pending_outcome_is_not_a_refusal_and_can_be_asked_again() {
        let answer = follow_up_answer(refused("E_CONTINUE_PENDING")).unwrap();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["state"], "pending");
        assert_eq!(answer["retryable"], true);
        assert_eq!(answer["code"], "E_CONTINUE_PENDING");
        let reason = answer["reason"].as_str().unwrap();
        assert!(reason.contains("same request id"), "{reason}");
        assert!(reason.contains("never sends it twice"), "{reason}");
        assert!(
            !reason.to_lowercase().contains("nothing was sent"),
            "{reason}"
        );
    }

    /// `E_CONTINUE_UNRESOLVED`: "the delivery cannot be told from a lost one",
    /// "not a refusal". It will not be resent, so it is not retryable either.
    #[test]
    fn an_unresolved_delivery_is_not_a_refusal_and_is_never_retried() {
        let answer = follow_up_answer(refused("E_CONTINUE_UNRESOLVED")).unwrap();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["state"], "unresolved");
        assert_eq!(answer["retryable"], false);
        let reason = answer["reason"].as_str().unwrap();
        assert!(reason.contains("cannot tell whether"), "{reason}");
        assert!(reason.contains("will not be sent again"), "{reason}");
    }

    /// An `E_` code this build has never heard of is not one Manvi documents as
    /// writing nothing, so it is not reported as "refused".
    #[test]
    fn an_unrecognised_code_is_unconfirmed_and_not_a_refusal() {
        let answer = follow_up_answer(refused("E_SOMETHING_NEW")).unwrap();
        assert_eq!(answer["state"], "unconfirmed");
        assert_eq!(answer["retryable"], false);
        assert_eq!(answer["code"], "E_SOMETHING_NEW");
        let reason = answer["reason"].as_str().unwrap();
        assert!(reason.contains("not known whether"), "{reason}");
        assert!(reason.contains("E_SOMETHING_NEW"), "{reason}");
    }

    /// Every code in [`WROTE_NOTHING`] is one Manvi's documentation lists, and
    /// none of the not-known states is.
    #[test]
    fn the_codes_that_wrote_nothing_exclude_the_ones_that_may_have() {
        for code in [
            "E_CONTINUE_PENDING",
            "E_CONTINUE_UNRESOLVED",
            "E_CONTINUE_UNSUPPORTED",
        ] {
            assert!(!WROTE_NOTHING.contains(&code), "{code}");
        }
        assert!(WROTE_NOTHING.contains(&"E_TURN_IN_FLIGHT"));
    }

    #[test]
    fn a_call_that_never_got_an_answer_stays_an_error() {
        for code in [
            "timeout",
            "unavailable",
            "busy",
            "not_installed",
            "protocol_error",
        ] {
            let error = follow_up_answer(refused(code)).expect_err(code);
            assert_eq!(error.code, code);
        }
    }

    #[test]
    fn the_params_name_exactly_the_keys_the_contract_declares() {
        assert_eq!(continue_params("run", None, None), json!({"id": "run"}));
        assert_eq!(
            continue_params("run", Some("r1"), Some("hello")),
            json!({"id": "run", "request_id": "r1", "message": "hello"})
        );
    }

    /// A follow-up reaches Manvi only for a live managed attempt, with a valid
    /// message and request id, and carries exactly what the person approved.
    #[test]
    fn a_follow_up_is_sent_only_for_a_live_managed_run_with_a_valid_message() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _) = prepared_attempt(dir.path(), "claude");
        let never =
            |_: &str, _: Value| -> Result<Value, WorkbenchError> { panic!("reached Manvi") };
        // Prepared: no process yet.
        assert_eq!(
            follow_up_with(&state, "run", Some("r1"), Some("hi"), never)
                .unwrap_err()
                .code,
            "invalid_state"
        );
        state.with_store(|store| query(store, "runs.claim", &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string())).unwrap();
        for (request, message) in [
            (None, Some("hi")),
            (Some("r1"), None),
            (Some("r 1"), Some("hi")),
            (Some("r1"), Some("")),
            (Some("r1"), Some("   ")),
            (Some("r1"), Some("bell \u{7}")),
        ] {
            let error = follow_up_with(&state, "run", request, message, never).unwrap_err();
            assert_eq!(error.code, "invalid_input", "{request:?} {message:?}");
        }
        let too_long = "x".repeat(crate::agent_mailbox::MAX_MESSAGE_BYTES + 1);
        assert_eq!(
            follow_up_with(&state, "run", Some("r1"), Some(&too_long), never)
                .unwrap_err()
                .code,
            "invalid_input"
        );
        assert_eq!(
            follow_up_with(&state, "no/such", None, None, never)
                .unwrap_err()
                .code,
            "invalid_input"
        );

        let mut seen = None;
        let answer = follow_up_with(
            &state,
            "run",
            Some("r1"),
            Some("CI failed.\nSee the run."),
            |op, params| {
                seen = Some((op.to_owned(), params));
                Ok(json!({"state": "delivered", "request_id": "r1", "turn": 2, "max_turns": 3}))
            },
        )
        .unwrap();
        assert_eq!(answer["state"], "delivered");
        assert_eq!(
            seen,
            Some((
                "work.runs.managed.continue".to_owned(),
                json!({"id": "run", "request_id": "r1", "message": "CI failed.\nSee the run."})
            ))
        );
        // The status read sends no message and no request id.
        let mut read = None;
        follow_up_with(&state, "run", None, None, |_, params| {
            read = Some(params);
            Ok(json!({"state": "parked", "turn": 1, "max_turns": 3}))
        })
        .unwrap();
        assert_eq!(read, Some(json!({"id": "run"})));
    }

    #[test]
    fn a_reached_spend_cap_refuses_a_follow_up_but_not_a_status_read() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                dir.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let (state, root) = prepared_attempt(dir.path(), "claude");
        state.with_store(|store| query(store, "runs.claim", &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string())).unwrap();
        // $15 of output, for the run's repository.
        crate::ledger::append(crate::ledger::Draft {
            repo_path: root.canonicalize().unwrap().to_string_lossy().into_owned(),
            action: "session.usage".into(),
            actor_kind: Some(crate::ledger::ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("elsewhere".into()),
            outcome: Some(crate::ledger::Outcome::Ok),
            detail_json: Some(
                json!({"model": "claude-sonnet-4-6", "usage": {"output": 1_000_000}}).to_string(),
            ),
            ..Default::default()
        })
        .unwrap();
        crate::insights::spend::save_breaker_config_in_dir(
            dir.path(),
            &crate::insights::spend::SpendBreakerConfig {
                daily_cap_usd: Some(1.0),
                enforce: true,
                ..Default::default()
            },
        )
        .unwrap();

        let never =
            |_: &str, _: Value| -> Result<Value, WorkbenchError> { panic!("reached Manvi") };
        let refused = follow_up_with(&state, "run", Some("r1"), Some("hi"), never).unwrap_err();
        assert_eq!(refused.code, "spend_breaker_tripped");
        let repo = root.to_str().unwrap();
        let refused =
            deliver_peer_follow_up_with(&state, repo, "run", "r2", "hi", never).unwrap_err();
        assert_eq!(refused.code, "spend_breaker_tripped");

        let read = follow_up_with(&state, "run", None, None, |_, _| {
            Ok(json!({"state": "parked", "turn": 1, "max_turns": 3}))
        })
        .unwrap();
        assert_eq!(read["state"], "parked");
    }

    /// Any repository's agent could stop any run whose id it knew.
    #[test]
    fn a_teardown_stops_only_the_runs_of_the_repository_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = prepared_attempt(dir.path(), "claude");
        let (other, linked) = another_repository_and_a_linked_worktree(dir.path(), &root);
        for (label, repo, expected) in [
            ("another repository", &other, "forbidden"),
            // Past the check: it is refused because no process has started.
            ("its own", &root, "invalid_state"),
            ("its linked worktree", &linked, "invalid_state"),
        ] {
            let error = stop_in_repository(&state, repo.to_str().unwrap(), "run").unwrap_err();
            assert_eq!(error.code, expected, "{label}: {}", error.message);
        }
    }

    /// The same, as the MCP process asks the app for it.
    #[cfg(feature = "gui")]
    #[test]
    fn the_app_refuses_a_teardown_of_another_repositorys_run() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = prepared_attempt(dir.path(), "claude");
        let other = dir.path().join("other");
        git_global(&["init", other.to_str().unwrap()]).unwrap();
        crate::test_support::trust_repo(&other);
        let app = tauri::test::mock_builder()
            .manage(state)
            .build(crate::context())
            .unwrap();
        for (repo, expected) in [(&other, "forbidden"), (&root, "invalid_state")] {
            let request = crate::desktop::instance::Request::AgentDeliver {
                id: "req-teardown".into(),
                repo: repo.to_str().unwrap().into(),
                peer_id: "teardown:managed".into(),
                msg_id: "msg-teardown".into(),
                spawn: None,
                provider: None,
                branch: None,
                prompt: None,
                task_id: Some("run".into()),
                caller_token: None,
                caller_session_id: None,
                caller_thread: None,
            };
            let error = crate::desktop::serve_agent_deliver(app.handle(), &request).unwrap_err();
            assert!(error.starts_with(expected), "{repo:?}: {error}");
        }
    }

    /// A peer registered in one repository with a run id of another had the text
    /// sent to it handed to that run's agent.
    #[test]
    fn a_peer_message_reaches_only_a_run_of_its_own_repository() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = prepared_attempt(dir.path(), "claude");
        state
            .with_store(|store| {
                query(
                    store,
                    "runs.claim",
                    &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string(),
                )
            })
            .unwrap();
        let (other, linked) = another_repository_and_a_linked_worktree(dir.path(), &root);

        let refused = deliver_peer_follow_up_with(
            &state,
            other.to_str().unwrap(),
            "run",
            "req-other",
            "from elsewhere",
            |_, _| panic!("a message from another repository reached Manvi"),
        )
        .unwrap_err();
        assert_eq!(refused.code, "forbidden", "{refused:?}");

        for (repo, request) in [(&root, "req-root"), (&linked, "req-linked")] {
            let mut sent = None;
            let answer = deliver_peer_follow_up_with(
                &state,
                repo.to_str().unwrap(),
                "run",
                request,
                "from here",
                |op, params| {
                    assert_eq!(op, OP_CONTINUE);
                    sent = Some(params);
                    Ok(json!({"state": "queued", "request_id": request, "turn": 2, "max_turns": 3}))
                },
            )
            .unwrap_or_else(|e| panic!("{repo:?}: {} {}", e.code, e.message));
            assert_eq!(answer["state"], "queued", "{repo:?}");
            assert_eq!(
                sent,
                Some(continue_params_queued("run", request, "from here"))
            );
        }
    }

    fn another_repository_and_a_linked_worktree(
        dir: &std::path::Path,
        root: &std::path::Path,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        let other = dir.join("other");
        git_global(&["init", other.to_str().unwrap()]).unwrap();
        let linked = dir.join("linked");
        crate::test_support::git_in(root, &["commit", "-q", "--allow-empty", "-m", "one"]);
        crate::test_support::git_in(root, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        (other, linked)
    }

    #[test]
    fn a_terminal_attempt_is_never_sent_a_managed_follow_up() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        git_global(&["init", root.to_str().unwrap()]).unwrap();
        crate::test_support::trust_repo(&root);
        let state = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(dir.path().join("profile.sqlite")),
            ..Default::default()
        }));
        state
            .register(root.to_str().unwrap(), "repo", "register")
            .unwrap();
        state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Inspect repository","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
        state.request("runs.prepare_terminal", &json!({"id":"run","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"claude","permission_mode":"inspect","repo_path":root}).to_string()).unwrap();
        let error = follow_up_with(&state, "run", Some("r1"), Some("hi"), |_, _| {
            panic!("reached Manvi")
        })
        .unwrap_err();
        assert_eq!(error.code, "run_kind_mismatch");
    }

    #[test]
    fn managed_launch_forwards_bounded_max_continuations_and_omits_zero_default() {
        let pid = std::process::id();
        let birth = process_birth::read(pid).unwrap();
        for (label, raw_input, expected_cont) in [
            ("default-omitted", r#"{"id":"run"}"#, None),
            (
                "explicit-zero",
                r#"{"id":"run","max_continuations":0}"#,
                None,
            ),
            (
                "warm-eight",
                r#"{"id":"run","max_continuations":8}"#,
                Some(8_u64),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (state, _) = prepared_attempt(dir.path(), "claude");
            let mut seen_prepare = None;
            let result = launch_with(
                &state,
                raw_input,
                |op, params| match op {
                    "work.runs.managed.prepare" => {
                        seen_prepare = Some(params);
                        state.with_store(|store| {
                            query(
                                store,
                                "runs.claim",
                                &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string(),
                            )
                        })?;
                        Ok(json!({"protocol_version":2,"id":"run","owner_id":"owner","session_id":"session","process_id":pid,"phase":"awaiting_activation"}))
                    }
                    "work.runs.managed.activate" => state.with_store(|store| {
                        query(
                            store,
                            "runs.started",
                            &json!({"id":"run","request_id":"started","expected_revision":2,"owner_id":"owner","session_id":"session","process_id":params["process_id"],"process_start":params["process_start"]}).to_string(),
                        )
                    }),
                    other => panic!("{label}: unexpected op {other}"),
                },
                |_| Ok(birth.clone()),
            )
            .unwrap_or_else(|e| panic!("{label}: {} {}", e.code, e.message));
            assert_eq!(result["item"]["state"], "running", "{label}");
            let prepare_params = seen_prepare.expect("prepare called");
            assert_eq!(prepare_params["id"], "run", "{label}");
            assert_eq!(
                prepare_params["request_id"], "managed_launch_run",
                "{label}"
            );
            assert_eq!(prepare_params["expected_revision"], 1, "{label}");
            assert_eq!(
                prepare_params
                    .get("max_continuations")
                    .and_then(Value::as_u64),
                expected_cont,
                "{label}: {prepare_params}"
            );
        }

        // Out-of-bounds max_continuations on launch and any max_continuations on stop are rejected pre-spawn.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent/profile.sqlite");
        let state = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(path.clone()),
            ..Default::default()
        }));
        for bad_launch in [
            r#"{"id":"run","max_continuations":9}"#,
            r#"{"id":"run","max_continuations":33}"#,
            r#"{"id":"run","max_continuations":-1}"#,
            r#"{"id":"run","max_continuations":"8"}"#,
        ] {
            assert_eq!(
                state
                    .request("runs.launch_managed", bad_launch)
                    .unwrap_err()
                    .code,
                "invalid_input",
                "{bad_launch}"
            );
        }
        assert_eq!(
            state
                .request("runs.stop_managed", r#"{"id":"run","max_continuations":2}"#)
                .unwrap_err()
                .code,
            "invalid_input"
        );
        assert!(!path.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[test]
    fn live_manvi_single_turn_finishes_while_warm_claude_and_agy_runs_park_continue_and_resume() {
        use crate::harness::sidecar::{bind_test_binary, test_serial};
        use std::os::unix::fs::PermissionsExt;

        let find_bin = |env_key: &str, bin_name: &str| -> Option<std::path::PathBuf> {
            if let Ok(explicit) = std::env::var(env_key) {
                let p = std::path::PathBuf::from(explicit);
                if p.is_file() {
                    return Some(p);
                }
            }
            let path_var = std::env::var_os("PATH")?;
            std::env::split_paths(&path_var)
                .map(|dir| dir.join(bin_name))
                .find(|candidate| candidate.is_file())
        };
        let Some(manvi_path) = find_bin("GITPULSE_WORKBENCH_TEST_MANVI", "manvi") else {
            return;
        };
        let Some(dcstore_path) = find_bin("GITPULSE_WORKBENCH_TEST_DCSTORE", "dc-store") else {
            return;
        };
        let manvi_bin = std::fs::canonicalize(manvi_path).unwrap();
        let dcstore_bin = std::fs::canonicalize(dcstore_path).unwrap();

        let serial = test_serial();
        let dir = tempfile::tempdir().unwrap();
        let fake_home = dir.path().join("home");
        let default_claude = fake_home.join(".claude");
        let seat_chandra = fake_home.join(".claude-chandra");
        let agy_cli_home = fake_home.join(".gemini/antigravity-cli");
        let agy_conv_dir = agy_cli_home.join("conversations");
        std::fs::create_dir_all(&default_claude).unwrap();
        std::fs::create_dir_all(&seat_chandra).unwrap();
        std::fs::create_dir_all(&agy_conv_dir).unwrap();
        std::fs::write(
            fake_home.join(".claude-accounts"),
            "chandra ~/.claude-chandra\n",
        )
        .unwrap();
        std::fs::write(
            default_claude.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"personal@example.com"}}"#,
        )
        .unwrap();
        std::fs::write(
            seat_chandra.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"chandra@example.com"}}"#,
        )
        .unwrap();

        let node_claude = dir.path().join("claude-node-mock");
        std::fs::write(
            &node_claude,
            r#"#!/usr/bin/env node
const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");

const args = process.argv.slice(2);
if (args.includes("--version")) {
  process.stdout.write("2.1.319 (Claude Code)\n");
  process.exit(0);
}
let session = "";
for (let i = 0; i < args.length - 1; i++) {
  if (args[i] === "--session-id" || args[i] === "--resume") session = args[i + 1];
}
let mode = "default";
for (let i = 0; i < args.length - 1; i++) {
  if (args[i] === "--permission-mode") mode = args[i + 1];
}
const cwd = process.cwd();
let turn = 0;
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === "control_request") {
    process.stdout.write(JSON.stringify({
      type: "control_response",
      response: {
        subtype: "success",
        request_id: msg.request_id,
        response: {
          pid: process.pid,
          current_permission_mode: mode,
          account: { apiProvider: "firstParty", subscriptionType: "Claude Max" },
          session_state: "idle"
        }
      }
    }) + "\n");
  } else if (msg.type === "user") {
    turn += 1;
    const cfgDir = process.env.CLAUDE_CONFIG_DIR || path.join(process.env.HOME, ".claude");
    const encoded = cwd.replace(/[^A-Za-z0-9]/g, "-");
    const projDir = path.join(cfgDir, "projects", encoded);
    fs.mkdirSync(projDir, { recursive: true });
    fs.writeFileSync(path.join(projDir, `${session}.jsonl`), "{}\n");
    const content = msg.message && Array.isArray(msg.message.content)
      ? msg.message.content.map((c) => c.text || "").join("")
      : String((msg.message && msg.message.content) || "");
    const reply = `CLAUDE_TURN_${turn}:${content.slice(0, 40)}`;
    process.stdout.write(JSON.stringify({
      type: "system",
      subtype: "init",
      session_id: session,
      cwd,
      model: "claude-sonnet-5",
      permissionMode: mode,
      claude_code_version: "2.1.319",
      tools: ["Bash"],
      uuid: `u-init-${turn}`
    }) + "\n");
    process.stdout.write(JSON.stringify({
      type: "assistant",
      session_id: session,
      message: { id: `msg_t${turn}`, role: "assistant", content: [{ type: "text", text: reply }] },
      uuid: `u-msg-${turn}`
    }) + "\n");
    process.stdout.write(JSON.stringify({
      type: "result",
      subtype: "success",
      is_error: false,
      session_id: session,
      result: reply,
      terminal_reason: "completed",
      uuid: `u-res-${turn}`
    }) + "\n");
  }
});
"#,
        )
        .unwrap();
        std::fs::set_permissions(&node_claude, std::fs::Permissions::from_mode(0o700)).unwrap();

        let node_agy = dir.path().join("agy-node-mock");
        std::fs::write(
            &node_agy,
            r#"#!/usr/bin/env node
const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");

const sessionId = "11111111-2222-4333-8444-555555555555";
let currentMode = "default";
let turn = 0;
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0",
      id: msg.id,
      result: {
        protocolVersion: 1,
        agentInfo: { name: "Antigravity ACP Server", version: "1.5.3" },
        agentCapabilities: { loadSession: true }
      }
    }) + "\n");
  } else if (msg.method === "session/new") {
    const convDir = path.join(process.env.HOME, ".gemini", "antigravity-cli", "conversations");
    fs.mkdirSync(convDir, { recursive: true });
    fs.writeFileSync(path.join(convDir, `${sessionId}.pb`), "proto");
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0",
      id: msg.id,
      result: {
        sessionId,
        models: { currentModelId: "gemini-4-argon-medium" },
        modes: {
          currentModeId: currentMode,
          availableModes: [{ id: "default" }, { id: "accept-edits" }, { id: "plan" }]
        }
      }
    }) + "\n");
  } else if (msg.method === "session/set_mode") {
    currentMode = msg.params.modeId;
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: {} }) + "\n");
  } else if (msg.method === "session/prompt") {
    turn += 1;
    const text = (msg.params && msg.params.prompt && msg.params.prompt[0] && msg.params.prompt[0].text) || "";
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0",
      method: "session/update",
      params: {
        sessionId,
        update: {
          sessionUpdate: "agent_message_chunk",
          content: { type: "text", text: `AGY_TURN_${turn}:${text.slice(0, 40)}\n` }
        }
      }
    }) + "\n");
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0",
      id: msg.id,
      result: { stopReason: "end_turn" }
    }) + "\n");
  }
});
"#,
        )
        .unwrap();
        std::fs::set_permissions(&node_agy, std::fs::Permissions::from_mode(0o700)).unwrap();

        let quote =
            |p: &std::path::Path| format!("'{}'", p.to_str().unwrap().replace('\'', "'\\''"));
        let wrapper = dir.path().join("managed-manvi");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport HOME={}\nexport MANVI_STORE_BINARY={}\nexport MANVI_CLAUDE_BINARY={}\nexport MANVI_AGY_BINARY={}\nexec {} \"$@\"\n",
                quote(&fake_home),
                quote(&dcstore_bin),
                quote(&node_claude),
                quote(&node_agy),
                quote(&manvi_bin),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _binary = bind_test_binary(&serial, wrapper.to_str().unwrap());

        let host = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(dir.path().join("profile.sqlite")),
            ..Default::default()
        }));

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let root = dir.path().join("checkout");
            git_global(&["init", root.to_str().unwrap()]).unwrap();
            crate::test_support::trust_repo(&root);
            std::fs::write(root.join(".git/info/exclude"), ".claude-account\n").unwrap();
            std::fs::write(root.join(".claude-account"), "chandra\n").unwrap();

            host.register(root.to_str().unwrap(), "repo", "register")
                .unwrap();
            host.request(
                "items.put",
                &json!({
                    "id": "task",
                    "request_id": "task",
                    "expected_revision": 0,
                    "title": "Verify single-turn vs multi-turn managed sessions",
                    "description": "Inspect the repository cleanly.",
                    "repository_ids": ["repo"],
                    "primary_repository_id": "repo"
                })
                .to_string(),
            )
            .unwrap();

            // (a) Single-turn default launch (`max_continuations` omitted) finishes immediately after Turn 1.
            host.request(
                "runs.prepare_managed",
                &json!({
                    "id": "claude-single",
                    "request_id": "prep-single",
                    "task_id": "task",
                    "source_revision": 1,
                    "repository_id": "repo",
                    "repository_revision": 1,
                    "provider": "claude",
                    "permission_mode": "inspect",
                    "repo_path": root
                })
                .to_string(),
            )
            .unwrap();
            host.request("runs.launch_managed", r#"{"id":"claude-single"}"#)
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            let single_end = loop {
                let row = host
                    .request("runs.get", r#"{"id":"claude-single"}"#)
                    .unwrap();
                if row["item"]["state"] != "running" {
                    break row;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "single-turn managed run stayed parked instead of finishing"
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            };
            assert_eq!(single_end["item"]["state"], "exited");
            assert_eq!(single_end["item"]["provider_state"], "completed");
            assert!(single_end["item"]["output"]
                .as_str()
                .unwrap()
                .contains("CLAUDE_TURN_1:"));

            // (b) Multi-turn warm launch (`max_continuations: 2`) parks after Turn 1 and accepts live Turn 2 for both Claude (pinned seat) and Antigravity.
            let mailbox = crate::agent_mailbox::Mailbox::new(dir.path().join("agent-mailbox"));
            let claude_configs =
                super::super::conversation::config_dirs_in(None, None, None, Some(&fake_home));
            let agy_homes =
                super::super::conversation::antigravity_homes_in(None, Some(&fake_home));

            for (provider, run_id, turn1_marker, follow_up_msg, turn2_marker) in [
                (
                    "claude",
                    "claude-warm",
                    "CLAUDE_TURN_1:",
                    "Follow up turn two",
                    "CLAUDE_TURN_2:Follow up turn two",
                ),
                (
                    "agy",
                    "agy-warm",
                    "AGY_TURN_1:",
                    "Antigravity turn two",
                    "AGY_TURN_2:Antigravity turn two",
                ),
            ] {
                host.request(
                    "runs.prepare_managed",
                    &json!({
                        "id": run_id,
                        "request_id": format!("prep-{run_id}"),
                        "task_id": "task",
                        "source_revision": 1,
                        "repository_id": "repo",
                        "repository_revision": 1,
                        "provider": provider,
                        "permission_mode": "inspect",
                        "repo_path": root
                    })
                    .to_string(),
                )
                .unwrap();
                host.request(
                    "runs.launch_managed",
                    &json!({"id": run_id, "max_continuations": 2}).to_string(),
                )
                .unwrap();

                let park_deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                let preview = loop {
                    let p = host
                        .request(
                            "runs.send_to_agent",
                            &json!({
                                "id": run_id,
                                "text": follow_up_msg,
                                "request_id": format!("req-{run_id}"),
                                "confirm": false
                            })
                            .to_string(),
                        )
                        .unwrap();
                    if p["route"] == "managed" && p["managed_state"] == "parked" {
                        break p;
                    }
                    assert!(
                        std::time::Instant::now() < park_deadline,
                        "{provider} warm run never parked for Turn 2; last preview: {p}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(50));
                };
                assert_eq!(preview["turn"], 1, "{provider}: {preview}");
                assert_eq!(preview["max_turns"], 3, "{provider}: {preview}");
                let after_t1 = host
                    .request("runs.get", &json!({"id": run_id}).to_string())
                    .unwrap();
                assert_eq!(after_t1["item"]["state"], "running", "{provider}");
                assert!(
                    after_t1["item"]["output"]
                        .as_str()
                        .unwrap_or_default()
                        .contains(turn1_marker),
                    "{provider} missing {turn1_marker}: {after_t1}"
                );

                // Deliver Turn 2 over live Route::Managed!
                let delivered = host
                    .request(
                        "runs.send_to_agent",
                        &json!({
                            "id": run_id,
                            "text": follow_up_msg,
                            "request_id": format!("req-{run_id}"),
                            "confirm": true,
                            "expect_route": "managed"
                        })
                        .to_string(),
                    )
                    .unwrap();
                assert_eq!(delivered["sent"], true, "{provider}: {delivered}");
                assert_eq!(delivered["status"], "delivered", "{provider}: {delivered}");
                assert_eq!(delivered["turn"], 2, "{provider}: {delivered}");

                let t2_deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                loop {
                    let row = host
                        .request("runs.get", &json!({"id": run_id}).to_string())
                        .unwrap();
                    if row["item"]["output"]
                        .as_str()
                        .unwrap_or_default()
                        .contains(turn2_marker)
                    {
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < t2_deadline,
                        "{provider} Turn 2 output never arrived: {row}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }

                // Stop the warm session, wait for it to end, and verify Route::Resume finds the seat / agy transcript!
                host.request("runs.stop_managed", &json!({"id": run_id}).to_string())
                    .unwrap();
                let stop_deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                loop {
                    let row = host
                        .request("runs.get", &json!({"id": run_id}).to_string())
                        .unwrap();
                    if row["item"]["state"] != "running" {
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < stop_deadline,
                        "{provider} run did not stop: {row}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }

                let resume_preview = super::super::send_to_agent::send_with_homes(
                    &host,
                    &json!({
                        "id": run_id,
                        "text": "After session ended",
                        "request_id": format!("resume-{run_id}"),
                        "confirm": false
                    })
                    .to_string(),
                    &mailbox,
                    &claude_configs,
                    &agy_homes,
                    |_, _| panic!("ended run called Manvi"),
                )
                .unwrap();
                assert_eq!(
                    resume_preview["route"], "resume",
                    "{provider} ended run did not route to resume: {resume_preview}"
                );
            }
        }));
        host.shutdown();
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn managed_launch_delegates_isolation_and_verifies_receipt_fail_closed() {
        use crate::isolation::policy::{
            ContainerRuntimeKind, EffectiveIsolation, EgressMode, EgressPolicy, IsolationPolicy,
            IsolationPosture, ResourceLimits, SandboxOwner,
        };

        // 1. prepare_params omits "isolation" for Native, includes it for Contained/Container.
        let native = IsolationPolicy::default();
        assert!(prepare_params("run", None, Some(&native), None)
            .get("isolation")
            .is_none());
        let contained = IsolationPolicy {
            posture: IsolationPosture::Contained,
            egress: EgressPolicy {
                mode: EgressMode::Allowlist,
                allowed_domains: vec!["api.openai.com".into()],
                ..EgressPolicy::default()
            },
            ..IsolationPolicy::default()
        };
        let params = prepare_params("run", None, Some(&contained), None);
        assert_eq!(params["isolation"]["posture"], "contained");
        assert_eq!(params["isolation"]["egress"]["mode"], "allowlist");

        // 2. Contained and Container succeed when Manvi returns a valid matching receipt.
        for (policy, receipt) in [
            (
                contained.clone(),
                EffectiveIsolation {
                    owner: SandboxOwner::ProviderCodex,
                    posture: IsolationPosture::Contained,
                    runtime: ContainerRuntimeKind::Auto,
                    egress_mode: EgressMode::Allowlist,
                    limits: ResourceLimits::default(),
                    degraded_reason: None,
                },
            ),
            (
                IsolationPolicy {
                    posture: IsolationPosture::Container,
                    egress: EgressPolicy {
                        mode: EgressMode::DenyAll,
                        ..EgressPolicy::default()
                    },
                    ..IsolationPolicy::default()
                },
                EffectiveIsolation {
                    owner: SandboxOwner::OciContainer,
                    posture: IsolationPosture::Container,
                    runtime: ContainerRuntimeKind::Docker,
                    egress_mode: EgressMode::DenyAll,
                    limits: ResourceLimits::default(),
                    degraded_reason: None,
                },
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (state, _root) = prepared_attempt(dir.path(), "codex");
            let pid = std::process::id();
            let birth = process_birth::read(pid).unwrap();
            let mut saw_isolation = false;
            let result = launch_with_policy(
                &state,
                r#"{"id":"run"}"#,
                Ok(policy.clone()),
                |op, params| match op {
                    "work.runs.managed.prepare" => {
                        saw_isolation = params.get("isolation").is_some();
                        state.with_store(|store| {
                            query(
                                store,
                                "runs.claim",
                                &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string(),
                            )
                        })?;
                        Ok(json!({
                            "protocol_version": 2,
                            "id": "run",
                            "owner_id": "owner",
                            "session_id": "session",
                            "process_id": pid,
                            "phase": "awaiting_activation",
                            "effective_isolation": receipt,
                        }))
                    }
                    "work.runs.managed.activate" => {
                        state.with_store(|store| {
                            query(
                                store,
                                "runs.started",
                                &json!({"id":"run","request_id":"started","expected_revision":2,"owner_id":"owner","session_id":"session","process_id":pid,"process_start":birth}).to_string(),
                            )
                        })?;
                        Ok(json!({"ok": true}))
                    }
                    other => panic!("unexpected op {other}"),
                },
                |_| Ok(birth.clone()),
            )
            .expect("matching receipt must succeed");
            assert!(saw_isolation);
            assert_eq!(result["item"]["state"], "running");
        }

        // 3. Fail closed (and stop prepared process) on missing, degraded, owner=none, weaker posture, or weaker egress.
        let bad_cases: Vec<(&str, IsolationPolicy, Option<EffectiveIsolation>, &str)> = vec![
            (
                "missing_receipt",
                contained.clone(),
                None,
                "isolation_unverified",
            ),
            (
                "degraded_receipt",
                contained.clone(),
                Some(EffectiveIsolation {
                    owner: SandboxOwner::ProviderCodex,
                    posture: IsolationPosture::Contained,
                    runtime: ContainerRuntimeKind::Auto,
                    egress_mode: EgressMode::Allowlist,
                    limits: ResourceLimits::default(),
                    degraded_reason: Some("fallback".into()),
                }),
                "isolation_degraded",
            ),
            (
                "owner_none",
                contained.clone(),
                Some(EffectiveIsolation {
                    owner: SandboxOwner::None,
                    posture: IsolationPosture::Contained,
                    runtime: ContainerRuntimeKind::Auto,
                    egress_mode: EgressMode::Allowlist,
                    limits: ResourceLimits::default(),
                    degraded_reason: None,
                }),
                "isolation_unverified",
            ),
            (
                "weaker_posture",
                IsolationPolicy {
                    posture: IsolationPosture::Container,
                    ..IsolationPolicy::default()
                },
                Some(EffectiveIsolation {
                    owner: SandboxOwner::ProviderCodex,
                    posture: IsolationPosture::Contained,
                    runtime: ContainerRuntimeKind::Auto,
                    egress_mode: EgressMode::Open,
                    limits: ResourceLimits::default(),
                    degraded_reason: None,
                }),
                "isolation_downgraded",
            ),
            (
                "weaker_egress",
                contained.clone(),
                Some(EffectiveIsolation {
                    owner: SandboxOwner::ProviderCodex,
                    posture: IsolationPosture::Contained,
                    runtime: ContainerRuntimeKind::Auto,
                    egress_mode: EgressMode::Open,
                    limits: ResourceLimits::default(),
                    degraded_reason: None,
                }),
                "isolation_egress_weakened",
            ),
        ];
        for (label, policy, receipt, expected_code) in bad_cases {
            let dir = tempfile::tempdir().unwrap();
            let (state, _root) = prepared_attempt(dir.path(), "codex");
            let pid = std::process::id();
            let mut stopped = false;
            let err = launch_with_policy(
                &state,
                r#"{"id":"run"}"#,
                Ok(policy),
                |op, _| match op {
                    "work.runs.managed.prepare" => {
                        state.with_store(|store| {
                            query(
                                store,
                                "runs.claim",
                                &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string(),
                            )
                        })?;
                        let mut reply = json!({
                            "protocol_version": 2,
                            "id": "run",
                            "owner_id": "owner",
                            "session_id": "session",
                            "process_id": pid,
                            "phase": "awaiting_activation",
                        });
                        if let Some(ref eff) = receipt {
                            reply["effective_isolation"] = json!(eff);
                        }
                        Ok(reply)
                    }
                    "work.runs.managed.stop" => {
                        stopped = true;
                        Ok(json!({"ok": true}))
                    }
                    other => panic!("{label}: unexpected op {other}"),
                },
                |_| panic!("{label}: must not observe process on invalid receipt"),
            )
            .expect_err(label);
            assert_eq!(err.code, expected_code, "{label}: {}", err.message);
            assert!(
                stopped,
                "{label}: must stop prepared process when receipt fails closed"
            );
        }
    }

    #[test]
    fn launch_with_policy_delegates_contained_isolation_and_verifies_receipt() {
        use crate::isolation::policy::{EgressMode, IsolationPolicy, IsolationPosture};

        let dir = tempfile::tempdir().unwrap();
        let (state, _root) = prepared_attempt(dir.path(), "claude");
        let mut policy = IsolationPolicy {
            posture: IsolationPosture::Contained,
            ..IsolationPolicy::default()
        };
        policy.egress.mode = EgressMode::DenyAll;

        let mut saw_isolation = None;
        let result = launch_with_policy(
            &state,
            r#"{"id":"run"}"#,
            Ok(policy),
            |op, params| match op {
                "work.runs.managed.prepare" => {
                    saw_isolation = params.get("isolation").cloned();
                    state
                        .with_store(|store| {
                            query(
                                store,
                                "runs.claim",
                                &json!({
                                    "id": "run",
                                    "request_id": "managed_launch_run",
                                    "expected_revision": 1,
                                    "kind": "managed",
                                    "owner_id": "owner_1",
                                    "session_id": "sess_1",
                                })
                                .to_string(),
                            )
                        })
                        .unwrap();
                    Ok(json!({
                        "protocol_version": 2,
                        "id": "run",
                        "owner_id": "owner_1",
                        "session_id": "sess_1",
                        "process_id": 4242,
                        "phase": "awaiting_activation",
                        "effective_isolation": {
                            "owner": "waylode_bwrap",
                            "posture": "contained",
                            "egress_mode": "deny_all"
                        }
                    }))
                }
                "work.runs.managed.activate" => {
                    state
                        .with_store(|store| {
                            query(
                                store,
                                "runs.started",
                                &json!({
                                    "id": "run",
                                    "request_id": "started",
                                    "expected_revision": 2,
                                    "owner_id": "owner_1",
                                    "session_id": "sess_1",
                                    "process_id": 4242,
                                    "process_start": "birth-4242",
                                })
                                .to_string(),
                            )
                        })
                        .unwrap();
                    Ok(json!({"ok": true}))
                }
                other => panic!("unexpected op {other}"),
            },
            |_| Ok("birth-4242".into()),
        )
        .expect("Contained managed launch with verified receipt must succeed");

        assert_eq!(result["item"]["state"], "running");
        let sent = saw_isolation.expect("isolation policy must be delegated to Manvi");
        assert_eq!(sent["posture"], "contained");
        assert_eq!(sent["egress"]["mode"], "deny_all");
    }

    #[test]
    fn launch_with_policy_fails_closed_and_stops_when_receipt_missing_or_weakened() {
        use crate::isolation::policy::{EgressMode, IsolationPolicy, IsolationPosture};

        let cases = [
            ("missing_receipt", None, "isolation_unverified"),
            (
                "downgraded_posture",
                Some(json!({
                    "owner": "waylode_bwrap",
                    "posture": "native",
                    "egress_mode": "deny_all"
                })),
                "isolation_downgraded",
            ),
            (
                "weakened_egress",
                Some(json!({
                    "owner": "waylode_bwrap",
                    "posture": "contained",
                    "egress_mode": "open"
                })),
                "isolation_egress_weakened",
            ),
            (
                "degraded_reason",
                Some(json!({
                    "owner": "waylode_bwrap",
                    "posture": "contained",
                    "egress_mode": "deny_all",
                    "degraded_reason": "fell back to unsandboxed"
                })),
                "isolation_degraded",
            ),
        ];

        for (label, receipt, expected_code) in cases {
            let dir = tempfile::tempdir().unwrap();
            let (state, _root) = prepared_attempt(dir.path(), "claude");
            let mut policy = IsolationPolicy {
                posture: IsolationPosture::Contained,
                ..IsolationPolicy::default()
            };
            policy.egress.mode = EgressMode::DenyAll;

            let mut stopped = false;
            let err = launch_with_policy(
                &state,
                r#"{"id":"run"}"#,
                Ok(policy),
                |op, _params| match op {
                    "work.runs.managed.prepare" => {
                        let mut reply = json!({
                            "protocol_version": 2,
                            "id": "run",
                            "owner_id": "owner_1",
                            "session_id": "sess_1",
                            "process_id": 4242,
                            "phase": "awaiting_activation",
                        });
                        if let Some(eff) = &receipt {
                            reply["effective_isolation"] = eff.clone();
                        }
                        Ok(reply)
                    }
                    "work.runs.managed.stop" => {
                        stopped = true;
                        Ok(json!({"ok": true}))
                    }
                    other => panic!("{label}: unexpected op {other}"),
                },
                |_| panic!("{label}: must not observe pid when receipt verification fails"),
            )
            .unwrap_err();
            assert_eq!(err.code, expected_code, "{label}: {err:?}");
            assert!(
                stopped,
                "{label}: failed receipt must stop prepared process"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn apply_managed_collision_gate_materializes_shim_for_codex_without_dirtying_tracked_hooks() {
        let serial = crate::test_support::env::env_serial();
        let repo = crate::test_support::git_repo();
        let root = repo.path();
        std::fs::create_dir_all(root.join(".githooks")).unwrap();
        let tracked = root.join(".githooks/pre-push");
        let original = "#!/usr/bin/env bash\nexit 0\n";
        std::fs::write(&tracked, original).unwrap();
        crate::test_support::git_in(root, &["add", ".githooks"]);
        crate::test_support::git_in(root, &["commit", "-m", "add hooks"]);
        crate::test_support::git_in(root, &["config", "core.hooksPath", ".githooks"]);

        let stub_dir = tempfile::tempdir().unwrap();
        let stub_hook = stub_dir.path().join("waylode-hook");
        crate::test_support::write_hook_stand_in(&stub_hook);

        // Exercise the exact managed-run helper with an explicit hook path.
        let _env = crate::test_support::env::bind_env(&serial).set("WAYLODE_HOOK_PATH", &stub_hook);
        let item = json!({
            "id": "run_managed_codex",
            "kind": "managed",
            "provider": "codex",
            "cwd": root.to_string_lossy(),
        });
        let env = apply_managed_collision_gate(&item);

        assert!(
            env.iter().any(|(k, v)| k == "WAYLODE_HOOK_PATH" && v == stub_hook.to_string_lossy().as_ref()),
            "{env:?}"
        );
        assert!(
            env.iter()
                .any(|(k, v)| k == "WAYLODE_COLLISION_GUARD_MODE" && v == "pre-push"),
            "{env:?}"
        );
        let shim_dir = crate::hooks::pre_push::shim_hooks_dir(root).unwrap();
        assert!(
            env.iter().any(|(k, v)| k
                == crate::workbench::terminal_command::COLLISION_HOOKS_PATH_ENV
                && v == shim_dir.to_string_lossy().as_ref()),
            "{env:?}"
        );
        assert!(shim_dir.join("pre-push").is_file());
        assert_eq!(std::fs::read_to_string(&tracked).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn launch_with_policy_forwards_git_hooks_path_when_manvi_advertises_capability() {
        use crate::isolation::policy::IsolationPolicy;

        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = prepared_attempt(dir.path(), "codex");
        let stub_hook = dir.path().join("waylode-hook");
        crate::test_support::write_hook_stand_in(&stub_hook);
        let _env = crate::test_support::env::bind_env(&serial).set("WAYLODE_HOOK_PATH", &stub_hook);

        let expected_shim = crate::hooks::pre_push::shim_hooks_dir(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let pid = std::process::id();
        let birth = process_birth::read(pid).unwrap();

        let mut seen_hooks_path: Option<String> = None;
        let result = launch_with_policy_and_caps(
            &state,
            r#"{"id":"run"}"#,
            Ok(IsolationPolicy::default()),
            true,
            |op, params| match op {
                "work.runs.managed.prepare" => {
                    seen_hooks_path = params
                        .get("git_hooks_path")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    state.with_store(|store| {
                        query(
                            store,
                            "runs.claim",
                            &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string(),
                        )
                    })?;
                    Ok(json!({
                        "protocol_version": 2,
                        "id": "run",
                        "owner_id": "owner",
                        "session_id": "session",
                        "process_id": pid,
                        "phase": "awaiting_activation",
                    }))
                }
                "work.runs.managed.activate" => Ok(json!({"ok": true})),
                other => panic!("unexpected op {other}"),
            },
            |_| Ok(birth.clone()),
        );
        assert!(result.is_ok(), "launch failed: {result:?}");
        assert_eq!(
            seen_hooks_path.as_deref(),
            Some(expected_shim.as_str()),
            "launch_with_policy must forward materialized WAYLODE_COLLISION_HOOKS_PATH as git_hooks_path"
        );

        // When Manvi does not advertise `git_hooks_path`, the field is omitted for backward compatibility.
        let dir2 = tempfile::tempdir().unwrap();
        let (state2, _root2) = prepared_attempt(dir2.path(), "codex");
        let mut omitted_when_unsupported = false;
        let result2 = launch_with_policy_and_caps(
            &state2,
            r#"{"id":"run"}"#,
            Ok(IsolationPolicy::default()),
            false,
            |op, params| match op {
                "work.runs.managed.prepare" => {
                    omitted_when_unsupported = params.get("git_hooks_path").is_none();
                    state2.with_store(|store| {
                        query(
                            store,
                            "runs.claim",
                            &json!({"id":"run","request_id":"claim","expected_revision":1,"kind":"managed","owner_id":"owner","session_id":"session"}).to_string(),
                        )
                    })?;
                    Ok(json!({
                        "protocol_version": 2,
                        "id": "run",
                        "owner_id": "owner",
                        "session_id": "session",
                        "process_id": pid,
                        "phase": "awaiting_activation",
                    }))
                }
                "work.runs.managed.activate" => Ok(json!({"ok": true})),
                other => panic!("unexpected op {other}"),
            },
            |_| Ok(birth.clone()),
        );
        assert!(result2.is_ok(), "launch without cap failed: {result2:?}");
        assert!(
            omitted_when_unsupported,
            "git_hooks_path must be omitted when Manvi does not advertise the capability"
        );
    }
}
