// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The MCP side of agent handoffs: `waylode_agent_handoff`, `waylode_agent_result`, the kickoff
//! body, and the notice `waylode_complete_task` leaves for the agent that delegated the task.
//!
//! The envelope types, git work and thread rules live in [`crate::engine::handoff`]; this
//! module only checks trust, builds the arguments of `waylode_agent_send`, and calls its handler,
//! so mailbox deposit, hop accounting and wake are the ones every other peer message gets.

use super::{
    a2a, parse, statement_tools, AgentHandoffArgs, AgentResultArgs, AgentSendArgs, HANDOFF_ACTIONS,
};
use crate::engine::agent_bus::{
    self, statements, AuthorityRequest, HandoffActor, HandoffStatus, MessageOrigin, NewStatement,
    NewStatements, WorkHandoffOffer,
};
use crate::engine::handoff::{
    self, HandoffEnvelope, OpenHandoff, ResultEnvelope, ResultStatus, RESULT_KIND,
};
use crate::harness::{HostRoute, McpTool};
use crate::insights::change_brief::ChangeBrief;
use crate::ipc_error::CommandError;
use crate::workbench::intake;
use serde_json::{json, Value};
use std::path::Path;

pub(super) fn gate(repo_path: &str, from_peer: &str) -> Result<(), String> {
    crate::repository_trust::require(Path::new(repo_path)).map_err(CommandError::into_message)?;
    crate::harness::guard_command(repo_path, &["git", "worktree", "list"])?;
    agent_bus::require_agent_sender(from_peer).map_err(CommandError::into_message)?;
    Ok(())
}

fn repo_root_of(repo_path: &str) -> String {
    crate::engine::git_cli::find_git_root(Path::new(repo_path))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| repo_path.to_string())
}

/// Posts through the `waylode_agent_send` handler.
#[allow(clippy::too_many_arguments)]
fn send(
    repo_path: &str,
    from_peer: &str,
    to_peer: &str,
    body: &str,
    kind: &str,
    thread_key: &str,
    msg_id: Option<&str>,
    in_reply_to: Option<&str>,
) -> Result<Value, String> {
    let mut args = json!({
        "repo_path": repo_path,
        "from_peer": from_peer,
        "to_peer": to_peer,
        "body": body,
        "kind": kind,
        "thread_key": thread_key,
    });
    if let Some(id) = msg_id {
        args["msg_id"] = json!(id);
    }
    if let Some(reply) = in_reply_to {
        args["in_reply_to"] = json!(reply);
    }
    a2a::handle_agent_send(parse::<AgentSendArgs>("waylode_agent_send", &args)?)
}

/// What one offer needs, from the MCP tool or from the app's IPC command: one function builds the
/// envelope, takes the snapshot, writes the record and the offer row, and delivers it.
pub(crate) struct OfferParams {
    pub repo_path: String,
    pub origin: MessageOrigin,
    pub from_peer: String,
    pub to_peer: String,
    pub title: String,
    pub summary: Option<String>,
    pub acceptance: Vec<String>,
    pub files: Vec<String>,
    pub symbols: Vec<String>,
    pub steps: Vec<String>,
    pub notes: Option<String>,
    pub verification_commands: Vec<String>,
    pub include_uncommitted: bool,
    pub force_ignored: bool,
    pub task_id: Option<String>,
    /// The job the work belongs to; the task's own when none is given.
    pub job_id: Option<String>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub base_commit: Option<String>,
    pub handoff_id: Option<String>,
    pub transfer_claims: bool,
    pub include_change_brief: bool,
    /// The limits the receiver works under once it accepts.
    pub authority: Option<AuthorityRequest>,
    /// What the offerer says is so.
    pub statements: Vec<NewStatement>,
    /// How the command that keeps the uncommitted work is judged.
    pub route: HostRoute,
}

/// An offer that is on the bus and on the record.
pub(crate) struct Offered {
    pub record: agent_bus::AgentWorkHandoff,
    pub message: agent_bus::AgentBusMessage,
    pub envelope: HandoffEnvelope,
    /// Whether another clone can fetch the base, or why that is not known.
    on_remote: (Option<bool>, Option<String>),
    target: a2a::SendTarget,
    /// The agent that offered, or nobody when a person did.
    offerer: Option<HandoffActor>,
}

/// Offers work to exactly one peer. In order: the checks that need nothing on disk (trust,
/// sender, acceptance, one addressee, id, base), the 14-day sweep (sparing open handoffs), the
/// snapshot ref, then one bus row plus the record under one lock
/// ([`agent_bus::create_work_handoff`]); a failure after the snapshot drops the ref, so no
/// snapshot is kept for a handoff nobody received. Delivery is [`offer_handoff`]'s: the app's
/// command leaves it to the app.
pub(crate) fn record_offer(p: &OfferParams) -> Result<Offered, String> {
    crate::repository_trust::require(Path::new(&p.repo_path))
        .map_err(CommandError::into_message)?;
    let agent = p.origin == MessageOrigin::Agent;
    // The checkout the offerer works in, for a change brief that names no other.
    let mut registered_in: Option<String> = None;
    let mut offerer: Option<HandoffActor> = None;
    // The record, the envelope and the row all name the offerer by its peer id, so the peer that
    // offered as "reviewer" is found, and answers, at every later step.
    let from_peer = if agent {
        gate(&p.repo_path, &p.from_peer)?;
        if !p.files.is_empty() || !p.symbols.is_empty() {
            // Accepting the offer can move these claims, on this offer's authority.
            a2a::require_claims_owner(&p.repo_path, &p.from_peer)?;
        }
        let actor = a2a::require_actor(&p.repo_path, &p.from_peer)?;
        offerer = Some(actor.on_handoff());
        registered_in = actor.worktree_path;
        actor.peer_id
    } else {
        p.from_peer.clone()
    };
    let acceptance: Vec<String> = p
        .acceptance
        .iter()
        .filter(|c| !c.trim().is_empty())
        .cloned()
        .collect();
    if agent && acceptance.is_empty() {
        return Err(
            "acceptance is required: give at least one criterion the receiver can check".into(),
        );
    }
    let selector = p.to_peer.trim();
    if agent_bus::is_group_selector(selector)
        || agent_bus::split_groups::is_split_selector(selector)
    {
        return Err(
            "a handoff goes to one peer: name a peer_id, callsign, session id, role or branch (waylode_agent_send reaches several)"
                .into(),
        );
    }
    a2a::refuse_other_host(&p.repo_path, selector, "a handoff")?;
    let target = a2a::resolve_send_target(&p.repo_path, selector)?;
    let repo = Path::new(&p.repo_path);
    let handoff_id = p.handoff_id.clone().unwrap_or_else(handoff::new_handoff_id);
    handoff::validate_handoff_id(&handoff_id)?;
    let base_oid = handoff::head_oid(repo)?;
    if let Some(want) = p
        .base_commit
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty())
    {
        if !base_oid.starts_with(&want.to_ascii_lowercase()) {
            return Err(format!(
                "base_commit {want} is not the sender's HEAD ({base_oid}); a result is verified against HEAD at offer time, so name it or leave base_commit out"
            ));
        }
    }
    // Snapshots of handoffs no longer open and untouched for two weeks are abandoned; sweeping
    // here needs no thread. An unreadable record sweeps nothing.
    let now_ms = agent_bus::now_epoch_ms();
    if let Ok(keep) = agent_bus::handoff_ids_keeping_refs(&p.repo_path, now_ms) {
        let now = i64::try_from(now_ms / 1000).unwrap_or(i64::MAX);
        let _ = handoff::sweep_stale_work_refs(repo, now, handoff::WORK_REF_MAX_AGE_SECS, &keep);
    }
    let work_ref = handoff::work_ref_name(&handoff_id);

    let mut envelope = HandoffEnvelope {
        v: handoff::ENVELOPE_VERSION,
        handoff_id: handoff_id.clone(),
        task_id: p.task_id.clone(),
        title: p.title.clone(),
        from_peer: from_peer.clone(),
        to_peer: Some(target.peer_id.clone()),
        repo_root: repo_root_of(&p.repo_path),
        branch: p.branch.clone(),
        base_oid: base_oid.clone(),
        work_ref: p.include_uncommitted.then(|| work_ref.clone()),
        work_oid: p.include_uncommitted.then(|| base_oid.clone()),
        files: p.files.clone(),
        acceptance: acceptance.clone(),
        steps: p.steps.clone(),
        notes: p.notes.clone(),
        authority: None,
        statements: statements::numbered(&handoff_id, statements::Side::Offer, 1, &p.statements)?,
    };
    // Validated and sized with a stand-in work_oid, before any snapshot or ref exists.
    let body = envelope.to_body()?;
    let change_brief = if p.include_change_brief {
        let checkout = p.worktree_path.as_deref().map(str::trim);
        Some(ChangeBrief::read(
            &p.repo_path,
            checkout
                .filter(|w| !w.is_empty())
                .or(registered_in.as_deref()),
            &body,
        )?)
    } else {
        None
    };

    let snapshot = if p.include_uncommitted {
        let snap = handoff::snapshot_work(
            repo,
            &handoff_id,
            &envelope.files,
            p.force_ignored,
            &mut |argv| p.route.guard(&p.repo_path, argv).map(drop),
        )?;
        envelope.base_oid = snap.base_oid.clone();
        envelope.work_ref = Some(snap.work_ref.clone());
        envelope.work_oid = Some(snap.work_oid.clone());
        Some(snap)
    } else {
        None
    };
    // Before the offer is out: the receiver must not wait on it, nor the caller believe it failed.
    let on_remote = handoff::base_on_remote(repo, &envelope.base_oid);
    let offerer_session = offerer.as_ref().and_then(|o| o.session_id.clone());
    let (record, message) = agent_bus::create_work_handoff(
        &p.repo_path,
        p.origin,
        WorkHandoffOffer {
            handoff_id: Some(handoff_id.clone()),
            title: p.title.clone(),
            summary: p.summary.clone().unwrap_or_else(|| p.title.clone()),
            from_peer,
            to_peer: target.peer_id.clone(),
            job_id: p.job_id.clone(),
            worktree_path: p.worktree_path.clone(),
            branch: p.branch.clone(),
            base_commit: None,
            head_commit: None,
            files: envelope.files.clone(),
            symbols: p.symbols.clone(),
            acceptance,
            verification_commands: p.verification_commands.clone(),
            steps: envelope.steps.clone(),
            notes: envelope.notes.clone(),
            base_oid: Some(envelope.base_oid.clone()),
            work_ref: envelope.work_ref.clone(),
            work_oid: envelope.work_oid.clone(),
            repo_root: Some(envelope.repo_root.clone()),
            task_id: p.task_id.clone(),
            transfer_claims: p.transfer_claims,
            expires_at_ms: None,
            change_brief,
            authority: p.authority.clone(),
            statements: new_statements(&p.statements, offerer_session.clone()),
            offerer_session,
        },
    )
    .map_err(CommandError::into_message)
    .inspect_err(|_| {
        if snapshot.is_some() {
            handoff::drop_work_ref(repo, &handoff_id);
        }
    })?;
    envelope.authority = record.authority.clone();
    envelope.statements = serde_json::from_str::<HandoffEnvelope>(&message.body)
        .map(|sent| sent.statements)
        .unwrap_or_default();
    a2a::notify_in_process_waiters();
    Ok(Offered {
        record,
        message,
        envelope,
        on_remote,
        target,
        offerer,
    })
}

/// `list` with what the caller's process shows of who makes it.
fn new_statements(list: &[NewStatement], by_session: Option<String>) -> NewStatements {
    if list.is_empty() {
        return NewStatements::default();
    }
    NewStatements {
        list: list.to_vec(),
        by_session,
        by_process: a2a::caller_process(),
    }
}

/// [`record_offer`], then the offer is delivered and woken like a send.
pub(crate) fn offer_handoff(p: OfferParams) -> Result<Value, String> {
    let offered = record_offer(&p)?;
    let mut out = a2a::deliver_existing_bus_message_to_target(
        &p.repo_path,
        &repo_root_of(&p.repo_path),
        &offered.target,
        &offered.message,
        offered.message.hop.unwrap_or(1),
        offered
            .message
            .max_hops
            .unwrap_or(agent_bus::DEFAULT_MAX_HOPS),
    );
    let envelope = &offered.envelope;
    out["ok"] = json!(true);
    out["repo_path"] = json!(p.repo_path);
    out["action"] = json!("offer");
    out["total"] = json!(1);
    out["handoff"] = serde_json::to_value(&offered.record).map_err(|e| e.to_string())?;
    out["handoff_id"] = json!(envelope.handoff_id);
    out["thread_key"] = json!(handoff::thread_key(&envelope.handoff_id));
    out["base_oid"] = json!(envelope.base_oid);
    let (on_remote, unknown) = offered.on_remote.clone();
    out["base_on_remote"] = json!(on_remote);
    out["base_on_remote_note"] = json!(match on_remote {
        Some(true) => None,
        Some(false) => Some(
            "no remote branch held base_oid when this clone last fetched: push the branch before anyone in another clone starts from it"
                .to_string(),
        ),
        None => unknown,
    });
    out["work_ref"] = json!(envelope.work_ref);
    out["work_oid"] = json!(envelope.work_oid);
    out["envelope"] = serde_json::to_value(envelope).map_err(|e| e.to_string())?;
    out["authority_enforcement"] = offered
        .record
        .authority
        .as_ref()
        .map_or(Value::Null, |_| authority_enforcement());
    if let Some(offerer) = &offered.offerer {
        statement_tools::add_tainted(&mut out, &p.repo_path, &envelope.handoff_id, offerer);
    }
    Ok(out)
}

/// Where the limits of an offer hold, for the agent that relies on them.
fn authority_enforcement() -> Value {
    json!({
        "holds_from": format!(
            "the receiver accepts, until the handoff ends or its authority's expires_at_ms, whichever is first; an offer that names no time gets {} hours from the offer, and after that nothing limits the receiver even if the work is still open; a blocked handoff allows no edits",
            agent_bus::authority::DEFAULT_TTL_MINUTES / 60
        ),
        "enforced": [
            "file edits with the host's own tools in Claude Code, Codex and Cursor sessions that have Waylode's edit guard on (the collision-guard hook)",
            "waylode_checkpoint_restore and waylode_resolve_conflicts",
        ],
        "not_enforced": [
            "shell commands: what one will write can't be known from its text",
            "Cursor's own Delete tool, which the edit guard does not see",
            "Antigravity sessions, and any session whose Waylode hooks are off or not trusted",
            "Waylode's tools that commit, merge or land: waylode_worktree_commit, waylode_worktree_merge, waylode_worktree_merge_batch and waylode_land_proposals",
            "agents the receiver starts, unless it hands them work with waylode_agent_handoff",
            "sessions guarded by an older Waylode build",
        ],
        "note": "This is a limit on the receiver, not a grant: it allows nothing the receiver's own host refuses",
    })
}

fn required_text(value: &Option<String>, what: &str, action: &str) -> Result<String, String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("{what} is required when action='{action}'"))
}

/// `waylode_agent_handoff`: one tool for a handoff's whole life. Each action validates what it
/// needs here; the work is [`offer_handoff`], the engine's transitions, [`report_result`] (the
/// path `waylode_agent_result` takes too) and the record listing.
pub(super) fn handle_agent_handoff(a: AgentHandoffArgs) -> Result<Value, String> {
    let action = a
        .action
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "offer".to_string());
    if a.statements.is_some()
        && matches!(action.as_str(), "list" | "accept" | "decline" | "progress")
    {
        return Err(format!(
            "statements go with an offer or a result; action '{action}' takes none"
        ));
    }
    match action.as_str() {
        "offer" => {
            if a.acceptance.is_some() && a.acceptance_criteria.is_some() {
                return Err("pass acceptance or its alias acceptance_criteria, not both".into());
            }
            offer_handoff(OfferParams {
                from_peer: required_text(&a.from_peer, "from_peer", "offer")?,
                to_peer: required_text(&a.to_peer, "to_peer", "offer")?,
                title: required_text(&a.title, "title", "offer")?,
                origin: MessageOrigin::Agent,
                summary: a.summary.clone(),
                acceptance: a
                    .acceptance
                    .clone()
                    .or(a.acceptance_criteria.clone())
                    .unwrap_or_default(),
                files: a.files.clone().unwrap_or_default(),
                symbols: a.symbols.clone().unwrap_or_default(),
                steps: a.steps.clone().unwrap_or_default(),
                notes: a.notes.clone(),
                verification_commands: a.verification_commands.clone().unwrap_or_default(),
                include_uncommitted: a.include_uncommitted.unwrap_or(false),
                force_ignored: a.force_ignored.unwrap_or(false),
                task_id: a.task_id.clone(),
                job_id: a.job_id.clone(),
                branch: a.branch.clone(),
                worktree_path: a.worktree_path.clone(),
                base_commit: a.base_commit.clone(),
                handoff_id: a.handoff_id.clone(),
                transfer_claims: a.transfer_claims.unwrap_or(false),
                include_change_brief: a.include_change_brief.unwrap_or(false),
                authority: (a.authority_paths.is_some()
                    || a.authority_read_only.is_some()
                    || a.authority_ttl_minutes.is_some())
                .then(|| AuthorityRequest {
                    paths: a.authority_paths.clone(),
                    read_only: a.authority_read_only,
                    ttl_minutes: a.authority_ttl_minutes,
                }),
                statements: statement_tools::given(a.statements.as_deref()),
                route: HostRoute::tool(McpTool::AgentHandoff, a.force_ignored.unwrap_or(false)),
                repo_path: a.repo_path.clone(),
            })
        }
        "list" => list_handoffs(&a),
        "accept" | "decline" | "progress" => move_handoff(&a, &action),
        "complete" | "fail" | "block" | "cancel" => close_handoff(&a, &action),
        other => Err(format!(
            "unknown action '{other}'; expected one of {}",
            HANDOFF_ACTIONS.join(", ")
        )),
    }
}

fn open_repo(repo_path: &str) -> Result<(), String> {
    crate::repository_trust::require(Path::new(repo_path)).map_err(CommandError::into_message)?;
    crate::harness::guard_command(repo_path, &["git", "worktree", "list"])?;
    Ok(())
}

fn list_handoffs(a: &AgentHandoffArgs) -> Result<Value, String> {
    open_repo(&a.repo_path)?;
    let status = a
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all")
        .map(HandoffStatus::parse)
        .transpose()
        .map_err(CommandError::into_message)?;
    let handoffs = agent_bus::list_work_handoffs_filtered(
        &a.repo_path,
        agent_bus::WorkHandoffFilter {
            peer: a.peer.clone(),
            status,
            job_id: a.job_id.clone(),
        },
    )
    .map_err(CommandError::into_message)?;
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "action": "list",
        "total": handoffs.len(),
        "handoffs": handoffs,
    }))
}

/// The peer acting on an existing handoff: actor_peer, else from_peer, else peer.
fn actor_of(a: &AgentHandoffArgs, action: &str) -> Result<String, String> {
    [&a.actor_peer, &a.from_peer, &a.peer]
        .into_iter()
        .find_map(|v| v.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_string)
        .ok_or_else(|| format!("actor_peer is required when action='{action}'"))
}

/// accept, decline, progress: the addressee only, through the engine's transition (which
/// checks that, and moves the claims of an accepted handoff that asked for it).
fn move_handoff(a: &AgentHandoffArgs, action: &str) -> Result<Value, String> {
    open_repo(&a.repo_path)?;
    let id = required_text(&a.handoff_id, "handoff_id", action)?;
    let actor = actor_of(a, action)?;
    agent_bus::require_agent_sender(&actor).map_err(CommandError::into_message)?;
    let actor = a2a::require_actor(&a.repo_path, &actor)?.on_handoff();
    let next = match action {
        "accept" => HandoffStatus::Accepted,
        "decline" => HandoffStatus::Declined,
        _ => HandoffStatus::InProgress,
    };
    let (record, message) = agent_bus::transition_work_handoff_as(
        &a.repo_path,
        MessageOrigin::Agent,
        &actor,
        &id,
        next,
        a.result_summary.as_deref().or(a.summary.as_deref()),
        a.head_commit.as_deref(),
    )
    .map_err(CommandError::into_message)?;
    let delivery = a2a::deliver_posted_message(&a.repo_path, &message);
    let claim_transfer = if next == HandoffStatus::Accepted
        && (!record.files.is_empty() || !record.symbols.is_empty())
    {
        if record.transfer_claims {
            // The transition moved them under its own lock.
            Some(json!({
                "ok": true,
                "from_peer": record.from_peer,
                "to_peer": record.to_peer,
                "transferred_files": record.files,
                "transferred_symbols": record.symbols,
                "dirty_files_warning": record.dirty_files_warning,
            }))
        } else if a.transfer_claims == Some(true) {
            let moved = agent_bus::execute_claim_transfer(agent_bus::ClaimTransferRequest {
                repo_path: a.repo_path.clone(),
                from_peer: record.from_peer.clone(),
                // As an offer that transfers them: under limits, to the peer that took the work.
                to_peer: record
                    .accepted_by
                    .clone()
                    .filter(|_| record.authority.is_some())
                    .unwrap_or_else(|| record.to_peer.clone()),
                files: record.files.clone(),
                symbols: record.symbols.clone(),
                worktree_path: a
                    .worktree_path
                    .clone()
                    .or_else(|| record.worktree_path.clone()),
            })
            .map_err(CommandError::into_message)?;
            let noted = agent_bus::note_claims_moved(
                &a.repo_path,
                &id,
                &moved.moved_files,
                &moved.moved_symbols,
            );
            let mut moved = json!(moved);
            // The handoff is accepted and the claims moved, so this is no error of the call.
            if let Err(error) = noted {
                moved["warning"] = json!(format!(
                    "the claims will not go back to their offerer on their own when the handoff ends: {}",
                    error.into_message()
                ));
            }
            Some(moved)
        } else {
            None
        }
    } else {
        None
    };
    let mut out = json!({
        "ok": true,
        "repo_path": a.repo_path,
        "action": action,
        "total": 1,
        "handoff": record,
        "message": message,
        "to_peer": delivery["to_peer"],
        "delivery_outcome": delivery["delivery_outcome"],
        "mailbox": delivery["mailbox"],
        "claim_transfer": claim_transfer,
    });
    // The envelope has the status each statement had when it was sent, and a refutation from before
    // the offer was told to nobody who got it.
    if next == HandoffStatus::Accepted {
        statement_tools::add_tainted_among(
            &mut out,
            &a.repo_path,
            |s| s.handoff_id == record.handoff_id && s.side == statements::Side::Offer.as_str(),
            "Statements of this offer were refuted, or rest on one that was. Check them with waylode_statements before you build on them",
        );
    }
    Ok(out)
}

/// complete, fail, block, cancel are results: they go through [`report_result`] like
/// `waylode_agent_result`, so there is one verification and one record update.
fn close_handoff(a: &AgentHandoffArgs, action: &str) -> Result<Value, String> {
    let id = required_text(&a.handoff_id, "handoff_id", action)?;
    let actor = actor_of(a, action)?;
    let (status, needs_summary) = match action {
        "complete" => (ResultStatus::Done, true),
        "fail" => (ResultStatus::Failed, true),
        "block" => (ResultStatus::Blocked, true),
        _ => (ResultStatus::Cancelled, false),
    };
    let summary = a
        .result_summary
        .clone()
        .or_else(|| a.summary.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let summary = match summary {
        Some(summary) => summary,
        None if needs_summary => {
            return Err(format!("result_summary is required when action='{action}'"));
        }
        None => "Cancelled.".to_string(),
    };
    let mut out = report_result(ResultParams {
        repo_path: a.repo_path.clone(),
        from_peer: actor,
        handoff_id: id,
        status,
        head_oid: a.head_commit.clone(),
        branch: a.branch.clone(),
        summary,
        evidence: a.evidence.clone().unwrap_or_default(),
        statements: statement_tools::given(a.statements.as_deref()),
    })?;
    out["action"] = json!(action);
    out["total"] = json!(1);
    Ok(out)
}

/// A result, from `waylode_agent_result` or a closing action of `waylode_agent_handoff`.
pub(crate) struct ResultParams {
    pub repo_path: String,
    pub from_peer: String,
    pub handoff_id: String,
    pub status: ResultStatus,
    pub head_oid: Option<String>,
    pub branch: Option<String>,
    pub summary: String,
    pub evidence: Vec<String>,
    /// What the sender says is so.
    pub statements: Vec<NewStatement>,
}

pub(super) fn handle_agent_result(a: AgentResultArgs) -> Result<Value, String> {
    report_result(ResultParams {
        status: ResultStatus::parse(&a.status)?,
        statements: statement_tools::given(a.statements.as_deref()),
        repo_path: a.repo_path,
        from_peer: a.from_peer,
        handoff_id: a.handoff_id,
        head_oid: a.head_oid,
        branch: a.branch,
        summary: a.summary,
        evidence: a.evidence.unwrap_or_default(),
    })
}

/// What a result answers, as it was stored.
struct Answered {
    record: Option<agent_bus::AgentWorkHandoff>,
    offerer: String,
    to: Option<String>,
    base: Option<String>,
    /// Whether the offer came with a snapshot of uncommitted work.
    shared_work: bool,
    /// The commit of that snapshot, where the record says it.
    work_oid: Option<String>,
    /// Whether the handoff allows its receiver no edits, as for a review.
    read_only: bool,
    /// What the result replies to, while the bus still has it.
    reply_id: Option<String>,
}

impl Answered {
    /// The handoff's record where there is one. A handoff whose record made room for a newer one
    /// is known by the row it was offered with, and a kickoff by the newest row that asked.
    fn find(repo_path: &str, handoff_id: &str) -> Result<Option<Self>, String> {
        let record = agent_bus::get_work_handoff(repo_path, handoff_id)
            .map_err(CommandError::into_message)?;
        let offer = handoff::find_offer_row(repo_path, handoff_id)?;
        if let Some(record) = record {
            return Ok(Some(Self {
                offerer: record.from_peer.clone(),
                to: Some(record.to_peer.clone()),
                base: record.base_commit.clone(),
                shared_work: record.work_ref.is_some(),
                work_oid: record.work_oid.clone(),
                read_only: record.authority.as_ref().is_some_and(|a| a.read_only),
                reply_id: offer.and_then(|row| row.msg_id),
                record: Some(record),
            }));
        }
        let had_record = agent_bus::handoff_status(repo_path, handoff_id)
            .map_err(CommandError::into_message)?
            .is_some();
        let row = match offer.filter(|_| had_record) {
            Some(row) => Some(row),
            None => handoff::find_handoff_message(repo_path, handoff_id)?,
        };
        Ok(row.map(|ask| Self {
            record: None,
            offerer: ask.from_agent.clone(),
            to: ask.to_agent.clone(),
            base: handoff::base_oid_from_body(&ask.body),
            shared_work: handoff::had_work_ref(&ask.body),
            work_oid: None,
            read_only: false,
            reply_id: Some(
                OpenHandoff {
                    thread_key: handoff::thread_key(handoff_id),
                    ask,
                }
                .reply_id(),
            ),
        }))
    }
}

/// The one way a handoff's addressee ends it, or its offerer cancels it. It is checked before
/// anything is posted (who may answer and the base commit from the handoff's record, the head
/// against that base, the done gate). Only a kickoff, which has no record, is checked against the
/// row that asked: any agent can post on a handoff's thread, so a row decides nothing else. the result row is posted through `waylode_agent_send`; the handoff's
/// record then moves to the status the result reports (a record already past it stays, and
/// `record_note` says so); a verified done or a cancellation drops the snapshot ref.
pub(crate) fn report_result(p: ResultParams) -> Result<Value, String> {
    gate(&p.repo_path, &p.from_peer)?;
    let who = a2a::require_actor(&p.repo_path, &p.from_peer)?.on_handoff();
    let from_peer = who.peer_id.clone();
    handoff::validate_handoff_id(&p.handoff_id)?;
    let status = p.status;
    let mut envelope = ResultEnvelope {
        v: handoff::ENVELOPE_VERSION,
        handoff_id: p.handoff_id.clone(),
        status,
        head_oid: p.head_oid.clone(),
        branch: p.branch.clone(),
        summary: p.summary.clone(),
        evidence: p.evidence.clone(),
        statements: statements::numbered(
            &p.handoff_id,
            statements::Side::Result,
            1,
            &p.statements,
        )?,
    };
    let mut body = envelope.to_body()?;

    let answered = Answered::find(&p.repo_path, &p.handoff_id)?.ok_or_else(|| {
        format!(
            "no handoff {} is on the bus (it may have been evicted); a result needs the handoff it answers",
            p.handoff_id
        )
    })?;
    // Who may answer comes from what was stored (from_peer is self-asserted on this bus).
    let peers = agent_bus::list_stored_peers(&p.repo_path).map_err(CommandError::into_message)?;
    let accepted = answered
        .record
        .as_ref()
        .is_some_and(|record| agent_bus::authority::is_accepter(record, &peers, &who));
    let recipient = if accepted {
        answered.offerer.clone()
    } else {
        handoff::authorize_answer(
            &answered.offerer,
            answered.to.as_deref(),
            &peers,
            &from_peer,
            status,
        )?
    };
    let is_addressee = accepted
        || answered
            .to
            .as_deref()
            .is_some_and(|to| agent_bus::identity::acts_for(&peers, to, &from_peer));
    if status == ResultStatus::Cancelled && !is_addressee {
        // The offerer is cancelling: it may only while the handoff is open.
        if let Ok(Some(standing)) = agent_bus::handoff_status(&p.repo_path, &p.handoff_id) {
            if !standing.is_open() {
                return Err(format!(
                    "the offerer may cancel a handoff only while it is open; this one is {}",
                    standing.as_str()
                ));
            }
        }
    }
    if let Some(record) = &answered.record {
        // The same rule is applied again when the record is written. Here it keeps a refused
        // result from being posted.
        agent_bus::authorize_handoff_actor(record, &peers, &who, handoff_status_of(status))
            .map_err(CommandError::into_message)?;
    }
    let repo = Path::new(&p.repo_path);
    // The base is read from the stored handoff, never from the result.
    let base = answered.base.clone();
    let shared_work = answered.shared_work;
    let (verified, reasons, commits_ahead) = match (&envelope.head_oid, &base) {
        (Some(head), Some(base)) => {
            let check = handoff::verify_descends(repo, base, head)?;
            let mut reasons = check.reasons.clone();
            let mut verified = check.verified;
            if status == ResultStatus::Done {
                let read_only = answered.read_only;
                let has_evidence = envelope.evidence.iter().any(|e| !e.trim().is_empty());
                if let Err(reason) =
                    handoff::done_gate(&check, shared_work, read_only, has_evidence)
                {
                    return Err(format!("done is refused: {reason}"));
                }
                // Waylode made the snapshot, so naming it shows no commit of the receiver's.
                let at_snapshot = answered
                    .work_oid
                    .as_deref()
                    .is_some_and(|oid| oid.eq_ignore_ascii_case(head));
                if read_only && at_snapshot && !has_evidence {
                    return Err("done is refused: head_oid is the handoff's own snapshot, so done needs evidence (a test run, a review note) for work that left no commit".into());
                }
                if read_only && (at_snapshot || check.commits_ahead == Some(0)) {
                    reasons.push("no commit was made: the handoff is read-only".into());
                } else if at_snapshot {
                    reasons.push(
                        "head_oid is the handoff's own snapshot: the receiver added no commit to it"
                            .into(),
                    );
                }
            } else if check.commits_ahead == Some(0) {
                reasons.push("head_oid is the handoff's base_oid: no work is claimed".into());
                verified = false;
            }
            (verified, reasons, check.commits_ahead)
        }
        (Some(_), None) => (
            false,
            vec!["the stored handoff carries no base_oid, so head_oid cannot be checked".into()],
            None,
        ),
        (None, _) => (
            false,
            vec![format!(
                "a {} result names no head_oid, so there is nothing to verify",
                status.as_str()
            )],
            None,
        ),
    };
    if status == ResultStatus::Done && !verified {
        return Err(format!("done is refused: {}", reasons.join("; ")));
    }

    // Stored before the row that names them, and taken back if that is not posted.
    let made = statements::store_for_result(
        &p.repo_path,
        &who,
        &p.handoff_id,
        &recipient,
        handoff_status_of(status),
        &new_statements(&p.statements, who.session_id.clone()),
        |sent| {
            envelope.statements = sent;
            body = envelope.to_body()?;
            Ok(())
        },
    )
    .map_err(CommandError::into_message)?;
    let sent = send(
        &p.repo_path,
        &from_peer,
        &recipient,
        &body,
        RESULT_KIND,
        &handoff::thread_key(&p.handoff_id),
        None,
        answered.reply_id.as_deref(),
    )
    .inspect_err(|_| statements::forget_unsent(&p.repo_path, &made))?;
    statements::record_made(&p.repo_path, &made);
    // The record follows the result row; a record that cannot be written is reported, never
    // allowed to undo a row that is already on the bus.
    let recorded = agent_bus::record_handoff_result(
        &p.repo_path,
        &who,
        &p.handoff_id,
        handoff_status_of(status),
        Some(&envelope.summary),
        envelope.head_oid.as_deref(),
        agent_bus::ResultCheck {
            verified,
            commits_ahead,
        },
    );
    // Recording an ended handoff released its snapshot ref (`agent_bus::record_handoff_result`
    // owns that for every way a handoff ends); a blocked one keeps it and may resume.
    let mut out = sent;
    out["ok"] = json!(true);
    out["repo_path"] = json!(p.repo_path);
    out["handoff_id"] = json!(p.handoff_id);
    out["commits_ahead"] = json!(commits_ahead);
    out["verified"] = json!(verified);
    out["reasons"] = json!(reasons);
    if !made.is_empty() {
        statement_tools::add_tainted_among(
            &mut out,
            &p.repo_path,
            |s| made.iter().any(|own| own.id == s.id),
            "Statements of your result rest on one that was refuted",
        );
    }
    match recorded {
        Ok(Some(done)) => {
            out["handoff"] = serde_json::to_value(&done.handoff).map_err(|e| e.to_string())?;
            out["record_note"] = json!(done.note);
        }
        Ok(None) => {
            out["handoff"] = Value::Null;
            out["record_note"] = match agent_bus::handoff_status(&p.repo_path, &p.handoff_id) {
                Ok(Some(ended)) if ended == handoff_status_of(status) => json!(format!(
                    "the record made room for a newer handoff; the handoff counts as {}",
                    ended.as_str()
                )),
                Ok(Some(ended)) => json!(format!(
                    "the record made room for a newer handoff and its end stays {}; the reported {} was posted as a result row only",
                    ended.as_str(),
                    handoff_status_of(status).as_str()
                )),
                _ => json!("no handoff record exists for this id (a kickoff row)"),
            };
        }
        Err(error) => {
            out["handoff"] = Value::Null;
            out["record_note"] = json!(format!(
                "the record could not be updated: {}",
                error.into_message()
            ));
        }
    }
    out["envelope"] = serde_json::to_value(&envelope).map_err(|e| e.to_string())?;
    Ok(out)
}

/// The record status a result reports.
pub(crate) fn handoff_status_of(status: ResultStatus) -> HandoffStatus {
    match status {
        ResultStatus::Done => HandoffStatus::Completed,
        ResultStatus::Blocked => HandoffStatus::Blocked,
        ResultStatus::Failed => HandoffStatus::Failed,
        ResultStatus::Cancelled => HandoffStatus::Cancelled,
    }
}

/// The body `waylode_kickoff_agent` posts, and the base commit it carries. The envelope fields
/// and the keys older readers use (`claimed_files`, `worktree_path`, ...) live in one object; `files`
/// is left out because `claimed_files` already carries the same list. On an unborn branch there
/// is no commit to base a result on, so the body has no envelope and a warning says so.
pub(super) struct KickoffBody {
    pub body: String,
    pub base_oid: Option<String>,
    pub warnings: Vec<String>,
}

pub(super) struct KickoffParts<'a> {
    pub repo_path: &'a str,
    pub from_agent: &'a str,
    pub to_agent: &'a str,
    pub task_id: &'a str,
    pub provider: &'a str,
    pub branch: &'a str,
    pub worktree_path: Option<&'a str>,
    pub instructions: &'a str,
    pub claimed_files: &'a [String],
    pub claimed_symbols: &'a [String],
    pub handoff_id: &'a str,
}

/// The handoff id of a kickoff, which also names its thread and default branch: the slug of the
/// task's key, with a short hash of the key when the slug lost more than its case. `SEC_12` and
/// `SEC-12` are two tasks, and with one id the answer to the first would be checked against the
/// second, on a branch and in a worktree both share. Fits the 64 characters of a handoff id.
pub(super) fn kickoff_slug(task_id: &str) -> String {
    let key = task_id.trim();
    let slug = crate::tasks::file_tasks::slugify(key);
    if slug == key.to_ascii_lowercase() {
        return slug;
    }
    let kept: String = slug.chars().take(51).collect();
    format!(
        "{}-{}",
        kept.trim_end_matches('-'),
        agent_bus::identity::short_hash(key)
    )
}

/// What a spawned worker is told. Its session starts with an id of its own and knows none of the
/// names it was launched under, so the prompt carries them: with them it registers under the name
/// its delegator uses, finds the ask, and answers the right handoff.
///
/// A managed run takes the prompt as one follow-up of at most [`MAX_MESSAGE_BYTES`], so long
/// instructions are cut here: the ask has them whole.
///
/// [`MAX_MESSAGE_BYTES`]: crate::agent_mailbox::MAX_MESSAGE_BYTES
pub(super) fn kickoff_prompt(p: &KickoffParts<'_>, role: Option<&str>, job_id: &str) -> String {
    let named = [
        // A name that cannot be a callsign ("claude:worker", "Worker_1") can still be the id.
        Some(match agent_bus::identity::as_callsign(p.to_agent) {
            Some(callsign) => format!("callsign=\"{callsign}\""),
            None => format!("peer_id=\"{}\"", p.to_agent),
        }),
        role.map(|r| format!("role=\"{r}\"")),
        Some(format!("job_id=\"{job_id}\"")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ");
    let part = format!(
        "\n\nYour part in this work, as {from} set it up:\n\
         - You were kicked off as \"{name}\", job {job_id}. Before anything else call waylode_agent_register with {named}, so that messages to that name reach you. If the name is taken, register without it and say so in your result.\n\
         - The handoff id is {id} and its thread is {thread}. Read the ask with waylode_agent_inbox.\n\
         - Report the outcome with waylode_agent_result and handoff_id=\"{id}\"; for a question, use waylode_agent_send with to_peer=\"{from}\" and thread_key=\"{thread}\".",
        from = p.from_agent,
        name = p.to_agent,
        id = p.handoff_id,
        thread = handoff::thread_key(p.handoff_id),
    );
    let lead = format!("Delegated task {} on branch {}: ", p.task_id, p.branch);
    const CUT: &str = " [cut here; the ask has the instructions in full]";
    let room = crate::agent_mailbox::MAX_MESSAGE_BYTES.saturating_sub(lead.len() + part.len());
    let instructions = if p.instructions.len() <= room {
        p.instructions.to_string()
    } else {
        truncate_bytes(p.instructions, room.saturating_sub(CUT.len())) + CUT
    };
    lead + &instructions + &part
}

fn truncate_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

pub(super) fn kickoff_body(p: &KickoffParts<'_>) -> Result<KickoffBody, String> {
    let title = truncate_bytes(
        &format!(
            "Delegated Task {}: {} ({})",
            p.task_id, p.to_agent, p.provider
        ),
        200,
    );
    let base_oid = handoff::try_head_oid(Path::new(p.worktree_path.unwrap_or(p.repo_path)));
    let mut warnings = Vec::new();
    let mut body = match &base_oid {
        Some(base) => {
            let envelope = HandoffEnvelope {
                v: handoff::ENVELOPE_VERSION,
                handoff_id: p.handoff_id.to_string(),
                task_id: Some(p.task_id.to_string()),
                title: title.clone(),
                from_peer: p.from_agent.to_string(),
                to_peer: Some(p.to_agent.to_string()),
                repo_root: repo_root_of(p.repo_path),
                branch: Some(p.branch.to_string()),
                base_oid: base.clone(),
                work_ref: None,
                work_oid: None,
                files: Vec::new(),
                acceptance: Vec::new(),
                steps: vec![p.instructions.to_string()],
                notes: None,
                authority: None,
                statements: Vec::new(),
            };
            envelope.validate()?;
            serde_json::to_value(&envelope).map_err(|e| e.to_string())?
        }
        None => {
            warnings.push(
                "no commit yet: the handoff carries no base_oid, so a result cannot be verified against it"
                    .to_string(),
            );
            json!({
                "title": title,
                "task_id": p.task_id,
                "branch": p.branch,
                "steps": [p.instructions],
            })
        }
    };
    body["ask_type"] = json!("do");
    body["provider"] = json!(p.provider);
    body["worktree_path"] = json!(p.worktree_path);
    body["claimed_files"] = json!(p.claimed_files);
    body["claimed_symbols"] = json!(p.claimed_symbols);
    let body = body.to_string();
    handoff::check_body_fits(&body)?;
    Ok(KickoffBody {
        body,
        base_oid,
        warnings,
    })
}

/// Tells the agent that delegated a task that its worker moved the task. Returns `None` when no
/// open handoff names the task or the call changed nothing, and otherwise whether the notice was
/// posted: a failure to notify never fails the completion, and is reported rather than dropped.
pub(super) fn notify_delegator(
    repo_path: &str,
    task_ref: &str,
    moved: &Value,
    summary: Option<&str>,
) -> Option<Value> {
    if moved["outcome"] != "updated" {
        return None;
    }
    let held = moved["held_for_review"] == true;
    let board_status = moved["status"].as_str().unwrap_or_default();
    if board_status != "done" && board_status != "review" {
        return None;
    }
    let item_id = moved["item_id"].as_str().unwrap_or_default();
    let repository_id = moved["repository"]["id"].as_str().unwrap_or_default();
    let open = match handoff::open_handoffs(repo_path) {
        Ok(open) => open,
        Err(error) => return Some(json!({"notified": false, "error": error})),
    };
    // The delegator named the task in one form and the worker may name it in another: the filed
    // key, or the board id that key maps to.
    // A handoff with a record is what the record says. The rows on its thread can be anybody's.
    let records = match agent_bus::list_work_handoffs(repo_path, None, None) {
        Ok(records) => records,
        Err(error) => return Some(json!({"notified": false, "error": error.into_message()})),
    };
    let record_of = |o: &OpenHandoff| records.iter().find(|r| r.handoff_id == o.handoff_id());
    let ask = open.into_iter().rev().find(|o| {
        let task = match record_of(o) {
            Some(record) => record.task_id.clone(),
            None => o.task_id(),
        };
        task.is_some_and(|t| {
            t == task_ref || t == item_id || intake::item_id(repository_id, &t) == item_id
        })
    })?;
    let record = record_of(&ask);
    let failed = |error: String| {
        Some(json!({"notified": false, "error": error, "thread_key": ask.thread_key}))
    };
    let Some(worker) = record
        .map(|r| r.accepted_by.clone().unwrap_or_else(|| r.to_peer.clone()))
        .or_else(|| ask.ask.to_agent.clone())
    else {
        return failed("the handoff names no worker to report as".into());
    };
    let who = match a2a::require_actor(repo_path, &worker) {
        Ok(actor) => actor.on_handoff(),
        Err(error) => return failed(error),
    };
    let (delegator, base, work_dir, reply_id) = match record {
        Some(record) => (
            record.from_peer.clone(),
            record.base_commit.clone(),
            None,
            handoff::find_offer_row(repo_path, &record.handoff_id)
                .ok()
                .flatten()
                .and_then(|row| row.msg_id),
        ),
        None => (
            ask.ask.from_agent.clone(),
            handoff::base_oid_from_body(&ask.ask.body),
            ask.worktree_path(),
            Some(ask.reply_id()),
        ),
    };
    let work_dir = work_dir.unwrap_or_else(|| repo_path.to_string());
    let head = handoff::try_head_oid(Path::new(&work_dir));
    let mut evidence = Vec::new();
    let mut status = if board_status == "done" && !held {
        ResultStatus::Done
    } else {
        ResultStatus::Blocked
    };
    let mut headline = if board_status == "done" && !held {
        format!("Task {task_ref} is done on the board.")
    } else if held {
        format!(
            "Task {task_ref} is held for review, not done: {}",
            moved["verification"]
                .as_str()
                .unwrap_or("verification did not pass")
        )
    } else {
        format!("Task {task_ref} was handed to a person for review.")
    };
    let mut recorded_check = agent_bus::ResultCheck::default();
    if let (Some(head), Some(base)) = (&head, base) {
        match handoff::verify_descends(Path::new(&work_dir), &base, head) {
            Ok(check) if check.verified => {
                recorded_check = agent_bus::ResultCheck {
                    verified: true,
                    commits_ahead: check.commits_ahead,
                };
                evidence.extend(check.reasons);
            }
            Ok(check) => {
                if status == ResultStatus::Done {
                    status = ResultStatus::Blocked;
                    headline = format!(
                        "Task {task_ref} is done on the board, but its head does not check out: {}",
                        check.reasons.join("; ")
                    );
                }
            }
            Err(error) => evidence.push(error),
        }
    }
    if status == ResultStatus::Done && head.is_none() {
        return failed("a done result needs a head commit and the worktree has none".into());
    }
    let mut text = headline;
    if let Some(summary) = summary.map(str::trim).filter(|s| !s.is_empty()) {
        text = format!("{text}\n{summary}");
    }
    let envelope = ResultEnvelope {
        v: handoff::ENVELOPE_VERSION,
        handoff_id: ask.handoff_id(),
        status,
        head_oid: head,
        branch: ask.ask.branch.clone(),
        summary: truncate_bytes(&text, handoff::MAX_SUMMARY_BYTES),
        evidence,
        statements: Vec::new(),
    };
    if let Some(record) = record {
        let allowed = agent_bus::list_stored_peers(repo_path).and_then(|peers| {
            agent_bus::authorize_handoff_actor(record, &peers, &who, handoff_status_of(status))
        });
        if let Err(error) = allowed {
            return failed(error.into_message());
        }
    }
    let sent = envelope.to_body().and_then(|body| {
        send(
            repo_path,
            &worker,
            &delegator,
            &body,
            RESULT_KIND,
            &ask.thread_key,
            Some(&format!("res-{}", ask.ask.seq)),
            reply_id.as_deref(),
        )
    });
    if sent.is_ok() {
        // The record follows the result row, as it does for a result the worker reports itself.
        let _ = agent_bus::record_handoff_result(
            repo_path,
            &who,
            &ask.handoff_id(),
            handoff_status_of(status),
            Some(&envelope.summary),
            envelope.head_oid.as_deref(),
            recorded_check,
        );
    }
    match sent {
        Ok(delivery) => Some(json!({
            "notified": true,
            "thread_key": ask.thread_key,
            "to_peer": delegator,
            "status": status.as_str(),
            "delivery_outcome": delivery["delivery_outcome"],
        })),
        Err(error) => failed(error),
    }
}
