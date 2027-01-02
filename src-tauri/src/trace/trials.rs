// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How the replays of a failure went, and what they settle.
//!
//! A replay either changes one input (`baseline: false`) or changes nothing (`baseline: true`).
//! A baseline replay is a control for every suspect of its failure, whichever one it was recorded
//! for. One run counts once.
//!
//! The rule, with at least [`MIN_RUNS`] replays on each side:
//!
//! - **supported**: the change passes more often, and a one-sided Fisher exact test gives
//!   p <= [`SIGNIFICANCE`]. Three of three against none of three is exactly 0.05 and counts.
//! - **refuted**: at least [`MIN_RUNS_TO_REFUTE`] on each side, and the change does not pass more
//!   often.
//! - anything else is **inconclusive**, with the least number of replays that could settle it.

use super::analyze::Category;
use super::links::{Link, MAX_ID_BYTES};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The ledger action a replay is recorded under.
pub const ACTION: &str = "trace.replay";
/// Fewest replays on each side before anything is said.
pub const MIN_RUNS: u32 = 3;
/// Fewest replays on each side before a suspect is refuted.
pub const MIN_RUNS_TO_REFUTE: u32 = 5;
/// Most replays on each side that are counted.
pub const MAX_RUNS: u32 = 200;
pub const SIGNIFICANCE: f64 = 0.05;
/// Three against three is 1/20, which a sum of floats can miss by its last digits.
const ROUNDING: f64 = 1e-9;

/// One recorded replay.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Trial {
    pub at_ms: u64,
    /// The label of the replay's run, by whoever recorded it.
    pub run: String,
    /// The input that was changed or, for a baseline, the one it is a control for.
    pub changed: Category,
    /// The suspect the change was about, when its category has more than one.
    pub step: Option<Link>,
    pub baseline: bool,
    pub passed: bool,
    /// Who said so. A claim, not a proven identity.
    pub recorded_by: String,
}

impl Trial {
    #[must_use]
    pub fn to_detail(&self) -> Value {
        let mut detail = json!({
            "changed": self.changed.as_str(),
            "baseline": self.baseline,
            "passed": self.passed,
            "run": self.run,
            "recorded_by": self.recorded_by,
            "recorded_by_basis": "claimed",
        });
        if let Some(step) = &self.step {
            detail["step"] = step.to_string().into();
        }
        detail
    }

    /// Reads [`Self::to_detail`] back; `None` when a member the verdict needs is missing.
    #[must_use]
    pub fn from_detail(detail: &Value, at_ms: u64) -> Option<Self> {
        let text = |key: &str| detail.get(key).and_then(Value::as_str);
        let step = match detail.get("step") {
            None | Some(Value::Null) => None,
            Some(step) => Some(Link::parse(step.as_str()?)?),
        };
        Some(Self {
            at_ms,
            run: text("run").filter(|run| is_label(run))?.to_string(),
            changed: Category::parse(text("changed")?)?,
            step,
            baseline: detail.get("baseline")?.as_bool()?,
            passed: detail.get("passed")?.as_bool()?,
            recorded_by: text("recorded_by").unwrap_or("unknown").to_string(),
        })
    }
}

/// Whether `text` can be a run's or a recorder's name: short, not blank, one line.
#[must_use]
pub fn is_label(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_ID_BYTES && !text.chars().any(char::is_control)
}

/// The replays of one side.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Arm {
    pub passed: u32,
    pub runs: u32,
}

impl Arm {
    fn add(&mut self, passed: bool) -> bool {
        let room = self.runs < MAX_RUNS;
        if room {
            self.runs += 1;
            self.passed += u32::from(passed);
        }
        room
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Supported,
    Refuted,
    /// The least number of further replays that could settle it.
    Inconclusive {
        change_needed: u32,
        baseline_needed: u32,
    },
}

/// What the replays that changed one input say about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub category: Category,
    pub step: Option<Link>,
    pub change: Arm,
    pub baseline: Arm,
    pub p_value: f64,
    pub verdict: Verdict,
}

/// The summaries, by input, and how many replays were not counted (a run recorded twice, or more
/// than [`MAX_RUNS`] on a side).
#[must_use]
pub fn summarize(trials: &[Trial]) -> (Vec<Summary>, usize) {
    let mut sorted: Vec<&Trial> = trials.iter().collect();
    sorted.sort();
    let mut runs = BTreeSet::new();
    let mut baseline = Arm::default();
    let mut changes: BTreeMap<(Category, Option<Link>), Arm> = BTreeMap::new();
    let mut left_out = 0;
    for trial in sorted {
        let counted = runs.insert(trial.run.as_str()) && {
            let arm = changes
                .entry((trial.changed, trial.step.clone()))
                .or_default();
            if trial.baseline {
                baseline.add(trial.passed)
            } else {
                arm.add(trial.passed)
            }
        };
        left_out += usize::from(!counted);
    }
    let summaries = changes
        .into_iter()
        .map(|((category, step), change)| Summary {
            category,
            step,
            change,
            baseline,
            p_value: p_value(change, baseline),
            verdict: verdict(change, baseline),
        })
        .collect();
    (summaries, left_out)
}

/// The rule in the module's documentation.
#[must_use]
pub fn verdict(change: Arm, baseline: Arm) -> Verdict {
    let least = change.runs.min(baseline.runs);
    let passes_more = u64::from(change.passed) * u64::from(baseline.runs)
        > u64::from(baseline.passed) * u64::from(change.runs);
    if least >= MIN_RUNS && passes_more && is_clear(change, baseline) {
        return Verdict::Supported;
    }
    if least >= MIN_RUNS_TO_REFUTE && !passes_more {
        return Verdict::Refuted;
    }
    let needs = |least: u32| Verdict::Inconclusive {
        change_needed: least.saturating_sub(change.runs),
        baseline_needed: least.saturating_sub(baseline.runs),
    };
    if least < MIN_RUNS {
        return needs(MIN_RUNS);
    }
    if !passes_more {
        return needs(MIN_RUNS_TO_REFUTE);
    }
    // The fewest more on each side that make the difference clear, if every one of them goes the
    // way of the suspicion.
    let more = (1..=MAX_RUNS)
        .find(|more| {
            let change = Arm {
                passed: change.passed + more,
                runs: change.runs + more,
            };
            let baseline = Arm {
                passed: baseline.passed,
                runs: baseline.runs + more,
            };
            is_clear(change, baseline)
        })
        .unwrap_or(MAX_RUNS);
    Verdict::Inconclusive {
        change_needed: more,
        baseline_needed: more,
    }
}

fn is_clear(change: Arm, baseline: Arm) -> bool {
    p_value(change, baseline) <= SIGNIFICANCE + ROUNDING
}

/// The one-sided Fisher exact test: how likely the change passes at least this often when it makes
/// no difference, given how many replays passed in all.
#[must_use]
pub fn p_value(change: Arm, baseline: Arm) -> f64 {
    let passed = change.passed + baseline.passed;
    let all = choose(change.runs + baseline.runs, passed);
    let at_least: f64 = (change.passed..=change.runs.min(passed))
        .map(|k| choose(change.runs, k) * choose(baseline.runs, passed - k))
        .sum();
    (at_least / all).min(1.0)
}

/// `n` choose `k`. Within a float's range for every `n` two full sides give.
fn choose(n: u32, k: u32) -> f64 {
    if k > n {
        return 0.0;
    }
    (0..k.min(n - k)).fold(1.0, |value, i| value * f64::from(n - i) / f64::from(i + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arm(passed: u32, runs: u32) -> Arm {
        Arm { passed, runs }
    }

    fn trial(run: &str, baseline: bool, passed: bool) -> Trial {
        Trial {
            at_ms: 1,
            run: run.into(),
            changed: Category::Memory,
            step: None,
            baseline,
            passed,
            recorded_by: "someone".into(),
        }
    }

    #[test]
    fn three_of_three_against_none_of_three_is_exactly_the_limit_and_counts() {
        assert!((p_value(arm(3, 3), arm(0, 3)) - 0.05).abs() < 1e-12);
        assert_eq!(verdict(arm(3, 3), arm(0, 3)), Verdict::Supported);
    }

    #[test]
    fn the_p_value_is_fishers() {
        // Fisher's tea tasting: 3 of 4 right is 17/70.
        assert!((p_value(arm(3, 4), arm(1, 4)) - 17.0 / 70.0).abs() < 1e-12);
        assert!((p_value(arm(0, 5), arm(5, 5)) - 1.0).abs() < 1e-12);
        assert!((p_value(arm(0, 0), arm(0, 0)) - 1.0).abs() < 1e-12);
        let widest = p_value(arm(101, MAX_RUNS), arm(100, MAX_RUNS));
        assert!(
            widest.is_finite() && widest > 0.4 && widest < 0.6,
            "{widest}"
        );
    }

    #[test]
    fn too_few_replays_settle_nothing_and_the_answer_says_how_many_are_missing() {
        assert_eq!(
            verdict(arm(1, 1), arm(0, 0)),
            Verdict::Inconclusive {
                change_needed: 2,
                baseline_needed: 3
            }
        );
        // Three each that do not differ: not refuted before five each.
        assert_eq!(
            verdict(arm(0, 3), arm(0, 4)),
            Verdict::Inconclusive {
                change_needed: 2,
                baseline_needed: 1
            }
        );
        // Better, not clearly: 2 of 3 against 0 of 3 is 0.2; 3 of 4 against 0 of 4 is 1/14; 4 of
        // 5 against 0 of 5 is 5/210.
        assert_eq!(
            verdict(arm(2, 3), arm(0, 3)),
            Verdict::Inconclusive {
                change_needed: 2,
                baseline_needed: 2
            }
        );
    }

    #[test]
    fn no_difference_or_a_worse_one_refutes_from_five_each() {
        assert_eq!(verdict(arm(0, 5), arm(0, 5)), Verdict::Refuted);
        assert_eq!(verdict(arm(1, 5), arm(3, 5)), Verdict::Refuted);
        assert_eq!(verdict(arm(2, 10), arm(1, 5)), Verdict::Refuted);
        assert_eq!(verdict(arm(5, 5), arm(0, 5)), Verdict::Supported);
    }

    #[test]
    fn one_run_counts_once_and_a_baseline_serves_every_suspect() {
        let mut trials: Vec<Trial> = (0..3)
            .flat_map(|i| {
                [
                    trial(&format!("c{i}"), false, true),
                    trial(&format!("b{i}"), true, false),
                ]
            })
            .collect();
        trials.push(trial("c0", false, true));
        let mut model = trial("m0", false, false);
        model.changed = Category::Model;
        trials.push(model);
        let (summaries, left_out) = summarize(&trials);
        assert_eq!(left_out, 1);
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].category, Category::Memory);
        assert_eq!(summaries[0].change, arm(3, 3));
        assert_eq!(summaries[0].verdict, Verdict::Supported);
        assert_eq!(summaries[1].baseline, arm(0, 3));
        assert!(matches!(summaries[1].verdict, Verdict::Inconclusive { .. }));
    }

    #[test]
    fn a_trial_survives_its_row_and_a_broken_row_is_no_trial() {
        let mut one = trial("r1", false, true);
        one.step = Link::parse("statement:s1");
        assert_eq!(Trial::from_detail(&one.to_detail(), 1), Some(one.clone()));
        for (key, value) in [
            ("passed", json!("yes")),
            ("changed", json!("weather")),
            ("run", json!(" ")),
            ("step", json!("nonsense")),
            ("baseline", Value::Null),
        ] {
            let mut detail = one.to_detail();
            detail[key] = value;
            assert_eq!(Trial::from_detail(&detail, 1), None, "{key}");
        }
    }
}
