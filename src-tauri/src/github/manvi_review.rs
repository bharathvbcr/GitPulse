// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A review of one pull request by Manvi (`work.review.pr`).
//!
//! The setting is off until a person turns it on, and every review is
//! confirmed with the model it goes to. Manvi reads the change from the local
//! checkout and builds its own prompts, so before a request that leaves this
//! machine everything it could quote is scanned for secrets here: the title,
//! the description, the whole patch, and the whole new content of each changed
//! file. What cannot be scanned is not sent.
//!
//! Manvi is asked not to run anything the pull request brings, nor to fix
//! anything. Its answer is advice: nothing here approves, comments or merges.
//! The attestation in it is not checked, because the key to check it with
//! arrives in the same reply.

use std::collections::HashSet;
use std::path::Path;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::PullRequestDetail;
use crate::ai::review::{block, line, AiReviewSeverity};
use crate::engine::git_cli::{git_captured, git_text, validate_repo};
use crate::engine::git_writer::is_full_oid;
use crate::harness::sidecar::ModelSelection;
use crate::ipc_error::CommandError;
use crate::leak_scan::staged::{changed_entries, scan_whole_change, ScanFailure};
use crate::leak_scan::Tally;

/// What Manvi is asked to stop at, for one review: $0.50.
const MAX_SPEND_NANO_USD: u64 = 500_000_000;
const LOOPBACK: &str = "loopback";
const MAX_FINDINGS: usize = 100;
const MAX_FILES_LISTED: usize = 200;
/// Reasons a review was weakened that are listed.
const MAX_DEGRADED: usize = 10;
const ATTESTATION_SCHEMA: &str = "manvi.pr_review_attestation/v1";
const EPHEMERAL_KEY_ID: &str = "manvi-pr-review-ephemeral";

/// The model a review goes to, or a Manvi thread runs on, as the person was shown
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManviReviewTarget {
    /// Manvi's name for where the model runs: `anthropic_api` or `loopback`.
    pub provider: String,
    pub model: String,
}

impl ManviReviewTarget {
    pub(crate) fn of(selection: &ModelSelection) -> Self {
        let (provider, model) = match selection {
            ModelSelection::Claude { model } => ("anthropic_api", model),
            ModelSelection::Local { model, .. } => (LOOPBACK, model),
        };
        Self {
            provider: provider.to_string(),
            model: model.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManviReviewFinding {
    pub id: String,
    pub severity: AiReviewSeverity,
    pub summary: String,
    pub note: String,
    pub quote: String,
    pub persona: String,
    pub confidence: String,
    /// A file the pull request changes, or empty when Manvi named none.
    pub path: String,
    pub line: Option<u32>,
    /// `line` counts lines of the file as it is at the commit shown here, and
    /// Manvi could confirm it there.
    pub line_at_head: bool,
}

/// One structured inline comment Manvi anchored to a changed diff line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManviReviewComment {
    pub path: String,
    pub line: u32,
    pub side: String,
    pub severity: AiReviewSeverity,
    pub persona: String,
    pub quote: String,
    pub category: String,
    pub confidence: String,
    pub body: String,
    pub source: String,
}

/// One degraded condition Manvi reported for the review run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManviReviewDegradation {
    pub code: String,
    pub reviewer_id: String,
    pub detail: String,
}

/// What the attestation in the reply says of itself. Its fields are compared
/// with the reply, but its signature is never checked: the key to check it with
/// arrives in the same reply. So no status here means "verified".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManviReviewAttestation {
    /// `"ephemeral"`, `"unverified"`, `"invalid"`, or `"missing"`.
    pub status: String,
    pub key_id: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManviReviewOmission {
    pub path: String,
    pub reason: String,
}

/// One review as Manvi reported it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ManviReview {
    pub number: u64,
    pub head_oid: String,
    pub target: ManviReviewTarget,
    /// `no_concerns_found`, `needs_review` or `changes_required`; `None` with
    /// `withheld` set when the answer does not support one.
    pub recommendation: Option<String>,
    pub withheld: Option<String>,
    pub summary: String,
    pub findings: Vec<ManviReviewFinding>,
    pub comments: Vec<ManviReviewComment>,
    pub unanchored_findings: Vec<String>,
    pub redaction: Option<String>,
    pub degraded: Vec<ManviReviewDegradation>,
    pub attestation: ManviReviewAttestation,
    pub files_reviewed: usize,
    pub files_omitted: Vec<ManviReviewOmission>,
    /// What Manvi says it spent; `None` when it could not price it.
    pub spent_usd: Option<f64>,
    pub warnings: Vec<String>,
}

pub(crate) fn review_pull_request(
    workbench: &crate::workbench::WorkbenchState,
    repo_path: &str,
    number: u64,
    head_oid: &str,
    consent: bool,
    confirmed: &ManviReviewTarget,
) -> Result<ManviReview, CommandError> {
    if crate::enterprise_policy::locks::active().is_locked("manvi_pr_review") {
        return Err(MANAGED_OFF.into());
    }
    require_consent(consent, crate::tool_config::manvi_pr_review())?;
    // Read once: the model compared with the confirmed one is the model the
    // worker is started for.
    let status = crate::harness::manvi_use::read();
    let Some(selection) = status.typed.clone() else {
        let why = if status.unsupported.is_empty() {
            status.detail
        } else {
            status.unsupported
        };
        return Err(format!("Manvi has no model this review can use. {why}").into());
    };
    let repo = validate_repo(repo_path)?;
    let remote = super::discover_named_github_remote(repo_path)?
        .ok_or("No GitHub remote configured")?
        .name;
    let detail = super::view_pull_request(repo_path, number)?;
    if detail.head_oid != head_oid {
        return Err("This pull request has a newer commit. Refresh it, then review again.".into());
    }
    review(&repo, &remote, &detail, &selection, confirmed, |params| {
        workbench
            .call_pr_review(selection.clone(), params)
            .map_err(|error| call_failure(&error, confirmed))
    })
}

/// What a person is told when Manvi's op failed. Giving up on the answer does
/// not stop Manvi, so a model that is paid for may still be used.
fn call_failure(
    error: &crate::workbench::WorkbenchError,
    target: &ManviReviewTarget,
) -> CommandError {
    if error.code != "timeout" {
        return error.message.clone().into();
    }
    if target.provider == LOOPBACK {
        "Manvi did not finish in time.".into()
    } else {
        "Manvi did not finish in time. The review may still have used credits.".into()
    }
}

/// Runs an opt-in pre-open Manvi review against a local `base..head` range
/// before a pull request is created. Enforces the same enterprise policy lock,
/// setting default, egress consent, model confirmation, and secret scan.
#[allow(clippy::too_many_arguments)]
pub(crate) fn review_local_branch(
    workbench: &crate::workbench::WorkbenchState,
    repo_path: &str,
    base_ref: &str,
    head_ref: &str,
    title: &str,
    body: &str,
    consent: bool,
    confirmed: &ManviReviewTarget,
) -> Result<ManviReview, CommandError> {
    if crate::enterprise_policy::locks::active().is_locked("manvi_pr_review") {
        return Err(MANAGED_OFF.into());
    }
    require_consent(consent, crate::tool_config::manvi_pr_review())?;
    let status = crate::harness::manvi_use::read();
    let Some(selection) = status.typed.clone() else {
        let why = if status.unsupported.is_empty() {
            status.detail
        } else {
            status.unsupported
        };
        return Err(format!("Manvi has no model this review can use. {why}").into());
    };
    let repo = validate_repo(repo_path)?;
    let remote = super::find_named_github_remote(&repo)?
        .map_or_else(|| "origin".to_string(), |remote| remote.name);
    review_branch(
        &repo,
        &remote,
        base_ref,
        head_ref,
        title,
        body,
        &selection,
        confirmed,
        |params| {
            workbench
                .call_pr_review(selection.clone(), params)
                .map_err(|error| call_failure(&error, confirmed))
        },
    )
}

fn valid_ref_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && !name.chars().any(char::is_whitespace)
}

#[allow(clippy::too_many_arguments)]
fn review_branch(
    repo: &Path,
    remote: &str,
    base_ref: &str,
    head_ref: &str,
    title: &str,
    body: &str,
    selection: &ModelSelection,
    confirmed: &ManviReviewTarget,
    call: impl FnOnce(Value) -> Result<Value, CommandError>,
) -> Result<ManviReview, CommandError> {
    let base_ref = base_ref.trim();
    let head_ref = head_ref.trim();
    if !valid_ref_name(base_ref) || !valid_ref_name(head_ref) {
        return Err("Pick valid base and head branches before reviewing.".into());
    }
    let target = ManviReviewTarget::of(selection);
    if target != *confirmed {
        return Err(
            "Manvi's model changed since you confirmed where this goes. Nothing was sent. Try again."
                .into(),
        );
    }
    let head_oid = git_text(
        repo,
        &["rev-parse", "--verify", &format!("{head_ref}^{{commit}}")],
    )
    .map_err(|error| {
        CommandError::from(format!(
            "Couldn't resolve branch {head_ref}. ({})",
            error.message()
        ))
    })?
    .trim()
    .to_string();
    // The base as the remote has it, as a pull request would be compared. A local
    // branch of that name can be behind it, and then commits that are already
    // merged would be sent too.
    let tracked = format!("refs/remotes/{remote}/{base_ref}");
    let base = git_text(repo, &["merge-base", &tracked, &head_oid])
        .or_else(|_| git_text(repo, &["merge-base", base_ref, &head_oid]))
        .map_err(|error| {
            CommandError::from(format!(
                "Couldn't find where {head_ref} leaves {base_ref}. ({})",
                error.message()
            ))
        })?
        .trim()
        .to_string();
    let range = format!("{base}..{head_oid}");
    let unscanned = |why: String| -> CommandError {
        format!("Couldn't check this branch for secrets, so nothing was sent: {why}.").into()
    };
    let entries = changed_entries(repo, &range).map_err(|ScanFailure(why)| unscanned(why))?;
    if entries.is_empty() {
        return Err("This branch changes nothing relative to its base.".into());
    }
    if target.provider != LOOPBACK {
        let mut tally = Tally::default();
        tally.scan_blob("the title", title.as_bytes());
        tally.scan_blob("the description", body.as_bytes());
        tally.scan_blob("the branch name", head_ref.as_bytes());
        scan_whole_change(repo, &range, &entries, &mut tally)
            .map_err(|ScanFailure(why)| unscanned(why))?;
        crate::ai::refuse_secrets(&tally, "Manvi's Claude model")?;
        if tally.skipped_total > 0 {
            let why = tally
                .skipped
                .first()
                .map_or("could not be read", |skip| skip.reason.describe());
            return Err(unscanned(format!(
                "{} changed files were not scanned ({why})",
                tally.skipped_total
            )));
        }
    }
    let payload = json!({
        "checkout_path": repo.to_string_lossy(),
        "base_sha": base,
        "head_sha": head_oid,
        "repository": "",
        "pull_number": 0,
        "title": title,
        "description": body,
        "budget_envelope": { "max_spend_nano_usd": MAX_SPEND_NANO_USD },
        "egress_consent": { "approved": true, "provider": target.provider },
        "run_affected_tests": false,
        "refresh_devmap_index": false,
        "disable_devmap": true,
        "disable_devcouncil": true,
        "disable_lappi": true,
    });
    let answer = call(payload)?;
    let changed: HashSet<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    read_answer_for(&answer, 0, &head_oid, target, &changed)
}

/// A policy can lock the setting to "off" only.
const MANAGED_OFF: &str =
    "Your organization's policy turns off pull request reviews by Manvi. Nothing was sent.";

fn require_consent(consent: bool, setting_on: bool) -> Result<(), CommandError> {
    if !setting_on {
        return Err(
            "Pull request reviews by Manvi are off. Turn them on in Settings > Agents.".into(),
        );
    }
    if !consent {
        return Err("Sending this pull request was not confirmed. Nothing was sent.".into());
    }
    Ok(())
}

/// Scans, sends and reads one review. `call` runs Manvi's op.
fn review(
    repo: &Path,
    remote: &str,
    detail: &PullRequestDetail,
    selection: &ModelSelection,
    confirmed: &ManviReviewTarget,
    call: impl FnOnce(Value) -> Result<Value, CommandError>,
) -> Result<ManviReview, CommandError> {
    let target = ManviReviewTarget::of(selection);
    if target != *confirmed {
        return Err(
            "Manvi's model changed since you confirmed where this goes. Nothing was sent. Try again."
                .into(),
        );
    }
    let base = merge_base(repo, remote, detail)?;
    let range = format!("{base}..{}", detail.head_oid);
    let unscanned = |why: String| -> CommandError {
        format!("Couldn't check this pull request for secrets, so nothing was sent: {why}.").into()
    };
    let entries = changed_entries(repo, &range).map_err(|ScanFailure(why)| unscanned(why))?;
    if entries.is_empty() {
        return Err("This pull request changes nothing.".into());
    }
    if target.provider != LOOPBACK {
        let mut tally = Tally::default();
        tally.scan_blob("the title", detail.title.as_bytes());
        tally.scan_blob("the description", detail.body.as_bytes());
        tally.scan_blob("the branch name", detail.head_ref.as_bytes());
        scan_whole_change(repo, &range, &entries, &mut tally)
            .map_err(|ScanFailure(why)| unscanned(why))?;
        crate::ai::refuse_secrets(&tally, "Manvi's Claude model")?;
        if tally.skipped_total > 0 {
            let why = tally
                .skipped
                .first()
                .map_or("could not be read", |skip| skip.reason.describe());
            return Err(unscanned(format!(
                "{} changed files were not scanned ({why})",
                tally.skipped_total
            )));
        }
    }
    let answer = call(params(repo, detail, &base, &target))?;
    let changed: HashSet<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    read_answer(&answer, detail, target, &changed)
}

/// The commit the pull request's own changes start at, from local objects.
fn merge_base(
    repo: &Path,
    remote: &str,
    detail: &PullRequestDetail,
) -> Result<String, CommandError> {
    let head = &detail.head_oid;
    let present = is_full_oid(head)
        && git_captured(repo, &["cat-file", "-e", &format!("{head}^{{commit}}")])
            .is_ok_and(|run| run.success);
    if !present {
        return Err(
            "Fetch this pull request first. Its newest commit is not on this computer.".into(),
        );
    }
    let tracked = format!("refs/remotes/{remote}/{}", detail.base_ref);
    let base = git_text(repo, &["merge-base", &tracked, head]).map_err(|error| {
        CommandError::from(format!(
            "Couldn't find where this pull request leaves {}. Fetch the remote first. ({})",
            detail.base_ref,
            error.message()
        ))
    })?;
    Ok(base.trim().to_string())
}

/// The request. What a pull request brings is never run or fixed, and no
/// other file is added to the prompts.
fn params(
    repo: &Path,
    detail: &PullRequestDetail,
    base: &str,
    target: &ManviReviewTarget,
) -> Value {
    json!({
        "checkout_path": repo.to_string_lossy(),
        "base_sha": base,
        "head_sha": detail.head_oid,
        "repository": detail.repository,
        "pull_number": detail.number,
        "title": detail.title,
        "description": detail.body,
        "budget_envelope": { "max_spend_nano_usd": MAX_SPEND_NANO_USD },
        "egress_consent": { "approved": true, "provider": target.provider },
        "run_affected_tests": false,
        "refresh_devmap_index": false,
        "disable_devmap": true,
        "disable_devcouncil": true,
        "disable_lappi": true,
    })
}

fn read_answer(
    answer: &Value,
    detail: &PullRequestDetail,
    target: ManviReviewTarget,
    changed: &HashSet<&str>,
) -> Result<ManviReview, CommandError> {
    read_answer_for(answer, detail.number, &detail.head_oid, target, changed)
}

fn read_answer_for(
    answer: &Value,
    number: u64,
    head_oid: &str,
    target: ManviReviewTarget,
    changed: &HashSet<&str>,
) -> Result<ManviReview, CommandError> {
    let summary = block(answer.get("summary"), 4_000);
    if answer["ok"] != true {
        return Err(format!("Manvi did not finish the review. {summary}").into());
    }
    let answered = &answer["provider"]["endpoint_class"];
    if answered
        .as_str()
        .is_some_and(|class| class != target.provider)
    {
        return Err(
            "Manvi answered from another provider than the one that was confirmed, so the answer was not used."
                .into(),
        );
    }
    let record = &answer["review_record"];
    let raw = match &record["findings"] {
        Value::Array(items) => items.as_slice(),
        Value::Null if record.is_object() => &[],
        _ => return Err("Couldn't read Manvi's answer.".into()),
    };
    let reviewed_here = answer["reviewed_head_sha"].as_str() == Some(head_oid);
    // The IDs of the findings Manvi couldn't place. They stay in the record,
    // and a line given with one is only the reviewer's guess.
    let unplaced: HashSet<&str> = rows(&answer["unanchored_findings"])
        .filter_map(finding_id)
        .collect();
    let mut warnings = Vec::new();
    let mut findings: Vec<ManviReviewFinding> = raw
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let guessed = finding_id(&item["id"]).is_some_and(|id| unplaced.contains(id));
            read_finding(
                item,
                index,
                changed,
                &answer["comments"],
                reviewed_here && !guessed,
            )
        })
        .filter(|finding| !finding.summary.is_empty())
        .collect();
    if findings.len() < raw.len() {
        warnings.push(format!(
            "{} findings couldn't be read and are not shown.",
            raw.len() - findings.len()
        ));
    }
    findings.sort_by_key(|finding| finding.severity);
    if findings.len() > MAX_FINDINGS {
        warnings.push(format!(
            "Manvi reported {} findings; the {MAX_FINDINGS} most severe are shown.",
            findings.len()
        ));
        findings.truncate(MAX_FINDINGS);
    }
    // The page lists and dismisses findings by ID, so no two may share one.
    let mut ids = HashSet::new();
    for finding in &mut findings {
        let given = finding.id.clone();
        let mut copy = 2;
        while !ids.insert(finding.id.clone()) {
            finding.id = format!("{given}-{copy}");
            copy += 1;
        }
    }
    let comments: Vec<ManviReviewComment> = rows(&answer["comments"])
        .filter_map(|item| read_comment(item, changed))
        .take(MAX_FINDINGS)
        .collect();
    let unanchored_findings: Vec<String> = rows(&answer["unanchored_findings"])
        .map(|item| line(Some(item), 120))
        .filter(|id| !id.is_empty())
        .take(MAX_FINDINGS)
        .collect();
    let degraded: Vec<ManviReviewDegradation> = rows(&answer["degraded"])
        .filter_map(read_degradation)
        .take(MAX_DEGRADED)
        .collect();
    let unfinished = rows(&record["reviewers"])
        .filter(|reviewer| !line(reviewer.get("error"), 200).is_empty())
        .count();
    if unfinished > 0 {
        warnings.push(format!("{unfinished} of Manvi's reviewers did not finish."));
    }
    warnings.extend(degraded_warnings(&answer["degraded"]));
    match answer["findings_over_cap"].as_u64().unwrap_or(0) {
        0 => {}
        1 => warnings.push("1 finding was over Manvi's own limit and may not be shown.".into()),
        n => warnings.push(format!(
            "{n} findings were over Manvi's own limit and may not be shown."
        )),
    }
    match answer["reviewers_at_cap"].as_u64().unwrap_or(0) {
        0 => {}
        1 => warnings.push("1 reviewer reached Manvi's limit and may have missed problems.".into()),
        n => warnings.push(format!(
            "{n} reviewers reached Manvi's limit and may have missed problems."
        )),
    }
    // One in the record is shown, or was counted above as unreadable or cut.
    let recorded: HashSet<&str> = raw
        .iter()
        .filter_map(|item| finding_id(&item["id"]))
        .collect();
    match unplaced.difference(&recorded).count() {
        0 => {}
        1 => warnings.push("1 finding that Manvi couldn't place on a line is not shown.".into()),
        n => warnings.push(format!(
            "{n} findings that Manvi couldn't place on a line are not shown."
        )),
    }

    let recommendation = line(answer["verdict"].get("recommendation"), 40);
    let redaction = match answer["redaction"].as_str() {
        Some("dcredact") => Some("dcredact".to_string()),
        Some("builtin") => Some("builtin".to_string()),
        _ => None,
    };
    let redacted = redaction.is_some();
    let withheld = if !reviewed_here {
        Some("Manvi reviewed another commit than the one shown here.")
    } else if target.provider != LOOPBACK && !redacted {
        Some("Manvi did not say that it removes secrets before it sends a change.")
    } else if !matches!(
        recommendation.as_str(),
        "no_concerns_found" | "needs_review" | "changes_required"
    ) {
        Some("Manvi gave no recommendation.")
    } else {
        None
    };

    let attestation = read_attestation(
        answer,
        head_oid,
        redaction.as_deref(),
        recommendation.as_str(),
    );

    let omitted: Vec<ManviReviewOmission> = rows(&answer["files_omitted"])
        .map(|row| ManviReviewOmission {
            path: line(row.get("path"), 1_024),
            reason: line(row.get("reason"), 40),
        })
        .chain(
            rows(&answer["files_skipped"]).map(|path| ManviReviewOmission {
                path: line(Some(path), 1_024),
                reason: "skipped".to_string(),
            }),
        )
        .collect();
    if omitted.len() > MAX_FILES_LISTED {
        warnings.push(format!(
            "{} files were left out; {MAX_FILES_LISTED} are listed.",
            omitted.len()
        ));
    }
    let budget = &answer["budget"];
    // `settled_nano_usd` adds up every review that shares a ledger; only an older
    // Manvi, which has no figure for this one alone, falls back to it.
    let spent = budget["review_nano_usd"]
        .as_u64()
        .or_else(|| budget["settled_nano_usd"].as_u64())
        .filter(|_| budget["unpriced"] != true);
    Ok(ManviReview {
        number,
        head_oid: head_oid.to_string(),
        target,
        recommendation: withheld.is_none().then_some(recommendation),
        withheld: withheld.map(str::to_string),
        summary,
        findings,
        comments,
        unanchored_findings,
        redaction,
        degraded,
        attestation,
        files_reviewed: rows(&answer["files_reviewed"]).count(),
        files_omitted: omitted.into_iter().take(MAX_FILES_LISTED).collect(),
        spent_usd: spent.map(crate::insights::spend::nano_to_usd),
        warnings,
    })
}

/// The entries of a list that may be missing or `null`.
fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// Whether Manvi's comment on this line is on the old side of the diff, whose
/// lines are numbered as before the change.
fn on_old_side(comments: &Value, path: &str, line: u32) -> bool {
    rows(comments).any(|comment| {
        comment["path"] == path
            && comment["line"] == line
            && comment["side"]
                .as_str()
                .is_some_and(|side| side.eq_ignore_ascii_case("left"))
    })
}

/// What Manvi says made this review weaker, one sentence for each reason.
fn degraded_warnings(degraded: &Value) -> Vec<String> {
    let mut codes = HashSet::new();
    let mut warnings: Vec<String> = rows(degraded)
        .filter_map(|entry| {
            let code = line(entry.get("code"), 60);
            // Several reviewers can report the same one.
            if !codes.insert(code.clone()) {
                return None;
            }
            let what = match code.as_str() {
                "response_format_dropped" => {
                    "Manvi dropped the answer format it asks its model for, so findings may be missing or incomplete.".to_string()
                }
                "learnings_unreadable" => {
                    "Manvi couldn't read its notes from earlier reviews, so this one was made without them.".to_string()
                }
                "" => "Manvi reports that this review was weakened, without saying how.".to_string(),
                other => format!("Manvi reports that this review was weakened: {other}."),
            };
            let detail = line(entry.get("detail"), 200);
            Some(if detail.is_empty() {
                what
            } else {
                format!("{what} ({detail})")
            })
        })
        .collect();
    let more = warnings.len().saturating_sub(MAX_DEGRADED);
    if more > 0 {
        warnings.truncate(MAX_DEGRADED);
        warnings.push(format!("Manvi gave {more} more warnings like these."));
    }
    warnings
}

/// The ID Manvi gives a finding, such as `f-1`.
fn finding_id(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|id| !id.is_empty())
}

fn read_finding(
    item: &Value,
    index: usize,
    changed: &HashSet<&str>,
    comments: &Value,
    line_confirmed: bool,
) -> ManviReviewFinding {
    let location = item["location"].as_str().unwrap_or("").trim();
    // `src/a.rs:12` or `src/a.rs:12-14`; a path the change does not hold is
    // not a place in it.
    let (path, at) = match location.rsplit_once(':') {
        Some((path, at)) if changed.contains(path) => {
            let first = at.split('-').next().and_then(|n| n.parse().ok());
            (path, first.filter(|n: &u32| *n > 0))
        }
        _ if changed.contains(location) => (location, None),
        _ => ("", None),
    };
    let raw_id = line(item.get("id"), 120);
    let id = if raw_id.is_empty() {
        format!("finding-{}", index + 1)
    } else {
        raw_id
    };
    let confidence = line(item.get("confidence"), 32).to_ascii_lowercase();
    ManviReviewFinding {
        id,
        severity: AiReviewSeverity::read(item["severity"].as_str().unwrap_or("")),
        summary: line(item.get("summary"), 300),
        note: block(item.get("note"), 4_000),
        quote: block(item.get("quote"), 1_000),
        persona: line(item.get("persona"), 60),
        confidence,
        path: path.to_string(),
        line: at,
        line_at_head: line_confirmed && at.is_some_and(|line| !on_old_side(comments, path, line)),
    }
}

fn read_comment(item: &Value, changed: &HashSet<&str>) -> Option<ManviReviewComment> {
    let path = line(item.get("path"), 1_024);
    if path.is_empty() || !changed.contains(path.as_str()) {
        return None;
    }
    let line_num = item["line"].as_u64().and_then(|n| u32::try_from(n).ok())?;
    if line_num == 0 {
        return None;
    }
    let body = block(item.get("body"), 4_000);
    if body.is_empty() {
        return None;
    }
    Some(ManviReviewComment {
        path,
        line: line_num,
        side: line(item.get("side"), 16),
        severity: AiReviewSeverity::read(item["severity"].as_str().unwrap_or("")),
        persona: line(item.get("persona"), 60),
        quote: block(item.get("quote"), 1_000),
        category: line(item.get("category"), 80),
        confidence: line(item.get("confidence"), 32).to_ascii_lowercase(),
        body,
        source: line(item.get("source"), 32),
    })
}

fn read_degradation(item: &Value) -> Option<ManviReviewDegradation> {
    let code = line(item.get("code"), 80);
    if code.is_empty() {
        return None;
    }
    Some(ManviReviewDegradation {
        code,
        reviewer_id: line(item.get("reviewer_id"), 80),
        detail: block(item.get("detail"), 500),
    })
}

fn read_attestation(
    answer: &Value,
    head_oid: &str,
    redaction: Option<&str>,
    recommendation: &str,
) -> ManviReviewAttestation {
    let Some(att) = answer.get("attestation").and_then(Value::as_object) else {
        return ManviReviewAttestation {
            status: "missing".to_string(),
            key_id: String::new(),
            detail: "Manvi did not include an attestation.".to_string(),
        };
    };
    let key_id = line(att.get("key_id"), 120);
    let schema = line(att.get("schema"), 80);
    if schema != ATTESTATION_SCHEMA {
        return ManviReviewAttestation {
            status: "invalid".to_string(),
            key_id,
            detail: "Attestation schema did not match manvi.pr_review_attestation/v1.".to_string(),
        };
    }
    let sig_raw = att.get("signature").and_then(Value::as_str).unwrap_or("");
    let sig_valid = base64::engine::general_purpose::STANDARD
        .decode(sig_raw)
        .is_ok_and(|bytes| bytes.len() == 64);
    if !sig_valid || key_id.is_empty() {
        return ManviReviewAttestation {
            status: "invalid".to_string(),
            key_id,
            detail: "Attestation signature or key identifier is missing or malformed.".to_string(),
        };
    }
    if att.get("head_sha").and_then(Value::as_str) != Some(head_oid) {
        return ManviReviewAttestation {
            status: "invalid".to_string(),
            key_id,
            detail: "Attestation head commit does not match the reviewed commit.".to_string(),
        };
    }
    let record_sig = answer["review_record"]["signature"].as_str().unwrap_or("");
    let att_record_sig = att
        .get("record_signature")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !record_sig.is_empty() && att_record_sig != record_sig {
        return ManviReviewAttestation {
            status: "invalid".to_string(),
            key_id,
            detail: "Attestation does not match the review record signature.".to_string(),
        };
    }
    if let Some(att_redaction) = att.get("redaction").and_then(Value::as_str) {
        if !att_redaction.is_empty() && Some(att_redaction) != redaction {
            return ManviReviewAttestation {
                status: "invalid".to_string(),
                key_id,
                detail: "Attestation redaction mode does not match the review response."
                    .to_string(),
            };
        }
    }
    if let Some(att_rec) = att
        .get("verdict")
        .and_then(|v| v.get("recommendation"))
        .and_then(Value::as_str)
    {
        if !att_rec.is_empty() && !recommendation.is_empty() && att_rec != recommendation {
            return ManviReviewAttestation {
                status: "invalid".to_string(),
                key_id,
                detail: "Attestation verdict does not match the review verdict.".to_string(),
            };
        }
    }
    if key_id == EPHEMERAL_KEY_ID {
        return ManviReviewAttestation {
            status: "ephemeral".to_string(),
            key_id,
            detail: "Signed with an ephemeral local key (not pinned).".to_string(),
        };
    }
    ManviReviewAttestation {
        status: "unverified".to_string(),
        key_id,
        detail: "Names this commit and verdict, but Waylode does not check its signature."
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;
    use std::cell::RefCell;

    struct Pull {
        dir: tempfile::TempDir,
        detail: PullRequestDetail,
    }

    /// A pull request that changes `src.rs`, whose third line stays as it was.
    fn pull(kept: &str, added: &str) -> Pull {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git_in(root, &["init", "-q", "-b", "main"]);
        let filler = "x\n".repeat(40);
        let write = |text: String| std::fs::write(root.join("src.rs"), text).unwrap();
        write(format!("first\n{filler}{kept}\n"));
        git_in(root, &["add", "src.rs"]);
        git_in(root, &["commit", "-q", "-m", "base"]);
        git_in(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        write(format!("{added}\n{filler}{kept}\n"));
        git_in(root, &["commit", "-q", "-am", "change"]);
        let head = git_text(root, &["rev-parse", "HEAD"]).unwrap();
        let detail = PullRequestDetail {
            number: 7,
            title: "Fix it".into(),
            state: "OPEN".into(),
            url: String::new(),
            is_draft: false,
            author: "someone".into(),
            head_ref: "fix".into(),
            base_ref: "main".into(),
            head_oid: head.trim().into(),
            body: "Because.".into(),
            body_truncated: false,
            additions: 1,
            deletions: 1,
            changed_files: 1,
            mergeable: String::new(),
            merge_state: String::new(),
            review_decision: String::new(),
            ci_status: String::new(),
            is_cross_repository: false,
            head_owner: String::new(),
            checks: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            repository: "o/r".into(),
            auto_merge_enabled: false,
        };
        Pull { dir, detail }
    }

    fn claude() -> ModelSelection {
        ModelSelection::Claude { model: "m".into() }
    }

    fn local() -> ModelSelection {
        ModelSelection::Local {
            base_url: "http://127.0.0.1:8080/v1".into(),
            model: "m".into(),
        }
    }

    fn answer(pull: &Pull, provider: &str) -> Value {
        json!({
            "ok": true,
            "summary": "One problem.",
            "reviewed_head_sha": pull.detail.head_oid,
            "redaction": "dcredact",
            "provider": { "name": "p", "endpoint_class": provider },
            "verdict": { "recommendation": "changes_required", "decided_by": null },
            "review_record": {
                "findings": [
                    {"id": "f-1", "severity": "low", "summary": "Elsewhere", "location": "other.rs:3", "resolution": "open"},
                    {"id": "f-2", "severity": "high", "summary": "Bad\u{202e} call", "note": "why", "quote": "x()", "location": "src.rs:1", "persona": "security", "resolution": "open"}
                ],
                "reviewers": [{"id": "a", "model": "m", "persona": "p", "status": "failed", "error": "timed out"}]
            },
            "files_reviewed": ["src.rs"],
            "files_omitted": [{"path": "Cargo.lock", "reason": "lockfile"}],
            "files_skipped": null,
            "budget": { "settled_nano_usd": 120_000_000, "ceiling_nano_usd": 500_000_000 }
        })
    }

    /// Runs a review against a fake Manvi, and answers what it was sent.
    fn run(
        pull: &Pull,
        selection: &ModelSelection,
        reply: Value,
    ) -> (Result<ManviReview, CommandError>, Option<Value>) {
        let sent = RefCell::new(None);
        let result = review(
            pull.dir.path(),
            "origin",
            &pull.detail,
            selection,
            &ManviReviewTarget::of(selection),
            |params| {
                *sent.borrow_mut() = Some(params);
                Ok(reply)
            },
        );
        (result, sent.into_inner())
    }

    #[test]
    fn a_review_maps_the_answer_and_never_asks_to_run_or_fix_anything() {
        let pull = pull("last", "changed");
        let (result, sent) = run(&pull, &claude(), answer(&pull, "anthropic_api"));
        let review = result.expect("review");
        assert_eq!(review.recommendation.as_deref(), Some("changes_required"));
        assert_eq!(review.findings[0].summary, "Bad call");
        assert_eq!(review.findings[0].path, "src.rs");
        assert_eq!(review.findings[0].line, Some(1));
        assert_eq!(review.findings[1].path, "", "not a changed file");
        assert_eq!(review.files_omitted[0].reason, "lockfile");
        assert_eq!(review.spent_usd, Some(0.12));
        assert_eq!(review.warnings.len(), 1, "{:?}", review.warnings);

        let sent = sent.expect("sent");
        for (key, value) in [
            ("run_affected_tests", false),
            ("refresh_devmap_index", false),
            ("disable_devmap", true),
            ("disable_devcouncil", true),
            ("disable_lappi", true),
        ] {
            assert_eq!(sent[key], value, "{key}");
        }
        for key in ["auto_fix", "required_checks"] {
            assert!(sent.get(key).is_none(), "{key}");
        }
        assert_eq!(
            sent["egress_consent"],
            json!({"approved": true, "provider": "anthropic_api"})
        );
        assert_eq!(sent["budget_envelope"]["max_spend_nano_usd"], 500_000_000);
        assert_eq!(sent["head_sha"], pull.detail.head_oid);
    }

    #[test]
    fn a_weakened_review_says_so_in_plain_sentences() {
        let pull = pull("last", "changed");
        let warnings = |extra: Value| {
            let mut reply = answer(&pull, "anthropic_api");
            reply["review_record"]["reviewers"] = json!(null);
            for (key, value) in extra.as_object().unwrap() {
                reply[key] = value.clone();
            }
            run(&pull, &claude(), reply).0.expect("review").warnings
        };
        assert_eq!(
            warnings(json!({
                "degraded": [
                    {"code": "response_format_dropped", "reviewer_id": "a"},
                    {"code": "response_format_dropped", "reviewer_id": "b"},
                    {"code": "learnings_unreadable", "detail": "bad\u{202e} file\n"},
                    {"code": "new\u{202e}_code"},
                    {"code": 7},
                ],
                "findings_over_cap": 3,
                "reviewers_at_cap": 1,
                "unanchored_findings": ["f-2", "f-9", " "],
            })),
            [
                "Manvi dropped the answer format it asks its model for, so findings may be missing or incomplete.",
                "Manvi couldn't read its notes from earlier reviews, so this one was made without them. (bad file)",
                "Manvi reports that this review was weakened: new_code.",
                "Manvi reports that this review was weakened, without saying how.",
                "3 findings were over Manvi's own limit and may not be shown.",
                "1 reviewer reached Manvi's limit and may have missed problems.",
                "1 finding that Manvi couldn't place on a line is not shown.",
            ]
        );
        for nothing in [
            json!({}),
            json!({"degraded": null, "findings_over_cap": 0, "reviewers_at_cap": -1, "unanchored_findings": null}),
            json!({"unanchored_findings": ["f-1", "f-2"]}),
            json!({"unanchored_findings": "f-9"}),
            json!({"unanchored_findings": [7, null, {"id": "f-9"}]}),
        ] {
            assert_eq!(warnings(nothing), Vec::<String>::new());
        }
        // An ID given twice is one finding.
        assert_eq!(
            warnings(json!({"unanchored_findings": ["f-9", "f-9"]})),
            ["1 finding that Manvi couldn't place on a line is not shown."]
        );

        let many: Vec<Value> = (0..50)
            .map(|n| json!({"code": format!("{n}{}", "x".repeat(5_000)), "detail": "y".repeat(5_000)}))
            .collect();
        let bounded = warnings(json!({ "degraded": many }));
        assert_eq!(bounded.len(), MAX_DEGRADED + 1);
        assert_eq!(
            bounded[MAX_DEGRADED],
            "Manvi gave 40 more warnings like these."
        );
        assert!(bounded.iter().all(|text| text.chars().count() < 400));
    }

    /// Manvi keeps a finding it couldn't place in the record, with the line the
    /// reviewer gave, and lists its ID in `unanchored_findings`.
    #[test]
    fn an_unplaced_finding_is_shown_without_a_line_to_follow() {
        let pull = pull("last", "changed");
        let mut reply = answer(&pull, "anthropic_api");
        reply["review_record"] = json!({"findings": [
            {"id": "f-1", "severity": "high", "summary": "Guessed", "location": "src.rs:1"},
            {"id": "f-2", "severity": "low", "summary": "Placed", "location": "src.rs:1"},
        ]});
        reply["unanchored_findings"] = json!(["f-1"]);
        let review = run(&pull, &claude(), reply).0.expect("review");
        assert_eq!(review.warnings, Vec::<String>::new());
        let shown: Vec<_> = review
            .findings
            .iter()
            .map(|finding| (finding.summary.as_str(), finding.line, finding.line_at_head))
            .collect();
        assert_eq!(
            shown,
            [("Guessed", Some(1), false), ("Placed", Some(1), true)]
        );
    }

    #[test]
    fn an_unplaced_finding_that_was_unreadable_or_cut_is_counted_once() {
        let pull = pull("last", "changed");
        let warnings = |findings: Vec<Value>| {
            let mut reply = answer(&pull, "anthropic_api");
            reply["unanchored_findings"] = findings.iter().map(|f| f["id"].clone()).collect();
            reply["review_record"] = json!({ "findings": findings });
            run(&pull, &claude(), reply).0.expect("review").warnings
        };
        assert_eq!(
            warnings(vec![
                json!({"id": "f-1", "severity": "low", "summary": "Fine"}),
                json!({"id": "f-2", "severity": "low", "summary": " "}),
            ]),
            ["1 findings couldn't be read and are not shown."]
        );
        let many = (1..=MAX_FINDINGS + 1)
            .map(|n| json!({"id": format!("f-{n}"), "severity": "low", "summary": "Same"}))
            .collect();
        assert_eq!(
            warnings(many),
            ["Manvi reported 101 findings; the 100 most severe are shown."]
        );
    }

    #[test]
    fn a_line_is_at_the_head_only_when_it_is_of_the_commit_shown() {
        let pull = pull("last", "changed");
        let bad_call = |reply| run(&pull, &claude(), reply).0.expect("review").findings[0].clone();
        let reply = answer(&pull, "anthropic_api");
        assert!(bad_call(reply.clone()).line_at_head);

        let mut other = reply.clone();
        other["reviewed_head_sha"] = json!("b".repeat(40));
        assert!(!bad_call(other).line_at_head);

        // A line that was removed is numbered in the old file.
        for (side, at_head) in [("LEFT", false), ("RIGHT", true)] {
            let mut sided = reply.clone();
            sided["comments"] = json!([{"path": "src.rs", "line": 1, "side": side}]);
            assert_eq!(bad_call(sided).line_at_head, at_head, "{side}");
        }
    }

    #[test]
    fn a_review_that_timed_out_says_it_may_have_used_credits() {
        let error = |code: &str| crate::workbench::WorkbenchError {
            code: code.into(),
            message: "work.review.pr did not answer within 900s".into(),
        };
        let told = |code: &str, selection: &ModelSelection| {
            call_failure(&error(code), &ManviReviewTarget::of(selection))
                .message()
                .to_string()
        };
        assert_eq!(
            told("timeout", &claude()),
            "Manvi did not finish in time. The review may still have used credits."
        );
        // A model on this computer costs none.
        assert_eq!(told("timeout", &local()), "Manvi did not finish in time.");
        assert_eq!(told("unavailable", &claude()), error("x").message);
    }

    #[test]
    fn a_verdict_is_withheld_for_another_commit_or_without_redaction() {
        let pull = pull("last", "changed");
        let mut other = answer(&pull, "anthropic_api");
        other["reviewed_head_sha"] = json!("b".repeat(40));
        let mut bare = answer(&pull, "anthropic_api");
        bare.as_object_mut().unwrap().remove("redaction");
        for reply in [other, bare.clone()] {
            let review = run(&pull, &claude(), reply).0.expect("review");
            assert_eq!(review.recommendation, None);
            assert!(review.withheld.is_some());
        }
        // A model on this machine sends nothing out, so there is nothing to redact.
        bare["provider"]["endpoint_class"] = json!("loopback");
        let review = run(&pull, &local(), bare).0.expect("review");
        assert!(review.recommendation.is_some());
    }

    #[test]
    fn an_answer_that_is_not_a_finished_review_is_an_error() {
        let pull = pull("last", "changed");
        for reply in [
            json!({"ok": false, "summary": "budget"}),
            json!({"ok": true}),
            answer(&pull, "aws_bedrock"),
        ] {
            assert!(run(&pull, &claude(), reply).0.is_err());
        }
    }

    /// A GitHub token shape, assembled at run time so this file holds none.
    fn token() -> String {
        format!(
            "ghp_{}",
            concat!("aB3dE5gH7jK9mN1p", "Q3sT5vW7yZ9bC1dE3fG5")
        )
    }

    /// The unchanged line is outside every hunk: only the whole-file scan
    /// sees it, and Manvi may read the whole file.
    #[test]
    fn a_secret_in_the_change_the_file_or_the_text_is_never_sent() {
        let secret = token();
        let mut in_title = pull("last", "changed");
        in_title.detail.title = secret.clone();
        let mut in_body = pull("last", "changed");
        in_body.detail.body = secret.clone();
        for pull in [
            pull("last", &secret),
            pull(&secret, "changed"),
            in_title,
            in_body,
        ] {
            let (result, sent) = run(&pull, &claude(), answer(&pull, "anthropic_api"));
            assert!(sent.is_none(), "something was sent");
            let Err(error) = result else {
                panic!("a change holding a secret was reviewed");
            };
            assert!(error.kind() == crate::ipc_error::IpcErrorKind::SecretScanBlocked);
            assert!(!error.message().contains(&secret));
        }
        let kept = pull(&secret, "changed");
        assert!(run(&kept, &local(), answer(&kept, LOOPBACK)).1.is_some());
    }

    #[test]
    fn a_policy_that_locks_the_setting_off_refuses_before_anything_is_read() {
        use crate::enterprise_policy::{locks::with_policy, parse_policy, PolicyLoadOutcome};
        let lock = PolicyLoadOutcome::Loaded {
            policy: parse_policy(r#"{"locked_tool_config":{"manvi_pr_review":false}}"#).unwrap(),
            path: "/etc/waylode/policy.json".into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let state = crate::workbench::WorkbenchState::for_profile(&dir.path().join("p.sqlite"));
        let target = ManviReviewTarget::of(&claude());
        let refused = with_policy(&lock, || {
            review_pull_request(&state, "/nowhere", 7, "head", true, &target).unwrap_err()
        });
        assert_eq!(refused.message(), MANAGED_OFF);
    }

    #[test]
    fn nothing_is_sent_without_consent_or_to_another_model() {
        assert!(require_consent(false, true).is_err());
        assert!(require_consent(true, false).is_err());
        assert!(require_consent(true, true).is_ok());

        let pull = pull("last", "changed");
        let shown = ManviReviewTarget {
            provider: "anthropic_api".into(),
            model: "cheaper".into(),
        };
        let refused = review(
            pull.dir.path(),
            "origin",
            &pull.detail,
            &claude(),
            &shown,
            |_| panic!("called"),
        );
        assert!(refused.is_err());
    }

    #[test]
    fn a_pull_request_that_was_not_fetched_or_cannot_be_scanned_is_refused() {
        let mut missing = pull("last", "changed");
        missing.detail.head_oid = "b".repeat(40);
        let (result, sent) = run(&missing, &claude(), json!({}));
        let error = result.expect_err("refused");
        assert!(error.message().starts_with("Fetch this pull request first"));
        assert!(sent.is_none());

        // The changed file's object is gone, so its content cannot be read.
        let gone = pull("last", "changed");
        let blob = git_text(gone.dir.path(), &["rev-parse", "HEAD:src.rs"]).unwrap();
        let blob = blob.trim();
        let object = (gone.dir.path().join(".git/objects"))
            .join(blob.get(..2).unwrap())
            .join(blob.get(2..).unwrap());
        std::fs::remove_file(object).unwrap();
        let (result, sent) = run(&gone, &claude(), json!({}));
        assert!(result.is_err());
        assert!(sent.is_none());
    }

    #[test]
    fn manvi_fixture_matches_unanchored_ids_and_reads_review_nano_usd() {
        let pull = pull("last", "changed");
        let mut reply = answer(&pull, "anthropic_api");
        reply["review_record"] = json!({
            "findings": [
                {
                    "id": "f-1",
                    "severity": "high",
                    "summary": "Missing lock around cache write",
                    "location": "other.rs:12",
                    "persona": "security",
                    "resolution": "open"
                },
                {
                    "id": "f-2",
                    "severity": "low",
                    "summary": "Prefer saturating arithmetic",
                    "location": "src.rs:1",
                    "persona": "correctness",
                    "resolution": "open"
                }
            ],
            "reviewers": [
                {"id": "r-1", "model": "m", "persona": "security", "status": "completed"}
            ]
        });
        reply["unanchored_findings"] = json!(["f-1"]);
        reply["budget"] = json!({
            "review_nano_usd": 45_000_000,
            "settled_nano_usd": 320_000_000,
            "ceiling_nano_usd": 500_000_000
        });

        let review = run(&pull, &claude(), reply.clone()).0.expect("review");
        assert_eq!(review.warnings, Vec::<String>::new());
        assert_eq!(review.spent_usd, Some(0.045));

        // An unanchored finding ID that genuinely does not appear in findings still warns.
        let mut missing_id = reply.clone();
        missing_id["unanchored_findings"] = json!(["f-1", "f-99"]);
        let review = run(&pull, &claude(), missing_id).0.expect("review");
        assert_eq!(
            review.warnings,
            vec!["1 finding that Manvi couldn't place on a line is not shown."]
        );

        // Zero review_nano_usd (e.g. cached/zero-cost run) is valid and must not fall back.
        let mut zero_cost = reply.clone();
        zero_cost["budget"] = json!({
            "review_nano_usd": 0,
            "settled_nano_usd": 320_000_000,
            "ceiling_nano_usd": 500_000_000
        });
        let review = run(&pull, &claude(), zero_cost).0.expect("review");
        assert_eq!(review.spent_usd, Some(0.0));

        // Older Manvi builds without review_nano_usd fall back to settled_nano_usd.
        let mut legacy_budget = reply.clone();
        legacy_budget["budget"] = json!({
            "settled_nano_usd": 120_000_000,
            "ceiling_nano_usd": 500_000_000
        });
        let review = run(&pull, &claude(), legacy_budget).0.expect("review");
        assert_eq!(review.spent_usd, Some(0.12));

        // Unpriced reviews report no spend even when budget fields are present.
        let mut unpriced = reply;
        unpriced["budget"] = json!({
            "review_nano_usd": 0,
            "settled_nano_usd": 120_000_000,
            "unpriced": true
        });
        let review = run(&pull, &claude(), unpriced).0.expect("review");
        assert_eq!(review.spent_usd, None);
    }

    #[test]
    fn parses_comments_unanchored_confidence_redaction_degraded_and_attestation() {
        let pull = pull("last", "changed");
        let mut reply = answer(&pull, "anthropic_api");
        let pub_key_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [7u8; 32]);
        let sig_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [9u8; 64]);
        reply["signing_public_key"] = json!(pub_key_b64);
        reply["review_record"]["signature"] = json!("rec-sig-1");
        reply["review_record"]["findings"][1]["confidence"] = json!("HIGH");
        reply["comments"] = json!([
            {
                "path": "src.rs",
                "line": 1,
                "side": "RIGHT",
                "severity": "high",
                "persona": "security",
                "quote": "x()",
                "category": "auth",
                "confidence": "high",
                "body": "Empty token fallback",
                "source": ""
            },
            {
                "path": "other.rs",
                "line": 4,
                "severity": "low",
                "persona": "style",
                "body": "Ignored because file not in diff"
            }
        ]);
        reply["unanchored_findings"] = json!(["f-1"]);
        reply["degraded"] = json!([
            {
                "code": "learnings_unreadable",
                "reviewer_id": "sec-1",
                "detail": "YAML parse error"
            }
        ]);
        reply["attestation"] = json!({
            "schema": "manvi.pr_review_attestation/v1",
            "record_signature": "rec-sig-1",
            "head_sha": pull.detail.head_oid,
            "redaction": "dcredact",
            "verdict": { "recommendation": "changes_required" },
            "key_id": "manvi-prod-key-1",
            "signature": sig_b64
        });

        let review = run(&pull, &claude(), reply).0.expect("review");
        assert_eq!(review.findings[0].id, "f-2");
        assert_eq!(review.findings[0].confidence, "high");
        assert_eq!(review.comments.len(), 1);
        assert_eq!(review.comments[0].path, "src.rs");
        assert_eq!(review.comments[0].line, 1);
        assert_eq!(review.comments[0].confidence, "high");
        assert_eq!(review.unanchored_findings, vec!["f-1"]);
        assert_eq!(review.redaction.as_deref(), Some("dcredact"));
        assert_eq!(review.degraded.len(), 1);
        assert_eq!(review.degraded[0].code, "learnings_unreadable");
        assert_eq!(review.degraded[0].reviewer_id, "sec-1");
        assert_eq!(review.degraded[0].detail, "YAML parse error");
        // Neither the key nor the signature above is a real one.
        assert_eq!(review.attestation.status, "unverified");
        assert_eq!(review.attestation.key_id, "manvi-prod-key-1");
    }

    #[test]
    fn attestation_flags_ephemeral_missing_and_mismatch_states() {
        let pull = pull("last", "changed");
        let sig_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [9u8; 64]);

        let missing = run(&pull, &claude(), answer(&pull, "anthropic_api"))
            .0
            .expect("missing attestation");
        assert_eq!(missing.attestation.status, "missing");

        let mut ephemeral = answer(&pull, "anthropic_api");
        ephemeral["attestation"] = json!({
            "schema": "manvi.pr_review_attestation/v1",
            "record_signature": "",
            "head_sha": pull.detail.head_oid,
            "redaction": "dcredact",
            "verdict": { "recommendation": "changes_required" },
            "key_id": "manvi-pr-review-ephemeral",
            "signature": sig_b64
        });
        let eph = run(&pull, &claude(), ephemeral).0.expect("ephemeral");
        assert_eq!(eph.attestation.status, "ephemeral");

        let mut mismatch = answer(&pull, "anthropic_api");
        mismatch["attestation"] = json!({
            "schema": "manvi.pr_review_attestation/v1",
            "record_signature": "",
            "head_sha": "c".repeat(40),
            "redaction": "dcredact",
            "verdict": { "recommendation": "changes_required" },
            "key_id": "manvi-prod-key-1",
            "signature": sig_b64
        });
        let bad = run(&pull, &claude(), mismatch).0.expect("mismatch");
        assert_eq!(bad.attestation.status, "invalid");
    }

    #[test]
    fn pre_open_branch_review_scans_secrets_and_sends_local_range() {
        let pull = pull("last", "changed");
        let root = pull.dir.path();
        git_in(root, &["checkout", "-q", "-b", "feat/pre-open"]);
        let secret = token();
        let sent = RefCell::new(None);
        let blocked = review_branch(
            root,
            "origin",
            "main",
            "feat/pre-open",
            &secret,
            "body",
            &claude(),
            &ManviReviewTarget::of(&claude()),
            |params| {
                *sent.borrow_mut() = Some(params);
                Ok(answer(&pull, "anthropic_api"))
            },
        );
        assert!(sent.borrow().is_none(), "secret must block before sending");
        assert!(blocked.is_err());

        let clean = review_branch(
            root,
            "origin",
            "main",
            "feat/pre-open",
            "Pre-open title",
            "Pre-open body",
            &claude(),
            &ManviReviewTarget::of(&claude()),
            |params| {
                *sent.borrow_mut() = Some(params);
                Ok(answer(&pull, "anthropic_api"))
            },
        );
        let review = clean.expect("clean pre-open review");
        assert_eq!(review.number, 0);
        assert_eq!(review.head_oid, pull.detail.head_oid);
        let payload = sent.into_inner().expect("payload sent");
        assert_eq!(payload["pull_number"], 0);
        // Local `main` already holds the change; the remote's does not.
        let tracked = git_text(root, &["rev-parse", "refs/remotes/origin/main"]).unwrap();
        assert_eq!(payload["base_sha"], tracked.trim());
        assert_eq!(payload["title"], "Pre-open title");
        assert_eq!(payload["description"], "Pre-open body");
    }

    #[test]
    fn findings_that_share_an_id_or_have_none_are_told_apart() {
        let pull = pull("last", "changed");
        let mut reply = answer(&pull, "anthropic_api");
        reply["review_record"] = json!({"findings": [
            {"id": "f-1", "severity": "low", "summary": "One"},
            {"id": "f-1", "severity": "low", "summary": "Two"},
            {"id": "f-1-2", "severity": "low", "summary": "Three"},
            {"severity": "low", "summary": "Four"},
        ]});
        let review = run(&pull, &claude(), reply).0.expect("review");
        let ids: Vec<_> = review.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["f-1", "f-1-2", "f-1-2-2", "finding-4"]);
    }
}
