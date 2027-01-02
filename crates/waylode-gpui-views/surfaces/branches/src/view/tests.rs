// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The views over the repository in memory: what a press sends, what a failure
//! shows, and what is dropped when the repository changes.

use std::sync::Arc;

use gpui::{px, size, AppContext as _, Context, Entity, Modifiers, MouseButton, TestAppContext};
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::{Destination, MemoryPrefs, SurfaceEvent, ToastKind};

use super::{bind_keys, CommitTarget, HistoryRequest, RemotesView, Repo, Sidebar};
use crate::backend::{MemoryBackend, MemoryState};
use crate::wire::*;

type Side<'a, E = SurfaceEvent> = Ui<'a, Sidebar, E>;
type Remotes<'a, E = SurfaceEvent> = Ui<'a, RemotesView, E>;

fn local(name: &str) -> BranchInfo {
    BranchInfo {
        name: name.into(),
        tip_commit_id: format!("{name}-tip"),
        last_commit_timestamp: 1_700_000_000,
        ..Default::default()
    }
}

fn changed(path: &str, staged: bool) -> FileStatus {
    FileStatus {
        path: path.into(),
        status_code: if staged { "M " } else { " M" }.into(),
        is_staged: staged,
        additions: 3,
        deletions: 1,
        ..Default::default()
    }
}

fn remote(name: &str) -> RemoteInfo {
    RemoteInfo {
        name: name.into(),
        fetch_url: Some(format!("https://example.org/{name}.git")),
        ..Default::default()
    }
}

fn entry(index: usize, oid: &str, message: &str) -> StashEntry {
    StashEntry {
        index,
        selector: format!("stash@{{{index}}}"),
        oid: oid.into(),
        message: message.into(),
        ..Default::default()
    }
}

fn state() -> MemoryState {
    MemoryState {
        branches: vec![
            BranchInfo {
                is_current: true,
                is_default: true,
                upstream: Some("origin/main".into()),
                ahead_count: 2,
                ..local("main")
            },
            BranchInfo {
                commits_ahead_of_base: 1,
                ..local("feature")
            },
            BranchInfo {
                is_remote: true,
                remote_name: Some("origin".into()),
                ..local("origin/main")
            },
        ],
        statuses: vec![changed("a.rs", true), changed("b.rs", false)],
        identity: GitIdentity {
            name: Some("Ada".into()),
            email: Some("ada@example.org".into()),
        },
        trust: TrustPreview {
            identity: "id-1".into(),
            scope: TrustScope::Repository,
            worktrees: 1,
            ..Default::default()
        },
        remotes: RemoteList {
            remotes: vec![remote("origin"), remote("fork")],
            truncated: false,
        },
        ..Default::default()
    }
}

fn repo<V>(backend: &Arc<MemoryBackend>, cx: &mut Context<V>) -> Entity<Repo> {
    let backend = backend.clone();
    cx.new(|cx| Repo::new(backend, MemoryPrefs::shared(), Some("/repo".into()), cx))
}

fn sidebar<E: Clone + 'static>(
    state: MemoryState,
    cx: &mut TestAppContext,
) -> (Arc<MemoryBackend>, Entity<Repo>, Side<'_, E>)
where
    Sidebar: gpui::EventEmitter<E>,
{
    let backend = Arc::new(MemoryBackend::new(state));
    let (mut made, source) = (None, backend.clone());
    let mut ui = open(bind_keys, cx, |window, cx| {
        let repo = repo(&source, cx);
        made = Some(repo.clone());
        Sidebar::new(repo, window, cx)
    });
    // High enough for every part of the sidebar at once.
    ui.cx.simulate_resize(size(px(1000.), px(1500.)));
    ui.settle();
    (backend, made.expect("the view was made"), ui)
}

fn remotes<E: Clone + 'static>(
    state: MemoryState,
    cx: &mut TestAppContext,
) -> (Arc<MemoryBackend>, Entity<Repo>, Remotes<'_, E>)
where
    RemotesView: gpui::EventEmitter<E>,
{
    let backend = Arc::new(MemoryBackend::new(state));
    let (mut made, source) = (None, backend.clone());
    let mut ui = open(bind_keys, cx, |window, cx| {
        let repo = repo(&source, cx);
        made = Some(repo.clone());
        RemotesView::new(repo, window, cx)
    });
    ui.cx.simulate_resize(size(px(1000.), px(1500.)));
    ui.settle();
    (backend, made.expect("the view was made"), ui)
}

/// What was asked for. The check of the edits comes and goes by itself.
fn sent(backend: &MemoryBackend) -> Vec<String> {
    let mut calls = backend.take_calls();
    calls.retain(|call| !call.starts_with("preview_edits"));
    calls
}

fn toasts<V: 'static>(ui: &Ui<V, SurfaceEvent>) -> Vec<(ToastKind, String)> {
    let events = ui.events().into_iter();
    events
        .filter_map(|event| match event {
            SurfaceEvent::Toast(toast) => Some((toast.kind, toast.message)),
            _ => None,
        })
        .collect()
}

fn branch_menu<E: Clone + 'static>(ui: &mut Side<'_, E>, name: &str) {
    let row = ui.read(|view, cx| view.branch_row(name, cx));
    ui.right_click(&row);
    assert!(ui.has("menu"));
}

fn type_over<V: 'static>(ui: &mut Ui<V, SurfaceEvent>, field: &str, text: &str) {
    ui.click(field);
    let all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    ui.keys(all);
    ui.type_text(text);
}

// The head of the sidebar.

#[gpui::test]
fn each_button_sends_its_command(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("sidebar-fetch");
    ui.click("sidebar-pull");
    ui.click("sidebar-push");
    let calls = sent(&backend);
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[0].starts_with("fetch -"), "{calls:?}");
    assert_eq!(calls[1], "pull - - rebase=None ff_only=None autostash=None");
    assert_eq!(calls[2], "push - - force=false shown=false confirmed=-");
    let changed = SurfaceEvent::RepositoryChanged("/repo".into());
    assert!(ui.events().contains(&changed));
    ui.click("sidebar-stash");
    let calls = sent(&backend);
    assert!(calls[0].starts_with("stash_save -"), "{calls:?}");
    assert!(ui.has("sidebar-clean"));
}

#[gpui::test]
fn a_failed_fetch_is_said(cx: &mut TestAppContext) {
    let mut state = state();
    state.failures.insert("fetch", "no route to host".into());
    let (_, _, mut ui) = sidebar(state, cx);
    ui.click("sidebar-fetch");
    let said = toasts(&ui);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].0, ToastKind::Error);
    assert!(said[0].1.contains("No route to host"), "{said:?}");
}

#[gpui::test]
fn a_cancelled_fetch_is_not_an_error(cx: &mut TestAppContext) {
    let mut state = state();
    state
        .refusals
        .insert("fetch", Refusal::Cancelled("Stopped".into()));
    let (_, _, mut ui) = sidebar(state, cx);
    ui.click("sidebar-fetch");
    assert!(toasts(&ui)
        .iter()
        .all(|(kind, _)| *kind != ToastKind::Error));
}

#[gpui::test]
fn a_push_that_found_secrets_waits_for_a_second_press(cx: &mut TestAppContext) {
    let mut state = state();
    let refusal = Refusal::SecretScan {
        message: "A key was found".into(),
        shown: ShownFindings::default(),
    };
    state.refusals.insert("push", refusal);
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    ui.click("sidebar-push");
    assert_eq!(sent(&backend), ["push refused"]);
    ui.click("notice-action-1");
    assert_eq!(
        sent(&backend),
        ["push - - force=false shown=true confirmed=-"]
    );
    assert!(!ui.has("notice-1"));
}

#[gpui::test]
fn the_push_menu_offers_each_remote(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("sidebar-options");
    // Three ways to pull, then the remotes.
    ui.click("menu-row-4");
    assert_eq!(
        sent(&backend),
        ["push fork main force=false shown=false confirmed=-"]
    );
    ui.click("sidebar-options");
    ui.click("menu-row-1");
    assert_eq!(
        sent(&backend),
        ["pull - - rebase=Some(true) ff_only=None autostash=None"]
    );
}

#[gpui::test]
fn the_push_menu_says_when_the_remotes_are_unknown(cx: &mut TestAppContext) {
    let mut state = state();
    state.failures.insert("remotes", "locked".into());
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    ui.click("sidebar-options");
    assert!(ui.has("menu-row-4"));
    ui.click("menu-row-3");
    assert!(sent(&backend).is_empty());
}

#[gpui::test]
fn a_force_push_asks_first(cx: &mut TestAppContext) {
    let mut state = state();
    state.branches = vec![BranchInfo {
        is_current: true,
        upstream: Some("origin/topic".into()),
        behind_count: 1,
        ..local("topic")
    }];
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    ui.click("sidebar-options");
    ui.click("menu-row-5");
    assert!(ui.has("dialog"));
    assert!(sent(&backend).is_empty());
    ui.click("dialog-cancel");
    assert!(sent(&backend).is_empty());
    ui.click("sidebar-options");
    ui.click("menu-row-5");
    ui.click("dialog-confirm");
    let calls = sent(&backend);
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains("topic force=true"), "{calls:?}");
}

#[gpui::test]
fn a_status_that_failed_is_not_a_clean_tree(cx: &mut TestAppContext) {
    let mut state = state();
    state.failures.insert("status", "index is broken".into());
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    assert!(ui.has("sidebar-status-failed"));
    assert!(!ui.has("sidebar-clean"));
    assert!(!ui.has("staged-empty"));
    backend.state().failures.clear();
    backend.state().statuses.clear();
    ui.click("sidebar-retry");
    assert!(!ui.has("sidebar-status-failed"));
    assert!(ui.has("sidebar-clean"));
}

#[gpui::test]
fn the_changed_files_open_as_a_diff(cx: &mut TestAppContext) {
    let (_, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("sidebar-dirty");
    let to = Destination::Diff {
        repo: "/repo".into(),
        commit: None,
        path: None,
        staged: false,
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(to)));
}

#[gpui::test]
fn the_sidebar_folds_to_a_rail_and_back(cx: &mut TestAppContext) {
    let (backend, repo, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("sidebar-collapse");
    assert!(ui.has("sidebar-rail") && !ui.has("sidebar-body"));
    ui.click("sidebar-fetch");
    assert_eq!(sent(&backend).len(), 1);
    let prefs = ui.cx.read(|cx| repo.read(cx).prefs().clone());
    let saved = crate::model::layout::Layout::load(&*prefs);
    assert!(saved.collapsed);
    ui.click("sidebar-expand");
    assert!(ui.has("sidebar-body"));
}

#[gpui::test]
fn the_edge_moves_by_keyboard_and_mouse_and_is_saved(cx: &mut TestAppContext) {
    let (_, repo, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    let prefs = ui.cx.read(|cx| repo.read(cx).prefs().clone());
    let width = || crate::model::layout::Layout::load(&*prefs).width;
    ui.click("sidebar-edge");
    ui.keys("right");
    assert_eq!(width(), 376.);
    ui.keys("home left");
    assert_eq!(width(), 264.);
    ui.keys("end");
    assert_eq!(width(), 560.);

    let edge = ui.cx.debug_bounds("sidebar-edge").expect("it is drawn");
    let (from, mut to) = (edge.center(), edge.center());
    let none = Modifiers::default();
    ui.cx.simulate_mouse_down(from, MouseButton::Left, none);
    for x in [540., 500., 450.] {
        to.x = px(x);
        ui.cx.simulate_mouse_move(to, MouseButton::Left, none);
    }
    ui.cx.simulate_mouse_up(to, MouseButton::Left, none);
    ui.settle();
    assert_eq!(width(), 450.);
}

#[gpui::test]
fn the_missing_approval_is_offered(cx: &mut TestAppContext) {
    let mut state = state();
    state.trust.scope = TrustScope::Inert;
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    ui.click("trust-go");
    assert_eq!(sent(&backend), ["grant_repository_trust id-1"]);
    assert!(!ui.has("trust"));
}

#[gpui::test]
fn one_worktree_needs_no_wider_approval(cx: &mut TestAppContext) {
    let mut state = state();
    state.trust.scope = TrustScope::Checkout;
    let (_, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    assert!(!ui.has("trust"));
}

#[gpui::test]
fn without_a_repository_nothing_is_offered(cx: &mut TestAppContext) {
    let (backend, repo, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    repo.update(ui.cx, |repo, cx| repo.open(None, cx));
    ui.settle();
    assert!(ui.has("sidebar-closed"));
    assert!(!ui.has("sidebar-fetch") && !ui.has("commit-message"));
    assert!(sent(&backend).is_empty());
}

#[gpui::test]
fn the_keyboard_stays_on_a_button_that_ran(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("sidebar-fetch");
    ui.keys("enter");
    assert_eq!(sent(&backend).len(), 2);
}

// Branches.

#[gpui::test]
fn the_menu_checks_out_a_branch(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    branch_menu(&mut ui, "feature");
    ui.click("menu-row-1");
    assert_eq!(sent(&backend), ["checkout feature"]);
}

#[gpui::test]
fn choosing_a_branch_filters_the_history(cx: &mut TestAppContext) {
    let (_, _, mut ui) = sidebar::<HistoryRequest>(state(), cx);
    let row = ui.read(|view, cx| view.branch_row("feature", cx));
    ui.click(&row);
    ui.click(&row);
    assert_eq!(
        ui.events(),
        [
            HistoryRequest::Filter(Some("feature".into())),
            HistoryRequest::Filter(None)
        ]
    );
    branch_menu(&mut ui, "feature");
    ui.click("menu-row-5");
    let compare = HistoryRequest::Compare {
        from: "main".into(),
        to: "feature".into(),
    };
    assert_eq!(ui.last_event(), Some(compare));
}

#[gpui::test]
fn an_unmerged_branch_is_deleted_after_two_questions_and_comes_back(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    branch_menu(&mut ui, "feature");
    // The last three are Delete, Copy name and Create tag here.
    ui.keys("end up up enter");
    assert!(ui.has("dialog"));
    assert!(sent(&backend).is_empty());
    ui.click("dialog-confirm");
    assert_eq!(sent(&backend), ["delete_branch feature force=false"]);
    assert!(ui.has("dialog"), "it asks again before it forces");
    ui.click("dialog-confirm");
    assert_eq!(sent(&backend), ["delete_branch feature force=true"]);
    ui.click("notice-action-1");
    assert_eq!(sent(&backend), ["create_branch feature feature-tip"]);
    assert!(!ui.has("notice-1"));
}

#[gpui::test]
fn a_branch_is_created_from_the_keyboard(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("branch-create");
    ui.keys("enter");
    ui.type_text("topic");
    ui.keys("enter");
    assert_eq!(sent(&backend), ["create_branch topic -"]);
}

#[gpui::test]
fn branches_that_cannot_be_read_are_not_an_empty_list(cx: &mut TestAppContext) {
    let mut state = state();
    state.failures.insert("branches", "bad object".into());
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    assert!(ui.has("branches-failed"));
    assert!(!ui.has("branches-empty"));
    backend.state().failures.clear();
    ui.click("branches-retry");
    assert!(!ui.has("branches-failed"));
    ui.read(|view, cx| view.branch_row("feature", cx));
}

#[gpui::test]
fn the_filter_narrows_the_list(cx: &mut TestAppContext) {
    let (_, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("branch-filter");
    ui.type_text("nothing-like-it");
    ui.cx
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    ui.settle();
    assert!(ui.has("branches-empty"));
    ui.click("branch-filter-clear");
    assert!(!ui.has("branches-empty"));
}

#[gpui::test]
fn a_question_of_the_repository_before_is_dropped(cx: &mut TestAppContext) {
    let (backend, repo, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    branch_menu(&mut ui, "feature");
    ui.keys("end up up enter");
    assert!(ui.has("dialog"));
    repo.update(ui.cx, |repo, cx| repo.open(Some("/other".into()), cx));
    ui.settle();
    assert!(!ui.has("dialog"));
    assert!(sent(&backend).is_empty());
}

#[gpui::test(iterations = 12)]
fn an_answer_about_the_repository_before_is_dropped(cx: &mut TestAppContext) {
    let mut state = state();
    state
        .elsewhere
        .insert("/other".into(), vec![local("theirs")]);
    let (_, repo, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    repo.update(ui.cx, |repo, cx| {
        // Both reads run at once, and either can be the first to answer.
        repo.refresh(cx);
        repo.open(Some("/other".into()), cx);
    });
    ui.settle();
    let names = ui.cx.read(|cx| {
        let branches = repo.read(cx).branch_list().iter();
        branches.map(|one| one.name.clone()).collect::<Vec<_>>()
    });
    assert_eq!(names, ["theirs"]);
    ui.read(|view, cx| view.branch_row("theirs", cx));
}

#[gpui::test]
fn two_presses_fetch_once(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    let hands = ui.read(|view, _| view.hands());
    ui.cx.update(|window, cx| {
        for _ in 0..2 {
            hands.run(window, cx, async |hands, cx| {
                hands.fetch(None, None, cx).await;
            });
        }
    });
    ui.settle();
    assert_eq!(sent(&backend).len(), 1);
    assert!(toasts(&ui).is_empty(), "a second press is not an error");
}

#[gpui::test]
fn a_merge_goes_through_its_dialog(cx: &mut TestAppContext) {
    let mut state = state();
    state.statuses.clear();
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    branch_menu(&mut ui, "feature");
    ui.click("menu-row-2");
    assert!(ui.has("merge-dialog"));
    assert!(sent(&backend).is_empty());
    ui.click("merge-submit");
    let calls = sent(&backend);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].starts_with("merge_branch") && calls[0].contains("feature"),
        "{calls:?}"
    );
    assert!(!ui.has("merge-dialog"));
}

#[gpui::test]
fn a_tag_is_made_at_the_branch(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    branch_menu(&mut ui, "feature");
    ui.keys("end enter");
    assert!(ui.has("tag-dialog"));
    ui.type_text("v1");
    ui.keys("enter");
    assert_eq!(
        sent(&backend),
        ["create_tag v1 feature-tip message=- sign=false key=-"]
    );
    assert!(!ui.has("tag-dialog"));
}

// Changes and the commit.

#[gpui::test]
fn a_file_moves_between_the_lists(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("change-move-0");
    assert_eq!(sent(&backend), ["stage_file b.rs"]);
    assert!(ui.has("staged-row-1"));
    ui.click("staged-all");
    assert_eq!(sent(&backend), ["change_index Unstage a.rs b.rs"]);
    assert!(!ui.has("staged-row-0"));
}

#[gpui::test]
fn discarding_asks_shows_and_can_be_undone(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.right_click("change-row-0");
    ui.click("menu-row-1");
    assert!(ui.has("dialog"));
    assert!(sent(&backend).is_empty());
    ui.click("dialog-confirm");
    assert_eq!(sent(&backend), ["discard_batch b.rs@token-b.rs"]);
    ui.click("notice-action-1");
    let calls = sent(&backend);
    assert!(calls[0].starts_with("stash_action pop"), "{calls:?}");
    assert!(calls[0].contains("d15ca4d0"), "{calls:?}");
}

#[gpui::test]
fn a_commit_sends_the_message_once(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("commit-message");
    ui.type_text("fix: one");
    ui.click("commit-submit");
    let calls = sent(&backend);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].starts_with("commit \"fix: one\" amend=false"),
        "{calls:?}"
    );
    // Nothing is staged now, and the message is gone.
    ui.click("commit-submit");
    assert!(sent(&backend).is_empty());
}

#[gpui::test]
fn a_commit_that_failed_keeps_the_message(cx: &mut TestAppContext) {
    let mut state = state();
    state.failures.insert("commit", "hook said no".into());
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    ui.click("commit-message");
    ui.type_text("fix: one");
    ui.click("commit-submit");
    assert!(ui.has("commit-error"));
    backend.state().failures.clear();
    ui.click("commit-submit");
    let calls = sent(&backend);
    assert!(calls[0].starts_with("commit \"fix: one\""), "{calls:?}");
    assert!(!ui.has("commit-error"));
}

#[gpui::test]
fn amending_needs_no_message(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("commit-amend");
    ui.click("commit-submit");
    let calls = sent(&backend);
    assert!(calls[0].starts_with("commit \"\" amend=true"), "{calls:?}");
}

#[gpui::test]
fn a_commit_with_secrets_waits_for_a_second_press(cx: &mut TestAppContext) {
    let mut state = state();
    let refusal = Refusal::SecretScan {
        message: "A key was found".into(),
        shown: ShownFindings::default(),
    };
    state.refusals.insert("commit", refusal);
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    ui.click("commit-message");
    ui.type_text("fix: one");
    ui.click("commit-submit");
    assert_eq!(sent(&backend), ["commit refused"]);
    assert!(ui.has("commit-secrets"));
    ui.click("commit-anyway");
    let calls = sent(&backend);
    assert!(calls[0].ends_with("shown=true"), "{calls:?}");
    assert!(!ui.has("commit-secrets"));
}

#[gpui::test]
fn a_missing_identity_is_asked_for(cx: &mut TestAppContext) {
    let mut state = state();
    state.identity = GitIdentity::default();
    let refusal = Refusal::IdentityMissing("Please tell me who you are".into());
    state.refusals.insert("commit", refusal);
    let (backend, _, mut ui) = sidebar(state, cx);
    ui.click("commit-message");
    ui.type_text("fix: one");
    ui.click("commit-submit");
    sent(&backend);
    type_over(&mut ui, "identity-name", "Ada");
    type_over(&mut ui, "identity-email", "ada@example.org");
    ui.click("identity-save");
    let calls = sent(&backend);
    assert!(
        calls[0].starts_with("set_git_identity Ada <ada@example.org>"),
        "{calls:?}"
    );
}

#[gpui::test]
fn a_fixup_names_its_target(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    let target = CommitTarget {
        commit_id: "abc1234".into(),
        summary: "older".into(),
        squash: false,
    };
    ui.update(|view, _, cx| view.set_commit_target(Some(target), cx));
    assert!(ui.has("commit-target"));
    ui.click("commit-submit");
    let calls = sent(&backend);
    assert!(calls[0].contains("fixup=abc1234"), "{calls:?}");
}

#[gpui::test]
fn a_generated_message_fills_the_field(cx: &mut TestAppContext) {
    let mut state = state();
    state.generation.text = "feat: made up".into();
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    ui.click("commit-generate");
    ui.click("commit-submit");
    let calls = sent(&backend);
    assert!(
        calls
            .last()
            .is_some_and(|call| call.starts_with("commit \"feat: made up\"")),
        "{calls:?}"
    );
}

#[gpui::test]
fn the_agent_panel_copies_what_to_ask(cx: &mut TestAppContext) {
    let (_, _, mut ui) = sidebar::<SurfaceEvent>(state(), cx);
    ui.click("sidebar-agent");
    assert!(ui.has("agent-panel"));
    ui.click("agent-details");
    ui.click("agent-copy");
    let copied = ui.cx.read_from_clipboard().and_then(|item| item.text());
    assert!(copied.is_some_and(|text| !text.is_empty()));
    ui.click("agent-close");
    assert!(!ui.has("agent-panel"));
}

// Clean stale branches.

fn stale(name: &str, merged: bool) -> StaleBranchInfo {
    StaleBranchInfo {
        name: name.into(),
        short_name: name.into(),
        full_ref: format!("refs/heads/{name}"),
        age_days: 90,
        severity: "stale".into(),
        is_merged: merged,
        ..Default::default()
    }
}

fn with_stale() -> MemoryState {
    let mut state = state();
    state.stale.branches = vec![
        stale("one", true),
        StaleBranchInfo {
            is_protected: true,
            ..stale("kept", true)
        },
        stale("two", false),
    ];
    state
}

#[gpui::test]
fn stale_branches_are_named_before_they_go_and_come_back(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar::<SurfaceEvent>(with_stale(), cx);
    ui.click("branch-cleanup");
    assert_eq!(
        sent(&backend),
        ["deadbranch_scan days=30 merged=true squash=true remote=false"]
    );
    ui.click("cleanup-run");
    assert!(ui.has("dialog"));
    assert!(sent(&backend).is_empty());
    ui.click("dialog-confirm");
    let calls = sent(&backend);
    // Only the merged one was ticked, and the protected one cannot be.
    assert_eq!(
        calls[0],
        "deadbranch_clean refs/heads/one force=false backup=true"
    );
    assert!(calls[1].starts_with("deadbranch_scan"), "it looks again");
    ui.click("cleanup-undo");
    let calls = sent(&backend);
    assert_eq!(calls[0], "deadbranch_restore /backups/one.txt");
    ui.keys("escape");
    assert!(!ui.has("cleanup"));
}

#[gpui::test]
fn a_scan_that_failed_shows_no_branch_as_clean(cx: &mut TestAppContext) {
    let mut state = with_stale();
    state.failures.insert("deadbranch_scan", "no".into());
    state.failures.insert("deadbranch_backups", "no".into());
    let (_, _, mut ui) = sidebar::<SurfaceEvent>(state, cx);
    ui.click("branch-cleanup");
    assert!(ui.has("cleanup-failed") && !ui.has("cleanup-empty"));
    ui.click("cleanup-tab-backups");
    assert!(ui.has("backups-failed") && !ui.has("backups-empty"));
}

#[gpui::test]
fn the_age_is_checked_and_scans_again(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = sidebar(with_stale(), cx);
    ui.click("branch-cleanup");
    sent(&backend);
    type_over(&mut ui, "cleanup-days", "900");
    ui.keys("enter");
    assert!(ui.has("cleanup-days-problem"));
    assert!(sent(&backend).is_empty());
    type_over(&mut ui, "cleanup-days", "7");
    ui.keys("enter");
    assert_eq!(
        sent(&backend),
        ["deadbranch_scan days=7 merged=true squash=true remote=false"]
    );
}

// Remotes.

#[gpui::test]
fn removing_a_remote_asks_first(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = remotes::<SurfaceEvent>(state(), cx);
    ui.click("remote-remove-1");
    assert!(sent(&backend).is_empty());
    ui.click("dialog-confirm");
    assert_eq!(
        sent(&backend),
        [r#"change_remote {"kind":"remove","name":"fork"}"#]
    );
    assert!(!ui.has("remote-remove-1"));
}

#[gpui::test]
fn a_remote_is_added_once_its_name_and_url_are_sound(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = remotes(state(), cx);
    ui.click("remote-add");
    assert!(ui.has("remote-add-error"));
    assert!(sent(&backend).is_empty());
    type_over(&mut ui, "remote-name", "extra");
    type_over(&mut ui, "remote-url", "https://example.org/x.git");
    ui.keys("enter");
    let calls = sent(&backend);
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains(r#""name":"extra""#), "{calls:?}");
    assert!(ui.has("remote-remove-2"));
}

#[gpui::test]
fn a_url_change_shows_where_it_goes(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = remotes(state(), cx);
    ui.click("remote-edit-0");
    type_over(&mut ui, "remote-edit-url", "https://example.org/new.git");
    ui.click("remote-edit-apply");
    assert!(ui.has("dialog"));
    assert!(sent(&backend).is_empty());
    ui.click("dialog-confirm");
    let calls = sent(&backend);
    assert!(
        calls[0].contains("https://example.org/new.git"),
        "{calls:?}"
    );
    assert!(!ui.has("remote-edit-url"));
}

#[gpui::test]
fn tags_are_shown_before_they_are_pruned(cx: &mut TestAppContext) {
    let mut state = state();
    state.prune_tags = PruneTagsPreview {
        tags: vec!["v1".into()],
        total: 1,
        token: "seen-1".into(),
        ..Default::default()
    };
    let (backend, _, mut ui) = remotes::<SurfaceEvent>(state, cx);
    // It needs one remote.
    ui.click("fetch-prune-tags");
    ui.click("fetch-from");
    ui.click("menu-row-1");
    ui.click("fetch-prune-tags");
    ui.click("fetch-go");
    assert!(ui.has("dialog"));
    assert!(sent(&backend).is_empty());
    ui.click("dialog-confirm");
    let calls = sent(&backend);
    assert_eq!(calls.len(), 1);
    assert!(calls[0].starts_with("fetch origin"), "{calls:?}");
    assert!(calls[0].contains(r#""seen-1""#), "{calls:?}");
}

#[gpui::test]
fn a_plain_fetch_takes_every_remote(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = remotes::<SurfaceEvent>(state(), cx);
    ui.click("fetch-tags");
    ui.click("fetch-go");
    let calls = sent(&backend);
    assert!(calls[0].starts_with("fetch -"), "{calls:?}");
    assert!(calls[0].contains(r#""tags":true"#), "{calls:?}");
}

#[gpui::test]
fn pull_follows_the_chosen_way(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = remotes::<SurfaceEvent>(state(), cx);
    ui.click("pull-by");
    ui.click("menu-row-2");
    ui.click("pull-go");
    assert_eq!(
        sent(&backend),
        ["pull - - rebase=Some(true) ff_only=None autostash=None"]
    );
}

#[gpui::test]
fn remotes_that_cannot_be_read_are_not_none(cx: &mut TestAppContext) {
    let mut state = state();
    state.failures.insert("remotes", "locked".into());
    let (backend, _, mut ui) = remotes::<SurfaceEvent>(state, cx);
    assert!(ui.has("remotes-failed") && !ui.has("remotes-empty"));
    backend.state().failures.clear();
    ui.click("remotes-retry");
    assert!(ui.has("remote-remove-0"));
}

#[gpui::test]
fn the_repository_fetches_by_itself_when_asked_to(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = remotes::<SurfaceEvent>(state(), cx);
    let wait = |ui: &mut Remotes| {
        ui.cx
            .executor()
            .advance_clock(std::time::Duration::from_secs(61 * 60));
        ui.settle();
    };
    wait(&mut ui);
    assert!(sent(&backend).is_empty());
    ui.click("auto-fetch");
    wait(&mut ui);
    assert!(!sent(&backend).is_empty());
}

// Stashes.

fn with_stash() -> MemoryState {
    let mut state = state();
    state.stash.entries = vec![
        entry(0, "aaaa1111", "first"),
        entry(1, "bbbb2222", "second"),
    ];
    state
}

fn stashes<E: Clone + 'static>(
    state: MemoryState,
    cx: &mut TestAppContext,
) -> (Arc<MemoryBackend>, Entity<Repo>, Remotes<'_, E>)
where
    RemotesView: gpui::EventEmitter<E>,
{
    let (backend, repo, mut ui) = remotes(state, cx);
    ui.click("stash-tab");
    (backend, repo, ui)
}

#[gpui::test]
fn a_stash_is_applied_at_once_but_deleted_after_a_question(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = stashes::<SurfaceEvent>(with_stash(), cx);
    ui.click("stash-restore-index");
    ui.click("stash-apply-1");
    assert_eq!(
        sent(&backend),
        ["stash_action apply 1 bbbb2222 index=Some(true) branch=-"]
    );
    ui.click("stash-drop-0");
    assert!(sent(&backend).is_empty());
    ui.click("dialog-confirm");
    assert_eq!(
        sent(&backend),
        ["stash_action drop 0 aaaa1111 index=None branch=-"]
    );
    assert!(ui.has("stash-row-0") && !ui.has("stash-row-1"));
}

#[gpui::test]
fn a_stash_list_that_moved_is_read_again(cx: &mut TestAppContext) {
    let mut state = with_stash();
    let refusal = Refusal::StaleStash("moved".into());
    state.refusals.insert("stash_action", refusal);
    let (_, _, mut ui) = stashes(state, cx);
    ui.click("stash-apply-0");
    assert_eq!(
        toasts(&ui),
        [(ToastKind::Error, crate::model::stash::STALE.to_string())]
    );
}

#[gpui::test]
fn a_stash_is_previewed_and_branched_by_keyboard(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = stashes::<SurfaceEvent>(with_stash(), cx);
    ui.click("stash-row-0");
    ui.keys("down space");
    assert!(ui.has("stash-preview"));
    ui.keys("space");
    assert!(!ui.has("stash-preview"));
    ui.keys("enter");
    // Preview, Open in Diff, Apply, Apply & remove, Create branch, Delete.
    ui.keys("end up enter");
    ui.type_text("rescue");
    ui.keys("enter");
    assert_eq!(
        sent(&backend),
        ["stash_action branch 1 bbbb2222 index=None branch=rescue"]
    );
}

#[gpui::test]
fn a_stash_opens_in_the_history(cx: &mut TestAppContext) {
    let (_, _, mut ui) = stashes::<HistoryRequest>(with_stash(), cx);
    ui.click("stash-open-1");
    let request = HistoryRequest::Stash {
        oid: "bbbb2222".into(),
    };
    assert_eq!(ui.events(), [request]);
}

#[gpui::test]
fn only_picked_files_are_stashed(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = stashes::<SurfaceEvent>(with_stash(), cx);
    ui.click("stash-selected");
    ui.click("stash-save");
    assert!(sent(&backend).is_empty(), "no file is ticked");
    ui.click("stash-file-1");
    ui.click("stash-save");
    let calls = sent(&backend);
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains(r#""paths":["b.rs"]"#), "{calls:?}");
}

#[gpui::test]
fn only_staged_changes_leave_the_other_choices_out(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = stashes::<SurfaceEvent>(with_stash(), cx);
    ui.click("stash-staged");
    ui.click("stash-save");
    let calls = sent(&backend);
    assert!(
        calls[0].contains(r#""include_untracked":false"#),
        "{calls:?}"
    );
    assert!(calls[0].contains(r#""staged_only":true"#), "{calls:?}");
}

#[gpui::test]
fn clearing_sends_the_stashes_that_were_shown(cx: &mut TestAppContext) {
    let (backend, _, mut ui) = stashes(with_stash(), cx);
    ui.click("stash-clear");
    assert!(sent(&backend).is_empty());
    ui.click("dialog-confirm");
    assert_eq!(sent(&backend), ["stash_clear aaaa1111 bbbb2222"]);
    assert!(ui.has("stash-empty"));
    assert_eq!(toasts(&ui)[0].0, ToastKind::Success);
}

#[gpui::test]
fn a_cut_stash_list_cannot_be_cleared(cx: &mut TestAppContext) {
    let mut state = with_stash();
    state.stash.truncated = true;
    let (backend, _, mut ui) = stashes::<SurfaceEvent>(state, cx);
    ui.click("stash-clear");
    assert!(!ui.has("dialog"));
    assert!(sent(&backend).is_empty());
}

#[gpui::test]
fn cleared_stashes_come_back_from_their_backup(cx: &mut TestAppContext) {
    let mut state = state();
    state.backups.backups = vec![StashBackup {
        reference: "refs/gitpulse/stash-backup/1-a".into(),
        taken_at: 1_700_000_000,
        count: 2,
        missing: 2,
        problem: None,
    }];
    let (backend, _, mut ui) = stashes::<SurfaceEvent>(state, cx);
    ui.click("stash-bring-back-1");
    assert_eq!(
        sent(&backend),
        ["stash_bring_back refs/gitpulse/stash-backup/1-a"]
    );
}

#[gpui::test]
fn stashes_that_cannot_be_read_are_not_none(cx: &mut TestAppContext) {
    let mut state = with_stash();
    state.failures.insert("stash_list", "locked".into());
    state.failures.insert("stash_backups", "locked".into());
    let (_, _, mut ui) = stashes::<SurfaceEvent>(state, cx);
    assert!(ui.has("stash-failed") && !ui.has("stash-empty"));
    assert!(ui.has("stash-backups-failed"));
}
