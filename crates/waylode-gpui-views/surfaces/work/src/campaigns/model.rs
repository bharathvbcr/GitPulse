// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rules of `campaigns/client.ts`.

use std::collections::{BTreeMap, HashMap, HashSet};

use waylode_gpui_views::kit::widgets::Tone;

use crate::text::{count, with_unseen_shown};
use crate::wire::*;

/// What a race or campaign can start, as the host accepts it.
pub const PROVIDERS: [&str; 2] = ["claude", "codex"];
pub const MIN_CANDIDATES: usize = 2;
pub const MAX_CANDIDATES: usize = 8;

/// Whether a candidate can be merged, and if not, why.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Promotion {
    pub can_promote: bool,
    /// Finished without passing CI: only an explicit yes merges it.
    pub can_override_ci: bool,
    pub reason: Option<String>,
}

pub fn promotion(row: &ComparisonRow) -> Promotion {
    let refuse = |can_override_ci, reason: &str| Promotion {
        can_promote: false,
        can_override_ci,
        reason: Some(reason.to_string()),
    };
    if let Some(why) = row.own_checks.as_deref().filter(|why| !why.is_empty()) {
        return refuse(false, why);
    }
    let ci_failed = "CI failed \u{2014} fix and re-verify, or use Override CI";
    match (row.status.as_str(), row.ci_passed) {
        ("completed", Some(true)) => Promotion {
            can_promote: true,
            ..Default::default()
        },
        ("completed" | "failed", Some(false)) => refuse(true, ci_failed),
        ("completed", None) => refuse(true, "Run Verify CI and pass checks before promoting"),
        ("provisioned", _) => refuse(false, "Candidate has not started running yet"),
        ("running", _) => refuse(false, "Wait for candidate run to finish before promoting"),
        ("verifying", _) => refuse(false, "CI verification is currently in progress"),
        // A run that failed has no CI verdict, so there is nothing to override.
        ("failed", _) => refuse(false, "Candidate run failed and cannot be promoted"),
        ("promoted", _) => refuse(false, "Candidate has already been promoted"),
        ("retired", _) => refuse(false, "Candidate worktree has been retired"),
        _ => refuse(false, "This version does not know the candidate's state"),
    }
}

/// What the checks came to. A pass of the affected tests alone warns: it says
/// nothing about the rest of the suite.
pub fn ci_chip(row: &ComparisonRow) -> (String, Tone) {
    if row.own_checks.as_deref().is_some_and(|why| !why.is_empty()) {
        return ("Not verified".into(), Tone::Warn);
    }
    match row.ci_passed {
        Some(false) => ("CI failed".into(), Tone::Danger),
        None => (row.status.clone(), Tone::Neutral),
        Some(true) if row.ci_narrowed => ("Affected tests passed".into(), Tone::Warn),
        Some(true) => ("CI passed".into(), Tone::Ok),
    }
}

pub struct Outcome {
    pub notice: String,
    pub warning: Option<String>,
    /// Every file settled by rule; the warning names the first ones.
    pub settled: Vec<AutoResolvedFile>,
}

pub fn promotion_outcome(race: &str, report: &PromotionReport) -> Outcome {
    let merge = &report.merge;
    let commits = count(merge.commits_merged, "commit");
    let notice = format!(
        "Promoted winner {} for race \"{race}\" ({commits} merged into {}).",
        report.winner_id, report.target_branch
    );
    let text = |field: &Option<String>| {
        field
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    };
    let mut warnings = Vec::new();
    warnings.extend(text(&merge.removal_error).map(|e| format!("Winner worktree kept: {e}")));
    warnings.extend(text(&merge.branch_error).map(|e| format!("Branch cleanup warning: {e}")));
    warnings.extend(text(&merge.checkout_note).map(|note| with_unseen_shown(&note)));
    warnings.extend(text(&merge.scan_note));
    for lane in &report.retired {
        warnings.extend(text(&lane.error).map(|e| format!("{}: {e}", lane.candidate_id)));
    }
    Outcome {
        notice,
        warning: (!warnings.is_empty()).then(|| warnings.join(" ")),
        settled: merge.auto_resolved.clone(),
    }
}

/// What the table says about uncommitted files; `None` only when the lane was
/// checked and has none.
pub fn uncommitted_label(dirty: usize, unknown: bool) -> Option<String> {
    match (dirty, unknown) {
        (0, false) => None,
        (n, false) => Some(format!("{n} uncommitted")),
        (0, true) => Some("Couldn't check for uncommitted files".into()),
        (n, true) => Some(format!(
            "At least {n} uncommitted, not all files could be checked"
        )),
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Layers {
    /// Steps by how many must run before them, as places in the list given.
    pub layers: Vec<Vec<usize>>,
    pub has_cycle: bool,
    /// `step->what it waits for`.
    pub missing: Vec<String>,
}

/// Without recursion, so a chain of any length from a file cannot end the app.
pub fn dag_layers(nodes: &[CampaignNodeView]) -> Layers {
    let by_id: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(at, node)| (node.id.as_str(), at))
        .collect();
    let mut out = Layers::default();
    let mut depth: HashMap<usize, usize> = HashMap::new();
    let mut open = HashSet::new();
    for start in 0..nodes.len() {
        // Each entry: a step, the next dependency to look at, and the deepest so far.
        let mut stack = vec![(start, 0, None::<usize>)];
        while let Some((at, next, deepest)) = stack.pop() {
            if depth.contains_key(&at) {
                continue;
            }
            open.insert(at);
            let Some(wanted) = nodes[at].depends_on.get(next) else {
                open.remove(&at);
                depth.insert(at, deepest.map_or(0, |d| d + 1));
                continue;
            };
            let Some(&needs) = by_id.get(wanted.as_str()) else {
                out.missing.push(format!("{}->{wanted}", nodes[at].id));
                stack.push((at, next + 1, deepest));
                continue;
            };
            if let Some(&d) = depth.get(&needs) {
                stack.push((at, next + 1, deepest.max(Some(d))));
            } else if open.contains(&needs) {
                out.has_cycle = true;
                stack.push((at, next + 1, deepest.max(Some(0))));
            } else {
                stack.push((at, next, deepest));
                stack.push((needs, 0, None));
            }
        }
    }
    let mut layers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for at in 0..nodes.len() {
        layers
            .entry(depth.get(&at).copied().unwrap_or(0))
            .or_default()
            .push(at);
    }
    out.layers = layers.into_values().collect();
    out
}

pub fn duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.)
    }
}

/// Trims what was typed; an empty model means the program's own default.
pub fn normalized(specs: &[BestOfNCandidateSpec]) -> Result<Vec<BestOfNCandidateSpec>, String> {
    let one = |spec: &BestOfNCandidateSpec| {
        let given = spec.provider.trim();
        let provider = given.to_lowercase();
        if !PROVIDERS.contains(&provider.as_str()) {
            let given = if given.is_empty() { "(empty)" } else { given };
            return Err(format!(
                "Unsupported Best-of-N provider \"{given}\". Supported providers: {}.",
                PROVIDERS.join(", ")
            ));
        }
        let model = spec
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        Ok(BestOfNCandidateSpec {
            label: spec.label.trim().into(),
            provider,
            model: model.map(str::to_string),
        })
    };
    specs.iter().map(one).collect()
}

/// Puts the new state of a campaign or race in its place, or first.
pub fn put<T>(all: &mut Vec<T>, new: T, id: impl Fn(&T) -> &str) {
    match all.iter().position(|old| id(old) == id(&new)) {
        Some(at) => all[at] = new,
        None => all.insert(0, new),
    }
}

/// Copies the fields a race and its comparison have in common.
macro_rules! copy_lane {
    ($from:expr => $to:expr) => {{
        let (from, to) = ($from, $to);
        to.status = from.status.clone();
        to.ci_passed = from.ci_passed;
        to.ci_narrowed = from.ci_narrowed;
        to.own_checks = from.own_checks.clone();
        to.edits_withheld = from.edits_withheld.clone();
        to.files_changed = from.files_changed;
        to.insertions = from.insertions;
        to.deletions = from.deletions;
        to.dirty_files = from.dirty_files;
        to.dirty_unknown = from.dirty_unknown;
        to.duration_ms = from.duration_ms;
        to.cost_usd = from.cost_usd;
        to.score = from.score;
    }};
}

/// A pushed race into the comparison that is on screen.
pub fn race_into_matrix(matrix: &mut ComparisonMatrix, race: &BestOfNRaceView) {
    for row in &mut matrix.rows {
        if let Some(lane) = race.candidates.iter().find(|c| c.id == row.candidate_id) {
            copy_lane!(lane => row);
        }
    }
}

/// A fresh comparison into the race it is about.
pub fn matrix_into_race(race: &mut BestOfNRaceView, matrix: &ComparisonMatrix) {
    for lane in &mut race.candidates {
        if let Some(row) = matrix.rows.iter().find(|row| row.candidate_id == lane.id) {
            copy_lane!(row => lane);
        }
    }
}

/// The comparison, or what the race itself says until there is one.
pub fn rows(race: &BestOfNRaceView, matrix: Option<&ComparisonMatrix>) -> Vec<ComparisonRow> {
    if let Some(matrix) = matrix.filter(|m| !m.rows.is_empty()) {
        return matrix.rows.clone();
    }
    let lanes = race.candidates.iter().enumerate();
    lanes
        .map(|(at, lane)| {
            let summary = match lane.ci_passed {
                Some(true) if lane.ci_narrowed => "affected tests only".into(),
                Some(true) => "CI passed".into(),
                Some(false) => "CI failed".into(),
                None => lane
                    .own_checks
                    .clone()
                    .unwrap_or_else(|| "not verified".into()),
            };
            let mut row = ComparisonRow {
                rank: at + 1,
                candidate_id: lane.id.clone(),
                label: lane.label.clone(),
                provider: lane.provider.clone(),
                model: lane.model.clone(),
                branch: lane.branch.clone(),
                ci_summary: summary,
                rationale: "Run Compare Matrix or Verify CI to inspect score rationale.".into(),
                ..Default::default()
            };
            copy_lane!(lane => &mut row);
            row
        })
        .collect()
}

pub fn status_tone(status: &str) -> Tone {
    match status.to_lowercase().as_str() {
        "passed" | "completed" | "done" | "winner" | "verified" | "landed" => Tone::Ok,
        "interrupted" | "imported" => Tone::Warn,
        "failed" | "error" => Tone::Danger,
        "running" | "in_progress" => Tone::Info,
        _ => Tone::Neutral,
    }
}

/// Steps run one after the other, so each waits for the one before it.
pub fn chained(mut nodes: Vec<CampaignNodeSpec>) -> Vec<CampaignNodeSpec> {
    let mut before = None;
    for node in &mut nodes {
        node.depends_on = before.replace(node.id.clone()).into_iter().collect();
    }
    nodes
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn lane(id: &str, status: &str) -> BestOfNCandidateResult {
        BestOfNCandidateResult {
            id: id.into(),
            label: format!("Lane {id}"),
            provider: "claude".into(),
            branch: format!("race/race-1/{id}"),
            worktree_path: format!("/repo/races/{id}"),
            status: status.into(),
            ..Default::default()
        }
    }

    pub fn race(status: &str, candidates: Vec<BestOfNCandidateResult>) -> BestOfNRaceView {
        BestOfNRaceView {
            id: "race-1".into(),
            base_oid: "abc".into(),
            title: "Fix".into(),
            status: status.into(),
            candidates,
            ..Default::default()
        }
    }

    pub fn row(id: &str, status: &str, ci: Option<bool>) -> ComparisonRow {
        ComparisonRow {
            rank: 1,
            candidate_id: id.into(),
            label: format!("Lane {id}"),
            branch: format!("race/race-1/{id}"),
            status: status.into(),
            ci_passed: ci,
            ..Default::default()
        }
    }

    pub fn node(id: &str, after: &[&str]) -> CampaignNodeView {
        CampaignNodeView {
            id: id.into(),
            title: id.to_uppercase(),
            depends_on: after.iter().map(|s| s.to_string()).collect(),
            launcher: "claude".into(),
            role: "author".into(),
            status: "pending".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_lane_that_could_not_be_checked_is_never_clean() {
        assert_eq!(uncommitted_label(0, false), None);
        assert_eq!(uncommitted_label(3, false).unwrap(), "3 uncommitted");
        assert_eq!(
            uncommitted_label(0, true).unwrap(),
            "Couldn't check for uncommitted files"
        );
        assert_eq!(
            uncommitted_label(2048, true).unwrap(),
            "At least 2048 uncommitted, not all files could be checked"
        );
    }

    #[test]
    fn steps_stand_in_layers_and_bad_graphs_are_named() {
        let clean = dag_layers(&[node("a", &[]), node("b", &["a"]), node("c", &["a", "b"])]);
        assert_eq!(clean.layers, [[0], [1], [2]]);
        assert!(!clean.has_cycle && clean.missing.is_empty());
        let bad = dag_layers(&[node("x", &["y", "missing"]), node("y", &["x"])]);
        assert!(bad.has_cycle);
        assert_eq!(bad.missing, ["x->missing"]);
        assert_eq!(duration_ms(1500), "1.5s");
        assert_eq!(duration_ms(999), "999ms");
    }

    #[test]
    fn a_very_long_chain_is_laid_out() {
        let nodes: Vec<_> = (0..50_000)
            .map(|n| node(&n.to_string(), &[(n + 1).to_string().as_str()]))
            .collect();
        let out = dag_layers(&nodes);
        assert_eq!(out.layers.len(), 50_000);
        assert_eq!(out.missing, ["49999->50000"]);
    }

    #[test]
    fn what_was_typed_is_trimmed_and_its_provider_checked() {
        let spec = |label: &str, provider: &str, model: &str| BestOfNCandidateSpec {
            label: label.into(),
            provider: provider.into(),
            model: Some(model.into()),
        };
        let got = normalized(&[
            spec(" Claude ", " CLAUDE ", "  sonnet "),
            spec("X", "codex", " "),
        ]);
        let got = got.unwrap();
        assert_eq!(
            (got[0].label.as_str(), got[0].model.as_deref()),
            ("Claude", Some("sonnet"))
        );
        assert_eq!((got[1].provider.as_str(), &got[1].model), ("codex", &None));
        let refused = normalized(&[spec("G", "grok", "")]).unwrap_err();
        assert!(refused.contains("Unsupported Best-of-N provider \"grok\""));
        assert!(normalized(&[spec("E", "  ", "")])
            .unwrap_err()
            .contains("\"(empty)\""));
    }

    #[test]
    fn only_a_finished_lane_can_be_promoted() {
        assert!(promotion(&row("a", "completed", Some(true))).can_promote);
        let unverified = promotion(&row("a", "completed", None));
        assert!(!unverified.can_promote && unverified.can_override_ci);
        assert!(unverified.reason.unwrap().contains("Verify CI"));
        for status in ["completed", "failed"] {
            let failed = promotion(&row("a", status, Some(false)));
            assert!(failed.can_override_ci && failed.reason.unwrap().contains("CI failed"));
        }
        for status in [
            "provisioned",
            "running",
            "verifying",
            "failed",
            "promoted",
            "retired",
            "?",
        ] {
            let state = promotion(&row("a", status, None));
            assert!(!state.can_promote && !state.can_override_ci, "{status}");
            assert!(state.reason.is_some(), "{status}");
        }
    }

    #[test]
    fn a_lane_that_changes_its_own_checks_is_refused_both_ways() {
        let why = "Not verified: it changes what its check runs (.waylode/ci.toml).";
        for status in ["completed", "failed"] {
            let mut row = row("a", status, None);
            row.own_checks = Some(why.into());
            let want = Promotion {
                reason: Some(why.into()),
                ..Default::default()
            };
            assert_eq!(promotion(&row), want);
        }
    }

    #[test]
    fn affected_tests_are_not_the_whole_suite() {
        let mut passed = row("a", "completed", Some(true));
        assert_eq!(ci_chip(&passed), ("CI passed".into(), Tone::Ok));
        passed.ci_narrowed = true;
        assert_eq!(
            ci_chip(&passed),
            ("Affected tests passed".into(), Tone::Warn)
        );
        passed.ci_passed = Some(false);
        assert_eq!(ci_chip(&passed), ("CI failed".into(), Tone::Danger));
        passed.ci_passed = None;
        assert_eq!(ci_chip(&passed), ("completed".into(), Tone::Neutral));
        passed.ci_passed = Some(true);
        passed.own_checks = Some("it changes its checks".into());
        assert_eq!(ci_chip(&passed).0, "Not verified");
        let mut lane = lane("a", "completed");
        (lane.ci_passed, lane.ci_narrowed) = (Some(true), true);
        assert_eq!(
            rows(&race("x", vec![lane]), None)[0].ci_summary,
            "affected tests only"
        );
    }

    #[test]
    fn pushed_races_replace_the_old_ones_and_their_rows() {
        let old = race("running", vec![lane("cand-1", "running")]);
        let mut new = race("ready_for_selection", vec![lane("cand-1", "completed")]);
        new.candidates[0].files_changed = 2;
        new.candidates[0].ci_narrowed = true;
        let mut all = vec![old];
        put(&mut all, new.clone(), |r| &r.id);
        assert_eq!(all, [new.clone()]);
        let mut none = Vec::new();
        put(&mut none, new.clone(), |r| &r.id);
        assert_eq!(none.len(), 1);
        let mut matrix = ComparisonMatrix {
            rows: vec![row("cand-1", "running", None), row("gone", "running", None)],
            ..Default::default()
        };
        race_into_matrix(&mut matrix, &new);
        let first = &matrix.rows[0];
        assert_eq!(
            (first.status.as_str(), first.files_changed),
            ("completed", 2)
        );
        assert!(first.ci_narrowed);
        assert_eq!(matrix.rows[1].status, "running");
    }

    #[test]
    fn a_promotion_says_what_it_could_not_clean_up() {
        let merge = MergeTeardownResult {
            commits_merged: 3,
            removal_error: Some("Worktree locked by another process.".into()),
            branch_error: Some("Branch could not be deleted.".into()),
            ..Default::default()
        };
        let kept = RetiredCandidateOutcome {
            candidate_id: "cand-2".into(),
            error: Some("This lane stays: deploy.pem".into()),
            ..Default::default()
        };
        let report = PromotionReport {
            winner_id: "cand-1".into(),
            target_branch: "main".into(),
            merge,
            retired: vec![kept],
            ..Default::default()
        };
        let told = promotion_outcome("Fix bug", &report);
        assert!(told.notice.contains("3 commits merged into main"));
        let warning = told.warning.unwrap();
        for part in [
            "locked by another process.",
            "could not be deleted.",
            "cand-2: This lane stays",
        ] {
            assert!(warning.contains(part), "{part}");
        }
        assert_eq!(
            promotion_outcome("x", &PromotionReport::default()).warning,
            None
        );
    }

    #[test]
    fn each_step_waits_for_the_one_before() {
        let spec = |id: &str| CampaignNodeSpec {
            id: id.into(),
            ..Default::default()
        };
        let nodes = chained(vec![spec("a"), spec("b"), spec("c")]);
        let after: Vec<_> = nodes.iter().map(|n| n.depends_on.join(",")).collect();
        assert_eq!(after, ["", "a", "b"]);
    }
}
