//! The MCP side of agent handoffs: `waylode_agent_handoff`, `waylode_agent_result`, the kickoff
//! body, and the notice `waylode_complete_task` leaves for the agent that delegated the task.
//!
//! The envelope types, git work and thread rules live in [`crate::engine::handoff`]; this
//! module only checks trust, builds the arguments of `waylode_agent_send`, and calls its handler,
//! so mailbox deposit, hop accounting and wake are the ones every other peer message gets.

use super::{a2a, parse, AgentHandoffArgs, AgentResultArgs, AgentSendArgs};
use crate::engine::agent_bus;
use crate::engine::handoff::{
    self, HandoffEnvelope, OpenHandoff, ResultEnvelope, ResultStatus, HANDOFF_KIND, RESULT_KIND,
};
use crate::ipc_error::CommandError;
use crate::workbench::intake;
use serde_json::{json, Value};
use std::path::Path;

fn gate(repo_path: &str, from_peer: &str) -> Result<(), String> {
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

pub(super) fn handle_agent_handoff(a: AgentHandoffArgs) -> Result<Value, String> {
    gate(&a.repo_path, &a.from_peer)?;
    let acceptance = a.acceptance.clone().unwrap_or_default();
    if acceptance.iter().all(|c| c.trim().is_empty()) {
        return Err(
            "acceptance is required: give at least one criterion the receiver can check".into(),
        );
    }
    let repo = Path::new(&a.repo_path);
    let handoff_id = a.handoff_id.clone().unwrap_or_else(handoff::new_handoff_id);
    handoff::validate_handoff_id(&handoff_id)?;
    let base_oid = handoff::head_oid(repo)?;
    // Snapshots nobody answered for two weeks are abandoned; sweeping here needs no thread.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let _ = handoff::sweep_stale_work_refs(repo, now, handoff::WORK_REF_MAX_AGE_SECS);
    let include = a.include_uncommitted.unwrap_or(false);
    let work_ref = handoff::work_ref_name(&handoff_id);

    let mut envelope = HandoffEnvelope {
        v: handoff::ENVELOPE_VERSION,
        handoff_id: handoff_id.clone(),
        task_id: a.task_id.clone(),
        title: a.title.clone(),
        from_peer: a.from_peer.clone(),
        to_peer: Some(a.to_peer.clone()),
        repo_root: repo_root_of(&a.repo_path),
        branch: a.branch.clone(),
        base_oid: base_oid.clone(),
        work_ref: include.then(|| work_ref.clone()),
        work_oid: include.then(|| base_oid.clone()),
        files: a.files.clone().unwrap_or_default(),
        acceptance,
        steps: a.steps.clone().unwrap_or_default(),
        notes: a.notes.clone(),
    };
    // Validated and sized with a stand-in work_oid, before any snapshot or ref exists.
    envelope.to_body()?;

    let snapshot = if include {
        crate::harness::guard_command(&a.repo_path, &["git", "update-ref", &work_ref, &base_oid])?;
        let snap = handoff::snapshot_work(
            repo,
            &handoff_id,
            &envelope.files,
            a.force_ignored.unwrap_or(false),
        )?;
        envelope.base_oid = snap.base_oid.clone();
        envelope.work_ref = Some(snap.work_ref.clone());
        envelope.work_oid = Some(snap.work_oid.clone());
        Some(snap)
    } else {
        None
    };
    let posted = envelope
        .to_body()
        .and_then(|body| {
            send(
                &a.repo_path,
                &a.from_peer,
                &a.to_peer,
                &body,
                HANDOFF_KIND,
                &handoff::thread_key(&handoff_id),
                Some(&handoff_id),
                None,
            )
        })
        .inspect_err(|_| {
            if snapshot.is_some() {
                handoff::drop_work_ref(repo, &handoff_id);
            }
        })?;

    let mut out = posted;
    out["handoff_id"] = json!(handoff_id);
    out["thread_key"] = json!(handoff::thread_key(&handoff_id));
    out["base_oid"] = json!(envelope.base_oid);
    out["work_ref"] = json!(envelope.work_ref);
    out["work_oid"] = json!(envelope.work_oid);
    out["envelope"] = serde_json::to_value(&envelope).map_err(|e| e.to_string())?;
    Ok(out)
}

pub(super) fn handle_agent_result(a: AgentResultArgs) -> Result<Value, String> {
    gate(&a.repo_path, &a.from_peer)?;
    handoff::validate_handoff_id(&a.handoff_id)?;
    let status = ResultStatus::parse(&a.status)?;
    let envelope = ResultEnvelope {
        v: handoff::ENVELOPE_VERSION,
        handoff_id: a.handoff_id.clone(),
        status,
        head_oid: a.head_oid.clone(),
        branch: a.branch.clone(),
        summary: a.summary.clone(),
        evidence: a.evidence.clone().unwrap_or_default(),
    };
    envelope.to_body()?;

    let ask = handoff::find_handoff_message(&a.repo_path, &a.handoff_id)?.ok_or_else(|| {
        format!(
            "no handoff {} is on the bus (it may have been evicted); a result needs the handoff it answers",
            a.handoff_id
        )
    })?;
    // Who may answer comes from the stored row (from_peer is self-asserted on this bus).
    let recipient = handoff::authorize_result(&ask, &a.from_peer, status)?;
    let repo = Path::new(&a.repo_path);
    // The base is read from the stored handoff row, never from the result.
    let base = handoff::base_oid_from_body(&ask.body);
    let shared_work = handoff::had_work_ref(&ask.body);
    let (verified, reasons, commits_ahead) = match (&envelope.head_oid, &base) {
        (Some(head), Some(base)) => {
            let check = handoff::verify_descends(repo, base, head)?;
            let mut reasons = check.reasons.clone();
            let mut verified = check.verified;
            if status == ResultStatus::Done {
                if let Err(reason) = handoff::done_gate(
                    &check,
                    shared_work,
                    envelope.evidence.iter().any(|e| !e.trim().is_empty()),
                ) {
                    return Err(format!("done is refused: {reason}"));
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

    let opening = OpenHandoff {
        thread_key: handoff::thread_key(&a.handoff_id),
        ask: ask.clone(),
    };
    let sent = send(
        &a.repo_path,
        &a.from_peer,
        &recipient,
        &envelope.to_body()?,
        RESULT_KIND,
        &opening.thread_key,
        None,
        Some(&opening.reply_id()),
    )?;
    // The result is recorded: a verified done or a cancellation ends the handoff, and its
    // snapshot ref has nothing left to keep. A blocked or failed one may be retried.
    if (status == ResultStatus::Done && verified) || status == ResultStatus::Cancelled {
        handoff::drop_work_ref(repo, &a.handoff_id);
    }
    let mut out = sent;
    out["handoff_id"] = json!(a.handoff_id);
    out["commits_ahead"] = json!(commits_ahead);
    out["verified"] = json!(verified);
    out["reasons"] = json!(reasons);
    out["envelope"] = serde_json::to_value(&envelope).map_err(|e| e.to_string())?;
    Ok(out)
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
    let ask = open.into_iter().rev().find(|o| {
        o.task_id().is_some_and(|t| {
            t == task_ref || t == item_id || intake::item_id(repository_id, &t) == item_id
        })
    })?;
    let failed = |error: String| {
        Some(json!({"notified": false, "error": error, "thread_key": ask.thread_key}))
    };
    let Some(worker) = ask.ask.to_agent.clone() else {
        return failed("the handoff names no worker to report as".into());
    };
    let work_dir = ask.worktree_path().unwrap_or_else(|| repo_path.to_string());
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
    if let (Some(head), Some(base)) = (&head, handoff::base_oid_from_body(&ask.ask.body)) {
        match handoff::verify_descends(Path::new(&work_dir), &base, head) {
            Ok(check) if check.verified => evidence.extend(check.reasons),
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
    };
    let sent = envelope.to_body().and_then(|body| {
        send(
            repo_path,
            &worker,
            &ask.ask.from_agent,
            &body,
            RESULT_KIND,
            &ask.thread_key,
            Some(&format!("res-{}", ask.ask.seq)),
            Some(&ask.reply_id()),
        )
    });
    match sent {
        Ok(delivery) => Some(json!({
            "notified": true,
            "thread_key": ask.thread_key,
            "to_peer": ask.ask.from_agent,
            "status": status.as_str(),
            "delivery_outcome": delivery["delivery_outcome"],
        })),
        Err(error) => failed(error),
    }
}
