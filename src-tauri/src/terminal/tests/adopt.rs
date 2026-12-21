// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A child spawned through orchestration is shown by the view that adopts it
//! (`attach_session`). A child that starts at a size other than the one it is
//! shown at is resized on adoption, which sends it a `SIGWINCH` and has a
//! full-screen program repaint over a screen the replay already drew.
use super::{init_test_repo, recording, wait_until};
use crate::terminal::orchestrate::{execute, OrchestrateCall};
use crate::terminal::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn seen(log: &Arc<Mutex<Vec<Vec<u8>>>>) -> String {
    String::from_utf8_lossy(&log.lock().unwrap().concat()).into_owned()
}

fn spawn_call(
    repo: &str,
    parent: &str,
    token: &str,
    size: (Option<u16>, Option<u16>),
    split: bool,
) -> OrchestrateCall {
    OrchestrateCall::Spawn {
        repo_path: repo.into(),
        caller_session_id: Some(parent.into()),
        caller_token: Some(token.into()),
        external_caller_id: None,
        launcher: Some("shell".into()),
        cwd: None,
        // The child reports the size its PTY has, over and over: an
        // interactive shell never sees a `SIGWINCH` while a job runs, so a
        // trap would show nothing. The doubled quotes keep the echoed command
        // line from reading as the output it prints.
        command: Some("echo rea''dy; while :; do stty size; sleep 0.1; done".into()),
        prompt: None,
        title: None,
        split: Some(split),
        rows: size.0,
        cols: size.1,
        agent: None,
        name: None,
        labels: None,
        outlive_parent: None,
        isolate_worktree: None,
        worktree_branch: None,
        pool_id: None,
        claimed_files: None,
        claimed_symbols: None,
        force: None,
    }
}

/// The size a caller asks a child to start at: `(rows, cols)`, either optional.
type ChildSize = (Option<u16>, Option<u16>);

/// Spawns one child of a parent per entry of `children` back to back (the
/// parent's pane is `parent_size` and the view has reported `hints`), then
/// adopts each at the grid it names and returns what each adopting view was
/// shown and kept seeing.
fn adopt_all(
    parent_size: (u16, u16),
    hints: &[(u16, u16)],
    split: bool,
    children: &[(ChildSize, (u16, u16))],
) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let repo = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let state = TerminalSessions::default();
    let ui = crate::terminal::orchestrate::tests::TestUiSink::default();
    let parent = "term-93001-1";
    let token = state
        .orchestration
        .register_test_parent(parent, std::path::Path::new(&repo));
    state
        .orchestration
        .resize(parent, parent_size.0, parent_size.1);
    assert!(state.orchestration.set_split_child_grids(parent, hints, 0));
    let ids: Vec<String> = children
        .iter()
        .map(|(size, _)| {
            let spawned = execute(&state, &ui, spawn_call(&repo, parent, &token, *size, split))
                .expect("the parent spawns a child");
            spawned["child_session_id"].as_str().unwrap().to_string()
        })
        .collect();
    // A `rows cols` line is the child reporting the grid it was spawned at.
    // Waiting for it, not for `ready`, means the attach cannot land before
    // the first `stty` has run and leave the starting grid unprinted.
    let reported = |text: &str| {
        text.lines().any(|line| {
            let mut fields = line.split_whitespace();
            matches!(
                (fields.next(), fields.next(), fields.next()),
                (Some(rows), Some(cols), None)
                    if rows.parse::<u16>().is_ok() && cols.parse::<u16>().is_ok()
            )
        })
    };
    let read_child = |child: &str| {
        execute(
            &state,
            &ui,
            OrchestrateCall::Read {
                repo_path: repo.clone(),
                caller_session_id: Some(parent.into()),
                caller_token: Some(token.clone()),
                external_caller_id: None,
                child_session_id: child.to_string(),
                max_lines: None,
                offset_lines: None,
                grep: None,
                last_command_only: None,
            },
        )
        .map(|read| read["text"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default()
    };
    ids.iter()
        .zip(children)
        .map(|(child, (_, shown_at))| {
            assert!(
                wait_until(Duration::from_secs(20), || reported(&read_child(child))),
                "the child never reported its grid: {:?}",
                read_child(child)
            );
            let (view, shown) = recording();
            attach_session(&state, child, shown_at.0, shown_at.1, view)
                .expect("the view adopts it");
            std::thread::sleep(Duration::from_millis(800));
            let after = seen(&shown);
            let _ = kill_session(&state, child, KillOrigin::Unspecified);
            after
        })
        .collect()
}

/// One child: see `adopt_all`.
fn adopt(
    parent_size: (u16, u16),
    hint: Option<(u16, u16)>,
    split: bool,
    child_size: ChildSize,
    shown_at: (u16, u16),
) -> String {
    let hints: Vec<(u16, u16)> = hint.into_iter().collect();
    adopt_all(parent_size, &hints, split, &[(child_size, shown_at)]).remove(0)
}

/// The defect: a child with no size of its own started at 28x100 whatever its
/// parent's pane was, so adopting it into the same panel resized it.
#[test]
fn a_child_with_no_size_of_its_own_starts_at_its_parents_grid_and_adoption_resizes_nothing() {
    let after = adopt((36, 120), None, true, (None, None), (36, 120));
    assert!(
        after.contains("36 120"),
        "the child reports the grid it is shown at: {after:?}"
    );
    // `rows cols` of the default grid, and of the nudge's one column off.
    for resized in ["28 100", "36 119"] {
        assert!(
            !after.contains(resized),
            "adoption resized the child through {resized}: {after:?}"
        );
    }
}

/// Positive control: a child that was given another size is still resized to
/// the one it is shown at, so the silence above is the spawn size and not a
/// trap that never fires.
#[test]
fn a_child_adopted_at_another_size_is_still_resized() {
    let after = adopt((36, 120), None, true, (Some(28), Some(100)), (36, 120));
    assert!(
        after.contains("28 100") && after.contains("36 120"),
        "the child was resized from the grid it started at: {after:?}"
    );
}

/// The split child is shown in a pane smaller than its parent's. The view said
/// which grid that pane has, so the child starts at it and adoption is silent.
#[test]
fn a_split_child_starts_at_the_grid_its_view_reported_and_adoption_resizes_nothing() {
    let after = adopt((36, 120), Some((36, 58)), true, (None, None), (36, 58));
    assert!(
        after.contains("36 58"),
        "the child reports the grid it is shown at: {after:?}"
    );
    for resized in ["36 120", "36 57"] {
        assert!(
            !after.contains(resized),
            "adoption resized the child through {resized}: {after:?}"
        );
    }
}

/// A child that is not split goes where the parent is, so the split pane's
/// grid is not its size.
#[test]
fn a_child_that_is_not_split_ignores_the_split_grid() {
    let after = adopt((36, 120), Some((36, 58)), false, (None, None), (36, 120));
    assert!(
        !after.contains("36 58") && !after.contains("36 119"),
        "a tab child started at the split pane's grid: {after:?}"
    );
}

/// An agent spawns children back to back, inside the view's debounce, so the
/// second is spawned before the view has laid the first out. The view reported
/// a grid per child it expects, and each child starts at its own: the second
/// is not started at the first's pane's grid and resized when it is adopted
/// into the three-pane stack. Pre-fix, both took the one reported grid.
#[test]
fn children_spawned_back_to_back_each_start_at_their_own_panes_grid() {
    let after = adopt_all(
        (36, 120),
        &[(36, 58), (18, 58)],
        true,
        &[((None, None), (36, 58)), ((None, None), (18, 58))],
    );
    assert!(
        after[0].contains("36 58"),
        "the first child: {:?}",
        after[0]
    );
    assert!(
        after[1].contains("18 58"),
        "the second child: {:?}",
        after[1]
    );
    for (child, resized) in [(0, "36 120"), (1, "36 58"), (1, "18 57")] {
        assert!(
            !after[child].contains(resized),
            "adopting child {child} resized it through {resized}: {:?}",
            after[child]
        );
    }
}

/// The grid entry a spawn took comes back when the spawn fails after the entry
/// is taken and before the child is announced (what a failed first-command
/// write does), so the next child starts at the pane its entry named. Spending
/// the entry any earlier than the announcement leaves the next child one pane
/// ahead of the view's layout.
#[test]
fn a_spawn_that_fails_gives_its_grid_entry_back_to_the_next_child() {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let repo = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let state = TerminalSessions::default();
    let ui = crate::terminal::orchestrate::tests::TestUiSink::default();
    let parent = "term-93005-1";
    let token = state
        .orchestration
        .register_test_parent(parent, std::path::Path::new(&repo));
    state.orchestration.resize(parent, 36, 120);
    assert!(state
        .orchestration
        .set_split_child_grids(parent, &[(36, 58), (18, 58), (12, 58)], 0));
    let spawn_in = |fail: bool| {
        crate::terminal::orchestrate::FAIL_BEFORE_ANNOUNCE.with(|cell| cell.set(fail));
        let result = execute(
            &state,
            &ui,
            spawn_call(&repo, parent, &token, (None, None), true),
        );
        crate::terminal::orchestrate::FAIL_BEFORE_ANNOUNCE.with(|cell| cell.set(false));
        result
    };
    let first = spawn_in(false).expect("the first child spawns");
    assert!(
        spawn_in(true).is_err(),
        "the spawn fails after it took an entry"
    );
    let third = spawn_in(false).expect("the next child spawns");
    let grid_of = |spawned: &serde_json::Value| {
        let child = spawned["child_session_id"].as_str().unwrap().to_string();
        let read = || {
            execute(
                &state,
                &ui,
                OrchestrateCall::Read {
                    repo_path: repo.clone(),
                    caller_session_id: Some(parent.into()),
                    caller_token: Some(token.clone()),
                    external_caller_id: None,
                    child_session_id: child.clone(),
                    max_lines: None,
                    offset_lines: None,
                    grep: None,
                    last_command_only: None,
                },
            )
            .map(|read| read["text"].as_str().unwrap_or_default().to_string())
            .unwrap_or_default()
        };
        let text = std::cell::RefCell::new(String::new());
        assert!(
            wait_until(Duration::from_secs(20), || {
                *text.borrow_mut() = read();
                text.borrow().lines().any(|l| {
                    l.split_whitespace().count() == 2
                        && l.split_whitespace().all(|f| f.parse::<u16>().is_ok())
                })
            }),
            "the child never reported its grid"
        );
        let _ = kill_session(&state, &child, KillOrigin::Unspecified);
        text.into_inner()
    };
    assert!(
        grid_of(&first).contains("36 58"),
        "the first child takes the first entry"
    );
    let text = grid_of(&third);
    assert!(
        text.contains("18 58") && !text.contains("12 58"),
        "the child after the refused spawn starts at the entry the refused one gave back: {text:?}"
    );
}

/// What the view lays children out from is the `terminal-child-spawned` event,
/// and it tells the backend how far it got with the `split_grid_seq` that event
/// carries. A split child announces one whether or not the report had an entry
/// left for it (a child past the list still takes a pane in the view's
/// layout), and the field is on the wire under that name; a non-split child
/// announces none.
#[test]
fn every_split_child_announces_its_sequence_number_on_the_wire() {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let repo = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let state = TerminalSessions::default();
    let ui = crate::terminal::orchestrate::tests::TestUiSink::default();
    let parent = "term-93007-1";
    let token = state
        .orchestration
        .register_test_parent(parent, std::path::Path::new(&repo));
    state.orchestration.resize(parent, 36, 120);
    assert!(state
        .orchestration
        .set_split_child_grids(parent, &[(36, 58)], 0));
    let mut children = Vec::new();
    for split in [true, true, false] {
        let spawned = execute(
            &state,
            &ui,
            spawn_call(&repo, parent, &token, (None, None), split),
        )
        .expect("the parent spawns a child");
        children.push(spawned["child_session_id"].as_str().unwrap().to_string());
    }
    let payloads = ui.spawned.lock().unwrap().clone();
    let seqs: Vec<Option<u64>> = payloads.iter().map(|p| p.split_grid_seq).collect();
    assert_eq!(
        seqs,
        [Some(1), Some(2), None],
        "the second split child took no entry and still has a place in the layout"
    );
    let wire = serde_json::to_value(&payloads[0]).unwrap();
    assert_eq!(
        wire["split_grid_seq"], 1,
        "the field the view reads: {wire}"
    );
    assert!(
        serde_json::to_value(&payloads[2])
            .unwrap()
            .get("split_grid_seq")
            .is_none(),
        "a non-split child carries no sequence"
    );
    for child in children {
        let _ = kill_session(&state, &child, KillOrigin::Unspecified);
    }
}
