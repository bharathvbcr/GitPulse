// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The app's own council against real repositories and a real board.

use super::*;
use crate::delegation::{DelegationDelivery, DelegationRole, DelegationStatus};
use crate::test_support::git_in;
use std::path::PathBuf;

/// A repository with a second worktree in it, as a delegation has.
struct Place {
    repo: PathBuf,
    lane: PathBuf,
    base: String,
    board: PathBuf,
    _env: crate::test_support::env::EnvBinding<'static>,
    _tmp: tempfile::TempDir,
}

fn place() -> Place {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
        .set("WAYLODE_CONFIG_DIR", root.join("config").to_str().unwrap())
        .set(crate::tool_config::TOOL_CONFIG_ENV, root.join("tools.json"))
        .invalidating(crate::tool_config::invalidate_cache);
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git_in(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(repo.join("src/b.rs"), "fn b() {}\n").unwrap();
    git_in(&repo, &["add", "-A"]);
    git_in(&repo, &["commit", "-qm", "first"]);
    let lane = root.join("lane");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "mavi/x-000000",
            lane.to_str().unwrap(),
        ],
    );
    Place {
        base: crate::engine::handoff::head_oid(&repo).unwrap(),
        repo,
        lane,
        board: root.join("board.sqlite"),
        _env: env,
        _tmp: tmp,
    }
}

fn council(board: Option<WorkbenchState>) -> DevCouncil {
    DevCouncil::new(board, Box::new(|_| {}))
}

fn ask(place: &Place, task: &str, files: &[&str]) -> ScopeAsk {
    ScopeAsk {
        repo_root: place.repo.to_string_lossy().into_owned(),
        branch: "mavi/y-111111".into(),
        title: "Work".into(),
        task: task.into(),
        files: files.iter().map(|f| (*f).to_owned()).collect(),
        edits: true,
        reviews: false,
        force: false,
        session: None,
        siblings: Vec::new(),
    }
}

fn sibling(files: &[&str], symbols: &[&str]) -> Sibling {
    let owned = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect();
    Sibling {
        id: "dlg-1".into(),
        title: "First".into(),
        files: owned(files),
        symbols: owned(symbols),
        edits: true,
    }
}

#[test]
fn work_on_unknown_files_is_refused_unless_it_only_reads_or_is_forced() {
    let place = place();
    let council = council(None);
    let mut unscoped = ask(&place, "Make it nicer", &[]);
    let refused = council.scope(&unscoped).unwrap_err();
    assert!(!refused.message().is_empty());
    // What the page reads to offer "Delegate anyway".
    let sent = crate::ipc_error::run_command(|| Err::<(), _>(refused)).unwrap_err();
    assert_eq!(sent.kind, crate::ipc_error::IpcErrorKind::PreflightBlocked);
    let detail = sent.detail.unwrap();
    assert_ne!(detail["code"], "branch_held");
    assert!(detail["override_hint"].is_string(), "{detail}");
    unscoped.force = true;
    let forced = council.scope(&unscoped).unwrap().scope;
    assert!(
        forced
            .warnings
            .iter()
            .any(|w| w.starts_with("Started over a refusal")),
        "{forced:?}"
    );
    unscoped.force = false;
    unscoped.edits = false;
    let reads = council.scope(&unscoped).unwrap().scope;
    assert!(!reads.symbols_available);
    assert!(reads.reason.is_some());
    // Files the task names are found by the gate.
    let named = council
        .scope(&ask(&place, "Fix src/a.rs", &[]))
        .unwrap()
        .scope;
    assert_eq!(named.files, ["src/a.rs"]);
    assert_eq!(named.warnings, [""; 0]);
    // No index was built here: unknown, and said.
    assert!(!named.symbols_available);
    assert!(named.reason.is_some());
}

/// `force` lifts neither a branch a restack holds nor missing trust, so the page
/// must be able to tell both from a refusal it does lift.
#[test]
fn a_refusal_force_cannot_lift_says_so() {
    use crate::ipc_error::{run_command, IpcErrorKind};
    use crate::preflight_policy::{LaunchGateRefusal, PreflightPolicyOutcome};
    let refusal = |code: &str, error| LaunchGateRefusal {
        code: code.into(),
        reason: "No.".into(),
        policy: PreflightPolicyOutcome {
            decision: crate::preflight_policy::PreflightGateDecision::Deny,
            allowed: false,
            overridden: false,
            code: Some(code.into()),
            blockers: vec!["No.".into()],
            warnings: Vec::new(),
            reason: Some("No.".into()),
            override_reason: None,
            override_hint: None,
        },
        inferred_scope: Default::default(),
        verdict: None,
        error,
    };
    let sent = |refusal| run_command(|| Err::<(), _>(gate_refusal(refusal, "/p"))).unwrap_err();
    let held = sent(refusal("branch_held", None));
    assert_eq!(held.kind, IpcErrorKind::PreflightBlocked);
    assert_eq!(
        held.detail,
        Some(json!({"code": "branch_held", "override_hint": null}))
    );
    let untrusted = CommandError::typed(IpcErrorKind::RepositoryTrustRequired, "Not trusted.");
    let untrusted = sent(refusal("preflight_error", Some(untrusted)));
    assert_eq!(untrusted.kind, IpcErrorKind::RepositoryTrustRequired);
}

#[test]
fn uncommitted_work_of_the_parent_is_named_as_missing() {
    let place = place();
    std::fs::write(place.repo.join("src/b.rs"), "fn c() {}\n").unwrap();
    std::fs::write(place.repo.join("new.txt"), "x").unwrap();
    let scope = council(None)
        .scope(&ask(&place, "Fix it", &["src/a.rs"]))
        .unwrap()
        .scope;
    assert!(
        scope
            .warnings
            .iter()
            .any(|w| w.contains("2 uncommitted files") && w.contains("without them")),
        "{scope:?}"
    );
    // The very file is refused, with what to do about it.
    let refused = council(None)
        .scope(&ask(&place, "Fix it", &["src/b.rs"]))
        .unwrap_err();
    assert!(
        refused.contains("uncommitted changes in src/b.rs. Commit them first"),
        "{}",
        refused.message()
    );
}

/// Waylode's edit hook claims each file a thread writes, for half an hour. That is
/// not in the way of what the same thread delegates, and is of what another one does.
#[test]
fn a_file_the_parent_edited_itself_is_not_held_against_it() {
    let place = place();
    let council = council(None);
    std::fs::write(place.repo.join("src/a.rs"), "fn a2() {}\n").unwrap();
    git_in(&place.repo, &["commit", "-qam", "second"]);
    let hook = |session: &str| {
        crate::insights::claims::record_observed(
            &place.repo,
            session,
            "src/a.rs",
            &place.repo.to_string_lossy(),
            crate::insights::claims::now_ms(),
        )
        .unwrap();
    };
    hook("parents-conversation");
    let mut theirs = ask(&place, "Fix it", &["src/a.rs"]);
    assert!(council.scope(&theirs).is_err());
    theirs.session = Some("parents-conversation".into());
    council.scope(&theirs).unwrap();
    hook("someone-else");
    let refused = council.scope(&theirs).unwrap_err();
    assert!(refused.contains("someone-else"), "{}", refused.message());
}

#[test]
fn an_overlap_is_a_shared_file_or_a_folder_that_holds_it() {
    let ours = ["src/a.rs".to_owned(), "docs".to_owned()];
    for (files, shared) in [
        (vec!["src/a.rs"], vec!["src/a.rs"]),
        (vec!["src"], vec!["src"]),
        (vec!["docs/x/y.md"], vec!["docs/x/y.md"]),
        (vec!["src/a.rs.bak", "doc", "src/ab"], vec![]),
    ] {
        let found = overlaps(&ours, &[sibling(&files, &[])]);
        let named: Vec<&str> = found
            .iter()
            .flat_map(|o| o.files.iter().map(String::as_str))
            .collect();
        assert_eq!(named, shared, "{files:?}");
    }
}

/// A task that names a symbol and no file is all there is to compare: a second one
/// about the same symbol is named before the first claimed it, and refused after.
#[test]
fn work_known_only_by_its_symbols_meets_other_work_on_them() {
    let place = place();
    let council = council(None);
    let mut second = ask(&place, "Also change `load_config`", &[]);
    let first = council
        .scope(&ask(&place, "Rename `load_config`", &[]))
        .unwrap();
    assert_eq!(first.symbols, ["load_config"]);
    assert_eq!(first.scope.files, [""; 0]);
    second.siblings = vec![sibling(&[], &["load_config"])];
    let named = council.scope(&second).unwrap().scope;
    assert!(
        named
            .warnings
            .contains(&"\"First\" is also about load_config.".to_owned()),
        "{named:?}"
    );

    let lane = |files: &[&str], symbols: &[&str]| Lane {
        id: "dlg-1".into(),
        worktree: place.lane.to_string_lossy().into_owned(),
        branch: "mavi/x-000000".into(),
        files: files.iter().map(|f| (*f).to_owned()).collect(),
        symbols: symbols.iter().map(|s| (*s).to_owned()).collect(),
    };
    council.claim(&lane(&[], &["load_config"])).unwrap();
    let refused = council.scope(&second).unwrap_err();
    assert!(
        refused.contains("mavi/x-000000") || refused.contains("dlg-1"),
        "{}",
        refused.message()
    );
    council.release(&lane(&[], &["load_config"]));
    council.scope(&second).unwrap();
    // Beside a file they do not narrow its claim.
    council
        .claim(&lane(&["src/a.rs"], &["load_config"]))
        .unwrap();
    assert!(council
        .scope(&ask(&place, "Change `other_thing` in src/a.rs", &[]))
        .is_err());
}

/// A word that only looks like code is in nobody's way: it is no claim, and no more
/// than a warning between siblings.
#[test]
fn a_word_that_looks_like_code_is_not_claimed() {
    let place = place();
    let council = council(None);
    let first = council
        .scope(&ask(&place, "Port the config loader to TypeScript", &[]))
        .unwrap();
    let lane = Lane {
        id: "dlg-1".into(),
        worktree: place.lane.to_string_lossy().into_owned(),
        branch: "mavi/x-000000".into(),
        files: first.scope.files.clone(),
        symbols: first.symbols.clone(),
    };
    council.claim(&lane).unwrap();
    council
        .scope(&ask(
            &place,
            "Fix the TypeScript examples in the docs",
            &["src/b.rs"],
        ))
        .unwrap();
    let mut second = ask(&place, "Check the TypeScript examples", &[]);
    let mut other = sibling(&[], &[]);
    other.symbols = first.symbols;
    second.siblings = vec![other];
    let warnings = council.scope(&second).unwrap().scope.warnings;
    assert_eq!(warnings, ["\"First\" is also about TypeScript."]);
    let lanes = crate::engine::agent_bus::list_lanes(&place.repo.to_string_lossy()).unwrap();
    assert!(lanes.is_empty(), "{lanes:?}");
    // Nothing was claimed, and letting go of it is no error.
    council.release(&lane);
}

/// Code is what the task writes as code, or the index has a declaration of.
#[test]
fn only_symbols_known_to_be_code_are_claimed() {
    let _devmap = crate::test_support::bind_real_devmap();
    let place = indexed();
    let council = council(None);
    let judged = council
        .scope(&ask(
            &place,
            "Make testBeta and testbetA use `otherThing`, `run_all(x)` and Config::load, not load_it, in TypeScript",
            &[],
        ))
        .unwrap();
    assert_eq!(judged.scope.files, [""; 0]);
    let known = ["Config::load", "otherThing", "run_all", "testBeta"];
    let mut all = known.to_vec();
    all.extend(["TypeScript?", "load_it?", "testbetA?"]);
    all.sort_unstable();
    let mut found = judged.symbols.clone();
    found.sort_unstable();
    assert_eq!(found, all);
    council
        .claim(&Lane {
            id: "dlg-1".into(),
            worktree: place.lane.to_string_lossy().into_owned(),
            branch: "mavi/x-000000".into(),
            files: Vec::new(),
            symbols: judged.symbols,
        })
        .unwrap();
    let lanes = crate::engine::agent_bus::list_lanes(&place.repo.to_string_lossy()).unwrap();
    let mut claimed = lanes[0].claimed_symbols.clone();
    claimed.sort_unstable();
    assert_eq!(claimed, known);
}

#[test]
fn a_sibling_whose_files_are_unknown_is_named_once() {
    let mut scope = DelegationScope {
        files: vec!["src/a.rs".into()],
        ..Default::default()
    };
    let unknown = [sibling(&[], &[])];
    compare(&mut scope, &[], true, &unknown);
    compare(&mut scope, &[], true, &unknown);
    assert_eq!(
        scope.warnings,
        ["It is not known which files \"First\" will change, so the two may overlap."]
    );
    // Work that only reads meets nobody.
    scope.warnings.clear();
    compare(&mut scope, &[], false, &unknown);
    let mut reads = sibling(&[], &[]);
    reads.edits = false;
    compare(&mut scope, &[], true, &[reads]);
    assert_eq!(scope.warnings, [""; 0]);
}

/// Claims do what they are for: other work on the file is refused while they
/// stand, and passes once they are released.
#[test]
fn claimed_files_are_refused_to_others_until_released() {
    let place = place();
    let council = council(None);
    let lane = Lane {
        id: "dlg-1".into(),
        worktree: place.lane.to_string_lossy().into_owned(),
        branch: "mavi/x-000000".into(),
        files: vec!["src/a.rs".into()],
        symbols: Vec::new(),
    };
    let theirs = ask(&place, "Fix it", &["src/a.rs"]);
    council.scope(&theirs).unwrap();
    council.claim(&lane).unwrap();
    let refused = council.scope(&theirs).unwrap_err();
    assert!(refused.contains("src/a.rs"), "{}", refused.message());
    council
        .scope(&ask(&place, "Fix it", &["src/b.rs"]))
        .unwrap();
    council.release(&lane);
    council.scope(&theirs).unwrap();
}

/// An app that crashed releases nothing. Its claims count until its process is gone,
/// not for the hours they are written for.
#[test]
fn a_claim_belongs_to_the_process_that_made_it() {
    let place = place();
    let council = council(None);
    council
        .claim(&Lane {
            id: "dlg-1".into(),
            worktree: place.lane.to_string_lossy().into_owned(),
            branch: "mavi/x-000000".into(),
            files: vec!["src/a.rs".into()],
            symbols: Vec::new(),
        })
        .unwrap();
    let lanes = crate::engine::agent_bus::list_lanes(&place.repo.to_string_lossy()).unwrap();
    assert_eq!(lanes[0].owner_pid, Some(std::process::id()));
    assert!(lanes[0].owner_proc_start_ns.is_some());
}

/// One child after another of a parent that commits as it goes, with an index that is a
/// commit behind: a child that holds nothing yet, or whose work is merged, is not in the
/// way of the next, and one with work of its own near the files is.
#[test]
fn a_parent_can_delegate_again_with_an_index() {
    let _devmap = crate::test_support::bind_real_devmap();
    let place = indexed();
    let council = council(None);
    let child = |name: &str| {
        let path = place.repo.with_file_name(name);
        let made = path.to_str().unwrap();
        git_in(&place.repo, &["worktree", "add", "-qb", name, made]);
        path
    };
    let next = |files: &[&str]| council.scope(&ask(&place, "Go on", files));
    std::fs::write(
        place.repo.join("src/b.ts"),
        "export function beta() {\n  return 2;\n}\n",
    )
    .unwrap();
    git_in(&place.repo, &["commit", "-qam", "second"]);

    child("idle");
    next(&["src/a.ts"]).unwrap();
    next(&["notes.txt"]).unwrap();
    let works = child("works");
    std::fs::write(
        works.join("src/b.ts"),
        "export function beta() {\n  return 3;\n}\n",
    )
    .unwrap();
    // Bound to what that child changes, and not the file itself.
    assert!(next(&["src/a.ts"]).is_err());
    next(&["notes.txt"]).unwrap();
    git_in(&works, &["commit", "-qam", "third"]);
    assert!(next(&["src/a.ts"]).is_err());
    git_in(&place.repo, &["merge", "-q", "--ff-only", "works"]);
    let scope = next(&["src/a.ts"]).unwrap().scope;
    assert_eq!(scope.warnings, [""; 0]);
}

/// A repository with an index: `src/a.ts` and `src/b.test.ts` call into `src/b.ts`.
fn indexed() -> Place {
    let mut place = place();
    for (file, text) in [
        ("src/b.ts", "export function beta() {\n  return 1;\n}\n"),
        (
            "src/a.ts",
            "import { beta } from \"./b\";\nexport function alpha() {\n  return beta();\n}\n",
        ),
        (
            "src/b.test.ts",
            "import { beta } from \"./b\";\nexport function testBeta() {\n  return beta();\n}\n",
        ),
        ("notes.txt", "x\n"),
        (".gitignore", ".devmap/\n.devcouncil/\n"),
    ] {
        std::fs::write(place.repo.join(file), text).unwrap();
    }
    git_in(&place.repo, &["add", "-A"]);
    git_in(&place.repo, &["commit", "-qm", "code"]);
    let built = crate::devmap::cli::build(&place.repo.to_string_lossy()).unwrap();
    assert!(built.ok, "{built:?}");
    place.base = crate::engine::handoff::head_oid(&place.repo).unwrap();
    git_in(&place.lane, &["reset", "-q", "--hard", &place.base]);
    place
}

#[test]
fn with_an_index_a_scope_names_what_its_files_are_bound_to() {
    let _devmap = crate::test_support::bind_real_devmap();
    let place = indexed();
    let mut b = ask(&place, "Fix it", &["src/b.ts"]);
    b.siblings = vec![sibling(&["src/a.ts"], &[])];
    let scope = council(None).scope(&b).unwrap().scope;
    assert!(scope.symbols_available, "{scope:?}");
    assert_eq!(scope.reason, None);
    assert_eq!(scope.overlaps, []);
    assert_eq!(
        scope.warnings,
        ["src/b.ts is bound to src/a.ts, which \"First\" works on."]
    );
    let brief = council(None).brief(&place.repo, "Change the function beta");
    assert!(brief.contains("src/b.ts"), "{brief}");
}

#[test]
fn with_an_index_an_outcome_names_what_the_change_reaches() {
    let _devmap = crate::test_support::bind_real_devmap();
    let place = indexed();
    crate::codeintel::provision_worktree_devmap_zero_copy(&place.repo, &place.lane).unwrap();
    std::fs::write(
        place.lane.join("src/b.ts"),
        "export function beta() {\n  return 2;\n}\n",
    )
    .unwrap();
    git_in(&place.lane, &["commit", "-qam", "change beta"]);
    let outcome = council(None).outcome(&place.lane, &place.base);
    assert_eq!(outcome.files, ["src/b.ts"], "{outcome:?}");
    assert!(outcome.impact_available, "{outcome:?}");
    assert!(outcome.impacted > 0, "{outcome:?}");
    assert_eq!(outcome.affected_tests, ["src/b.test.ts"]);
    assert!(!outcome.run_full_suite, "{outcome:?}");
}

/// Only a whole answer is one. Everything short of that leaves the full suite to run,
/// and the impact unknown unless the other answer is whole.
#[test]
fn an_answer_with_a_gap_is_never_a_whole_one() {
    use crate::codeintel::blast::{CodeintelBlastPayload, CodeintelBlastScope};
    use crate::codeintel::{
        CodeintelAffectedTest, CodeintelAffectedTests, CodeintelBlastRadius, CodeintelResponse,
    };
    struct Case {
        tests: CodeintelAffectedTests,
        blast: CodeintelBlastPayload,
        facts: GitFacts,
    }
    let test = |at: usize| CodeintelAffectedTest {
        path: format!("t{at}"),
        depth: 1,
        symbols: Vec::new(),
        reached_symbols: 1,
    };
    let judged = |change: &dyn Fn(&mut Case)| {
        let mut case = Case {
            tests: CodeintelAffectedTests {
                available: true,
                reason: None,
                targets: Vec::new(),
                tests: CodeintelResponse::ok(vec![test(0)], 1, 1, false),
                blast_radius: CodeintelBlastRadius {
                    seeds: Vec::new(),
                    unmatched_targets: Vec::new(),
                    layers: CodeintelResponse::ok(Vec::new(), 0, 0, false),
                    total_impacted: 3,
                },
                fail_closed: false,
                fail_closed_reason: None,
            },
            blast: CodeintelBlastPayload {
                response: CodeintelResponse::ok(Vec::new(), 7, 0, false),
                change: String::new(),
                complete: true,
                seeds: Vec::new(),
                unattributed: Vec::new(),
                impacted: Vec::new(),
                files: Vec::new(),
                modules: Vec::new(),
                affected_tests: Vec::new(),
                owners: Vec::new(),
                scope: Some(CodeintelBlastScope {
                    indexed_head: "h".into(),
                    change: String::new(),
                    changed_files_count: 1,
                    seed_count: 1,
                    unattributed_count: 0,
                    refusals: Vec::new(),
                }),
            },
            facts: GitFacts {
                head: "h".into(),
                commits: 1,
                files: vec!["a".into()],
                uncommitted: 0,
            },
        };
        change(&mut case);
        let mut outcome = DelegationOutcome::default();
        weigh(case.tests, &case.blast, &case.facts, &mut outcome);
        outcome
    };
    let known = |outcome: &DelegationOutcome| {
        (
            outcome.run_full_suite,
            outcome.impact_available.then_some(outcome.impacted),
        )
    };

    assert_eq!(known(&judged(&|_| {})), (false, Some(7)));
    // The change-set answer has a gap: the tests' own count stands in for it.
    let no_blast: [&dyn Fn(&mut Case); 5] = [
        &|c| c.blast.complete = false,
        &|c| c.blast.response.truncated = true,
        &|c| c.blast.scope = None,
        &|c| c.blast.scope.as_mut().unwrap().indexed_head = "older".into(),
        &|c| c.facts.uncommitted = 1,
    ];
    for (at, change) in no_blast.iter().enumerate() {
        assert_eq!(known(&judged(*change)), (false, Some(3)), "blast {at}");
    }
    // The tests' answer has one: the suite runs whole, and with both short of whole
    // nothing is known.
    let no_tests: [&dyn Fn(&mut Case); 5] = [
        &|c| c.tests.available = false,
        &|c| {
            c.tests.fail_closed = true;
            c.tests.fail_closed_reason = Some("the map is stale.".into());
        },
        &|c| c.tests.tests.truncated = true,
        &|c| c.tests.tests.walk_incomplete = Some("stopped".into()),
        &|c| c.tests.tests.items = (0..=MAX_TESTS).map(test).collect(),
    ];
    for (at, change) in no_tests.iter().enumerate() {
        assert_eq!(known(&judged(*change)), (true, Some(7)), "tests {at}");
        let neither = judged(&|c| {
            change(c);
            c.blast.complete = false;
        });
        assert_eq!(known(&neither), (true, None), "tests {at}");
        assert!(neither.impact_reason.is_some(), "tests {at}");
        assert!(neither.affected_tests.len() <= MAX_TESTS);
        if at == 1 {
            assert_eq!(neither.impact_reason.as_deref(), Some("the map is stale."));
        }
    }
}

#[test]
fn an_outcome_counts_what_changed_and_never_calls_the_unknown_clean() {
    let place = place();
    let council = council(None);
    let same = council.outcome(&place.lane, &place.base);
    assert_eq!((same.commits, same.uncommitted), (0, 0));
    assert!(same.impact_available && same.impacted == 0 && !same.run_full_suite);

    std::fs::write(place.lane.join("src/a.rs"), "fn a2() {}\n").unwrap();
    git_in(&place.lane, &["commit", "-qam", "second"]);
    std::fs::write(place.lane.join("new file.txt"), "x").unwrap();
    let changed = council.outcome(&place.lane, &place.base);
    assert_eq!((changed.commits, changed.uncommitted), (1, 1));
    assert_eq!(changed.files, ["new file.txt", "src/a.rs"]);
    assert!(!changed.impact_available);
    assert_eq!(
        changed.impact_reason.as_deref(),
        Some("this repository has no code index.")
    );
    assert!(changed.run_full_suite);

    let gone = council.outcome(&place.lane.join("nowhere"), &place.base);
    assert_eq!(gone.head_oid, None);
    assert!(!gone.impact_available && gone.run_full_suite && gone.impact_reason.is_some());
}

#[test]
fn a_brief_without_an_index_is_one_honest_line() {
    let place = place();
    let brief = council(None).brief(&place.lane, "Fix src/a.rs");
    assert!(
        brief.starts_with("No code index was read for this task: "),
        "{brief}"
    );
    assert_eq!(brief.lines().count(), 1, "{brief}");
}

fn delegation(place: &Place, backend: DelegateBackend, title: &str) -> Delegation {
    Delegation {
        id: format!("dlg-{}", sequence()),
        parent_key: "p".into(),
        child_key: "1f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b".into(),
        session_id: Some("mavi-1".into()),
        title: title.into(),
        role: DelegationRole::General,
        backend,
        launcher_id: None,
        model: None,
        mode: "ask".into(),
        status: DelegationStatus::Working,
        task: format!("{title}, please"),
        repo_root: place.repo.to_string_lossy().into_owned(),
        worktree: Some(place.lane.to_string_lossy().into_owned()),
        branch: Some("mavi/x-000000".into()),
        base_oid: Some(place.base.clone()),
        conversation_id: None,
        result: None,
        result_truncated: false,
        error: None,
        delivery: DelegationDelivery::None,
        created_at_ms: 1,
        started_at_ms: None,
        finished_at_ms: None,
        turns: 1,
        review_of: None,
        review: None,
        scope: None,
        outcome: None,
        record: None,
    }
}

fn run(delegation: Delegation, task_id: Option<&str>) -> RunAsk {
    RunAsk {
        delegation,
        task_id: task_id.map(str::to_owned),
        // Each start of an agent is a session of its own.
        session: format!("mavi-{}", sequence()),
        // A process that is there: this one.
        process_id: Some(std::process::id()),
    }
}

#[test]
fn a_run_is_opened_and_closed_on_a_registered_repositorys_board() {
    let place = place();
    let board = WorkbenchState::for_profile(&place.board);
    let council = council(Some(board.clone()));
    let d = delegation(&place, DelegateBackend::Claude, "Sort the invoices");

    // No board, then a board that does not know the repository: neither is
    // made, and the reason is said.
    let (record, ticket) = council.record_start(&run(d.clone(), None));
    assert_eq!(record.state, DelegationRecordState::NotRecorded);
    assert_eq!(
        record.reason.as_deref(),
        Some("There is no Work board yet.")
    );
    assert!(ticket.is_none() && !place.board.exists());
    let store = board.open_writable_upgraded().unwrap();
    let (record, _) = council.record_start(&run(d.clone(), None));
    assert_eq!(
        record.reason.as_deref(),
        Some("This repository is not on the Work board.")
    );

    let local = intake::resolve(&d.repo_root).unwrap();
    intake::register(&store, &local, "repo", "register").unwrap();
    let (record, ticket) = council.record_start(&run(d.clone(), None));
    assert_eq!(record.state, DelegationRecordState::Recorded, "{record:?}");
    let get = |method: &str, id: &str| {
        crate::workbench::query(&store, method, &json!({"id": id}).to_string()).unwrap()["item"]
            .clone()
    };
    let run_id = record.run_id.clone().unwrap();
    let open = get("runs.get", &run_id);
    assert_eq!(open["state"], "running");
    assert_eq!(open["kind"], "mavi");
    assert_eq!(open["mavi_thread_key"], d.child_key.as_str());
    // It is what the child's agent acts as, so other agents are not shown it.
    let seen = crate::mcp::board_view_of(&place.board, &d.repo_root);
    assert_eq!(seen["runs"][0]["id"], run_id.as_str(), "{seen}");
    assert!(!seen.to_string().contains(&d.child_key), "{seen}");
    let item = record.task_id.clone().unwrap();
    assert_eq!(get("items.get", &item)["title"], "Sort the invoices");
    council
        .record_finish(ticket.clone().unwrap(), Ending::Completed)
        .unwrap();
    assert_eq!(get("runs.get", &run_id)["state"], "exited");
    // Closed already, by the sweep for one: nothing to report.
    council
        .record_finish(ticket.unwrap(), Ending::Stopped)
        .unwrap();

    // A later message goes on with the same item.
    let mut again = d.clone();
    again.record = Some(record);
    let (second, ticket) = council.record_start(&run(again, None));
    assert_eq!(second.task_id, Some(item.clone()), "{second:?}");
    assert_eq!(second.state, DelegationRecordState::Recorded, "{second:?}");
    assert_ne!(second.run_id, Some(run_id));
    council
        .record_finish(ticket.unwrap(), Ending::Failed)
        .unwrap();

    // Work the board already has is not filed twice, and is named.
    let twin = delegation(&place, DelegateBackend::Claude, "Sort the invoices");
    let (record, _) = council.record_start(&run(twin.clone(), None));
    assert_eq!(record.state, DelegationRecordState::NotRecorded);
    let reason = record.reason.unwrap();
    assert!(
        reason.contains(&item) && reason.contains("task_id"),
        "{reason}"
    );
    let (record, ticket) = council.record_start(&run(twin, Some(&item)));
    assert_eq!(record.task_id, Some(item), "{record:?}");
    council
        .record_finish(ticket.unwrap(), Ending::Stopped)
        .unwrap();

    let acp = delegation(&place, DelegateBackend::Acp, "Something else");
    let (record, _) = council.record_start(&run(acp, None));
    assert_eq!(record.state, DelegationRecordState::NotRecorded);
    assert!(record.reason.unwrap().contains("custom ACP"));
}
