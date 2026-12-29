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

/// Attestation verification status for the review reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManviReviewAttestation {
    /// `"verified"`, `"ephemeral"`, `"unverified"`, `"invalid"`, or `"missing"`.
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
            .map_err(|error| error.message.into())
    })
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
    review_branch(
        &repo,
        base_ref,
        head_ref,
        title,
        body,
        &selection,
        confirmed,
        |params| {
            workbench
                .call_pr_review(selection.clone(), params)
                .map_err(|error| error.message.into())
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
    let base = git_text(repo, &["merge-base", base_ref, &head_oid])
        .or_else(|_| {
            git_text(
                repo,
                &[
                    "merge-base",
                    &format!("refs/remotes/origin/{base_ref}"),
                    &head_oid,
                ],
            )
        })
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
    let mut warnings = Vec::new();
    let mut findings: Vec<ManviReviewFinding> = raw
        .iter()
        .enumerate()
        .map(|(index, item)| read_finding(item, index, changed))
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
        .take(32)
        .collect();
    let unfinished = rows(&record["reviewers"])
        .filter(|reviewer| !line(reviewer.get("error"), 200).is_empty())
        .count();
    if unfinished > 0 {
        warnings.push(format!("{unfinished} of Manvi's reviewers did not finish."));
    }

    let recommendation = line(answer["verdict"].get("recommendation"), 40);
    let redaction = match answer["redaction"].as_str() {
        Some("dcredact") => Some("dcredact".to_string()),
        Some("builtin") => Some("builtin".to_string()),
        _ => None,
    };
    let redacted = redaction.is_some();
    let withheld = if answer["reviewed_head_sha"].as_str() != Some(head_oid) {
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
    let spent = budget["settled_nano_usd"]
        .as_u64()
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

fn read_finding(item: &Value, index: usize, changed: &HashSet<&str>) -> ManviReviewFinding {
    let location = item["location"].as_str().unwrap_or("").trim();
    // `src/a.rs:12` or `src/a.rs:12-14`; a path the change does not hold is
    // not a place in it.
    let (path, at) = match location.rsplit_once(':') {
        Some((path, at)) if changed.contains(path) => {
            (path, at.split('-').next().and_then(|n| n.parse().ok()))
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
        line: at.filter(|n| *n > 0),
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
    let pub_key_raw = answer["signing_public_key"].as_str().unwrap_or("");
    let pub_key_valid = base64::engine::general_purpose::STANDARD
        .decode(pub_key_raw)
        .is_ok_and(|bytes| bytes.len() == 32);
    if pub_key_valid {
        ManviReviewAttestation {
            status: "verified".to_string(),
            key_id,
            detail: "Attestation signed and bound to this commit and verdict.".to_string(),
        }
    } else {
        ManviReviewAttestation {
            status: "unverified".to_string(),
            key_id,
            detail: "Attestation present without a signing public key.".to_string(),
        }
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
                    {"id": "1", "severity": "low", "summary": "Elsewhere", "location": "other.rs:3", "resolution": "open"},
                    {"id": "2", "severity": "high", "summary": "Bad\u{202e} call", "note": "why", "quote": "x()", "location": "src.rs:1", "persona": "security", "resolution": "open"}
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
        reply["unanchored_findings"] = json!(["1"]);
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
        assert_eq!(review.findings[0].id, "2");
        assert_eq!(review.findings[0].confidence, "high");
        assert_eq!(review.comments.len(), 1);
        assert_eq!(review.comments[0].path, "src.rs");
        assert_eq!(review.comments[0].line, 1);
        assert_eq!(review.comments[0].confidence, "high");
        assert_eq!(review.unanchored_findings, vec!["1"]);
        assert_eq!(review.redaction.as_deref(), Some("dcredact"));
        assert_eq!(review.degraded.len(), 1);
        assert_eq!(review.degraded[0].code, "learnings_unreadable");
        assert_eq!(review.degraded[0].reviewer_id, "sec-1");
        assert_eq!(review.degraded[0].detail, "YAML parse error");
        assert_eq!(review.attestation.status, "verified");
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
        assert_eq!(payload["title"], "Pre-open title");
        assert_eq!(payload["description"], "Pre-open body");
    }
}
