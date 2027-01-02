// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How a pull request, its checks and its merge state are said, and what its
//! branch rules still ask for.

use crate::wire::{
    PrBranchProtectionSummary, PrDraftSuggestion, PrPreflightReport, PullRequestCheckRun,
    PullRequestDetail, PullRequestInfo,
};

/// What a fact means. `Unknown` is its own tone, so nothing unread looks like a pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FactTone {
    #[default]
    Neutral,
    Ok,
    Warn,
    Danger,
    Unknown,
}

impl FactTone {
    pub fn widget(self) -> waylode_gpui_views::kit::widgets::Tone {
        use waylode_gpui_views::kit::widgets::Tone;
        match self {
            Self::Neutral => Tone::Neutral,
            Self::Ok => Tone::Ok,
            Self::Warn => Tone::Warn,
            Self::Danger => Tone::Danger,
            Self::Unknown => Tone::Muted,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub label: String,
    pub tone: FactTone,
}

fn fact(label: impl Into<String>, tone: FactTone) -> Fact {
    Fact {
        label: label.into(),
        tone,
    }
}

pub fn ci_fact(status: &str) -> Fact {
    match status.trim().to_lowercase().as_str() {
        "success" => fact("Checks passed", FactTone::Ok),
        "failure" => fact("Checks failing", FactTone::Danger),
        "pending" => fact("Checks running", FactTone::Warn),
        "none" => fact("No checks", FactTone::Neutral),
        _ => fact("Checks unknown", FactTone::Unknown),
    }
}

/// The counts, never shown as better than the status: GitHub counts only the
/// first hundred checks, and the red one can be past them.
pub fn checks_fact(pr: &PullRequestInfo) -> Fact {
    let ci = ci_fact(&pr.ci_status);
    let total = pr.checks_total.unwrap_or(0);
    if total == 0 {
        return ci;
    }
    let (passed, failed) = (pr.checks_passed.unwrap_or(0), pr.checks_failed.unwrap_or(0));
    let more = if pr.checks_truncated { "+" } else { "" };
    let label = format!("{passed}/{total}{more} checks");
    if failed > 0 {
        return fact(format!("{label} ({failed} failed)"), FactTone::Danger);
    }
    let counted = if pr.checks_pending.unwrap_or(0) > 0 {
        FactTone::Warn
    } else if passed == total {
        FactTone::Ok
    } else {
        ci.tone
    };
    let rank = |tone| match tone {
        FactTone::Ok => 0,
        FactTone::Neutral => 1,
        FactTone::Unknown => 2,
        FactTone::Warn => 3,
        FactTone::Danger => 4,
    };
    if rank(ci.tone) <= rank(counted) {
        return fact(label, counted);
    }
    let past = match ci.tone {
        FactTone::Danger => " (failing)",
        FactTone::Warn => " (running)",
        FactTone::Unknown => " (unknown)",
        _ => "",
    };
    fact(format!("{label}{past}"), ci.tone)
}

pub fn state_fact(state: &str, is_draft: bool) -> Fact {
    match state.trim().to_uppercase().as_str() {
        "OPEN" if is_draft => fact("Draft", FactTone::Neutral),
        "OPEN" => fact("Open", FactTone::Ok),
        "MERGED" => fact("Merged", FactTone::Neutral),
        "CLOSED" => fact("Closed", FactTone::Neutral),
        _ => fact("State unknown", FactTone::Unknown),
    }
}

pub fn review_fact(decision: &str, first_review_at: &str, is_draft: bool) -> Option<Fact> {
    Some(match decision.trim().to_uppercase().as_str() {
        "APPROVED" => fact("Approved", FactTone::Ok),
        "CHANGES_REQUESTED" => fact("Changes requested", FactTone::Danger),
        "REVIEW_REQUIRED" if is_draft => fact("Review required", FactTone::Neutral),
        "REVIEW_REQUIRED" => fact("Review required", FactTone::Warn),
        "" if first_review_at.is_empty() => return None,
        "" => fact("Reviewed", FactTone::Neutral),
        _ => fact("Review state unknown", FactTone::Unknown),
    })
}

pub fn merge_fact(mergeable: &str, merge_state: &str) -> Fact {
    if mergeable.trim().eq_ignore_ascii_case("CONFLICTING") {
        return fact("Has conflicts", FactTone::Danger);
    }
    match merge_state.trim().to_uppercase().as_str() {
        "CLEAN" | "HAS_HOOKS" => fact("Ready to merge", FactTone::Ok),
        "DIRTY" => fact("Has conflicts", FactTone::Danger),
        "BLOCKED" => fact("Merge blocked", FactTone::Warn),
        "BEHIND" => fact("Behind its base", FactTone::Warn),
        "UNSTABLE" => fact("Mergeable, checks not passing", FactTone::Warn),
        "DRAFT" => fact("Draft", FactTone::Neutral),
        _ => fact("Merge state unknown", FactTone::Unknown),
    }
}

/// An app's login without the prefix `gh` puts on it.
pub fn author_name(login: &str) -> &str {
    login.strip_prefix("app/").unwrap_or(login)
}

pub fn pull_request_line(pr: &PullRequestInfo) -> String {
    let what = if pr.is_draft {
        "Draft pull request"
    } else {
        "Pull request"
    };
    let mut parts = vec![
        format!("{what} #{}", pr.number),
        ci_fact(&pr.ci_status).label.to_lowercase(),
    ];
    if let Some(review) = review_fact(&pr.review_decision, &pr.first_review_at, pr.is_draft) {
        parts.push(review.label.to_lowercase());
    }
    parts.join(", ")
}

/// What filled the form, and how much of the history it read.
pub fn draft_notice(draft: &PrDraftSuggestion, by_model: bool) -> String {
    let count = if draft.truncated {
        format!("the newest {}", draft.commit_count)
    } else {
        draft.commit_count.to_string()
    };
    let commits = if draft.commit_count == 1 {
        "commit"
    } else {
        "commits"
    };
    if !by_model {
        return format!("Filled from {count} local {commits}.");
    }
    if !draft.fallback && draft.warnings.is_empty() {
        return format!(
            "Draft generated with {} from {count} {commits}.",
            draft.provider
        );
    }
    let why = if draft.warnings.is_empty() {
        "AI provider unavailable; filled from local commits instead.".to_string()
    } else {
        draft.warnings.join(" ")
    };
    if draft.truncated {
        format!("{why} Only {count} {commits} were read.")
    } else {
        why
    }
}

/// Checks that want a look, worst first, and those that passed.
pub fn arrange_checks(
    checks: &[PullRequestCheckRun],
) -> (Vec<PullRequestCheckRun>, Vec<PullRequestCheckRun>) {
    let (passing, mut attention): (Vec<_>, Vec<_>) = checks
        .iter()
        .cloned()
        .partition(|check| check.bucket == "pass");
    attention.sort_by_key(|check| match check.bucket.as_str() {
        "fail" => 0,
        "pending" => 1,
        _ => 2,
    });
    (attention, passing)
}

pub fn checks_summary(checks: &[PullRequestCheckRun]) -> String {
    let count = |bucket: &str| checks.iter().filter(|c| c.bucket == bucket).count();
    let (failing, running, passed) = (count("fail"), count("pending"), count("pass"));
    let other = checks.len() - failing - running - passed;
    [
        (failing, "failing"),
        (running, "running"),
        (other, "other"),
        (passed, "passed"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, word)| format!("{count} {word}"))
    .collect::<Vec<_>>()
    .join(", ")
}

/// Where the reviews could not be read, the decision is all there is to go by.
fn approvals_missing(decision: &str, rules: &PrBranchProtectionSummary) -> bool {
    (rules.available || decision != "APPROVED")
        && rules.approving_review_count < rules.required_approving_review_count.unwrap_or(0)
}

fn is_blocked_state(merge_state: &str) -> bool {
    matches!(merge_state, "BLOCKED" | "BEHIND" | "DIRTY")
}

pub fn branch_protection_blocks(
    merge_state: &str,
    decision: &str,
    rules: Option<&PrBranchProtectionSummary>,
) -> bool {
    let decision = decision.trim().to_uppercase();
    if is_blocked_state(&merge_state.trim().to_uppercase())
        || matches!(decision.as_str(), "REVIEW_REQUIRED" | "CHANGES_REQUESTED")
    {
        return true;
    }
    rules.is_some_and(|rules| {
        approvals_missing(&decision, rules)
            || (rules.requires_code_owner_reviews == Some(true)
                && rules.code_owner_approval_satisfied != Some(true))
            || (rules.requires_conversation_resolution == Some(true)
                && rules.unresolved_thread_count > 0)
    })
}

/// Whether the detail alone holds a merge back. The host's own gate is trusted
/// only for the state it judged.
pub fn detail_blocks_merge(
    mergeable: &str,
    merge_state: &str,
    decision: &str,
    preflight: Option<&PrPreflightReport>,
) -> bool {
    if mergeable.trim().eq_ignore_ascii_case("CONFLICTING") {
        return true;
    }
    let judged = preflight.is_some_and(|p| {
        p.merge_gate_passes == Some(true)
            && p.merge_state == merge_state
            && p.review_decision == decision
    });
    !judged && branch_protection_blocks(merge_state, decision, None)
}

pub fn preflight_blocks(preflight: &PrPreflightReport, head_oid: &str) -> bool {
    if !preflight.head_oid.is_empty() && preflight.head_oid != head_oid {
        return true;
    }
    if preflight.merge_gate_passes == Some(true) {
        return false;
    }
    preflight.verdict == "blocked"
        || preflight.mergeability.state == "conflict"
        || !preflight.failing_checks.is_empty()
        || preflight.ci_note.status == "failed"
        || branch_protection_blocks(
            &preflight.merge_state,
            &preflight.review_decision,
            preflight.branch_protection.as_ref(),
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectionItem {
    pub id: &'static str,
    pub label: &'static str,
    pub detail: String,
    pub tone: FactTone,
    pub blocking: bool,
}

/// The branch rules one by one, and a note when their details were not read.
pub fn protection_checklist(
    detail: &PullRequestDetail,
    preflight: Option<&PrPreflightReport>,
) -> (Vec<ProtectionItem>, Option<String>) {
    let rules = preflight.and_then(|p| p.branch_protection.as_ref());
    let pick = |from: fn(&PrPreflightReport) -> &String, or: &str| -> String {
        preflight
            .map(from)
            .filter(|text| !text.is_empty())
            .map_or(or, |text| text.as_str())
            .trim()
            .to_uppercase()
    };
    let merge_state = pick(|p| &p.merge_state, &detail.merge_state);
    let decision = pick(|p| &p.review_decision, &detail.review_decision);
    let ci = pick(|p| &p.ci_status, &detail.ci_status);
    let mut items = Vec::new();
    let mut add = |id, label, detail: String, tone, blocking| {
        items.push(ProtectionItem {
            id,
            label,
            detail,
            tone,
            blocking,
        });
    };

    const CHECKS: &str = "Required status checks";
    match rules.filter(|rules| !rules.required_checks.is_empty()) {
        Some(rules) => {
            let total = rules.required_checks.len();
            let unmet: Vec<&String> = rules
                .required_checks
                .iter()
                .filter(|name| {
                    !detail.checks.iter().any(|check| {
                        check.name == **name && matches!(check.bucket.as_str(), "pass" | "skipping")
                    })
                })
                .collect();
            if unmet.is_empty() {
                add(
                    "checks",
                    CHECKS,
                    format!("{total}/{total} passing"),
                    FactTone::Ok,
                    false,
                );
            } else {
                let named: Vec<&str> = unmet.iter().take(3).map(|name| name.as_str()).collect();
                let more = match unmet.len() {
                    n if n > 3 => format!(" (+{})", n - 3),
                    _ => String::new(),
                };
                let text = format!("Missing/failing: {}{more}", named.join(", "));
                add("checks", CHECKS, text, FactTone::Danger, true);
            }
        }
        None => {
            let (text, tone) = match ci.as_str() {
                "SUCCESS" => ("Passing", FactTone::Ok),
                "FAILURE" => ("Failing checks", FactTone::Danger),
                "PENDING" => ("Checks pending", FactTone::Warn),
                "NONE" => ("None configured", FactTone::Neutral),
                _ => ("Unknown", FactTone::Neutral),
            };
            add("checks", CHECKS, text.into(), tone, ci == "FAILURE");
        }
    }

    const APPROVALS: &str = "Required approvals";
    let required = rules
        .and_then(|r| r.required_approving_review_count)
        .filter(|n| *n > 0);
    if let (Some(rules), Some(required)) = (rules, required) {
        let have = rules.approving_review_count;
        let changes = decision == "CHANGES_REQUESTED";
        let met = !approvals_missing(&decision, rules) && !changes;
        let text = if changes {
            format!("Changes requested ({have}/{required} approved)")
        } else if met && have < required {
            "Approved".into()
        } else {
            format!("{have}/{required} approved")
        };
        let tone = if changes {
            FactTone::Danger
        } else if met {
            FactTone::Ok
        } else {
            FactTone::Warn
        };
        add("approvals", APPROVALS, text, tone, !met);
    } else {
        let (text, tone, blocking) = match decision.as_str() {
            "APPROVED" => ("Approved", FactTone::Ok, false),
            "CHANGES_REQUESTED" => ("Changes requested", FactTone::Danger, true),
            "REVIEW_REQUIRED" => ("Review required", FactTone::Warn, true),
            _ => ("No review required", FactTone::Neutral, false),
        };
        add("approvals", APPROVALS, text.into(), tone, blocking);
    }

    const OWNERS: &str = "CODEOWNERS approval";
    match rules.and_then(|r| r.requires_code_owner_reviews) {
        Some(true) if rules.and_then(|r| r.code_owner_approval_satisfied) == Some(true) => {
            add("codeowners", OWNERS, "Approved".into(), FactTone::Ok, false);
        }
        Some(true) => add(
            "codeowners",
            OWNERS,
            "Approval required".into(),
            FactTone::Warn,
            true,
        ),
        Some(false) => add(
            "codeowners",
            OWNERS,
            "Not required".into(),
            FactTone::Neutral,
            false,
        ),
        None => {
            let read = rules.is_some_and(|r| r.available);
            let text = if read { "No rule found" } else { "Not checked" };
            add("codeowners", OWNERS, text.into(), FactTone::Neutral, false);
        }
    }

    const THREADS: &str = "Unresolved review threads";
    match rules.filter(|r| r.available) {
        Some(rules) => {
            let required = rules.requires_conversation_resolution == Some(true);
            let count = rules.unresolved_thread_count;
            let text = if count == 0 {
                "All resolved".into()
            } else {
                let more = if rules.unresolved_threads_truncated {
                    "+"
                } else {
                    ""
                };
                let optional = if required { "" } else { ", not required" };
                format!("{count}{more} unresolved{optional}")
            };
            let tone = match (count, required) {
                (0, _) => FactTone::Ok,
                (_, true) => FactTone::Danger,
                (_, false) => FactTone::Warn,
            };
            add("threads", THREADS, text, tone, required && count > 0);
        }
        None => add(
            "threads",
            THREADS,
            "Not checked".into(),
            FactTone::Neutral,
            false,
        ),
    }

    if !merge_state.is_empty() {
        let text = match merge_state.as_str() {
            "CLEAN" | "HAS_HOOKS" => "Clean".into(),
            "BLOCKED" => "Blocked by branch rules".into(),
            "BEHIND" => "Behind base branch".into(),
            "DIRTY" => "Merge conflicts".into(),
            other => other.to_lowercase().replace('_', " "),
        };
        let blocked = is_blocked_state(&merge_state);
        let tone = if text == "Clean" {
            FactTone::Ok
        } else if blocked {
            FactTone::Danger
        } else {
            FactTone::Warn
        };
        add(
            "merge_state",
            "Branch protection state",
            text,
            tone,
            blocked,
        );
    }

    let held = matches!(merge_state.as_str(), "BLOCKED" | "BEHIND")
        || matches!(decision.as_str(), "REVIEW_REQUIRED" | "CHANGES_REQUESTED");
    let notice = match rules {
        Some(rules) if !rules.available => Some(rules.fallback_notice.clone().unwrap_or_else(|| {
            "Branch-protection ruleset details unavailable via GraphQL; falling back to merge state and review decision.".into()
        })),
        None if held => Some(
            "Branch-protection ruleset details unavailable; enforcing merge state and review decision.".into(),
        ),
        _ => None,
    };
    (items, notice)
}

/// The list saw a head this detail was not read at. The list's older head does
/// not count when the detail is the newer read.
pub fn new_commits_arrived(list_head: &str, shown_head: &str, list_at_read: &str) -> bool {
    !list_head.is_empty()
        && !shown_head.is_empty()
        && list_head != shown_head
        && list_head != list_at_read
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchHead {
    Same,
    Other,
    Unknown,
}

pub fn patch_head(patch: &str, shown: &str) -> PatchHead {
    if patch.is_empty() || shown.is_empty() {
        PatchHead::Unknown
    } else if patch == shown {
        PatchHead::Same
    } else {
        PatchHead::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, bucket: &str) -> PullRequestCheckRun {
        PullRequestCheckRun {
            name: name.into(),
            bucket: bucket.into(),
            ..Default::default()
        }
    }

    fn preflight() -> PrPreflightReport {
        PrPreflightReport {
            verdict: "ready".into(),
            head_oid: "aaa".into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_unrecognised_value_is_never_a_pass() {
        for odd in ["", "startup_failure"] {
            assert_eq!(ci_fact(odd).tone, FactTone::Unknown);
        }
        assert_eq!(merge_fact("UNKNOWN", "UNKNOWN").tone, FactTone::Unknown);
        assert_eq!(merge_fact("", "").tone, FactTone::Unknown);
        assert_eq!(state_fact("odd", false).tone, FactTone::Unknown);
        assert_eq!(
            review_fact("NEW_STATE", "", false).unwrap().tone,
            FactTone::Unknown
        );
    }

    #[test]
    fn checks_are_never_shown_as_better_than_the_status() {
        let with = |status: &str, edit: fn(&mut PullRequestInfo)| {
            let mut pr = PullRequestInfo {
                ci_status: status.into(),
                checks_passed: Some(100),
                checks_total: Some(100),
                checks_truncated: true,
                ..Default::default()
            };
            edit(&mut pr);
            let fact = checks_fact(&pr);
            (fact.label, fact.tone)
        };
        assert_eq!(
            with("failure", |_| ()),
            ("100/100+ checks (failing)".into(), FactTone::Danger)
        );
        assert_eq!(
            with("pending", |_| ()),
            ("100/100+ checks (running)".into(), FactTone::Warn)
        );
        assert_eq!(with("unknown", |_| ()).1, FactTone::Unknown);
        assert_eq!(
            with("success", |_| ()),
            ("100/100+ checks".into(), FactTone::Ok)
        );
        let failed = with("failure", |pr| {
            pr.checks_truncated = false;
            pr.checks_passed = Some(97);
            pr.checks_failed = Some(3);
        });
        assert_eq!(
            failed,
            ("97/100 checks (3 failed)".into(), FactTone::Danger)
        );
        let none = with("none", |pr| pr.checks_total = Some(0));
        assert_eq!(none, ("No checks".into(), FactTone::Neutral));
    }

    #[test]
    fn a_bare_review_is_neutral_and_a_conflict_comes_first() {
        let tone = |decision, draft| review_fact(decision, "", draft).unwrap().tone;
        assert_eq!(tone("CHANGES_REQUESTED", false), FactTone::Danger);
        assert_eq!(tone("APPROVED", false), FactTone::Ok);
        assert_eq!(tone("REVIEW_REQUIRED", false), FactTone::Warn);
        assert_eq!(tone("REVIEW_REQUIRED", true), FactTone::Neutral);
        assert_eq!(
            review_fact("", "2026-01-01T00:00:00Z", false)
                .unwrap()
                .label,
            "Reviewed"
        );
        assert!(review_fact("", "", false).is_none());
        assert_eq!(merge_fact("CONFLICTING", "CLEAN").tone, FactTone::Danger);
        assert_eq!(merge_fact("MERGEABLE", "DRAFT").tone, FactTone::Neutral);
        assert_eq!(state_fact("OPEN", true).label, "Draft");
        assert_eq!(author_name("app/renovate"), "renovate");
    }

    #[test]
    fn it_reads_as_one_line() {
        let mut pr = PullRequestInfo {
            number: 12,
            ci_status: "failure".into(),
            ..Default::default()
        };
        assert_eq!(pull_request_line(&pr), "Pull request #12, checks failing");
        pr.is_draft = true;
        pr.review_decision = "APPROVED".into();
        assert_eq!(
            pull_request_line(&pr),
            "Draft pull request #12, checks failing, approved"
        );
    }

    #[test]
    fn a_draft_says_how_much_it_read() {
        let draft = PrDraftSuggestion {
            commit_count: 50,
            truncated: true,
            provider: "qwen".into(),
            ..Default::default()
        };
        assert_eq!(
            draft_notice(&draft, false),
            "Filled from the newest 50 local commits."
        );
        assert_eq!(
            draft_notice(&draft, true),
            "Draft generated with qwen from the newest 50 commits."
        );
        let fell = PrDraftSuggestion {
            fallback: true,
            warnings: vec!["No model.".into()],
            ..draft
        };
        assert_eq!(
            draft_notice(&fell, true),
            "No model. Only the newest 50 commits were read."
        );
        let whole = PrDraftSuggestion {
            commit_count: 1,
            truncated: false,
            ..fell
        };
        assert_eq!(draft_notice(&whole, false), "Filled from 1 local commit.");
        assert_eq!(draft_notice(&whole, true), "No model.");
    }

    #[test]
    fn failing_checks_come_first_and_only_passes_are_folded() {
        let checks = [
            check("a", "pass"),
            check("b", "unknown"),
            check("c", "pending"),
            check("d", "fail"),
            check("e", "pass"),
        ];
        let (attention, passing) = arrange_checks(&checks);
        let names =
            |rows: &[PullRequestCheckRun]| rows.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&attention), ["d", "c", "b"]);
        assert_eq!(names(&passing), ["a", "e"]);
        assert_eq!(
            checks_summary(&checks),
            "1 failing, 1 running, 1 other, 2 passed"
        );
    }

    #[test]
    fn only_a_clean_report_for_this_head_passes() {
        assert!(!preflight_blocks(&preflight(), "aaa"));
        assert!(preflight_blocks(&preflight(), "bbb"));
        let blocked = |edit: fn(&mut PrPreflightReport)| {
            let mut report = preflight();
            edit(&mut report);
            preflight_blocks(&report, "aaa")
        };
        assert!(blocked(|r| r.verdict = "blocked".into()));
        assert!(blocked(|r| r.failing_checks = vec![check("a", "fail")]));
        assert!(blocked(|r| r.merge_state = "BEHIND".into()));
        assert!(blocked(|r| r.review_decision = "CHANGES_REQUESTED".into()));
        assert!(blocked(|r| r.branch_protection =
            Some(PrBranchProtectionSummary {
                available: true,
                requires_conversation_resolution: Some(true),
                unresolved_thread_count: 1,
                ..Default::default()
            })));
    }

    #[test]
    fn the_hosts_own_gate_is_trusted_for_what_it_judged() {
        let report = |passes| PrPreflightReport {
            verdict: "blocked".into(),
            merge_state: "BLOCKED".into(),
            review_decision: "REVIEW_REQUIRED".into(),
            merge_gate_passes: passes,
            ..preflight()
        };
        let detail = |p: Option<&PrPreflightReport>| {
            detail_blocks_merge("MERGEABLE", "BLOCKED", "REVIEW_REQUIRED", p)
        };
        let advisory = report(Some(true));
        assert!(!preflight_blocks(&advisory, "aaa") && !detail(Some(&advisory)));
        for strict in [report(Some(false)), report(None)] {
            assert!(preflight_blocks(&strict, "aaa") && detail(Some(&strict)));
        }
        assert!(detail(None));
        assert!(preflight_blocks(&advisory, "bbb"));
        let earlier = PrPreflightReport {
            merge_state: "CLEAN".into(),
            ..advisory.clone()
        };
        assert!(detail(Some(&earlier)));
        assert!(detail_blocks_merge(
            "CONFLICTING",
            "BLOCKED",
            "REVIEW_REQUIRED",
            Some(&advisory)
        ));
    }

    fn rules() -> PrBranchProtectionSummary {
        PrBranchProtectionSummary {
            available: true,
            required_checks: vec!["CI / test".into(), "lint".into()],
            required_approving_review_count: Some(2),
            approving_review_count: 1,
            requires_code_owner_reviews: Some(true),
            code_owner_approval_satisfied: Some(false),
            requires_conversation_resolution: Some(true),
            unresolved_thread_count: 1,
            ..Default::default()
        }
    }

    fn item(items: &[ProtectionItem], id: &str) -> ProtectionItem {
        items.iter().find(|item| item.id == id).unwrap().clone()
    }

    #[test]
    fn the_checklist_names_what_is_missing() {
        let detail = PullRequestDetail {
            merge_state: "BLOCKED".into(),
            review_decision: "REVIEW_REQUIRED".into(),
            ci_status: "success".into(),
            checks: vec![check("CI / test", "pass")],
            ..Default::default()
        };
        let report = PrPreflightReport {
            branch_protection: Some(rules()),
            ..preflight()
        };
        let (items, notice) = protection_checklist(&detail, Some(&report));
        assert!(notice.is_none());
        assert!(items.iter().all(|item| item.blocking));
        assert_eq!(item(&items, "checks").detail, "Missing/failing: lint");
        assert_eq!(item(&items, "approvals").detail, "1/2 approved");
        assert_eq!(item(&items, "threads").detail, "1 unresolved");
    }

    #[test]
    fn open_threads_block_only_where_they_must_be_resolved() {
        for (required, blocks) in [(Some(true), true), (Some(false), false), (None, false)] {
            let rules = PrBranchProtectionSummary {
                required_checks: vec!["lint".into()],
                approving_review_count: 2,
                code_owner_approval_satisfied: Some(true),
                requires_conversation_resolution: required,
                ..rules()
            };
            let detail = PullRequestDetail {
                merge_state: "CLEAN".into(),
                review_decision: "APPROVED".into(),
                checks: vec![check("lint", "skipping")],
                ..Default::default()
            };
            assert_eq!(
                branch_protection_blocks("CLEAN", "APPROVED", Some(&rules)),
                blocks
            );
            let report = PrPreflightReport {
                branch_protection: Some(rules),
                ..preflight()
            };
            let (items, _) = protection_checklist(&detail, Some(&report));
            assert_eq!(item(&items, "threads").blocking, blocks);
            assert!(!item(&items, "checks").blocking);
        }
    }

    #[test]
    fn rules_that_were_not_read_are_said_to_be() {
        let unread = PrBranchProtectionSummary {
            required_approving_review_count: Some(2),
            fallback_notice: Some("falling back to merge state and review decision".into()),
            ..Default::default()
        };
        let detail = PullRequestDetail {
            merge_state: "CLEAN".into(),
            review_decision: "APPROVED".into(),
            ..Default::default()
        };
        let report = PrPreflightReport {
            branch_protection: Some(unread),
            ..preflight()
        };
        let (items, notice) = protection_checklist(&detail, Some(&report));
        assert!(notice.unwrap().contains("falling back"));
        assert_eq!(item(&items, "threads").detail, "Not checked");
        assert_eq!(item(&items, "approvals").detail, "Approved");
        assert!(!item(&items, "approvals").blocking);
    }

    #[test]
    fn only_a_newer_head_is_announced() {
        assert!(new_commits_arrived("bbb", "aaa", "aaa"));
        assert!(!new_commits_arrived("aaa", "aaa", "aaa"));
        assert!(!new_commits_arrived("aaa", "bbb", "aaa"));
        assert!(!new_commits_arrived("", "aaa", ""));
        assert!(!new_commits_arrived("aaa", "", ""));
        assert_eq!(patch_head("aaa", "aaa"), PatchHead::Same);
        assert_eq!(patch_head("bbb", "aaa"), PatchHead::Other);
        assert_eq!(patch_head("", "aaa"), PatchHead::Unknown);
    }
}
