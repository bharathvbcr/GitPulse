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
        siblings: Vec::new(),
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
    let forced = council.scope(&unscoped).unwrap();
    assert!(
        forced
            .warnings
            .iter()
            .any(|w| w.starts_with("Started over a refusal")),
        "{forced:?}"
    );
    unscoped.force = false;
    unscoped.edits = false;
    let reads = council.scope(&unscoped).unwrap();
    assert!(!reads.symbols_available);
    assert!(reads.reason.is_some());
    // Files the task names are found by the gate.
    let named = council.scope(&ask(&place, "Fix src/a.rs", &[])).unwrap();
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
    let sent = |refusal| run_command(|| Err::<(), _>(gate_refusal(refusal))).unwrap_err();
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
        .unwrap();
    assert!(
        scope
            .warnings
            .iter()
            .any(|w| w.contains("2 uncommitted files") && w.contains("without them")),
        "{scope:?}"
    );
}

#[test]
fn an_overlap_is_a_shared_file_or_a_folder_that_holds_it() {
    let theirs = |files: &[&str]| {
        vec![(
            "dlg-1".to_owned(),
            "First".to_owned(),
            files.iter().map(|f| (*f).to_owned()).collect::<Vec<_>>(),
        )]
    };
    let ours = ["src/a.rs".to_owned(), "docs".to_owned()];
    for (files, shared) in [
        (vec!["src/a.rs"], vec!["src/a.rs"]),
        (vec!["src"], vec!["src"]),
        (vec!["docs/x/y.md"], vec!["docs/x/y.md"]),
        (vec!["src/a.rs.bak", "doc", "src/ab"], vec![]),
    ] {
        let found = overlaps(&ours, &theirs(&files));
        let named: Vec<&str> = found
            .iter()
            .flat_map(|o| o.files.iter().map(String::as_str))
            .collect();
        assert_eq!(named, shared, "{files:?}");
    }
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
