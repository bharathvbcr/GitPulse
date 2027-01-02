// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Why a step failed, as the answer a caller gets, and the recording of replays.
//!
//! [`failure_analysis`] answers with these members and no others:
//!
//! - `ok`, `repo_path`;
//! - `available`: false when there is no ledger to look in, so the answer is no evidence that
//!   nothing failed;
//! - `note`: why there is nothing to show, that the step is not recorded as failed, or that its agent
//!   went on after it; else null;
//! - `ledger`: how current the record is, `{as_of, last_catch_up, last_catch_up_basis, stale,
//!   stale_reason}`. `stale` is also true when rows were written just now and the agents' transcripts
//!   were not read for a while;
//! - `failure`: `{step, at, session_id, subagent_id, label, outcome, error_class, never_ran,
//!   passed_since, inputs}` or null; `never_ran` is a campaign step that another one stopped, of which
//!   there is nothing to replay; `passed_since` counts the later commands and edits of the same agent
//!   that passed, and is null when that was not counted;
//! - `suspects`: best first, each `{category, step, at, session_id, label, confidence, status,
//!   evidence, evidence_total, swap}`, and `suspects_total`;
//! - `first_divergence`: `{step, at, session_id, label, reason}` or null;
//! - `gaps`: what was not seen, and `gaps_total`;
//! - `trials`: `{category, step, change, baseline, p_value, verdict, needed}`, the recorded replays;
//! - `truncated`: whether a list or a read was cut.
//!
//! `step` is a link, such as `event:01J...` or `statement:s-1`, and is what [`record_replay`] takes.

use super::analyze::{
    analyze, suspected_steps, Category, ErrorClass, Outcome, Step, MAX_GAPS, MAX_SUSPECTS,
};
use super::collect::{collect, Collected, Target};
use super::links::{self, Link};
use super::trials::{self, is_label, Summary, Trial, Verdict};
use crate::campaigns::FailureStage;
use crate::engine::git_cli::{validate_repo, validate_repo_git_safe};
use crate::ipc_error::CommandError;
use crate::ledger::{self, ActorKind, Draft};
use serde_json::{json, Value};

pub use super::collect::Selectors;

/// One replay, as its caller reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewTrial {
    /// `failure.step` of the analysis, or the ulid of the failed event.
    pub failure: String,
    /// The category of the suspect whose input was changed or, for a baseline, that it is a
    /// control for.
    pub changed: String,
    /// The suspect's `step`, needed only when its category has more than one suspect.
    pub step: Option<String>,
    /// Whether nothing was changed.
    pub baseline: bool,
    pub passed: bool,
    /// The run's own name. Each run is recorded once.
    pub run: String,
    /// Who reports it. Kept as claimed.
    pub recorded_by: String,
}

/// Ranks what may have made the selected step, or the newest failure, fail. Reads only: it makes
/// neither a ledger nor a key.
pub fn failure_analysis(repo_path: &str, sel: Selectors) -> Result<Value, String> {
    let target = Target::of(sel)?;
    let repo = validate_repo_git_safe(repo_path).map_err(CommandError::into_message)?;
    let repo = repo.to_string_lossy();
    // Before the steps are read, so that the answer is never older than it says.
    let (ledger, unseen) = ledger_age(&repo);
    // A campaign writes its own record, which is as new as the campaign.
    let unseen = unseen.filter(|_| !matches!(target, Target::Campaign(..)));
    Ok(answer(&repo, collect(&repo, target)?, &ledger, unseen))
}

/// How current the ledger is, and what an answer from it may lack for that. Messages and handoffs are
/// written when they are sent and an agent's steps only when its transcript is read, so new rows
/// alone don't show that the steps are there.
fn ledger_age(repo: &str) -> (Value, Option<String>) {
    let fresh = crate::insights::ledger_freshness(repo);
    let read_at = fresh
        .last_catch_up
        .as_deref()
        .filter(|_| fresh.last_catch_up_basis == "catch_up_state");
    let is_recent = |at: &str| {
        ledger::ids::parse_event_time(at).is_some_and(|at| {
            ledger::ids::now_millis().saturating_sub(at) <= fresh.stale_after_secs * 1000
        })
    };
    let how = "open this repository in Waylode or run wayloded to read them";
    let unseen = match read_at {
        _ if !fresh.freshness_ok => Some(
            "how current the ledger is could not be read, so the newest steps may be missing"
                .to_string(),
        ),
        None => Some(format!(
            "no finished read of the agents' transcripts is recorded, so their steps may be missing; {how}"
        )),
        Some(at) if !is_recent(at) => Some(format!(
            "the agents' transcripts were last read into the ledger at {at}, so steps they took after that may be missing; {how}"
        )),
        Some(_) => None,
    };
    let stale_reason = if fresh.stale {
        fresh.stale_reason.as_str()
    } else {
        unseen.as_deref().unwrap_or_default()
    };
    let ledger = json!({
        "as_of": fresh.as_of,
        "last_catch_up": fresh.last_catch_up,
        "last_catch_up_basis": fresh.last_catch_up_basis,
        "stale": fresh.stale || unseen.is_some(),
        "stale_reason": stale_reason,
    });
    (ledger, unseen)
}

fn answer(repo: &str, collected: Collected, ledger: &Value, unseen: Option<String>) -> Value {
    let (trace, trials, cut, passed_since) = match collected {
        Collected::Nothing { available, note } => {
            // Without a ledger the note says it all.
            let gaps: Vec<String> = unseen.into_iter().filter(|_| available).collect();
            return json!({
                "ok": true,
                "repo_path": repo,
                "available": available,
                "note": note,
                "ledger": ledger,
                "failure": null,
                "suspects": [],
                "suspects_total": 0,
                "first_divergence": null,
                "gaps": gaps,
                "gaps_total": gaps.len(),
                "trials": [],
                "truncated": false,
            });
        }
        Collected::Failure {
            trace,
            trials,
            cut,
            passed_since,
            ..
        } => (trace, trials, cut, passed_since),
    };
    let mut analysis = analyze(&trace, &trials);
    if let Some(unseen) = unseen {
        // First, so that the limit of the list never takes it.
        analysis.gaps.insert(0, unseen);
        analysis.gaps.truncate(MAX_GAPS);
        analysis.gaps_total += 1;
        analysis.truncated |= analysis.gaps.len() < analysis.gaps_total;
    }
    let cancelled = Some(ErrorClass::Stage(FailureStage::Cancelled));
    let note = match analysis
        .failure
        .as_ref()
        .map(|step| (step.outcome, step.error_class))
    {
        Some((Outcome::Failed, _)) => passed_since.filter(|passed| *passed > 0).map(|passed| {
            format!("this agent went on: {passed} later commands or edits of it passed")
        }),
        Some((Outcome::Ok, _)) => Some("this step is recorded as passed".to_string()),
        Some((Outcome::Unknown, class)) if class == cancelled => {
            Some("this step was cancelled, so it has no result".to_string())
        }
        Some((Outcome::Unknown, _)) => Some("no result is recorded for this step".to_string()),
        None => Some("the steps behind this failure could not be read".to_string()),
    };
    let failure = analysis.failure.as_ref().map(|step| {
        let mut shown = shown(step);
        shown["subagent_id"] = json!(step.subagent);
        shown["outcome"] = step.outcome.as_str().into();
        shown["error_class"] = json!(step.error_class.map(|class| class.as_str()));
        shown["never_ran"] = step.never_ran.into();
        shown["passed_since"] = json!(passed_since);
        shown["inputs"] = step.inputs.to_json();
        shown
    });
    let suspects: Vec<Value> = analysis
        .suspects
        .iter()
        .map(|suspect| {
            let mut shown = shown(&suspect.step);
            shown["category"] = suspect.category.as_str().into();
            shown["confidence"] = suspect.confidence.as_str().into();
            shown["status"] = suspect.status.as_str().into();
            shown["evidence"] = json!(suspect.evidence);
            shown["evidence_total"] = json!(suspect.evidence_total);
            shown["swap"] = suspect.swap.clone().into();
            shown
        })
        .collect();
    let first_divergence = analysis.first_divergence.as_ref().map(|(step, reason)| {
        let mut shown = shown(step);
        shown["reason"] = reason.clone().into();
        shown
    });
    json!({
        "ok": true,
        "repo_path": repo,
        "available": true,
        "note": note,
        "ledger": ledger,
        "failure": failure,
        "suspects": suspects,
        "suspects_total": analysis.suspects_total,
        "first_divergence": first_divergence,
        "gaps": analysis.gaps,
        "gaps_total": analysis.gaps_total,
        "trials": analysis.trials.iter().map(shown_trials).collect::<Vec<_>>(),
        "truncated": analysis.truncated || cut,
    })
}

fn shown(step: &Step) -> Value {
    json!({
        "step": step.id.to_string(),
        "at": ledger::ids::iso8601_utc(step.at_ms),
        "session_id": step.session,
        "label": step.label,
    })
}

fn shown_trials(summary: &Summary) -> Value {
    let (verdict, needed) = match summary.verdict {
        Verdict::Supported => ("supported", None),
        Verdict::Refuted => ("refuted", None),
        Verdict::Inconclusive {
            change_needed,
            baseline_needed,
        } => (
            "inconclusive",
            Some(json!({ "change": change_needed, "baseline": baseline_needed })),
        ),
    };
    json!({
        "category": summary.category.as_str(),
        "step": summary.step.as_ref().map(ToString::to_string),
        "change": { "passed": summary.change.passed, "runs": summary.change.runs },
        "baseline": { "passed": summary.baseline.passed, "runs": summary.baseline.runs },
        "p_value": summary.p_value,
        "verdict": verdict,
        "needed": needed,
    })
}

/// Records how one replay of a failure went, and answers with what the replays say so far, what was
/// not seen (`gaps`, `gaps_total`) and whether a list or a read was cut (`truncated`). One that could
/// not count is refused: a run that is recorded already or can't be told from such a one, and a
/// change that could be that of several suspects.
pub fn record_replay(repo_path: &str, t: NewTrial) -> Result<Value, String> {
    let changed = Category::parse(&t.changed)
        .ok_or_else(|| format!("changed {:?} is not a category of a suspect", t.changed))?;
    for (name, text) in [("run", &t.run), ("recorded_by", &t.recorded_by)] {
        if !is_label(text) {
            return Err(format!(
                "{name} must be one line of 1 to {} bytes",
                links::MAX_ID_BYTES
            ));
        }
    }
    let mut step = match t.step.as_deref() {
        None => None,
        Some(text) => Some(
            Link::parse(text)
                .ok_or_else(|| format!("step {text:?} is not the step of a suspect"))?,
        ),
    };
    let target = Target::parse(&t.failure)?;
    let repo = validate_repo(repo_path).map_err(CommandError::into_message)?;
    let repo = repo.to_string_lossy();
    let (trace, mut trials, trials_cut, cut) = match collect(&repo, target)? {
        Collected::Failure {
            trace,
            trials,
            trials_cut,
            cut,
            ..
        } => (trace, trials, trials_cut, cut),
        Collected::Nothing { note, .. } => return Err(note),
    };
    let failed = trace.steps.iter().find(|step| step.id == trace.failure);
    match failed.map(|step| step.outcome) {
        Some(Outcome::Ok) => {
            return Err(format!(
                "{} is recorded as passed, so there is no failure to replay",
                trace.failure
            ))
        }
        None => return Err(format!("{} could not be read", trace.failure)),
        Some(Outcome::Failed | Outcome::Unknown) => {}
    }
    if failed.is_some_and(|step| step.never_ran) {
        return Err(format!(
            "{} never ran, so there is nothing of it to replay; ask about the step that stopped it",
            trace.failure
        ));
    }
    if let Some(step) = &step {
        if !trace.steps.iter().any(|known| known.is(step)) {
            return Err(format!("{step} is not a step behind {}", trace.failure));
        }
    }
    if trials.iter().any(|known| known.run == t.run) {
        return Err(format!(
            "run {:?} is already recorded for this failure; each run counts once",
            t.run
        ));
    }
    if trials_cut {
        return Err(format!(
            "not every replay of {} could be read, so whether run {:?} is already recorded is not known; nothing was recorded",
            trace.failure, t.run
        ));
    }
    if !t.baseline && step.is_none() {
        let mut steps = suspected_steps(&trace, changed);
        if steps.len() == 1 {
            // Kept, since the suspects of a failure can change after this.
            step = steps.pop();
        } else if steps.len() > 1 {
            let shown: Vec<String> = steps
                .iter()
                .take(MAX_SUSPECTS)
                .map(ToString::to_string)
                .collect();
            let more = match steps.len() - shown.len() {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            return Err(format!(
                "{} suspects of {} are {}, so step has to name the one that was changed: {}{more}",
                steps.len(),
                trace.failure,
                changed.as_str(),
                shown.join(", ")
            ));
        }
    }

    let trial = Trial {
        at_ms: ledger::ids::now_millis(),
        run: t.run,
        changed,
        step,
        baseline: t.baseline,
        passed: t.passed,
        recorded_by: t.recorded_by,
    };
    let mut detail = trial.to_detail();
    links::attach(&mut detail, std::slice::from_ref(&trace.failure));
    let address = ledger::bindings::repository_address(&repo).map_err(|e| e.to_string())?;
    ledger::append(Draft {
        worktree_path: (address.worktree != address.anchor).then(|| address.worktree.clone()),
        repo_path: address.anchor,
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some(trial.recorded_by.clone()),
        action: trials::ACTION.to_string(),
        object: Some(trace.failure.to_string()),
        outcome: Some(if trial.passed {
            ledger::Outcome::Ok
        } else {
            ledger::Outcome::Failed
        }),
        detail_json: Some(detail.to_string()),
        ..Draft::default()
    })
    .map_err(|e| e.to_string())?;

    let recorded = trial.to_detail();
    trials.push(trial);
    let analysis = analyze(&trace, &trials);
    Ok(json!({
        "ok": true,
        "repo_path": repo,
        "failure": trace.failure.to_string(),
        "recorded": recorded,
        "trials": analysis.trials.iter().map(shown_trials).collect::<Vec<_>>(),
        "gaps": analysis.gaps,
        "gaps_total": analysis.gaps_total,
        "truncated": analysis.truncated || cut,
    }))
}

#[cfg(test)]
mod tests;
