// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::trace::digest::TraceKey;
use crate::trace::inputs::{InForce, InputSet, ShownBy};

fn link(text: &str) -> Link {
    Link::parse(text).expect("a link")
}

/// Step `n` of session `A`, one second after the one before it.
fn step(n: u64, label: &str, outcome: Outcome) -> Step {
    let mut step = Step::new(link(&format!("event:e{n:04}")), n * 1000);
    step.session = Some("A".into());
    step.label = label.into();
    step.outcome = outcome;
    step
}

fn inputs(pairs: &[(InputKind, &str)]) -> InForce {
    let key = TraceKey::fixed(1);
    let mut set = InputSet::default();
    for (kind, value) in pairs {
        set.digest(&key, *kind, &[value.as_bytes()]);
        set.plain(*kind, value);
    }
    InForce::of(ShownBy::Prompt, &set)
}

fn all_same() -> InForce {
    inputs(&InputKind::ALL.map(|kind| (kind, "same")))
}

fn trace(steps: Vec<Step>, failure: &str) -> Trace {
    Trace {
        steps,
        failure: link(failure),
        gaps: Vec::new(),
    }
}

fn read(steps: Vec<Step>, failure: &str) -> Analysis {
    analyze(&trace(steps, failure), &[])
}

fn summary(analysis: &Analysis) -> Vec<(Category, String, Confidence)> {
    analysis
        .suspects
        .iter()
        .map(|s| (s.category, s.step.id.to_string(), s.confidence))
        .collect()
}

fn confidence(analysis: &Analysis, category: Category) -> Option<Confidence> {
    let of = |s: &&Suspect| s.category == category;
    analysis.suspects.iter().find(of).map(|s| s.confidence)
}

/// A step that passed on `before`, and one that failed with `class` on `after`.
fn pair(class: ErrorClass, before: InForce, after: InForce) -> Analysis {
    let mut ok = step(1, "Bash: a", Outcome::Ok);
    ok.inputs = before;
    let mut failed = step(2, "Bash: b", Outcome::Failed);
    failed.inputs = after;
    failed.error_class = Some(class);
    read(vec![ok, failed], "event:e0002")
}

#[test]
fn each_error_class_points_to_its_own_category() {
    use ErrorClass::*;
    for (class, category) in [
        (SchemaValidation, Category::ToolSchema),
        (UnknownTool, Category::ToolCall),
        (PermissionDenied, Category::Permission),
        (ContextLimit, Category::Prompt),
        (Timeout, Category::Environment),
        (RateLimited, Category::Environment),
        (NotFound, Category::ToolCall),
        (CommandFailed, Category::Code),
    ] {
        let analysis = pair(class, InForce::default(), InForce::default());
        assert!(
            confidence(&analysis, category).is_some(),
            "{class:?}: {:?}",
            summary(&analysis)
        );
        assert!(analysis
            .suspects
            .iter()
            .all(|s| s.status == Status::Suspected && !s.evidence.is_empty()));
    }
    let other = pair(Other, InForce::default(), InForce::default());
    assert!(other.suspects.is_empty());
}

#[test]
fn an_input_seen_to_be_the_same_lowers_its_category_and_an_unseen_one_does_not() {
    let class = ErrorClass::PermissionDenied;
    let same = pair(class, all_same(), all_same());
    assert_eq!(
        confidence(&same, Category::Permission),
        Some(Confidence::Medium)
    );
    assert!(!same.gaps.iter().any(|gap| gap.starts_with("input")));

    let unseen = pair(class, all_same(), InForce::default());
    assert_eq!(
        confidence(&unseen, Category::Permission),
        Some(Confidence::High)
    );
    for kind in InputKind::ALL {
        let gap = format!(
            "input {} was not observed at the failed step",
            kind.as_str()
        );
        assert!(unseen.gaps.contains(&gap), "{gap}: {:?}", unseen.gaps);
    }

    let schema = pair(ErrorClass::SchemaValidation, all_same(), all_same());
    assert_eq!(
        confidence(&schema, Category::ToolSchema),
        Some(Confidence::Low)
    );
    assert_eq!(
        confidence(&schema, Category::ToolCall),
        Some(Confidence::High)
    );
}

#[test]
fn digests_of_two_keys_are_a_gap_and_not_a_change() {
    let mut other = InputSet::default();
    other.digest(&TraceKey::fixed(2), InputKind::Memory, &[b"same"]);
    let analysis = pair(
        ErrorClass::Other,
        inputs(&[(InputKind::Memory, "same")]),
        InForce::of(ShownBy::Prompt, &other),
    );
    assert!(analysis.suspects.is_empty(), "{:?}", summary(&analysis));
    assert!(analysis
        .gaps
        .iter()
        .any(|gap| gap.contains("memory can't be compared")));
}

#[test]
fn a_change_between_the_last_pass_and_the_failure_is_the_suspect() {
    for (kind, category, expected) in [
        (InputKind::Memory, Category::Memory, Confidence::High),
        (InputKind::Model, Category::Model, Confidence::High),
        (
            InputKind::ToolSchema,
            Category::ToolSchema,
            Confidence::High,
        ),
        (
            InputKind::PermissionMode,
            Category::Permission,
            Confidence::High,
        ),
        (InputKind::SystemPrompt, Category::Prompt, Confidence::High),
        // Every turn has its own prompt and every commit its own state.
        (InputKind::Prompt, Category::Prompt, Confidence::Medium),
        (InputKind::CodeState, Category::Code, Confidence::Medium),
    ] {
        let mut steps: Vec<Step> = (1..=4)
            .map(|n| step(n, &format!("Bash: {n}"), Outcome::Ok))
            .collect();
        steps[2].outcome = Outcome::Unknown;
        steps[3].outcome = Outcome::Failed;
        for (i, step) in steps.iter_mut().enumerate() {
            step.inputs = inputs(&[(kind, if i < 2 { "old" } else { "new" })]);
        }
        let analysis = read(steps, "event:e0004");
        assert_eq!(
            summary(&analysis),
            [(category, "event:e0003".to_string(), expected)]
        );
        let (at, _) = analysis.first_divergence.expect("a divergence");
        assert_eq!(at.id, link("event:e0003"));
    }
}

#[test]
fn a_new_prompt_that_steps_passed_on_is_no_suspect_and_an_old_memory_change_stays_one() {
    let steps = |kind| {
        let mut steps: Vec<Step> = (1..=6)
            .map(|n| step(n, &format!("Bash: {n}"), Outcome::Ok))
            .collect();
        steps[5].outcome = Outcome::Failed;
        for (i, step) in steps.iter_mut().enumerate() {
            step.inputs = inputs(&[(kind, if i < 2 { "old" } else { "new" })]);
        }
        steps
    };
    let prompt = read(steps(InputKind::Prompt), "event:e0006");
    assert!(prompt.suspects.is_empty());
    assert!(prompt.first_divergence.is_none());
    let memory = read(steps(InputKind::Memory), "event:e0006");
    assert_eq!(
        summary(&memory),
        [(
            Category::Memory,
            "event:e0003".to_string(),
            Confidence::Medium
        )]
    );
    assert!(memory.suspects[0].evidence[0].ends_with("passed since: 3"));
}

#[test]
fn an_input_that_changed_and_came_back_is_not_a_change() {
    let mut steps: Vec<Step> = (1..=3)
        .map(|n| step(n, &format!("Bash: {n}"), Outcome::Unknown))
        .collect();
    steps[0].outcome = Outcome::Ok;
    steps[2].outcome = Outcome::Failed;
    for (step, value) in steps.iter_mut().zip(["one", "two", "one"]) {
        step.inputs = inputs(&[(InputKind::Memory, value)]);
    }
    assert!(read(steps, "event:e0003").suspects.is_empty());
}

#[test]
fn another_agents_steps_are_not_compared_with_the_failing_ones() {
    let mut other = step(1, "Bash: a", Outcome::Ok);
    other.subagent = Some("helper".into());
    other.inputs = inputs(&[(InputKind::Memory, "old")]);
    let mut failed = step(2, "Bash: b", Outcome::Failed);
    failed.inputs = inputs(&[(InputKind::Memory, "new")]);
    let analysis = read(vec![other, failed], "event:e0002");
    assert!(analysis.suspects.is_empty());
    assert!(analysis
        .gaps
        .iter()
        .any(|gap| gap.contains("no earlier step of this agent is known to have passed")));
}

#[test]
fn a_result_nobody_read_is_not_a_pass() {
    let mut unread = step(1, "Bash: a", Outcome::Unknown);
    unread.inputs = all_same();
    let mut failed = step(2, "Bash: b", Outcome::Failed);
    failed.inputs = all_same();
    failed.error_class = Some(ErrorClass::PermissionDenied);
    let analysis = read(vec![unread, failed], "event:e0002");
    // Taken for a pass, the same permission mode would have lowered this.
    assert_eq!(
        confidence(&analysis, Category::Permission),
        Some(Confidence::High)
    );
    assert!(analysis
        .gaps
        .iter()
        .any(|gap| gap.starts_with("1 steps between")));
}

#[test]
fn the_first_of_several_identical_failures_is_the_suspect() {
    let fail = |n| {
        let mut step = step(n, "Bash: make", Outcome::Failed);
        step.error_class = Some(ErrorClass::CommandFailed);
        step
    };
    let steps = vec![
        fail(1),
        step(2, "Bash: make", Outcome::Ok),
        fail(3),
        step(4, "Bash: ls", Outcome::Ok),
        fail(5),
        fail(6),
    ];
    let analysis = read(steps, "event:e0006");
    assert!(analysis
        .suspects
        .iter()
        .all(|s| s.step.id == link("event:e0003")));
    assert!(analysis.suspects[0]
        .evidence
        .iter()
        .any(|e| e.contains("happened 3 times")));
    let (at, _) = analysis.first_divergence.expect("a divergence");
    assert_eq!(at.id, link("event:e0003"));
}

#[test]
fn another_sessions_edit_in_the_window_is_a_code_suspect_only_in_the_same_checkout() {
    let run = |worktree: Option<&str>, commit: &str| {
        let mut ok = step(1, "Bash: a", Outcome::Ok);
        ok.inputs = inputs(&[(InputKind::CodeState, "c1")]);
        let mut edit = step(2, "Edit: lib.rs", Outcome::Ok);
        edit.session = Some("B".into());
        edit.changes_code = true;
        edit.worktree = worktree.map(str::to_string);
        let mut failed = step(3, "Bash: a", Outcome::Failed);
        failed.inputs = inputs(&[(InputKind::CodeState, commit)]);
        read(vec![ok, edit, failed], "event:e0003")
    };
    let moved = run(None, "c2");
    assert!(summary(&moved).contains(&(
        Category::Code,
        "event:e0002".to_string(),
        Confidence::Medium
    )));
    assert_eq!(
        summary(&run(None, "c1")),
        [(Category::Code, "event:e0002".to_string(), Confidence::Low)]
    );
    assert!(run(Some("/elsewhere"), "c1").suspects.is_empty());
}

/// Session `B` made a refuted statement and handed it to `A`, which failed.
fn refuted() -> Vec<Step> {
    let mut statement = Step::new(link("statement:s1"), 500);
    statement.standing = Some(Standing::Refuted);
    statement.made_by = vec![("B".into(), 500)];
    let mut later = Step::new(link("statement:s2"), 600);
    later.standing = Some(Standing::Unverified);
    later.causes = vec![link("statement:s1")];
    let mut handoff = Step::new(link("handoff:h1"), 1500);
    handoff.made_by = vec![("B".into(), 1500)];
    handoff.delivered = vec![("A".into(), 1500)];
    handoff.causes = vec![link("statement:s2")];
    let mut failed = step(3, "Bash: b", Outcome::Failed);
    failed.error_class = Some(ErrorClass::CommandFailed);
    vec![
        statement,
        later,
        step(1, "Bash: a", Outcome::Ok),
        handoff,
        failed,
    ]
}

#[test]
fn a_refuted_statement_behind_a_handoff_comes_first() {
    let analysis = read(refuted(), "event:e0003");
    assert_eq!(
        summary(&analysis)[0],
        (
            Category::Statement,
            "statement:s1".to_string(),
            Confidence::High
        )
    );
    assert!(analysis.suspects[0].evidence[0].contains("3 links back"));
    assert!(analysis.suspects[0].swap.contains("statement:s1"));
    assert_eq!(
        analysis.first_divergence.expect("one").0.id,
        link("statement:s1")
    );
}

#[test]
fn a_handoff_that_arrived_after_the_failure_is_not_behind_it() {
    let mut steps = refuted();
    steps[3].delivered[0].1 = 9000;
    let analysis = read(steps, "event:e0003");
    assert!(analysis
        .suspects
        .iter()
        .all(|s| s.category != Category::Statement));
}

#[test]
fn a_result_nobody_verified_and_a_failed_handoff_are_suspects() {
    let run = |outcome, standing| {
        let mut handoff = Step::new(link("handoff:h1"), 500);
        handoff.outcome = outcome;
        handoff.standing = Some(standing);
        let mut failed = step(1, "Bash: a", Outcome::Failed);
        failed.causes = vec![link("handoff:h1")];
        confidence(
            &read(vec![handoff, failed], "event:e0001"),
            Category::Handoff,
        )
    };
    assert_eq!(
        run(Outcome::Ok, Standing::Unverified),
        Some(Confidence::Low)
    );
    assert_eq!(
        run(Outcome::Failed, Standing::Unverified),
        Some(Confidence::Medium)
    );
    assert_eq!(run(Outcome::Ok, Standing::Verified), None);
}

#[test]
fn an_error_class_of_a_named_cause_counts_for_less() {
    let mut cause = step(1, "WebFetch: call failed", Outcome::Failed);
    cause.session = Some("B".into());
    cause.error_class = Some(ErrorClass::RateLimited);
    let mut failed = step(2, "Bash: a", Outcome::Failed);
    failed.causes = vec![link("event:e0001")];
    let analysis = read(vec![cause, failed], "event:e0002");
    assert_eq!(
        summary(&analysis),
        [(
            Category::Environment,
            "event:e0001".to_string(),
            Confidence::Medium
        )]
    );
}

#[test]
fn a_campaign_step_suspects_the_step_it_depends_on() {
    let mut author = Step::new(link("campaign:c/impl"), 1);
    author.outcome = Outcome::Ok;
    let mut verifier = Step::new(link("campaign:c/verify"), 2);
    verifier.outcome = Outcome::Failed;
    verifier.causes = vec![link("campaign:c/impl")];
    let analysis = read(vec![verifier, author], "campaign:c/verify");
    assert_eq!(
        summary(&analysis),
        [(
            Category::Code,
            "campaign:c/impl".to_string(),
            Confidence::Low
        )]
    );
}

/// The steps of one campaign, the last of which failed at `stage`. `seen` is what each ran on.
fn campaign(stage: FailureStage, seen: [InForce; 2]) -> Analysis {
    let [before, after] = seen;
    let mut author = Step::new(link("campaign:c/impl"), 1);
    author.outcome = Outcome::Ok;
    author.inputs = before;
    let mut verifier = Step::new(link("campaign:c/verify"), 2);
    verifier.outcome = Outcome::Failed;
    verifier.error_class = Some(ErrorClass::Stage(stage));
    verifier.causes = vec![link("campaign:c/impl")];
    verifier.inputs = after;
    read(vec![verifier, author], "campaign:c/verify")
}

#[test]
fn the_stage_of_a_campaign_step_points_to_what_stopped_it() {
    for (stage, expected) in [
        (FailureStage::Timeout, Some(Category::Environment)),
        (FailureStage::Launch, Some(Category::Environment)),
        (FailureStage::ProgramRefusal, Some(Category::Environment)),
        (FailureStage::NoChange, Some(Category::Prompt)),
        (FailureStage::VerdictFail, Some(Category::Code)),
        (FailureStage::Turn, None),
        (FailureStage::Cancelled, None),
        (FailureStage::Other, None),
    ] {
        let analysis = campaign(stage, [InForce::default(), InForce::default()]);
        let strong = analysis
            .suspects
            .iter()
            .find(|s| s.confidence > Confidence::Low);
        assert_eq!(strong.map(|s| s.category), expected, "{stage:?}");
    }
}

#[test]
fn campaign_steps_are_compared_only_where_they_are_not_meant_to_differ() {
    let seen = |kind, by, value: &str| {
        let mut set = InputSet::default();
        set.digest(&TraceKey::fixed(1), kind, &[value.as_bytes()]);
        set.plain(kind, value);
        InForce::of(by, &set)
    };
    let of = |verifier, codex| ShownBy::CampaignAgent { verifier, codex };
    for (kind, before, after, expected) in [
        (
            InputKind::Memory,
            ShownBy::CampaignFiles,
            ShownBy::CampaignFiles,
            Some(Confidence::High),
        ),
        (
            InputKind::Model,
            of(true, false),
            of(true, false),
            Some(Confidence::High),
        ),
        // Another program runs another model, and another role has other permissions.
        (InputKind::Model, of(true, false), of(true, true), None),
        (
            InputKind::PermissionMode,
            of(false, false),
            of(true, false),
            None,
        ),
        // Each step has its own.
        (
            InputKind::Prompt,
            ShownBy::CampaignStep,
            ShownBy::CampaignStep,
            None,
        ),
        // A transcript's digest and a campaign's are made in two ways.
        (
            InputKind::Memory,
            ShownBy::Instructions,
            ShownBy::CampaignFiles,
            None,
        ),
    ] {
        let analysis = campaign(
            FailureStage::Turn,
            [seen(kind, before, "one"), seen(kind, after, "two")],
        );
        assert_eq!(
            confidence(&analysis, Category::of(kind)).filter(|c| *c > Confidence::Low),
            expected,
            "{kind:?}: {:?}",
            summary(&analysis)
        );
    }
}

#[test]
fn a_cycle_of_links_ends_and_a_link_to_nothing_is_a_gap() {
    let mut steps = refuted();
    steps[0].causes = vec![link("handoff:h1"), link("statement:s2")];
    steps[3].causes.push(link("handoff:h1"));
    steps[4].causes = vec![link("event:e0003"), link("handoff:gone")];
    let analysis = read(steps, "event:e0003");
    assert_eq!(
        confidence(&analysis, Category::Statement),
        Some(Confidence::High)
    );
    assert!(analysis
        .gaps
        .contains(&"handoff:gone is named as a cause and was not found".to_string()));
}

#[test]
fn links_are_followed_sixty_four_hops_and_no_further() {
    let chain = |length: u32| {
        let mut steps: Vec<Step> = (1..=length)
            .map(|i| {
                let mut step = Step::new(link(&format!("statement:s{i}")), 1);
                step.standing = Some(Standing::Verified);
                step.causes = Link::parse(&format!("statement:s{}", i + 1))
                    .filter(|_| i < length)
                    .into_iter()
                    .collect();
                step
            })
            .collect();
        if let Some(last) = steps.last_mut() {
            last.standing = Some(Standing::Refuted);
        }
        let mut failed = step(1, "Bash: a", Outcome::Failed);
        failed.causes = vec![link("statement:s1")];
        steps.push(failed);
        read(steps, "event:e0001")
    };
    assert_eq!(chain(MAX_HOPS).suspects.len(), 1);
    let far = chain(MAX_HOPS + 1);
    assert!(far.suspects.is_empty());
    assert!(far.gaps.iter().any(|gap| gap.contains("more than 64")));
}

/// A small deterministic shuffle.
fn shuffled<T: Clone>(items: &[T], mut seed: u64) -> Vec<T> {
    let mut items = items.to_vec();
    for i in (1..items.len()).rev() {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        items.swap(i, (seed >> 33) as usize % (i + 1));
    }
    items
}

#[test]
fn the_order_the_steps_come_in_does_not_change_the_answer() {
    let mut steps = refuted();
    for n in 10..60 {
        // Several steps share each millisecond.
        let mut more = step(n, &format!("Bash: {}", n % 7), Outcome::Ok);
        more.at_ms = 1600 + n / 5;
        more.seq = (n % 3) as i64;
        more.inputs = inputs(&[
            (InputKind::Memory, if n < 30 { "old" } else { "new" }),
            (InputKind::Model, if n < 40 { "m1" } else { "m2" }),
        ]);
        more.outcome = [Outcome::Ok, Outcome::Unknown, Outcome::Failed][(n % 3) as usize];
        steps.push(more);
    }
    // Two records of one step that differ.
    let mut twin = steps[20].clone();
    twin.error_class = Some(ErrorClass::Timeout);
    steps.push(twin);
    let trials: Vec<Trial> = (0..8)
        .map(|i| Trial {
            at_ms: i / 2,
            run: format!("r{i}"),
            changed: Category::Memory,
            step: None,
            baseline: i % 2 == 0,
            passed: i % 2 == 1,
            recorded_by: "x".into(),
        })
        .collect();
    let expected = analyze(&trace(steps.clone(), "event:e0003"), &trials);
    assert!(expected.suspects.len() > 2, "{:?}", summary(&expected));
    for seed in 1..40 {
        let shuffled_trace = trace(shuffled(&steps, seed), "event:e0003");
        assert_eq!(
            analyze(&shuffled_trace, &shuffled(&trials, seed)),
            expected,
            "seed {seed}"
        );
    }
}

#[test]
fn every_list_is_bounded_and_says_what_it_left_out() {
    let mut failed = step(5000, "Bash: a", Outcome::Failed);
    let mut steps: Vec<Step> = (0..40)
        .map(|i| {
            let mut statement = Step::new(link(&format!("statement:s{i}")), i);
            statement.standing = Some(Standing::Refuted);
            failed.causes.push(statement.id.clone());
            failed.causes.push(link(&format!("handoff:gone{i}")));
            statement
        })
        .collect();
    steps.extend((1..3000).map(|n| step(n, "Bash: b", Outcome::Ok)));
    steps.push(failed);
    let analysis = read(steps, "event:e5000");
    assert_eq!(analysis.suspects.len(), MAX_SUSPECTS);
    assert_eq!(analysis.suspects_total, 40);
    assert_eq!(analysis.gaps.len(), MAX_GAPS);
    assert!(analysis.gaps_total > 40);
    assert!(analysis.truncated);
    assert!(
        analysis.gaps[0].starts_with("1040 of 3040 steps"),
        "{:?}",
        analysis.gaps
    );
}

fn replays_of(changed: Category, step: Option<&str>, good: u32, bad: u32) -> Vec<Trial> {
    let one = |i: u32, baseline| Trial {
        at_ms: 1,
        run: format!("{baseline}{}{i}", changed.as_str()),
        changed,
        step: step.map(link),
        baseline,
        passed: !baseline,
        recorded_by: "x".into(),
    };
    (0..good)
        .map(|i| one(i, false))
        .chain((0..bad).map(|i| one(i, true)))
        .collect()
}

#[test]
fn only_replays_support_or_refute_a_suspect() {
    let trace = trace(refuted(), "event:e0003");
    let status = |trials: &[Trial]| {
        let analysis = analyze(&trace, trials);
        let of = |s: &&Suspect| s.step.id == link("statement:s1");
        analysis.suspects.iter().find(of).map(|s| s.status)
    };
    let supported = replays_of(Category::Statement, Some("statement:s1"), 3, 3);
    assert_eq!(status(&supported), Some(Status::Supported));
    assert_eq!(status(&supported[..5]), Some(Status::Suspected));
    let mut refuted = replays_of(Category::Statement, Some("statement:s1"), 5, 5);
    for trial in &mut refuted {
        trial.passed = false;
    }
    assert_eq!(status(&refuted), Some(Status::Refuted));
    assert_eq!(
        analyze(&trace, &refuted)
            .suspects
            .last()
            .map(|s| s.step.id.clone()),
        Some(link("statement:s1")),
        "a refuted suspect comes last"
    );
}

#[test]
fn replays_that_do_not_say_which_statement_change_no_status() {
    let trace = trace(refuted(), "event:e0003");
    let analysis = analyze(&trace, &replays_of(Category::Statement, None, 3, 3));
    assert!(analysis
        .suspects
        .iter()
        .all(|s| s.status == Status::Suspected));
    assert!(analysis
        .gaps
        .iter()
        .any(|gap| gap.contains("without saying which")));
    assert_eq!(analysis.trials[0].verdict, Verdict::Supported);
}

#[test]
fn replays_can_support_what_reading_did_not_see() {
    let trace = trace(refuted(), "event:e0003");
    let analysis = analyze(&trace, &replays_of(Category::Model, None, 3, 3));
    assert_eq!(analysis.suspects[0].category, Category::Model);
    assert_eq!(analysis.suspects[0].status, Status::Supported);
}

#[test]
fn a_failure_that_is_not_in_the_trace_is_said_to_be_missing() {
    let analysis = read(refuted(), "event:gone");
    assert!(analysis.failure.is_none() && analysis.suspects.is_empty());
    assert!(analysis.gaps[0].contains("event:gone"));
}

/// Steps of `A`, numbered by their place: a passed, failed or unread command each.
fn run_of(steps: &[(&str, Outcome)]) -> Vec<Step> {
    (1..)
        .zip(steps)
        .map(|(n, (label, outcome))| step(n, label, *outcome))
        .collect()
}

fn mode_changes_at(steps: &mut [Step], at: u64) {
    for step in steps {
        let mode = if step.at_ms < at * 1000 {
            "plan"
        } else {
            "edit"
        };
        step.inputs = inputs(&[(InputKind::PermissionMode, mode)]);
    }
}

fn edit_by(n: u64, session: &str, subagent: Option<&str>) -> Step {
    let mut edit = step(n, "Edit: lib.rs", Outcome::Ok);
    edit.session = Some(session.into());
    edit.subagent = subagent.map(str::to_string);
    edit.changes_code = true;
    edit
}

#[test]
fn what_steps_passed_on_since_comes_after_what_nothing_passed_on() {
    let mut steps = run_of(&[("Bash: ls", Outcome::Ok); 50]);
    mode_changes_at(&mut steps, 5);
    steps[49].outcome = Outcome::Failed;
    steps[49].error_class = Some(ErrorClass::CommandFailed);
    let mut edit = edit_by(49, "B", None);
    edit.id = link("event:edit");
    edit.at_ms += 1;
    steps.push(edit);
    let analysis = read(steps, "event:e0050");
    let (permission, code) = (Category::Permission, Category::Code);
    assert_eq!(
        summary(&analysis)[..2],
        [
            (code, "event:edit".to_string(), Confidence::Medium),
            (permission, "event:e0005".to_string(), Confidence::Medium),
        ]
    );
    // It is still the earliest step where a tracked input changed.
    assert_eq!(
        analysis.first_divergence.expect("one").0.id,
        link("event:e0005")
    );
}

#[test]
fn an_edit_since_the_same_command_passed_is_suspected_although_another_command_passed_after_it() {
    let commands = [
        ("Bash: cargo test", Outcome::Ok),
        ("", Outcome::Ok),
        ("Bash: ls", Outcome::Ok),
        ("Bash: cargo test", Outcome::Failed),
    ];
    let mut steps = run_of(&commands);
    steps[1] = edit_by(2, "B", None);
    steps[3].error_class = Some(ErrorClass::CommandFailed);
    let analysis = read(steps.clone(), "event:e0004");
    let edit = (Category::Code, "event:e0002".to_string(), Confidence::Low);
    assert_eq!(summary(&analysis)[0], edit);
    assert!(analysis.suspects[0].evidence[0].contains("after this command last passed"));
    assert!(analysis.suspects[0].swap.contains("event:e0001"));
    let trace = trace(steps.clone(), "event:e0004");
    assert_eq!(window(&trace), Some((1000, 4000)));

    // One that came after the last pass is a better suspect and does not hide the other.
    let mut late = edit_by(3, "C", None);
    late.id = link("event:late");
    late.at_ms += 1;
    steps.push(late);
    let analysis = read(steps, "event:e0004");
    let first = (Category::Code, "event:late".to_string(), Confidence::Medium);
    assert_eq!(summary(&analysis)[..2], [first, edit]);
    assert!(analysis.suspects[0].swap.contains("event:e0003"));
}

#[test]
fn an_edit_by_another_subagent_or_the_parent_of_the_session_is_suspected() {
    for (failing, editing) in [
        (Some("a"), Some("b")),
        (None, Some("b")),
        (Some("a"), None),
        (Some("a"), Some("a")),
    ] {
        let mut steps = run_of(&[
            ("Bash: cargo test", Outcome::Ok),
            ("", Outcome::Ok),
            ("Bash: cargo test", Outcome::Failed),
        ]);
        for step in &mut steps {
            step.subagent = failing.map(str::to_string);
        }
        steps[1] = edit_by(2, "A", editing);
        steps[2].error_class = Some(ErrorClass::CommandFailed);
        let found = summary(&read(steps, "event:e0003"));
        let edit = (
            Category::Code,
            "event:e0002".to_string(),
            Confidence::Medium,
        );
        assert_eq!(
            found.contains(&edit),
            failing != editing,
            "{failing:?} {editing:?}: {found:?}"
        );
    }
}

#[test]
fn an_unchanged_record_of_loaded_tools_does_not_clear_the_schemas() {
    let record = || {
        let mut set = InputSet::default();
        set.digest(&TraceKey::fixed(1), InputKind::ToolSchema, &[b"same"]);
        InForce::of(ShownBy::LoadedTools, &set)
    };
    let is_said = |analysis: &Analysis| {
        let said = "seen only as the record of loaded tools";
        analysis.gaps.iter().any(|gap| gap.contains(said))
    };
    let bad = pair(ErrorClass::SchemaValidation, record(), record());
    let medium = Some(Confidence::Medium);
    assert_eq!(confidence(&bad, Category::ToolSchema), medium);
    assert_eq!(confidence(&bad, Category::ToolCall), medium);
    assert!(is_said(&bad), "{:?}", bad.gaps);
    // It is no gap of a failure that the tools do not explain, or when the schemas were seen.
    assert!(!is_said(&pair(
        ErrorClass::CommandFailed,
        record(),
        record()
    )));
    assert!(!is_said(&pair(
        ErrorClass::SchemaValidation,
        all_same(),
        all_same()
    )));
}

#[test]
fn memory_that_one_kind_of_record_no_longer_shows_is_a_gap() {
    let mut before = inputs(&[(InputKind::Memory, "rules")]);
    let mut saved = InputSet::default();
    saved.digest(&TraceKey::fixed(1), InputKind::Memory, &[b"saved"]);
    before.show(ShownBy::SavedMemory, &saved);
    let mut after = before.clone();
    after.forget(InputKind::Memory, ShownBy::SavedMemory);
    let analysis = pair(ErrorClass::Other, before, after);
    let said = "input memory as cowork_memory_context shows it was not observed at the failed step";
    assert!(
        analysis.gaps.iter().any(|gap| gap == said),
        "{:?}",
        analysis.gaps
    );
}

#[test]
fn a_result_that_was_too_large_points_to_the_call_before_the_prompt() {
    let same = (all_same(), all_same());
    for (before, after) in [same, (InForce::default(), InForce::default())] {
        let analysis = pair(ErrorClass::ContextLimit, before, after);
        let (category, _, first) = summary(&analysis)[0].clone();
        assert_eq!((category, first), (Category::ToolCall, Confidence::High));
        assert!(confidence(&analysis, Category::Prompt) < Some(Confidence::High));
        assert!(analysis.suspects[0].swap.contains("corrected arguments"));
    }
}

#[test]
fn a_failed_step_that_nothing_passed_after_is_a_weak_suspect() {
    let read = |between: &[(&str, Outcome)]| {
        let mut steps = vec![
            ("Bash: ls", Outcome::Ok),
            ("Bash: npm install", Outcome::Failed),
        ];
        steps.extend(between);
        steps.push(("Bash: npm test", Outcome::Failed));
        let failure = format!("event:e{:04}", steps.len());
        read(run_of(&steps), &failure)
    };
    let install = (
        Category::ToolCall,
        "event:e0002".to_string(),
        Confidence::Low,
    );
    let analysis = read(&[]);
    assert_eq!(summary(&analysis), std::slice::from_ref(&install));
    assert!(analysis.suspects[0].evidence[0].contains("(1 failed steps)"));
    assert!(analysis.first_divergence.is_none());
    // The earliest of several, and none that a step passed after.
    let analysis = read(&[("Bash: npm ci", Outcome::Failed)]);
    assert_eq!(summary(&analysis), [install]);
    assert!(analysis.suspects[0].evidence[0].contains("(2 failed steps)"));
    assert!(read(&[("Bash: ls", Outcome::Ok)]).suspects.is_empty());
}

#[test]
fn a_model_that_was_asked_for_and_then_answered_is_one_change() {
    let model = |by, name: &str| {
        let mut set = InputSet::default();
        set.plain(InputKind::Model, name);
        (by, set)
    };
    let mut in_force = InForce::default();
    let mut steps = run_of(&[
        ("Bash: a", Outcome::Ok),
        ("inputs seen: model", Outcome::Unknown),
        ("model in use: two", Outcome::Unknown),
        ("Bash: b", Outcome::Ok),
        ("model in use: three", Outcome::Unknown),
        ("Bash: c", Outcome::Failed),
    ]);
    let shown = [
        Some(model(ShownBy::Response, "one")),
        Some(model(ShownBy::Model, "asked-two")),
        Some(model(ShownBy::Response, "two")),
        None,
        Some(model(ShownBy::Response, "three")),
        None,
    ];
    in_force.show(ShownBy::Model, &model(ShownBy::Model, "asked-one").1);
    for (step, shown) in steps.iter_mut().zip(shown) {
        if let Some((by, set)) = shown {
            in_force.show(by, &set);
        }
        step.inputs = in_force.clone();
    }
    let of_the_model = |steps: Vec<Step>, failure: &str| -> Vec<String> {
        summary(&read(steps, failure))
            .into_iter()
            .map(|(category, step, _)| {
                assert_eq!(category, Category::Model);
                step
            })
            .collect()
    };
    // The host went to the third one by itself after a step had passed on the second.
    assert_eq!(
        of_the_model(steps.clone(), "event:e0006"),
        ["event:e0005", "event:e0002"]
    );
    steps.truncate(4);
    steps[3].outcome = Outcome::Failed;
    assert_eq!(of_the_model(steps, "event:e0004"), ["event:e0002"]);
}

#[test]
fn baselines_alone_are_about_no_suspect() {
    let trace = trace(refuted(), "event:e0003");
    let analysis = analyze(&trace, &replays_of(Category::Statement, None, 0, 3));
    assert!(!analysis.gaps.iter().any(|gap| gap.contains("replays")));
    assert_eq!(
        suspected_steps(&trace, Category::Statement).len(),
        2,
        "{:?}",
        summary(&analysis)
    );
}
