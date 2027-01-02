// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The GitHub page, driven by clicks and keys: what reaches the backend, what
//! the person sees of a failure, and which answers are dropped.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gpui::{InputEvent, MouseDownEvent, MouseUpEvent, TestAppContext};
use waylode_gpui_github::backend::{Publish, WriteError};
use waylode_gpui_github::memory::MemoryBackend;
use waylode_gpui_github::view::{
    bind_keys, AgentTarget, DetailTab, GitHubEvent, GitHubView, ReviewRequestsView,
};
use waylode_gpui_github::wire::*;
use waylode_gpui_views::kit::event::{Destination, SurfaceEvent};
use waylode_gpui_views::kit::testing::{self, Ui};
use waylode_gpui_views::kit::{MemoryPrefs, Prefs};

type Page<'a> = Ui<'a, GitHubView, GitHubEvent>;

const REPO: &str = "/repo";

fn done(text: &str) -> Guarded<String> {
    Guarded {
        output: text.into(),
        ..Guarded::default()
    }
}

fn pr(number: u64, head: &str, base: &str) -> PullRequestInfo {
    PullRequestInfo {
        number,
        title: format!("Change {number}"),
        state: "OPEN".into(),
        head_ref: head.into(),
        base_ref: base.into(),
        url: format!("https://github.com/o/r/pull/{number}"),
        ci_status: "success".into(),
        created_at: format!("2026-01-0{}T00:00:00Z", 10 - number.min(9)),
        updated_at: "2026-02-01T00:00:00Z".into(),
        head_oid: format!("{number}").repeat(40),
        author: "ann".into(),
        ..PullRequestInfo::default()
    }
}

fn run(id: u64, status: &str, outcome: RunOutcome) -> WorkflowRunInfo {
    WorkflowRunInfo {
        id,
        outcome,
        name: "CI".into(),
        title: format!("Run {id}"),
        status: status.into(),
        conclusion: if outcome == RunOutcome::Failed {
            "failure".into()
        } else {
            String::new()
        },
        head_branch: "feat/x".into(),
        head_sha: "a".repeat(40),
        url: format!("https://github.com/o/r/actions/runs/{id}"),
        created_at: "2026-02-01T00:00:00Z".into(),
        ..WorkflowRunInfo::default()
    }
}

fn issue(number: u64) -> IssueInfo {
    IssueInfo {
        number,
        title: format!("Issue {number}"),
        author: "ben".into(),
        url: format!("https://github.com/o/r/issues/{number}"),
        ..IssueInfo::default()
    }
}

fn context() -> GitHubContext {
    GitHubContext {
        available: true,
        cli_present: true,
        host: "github.com".into(),
        owner: "o".into(),
        repo: "r".into(),
        html_url: "https://github.com/o/r".into(),
        pull_requests: vec![
            pr(1, "feat/a", "main"),
            pr(2, "feat/b", "feat/a"),
            pr(3, "fix/c", "main"),
        ],
        issues: vec![issue(11), issue(12)],
        workflow_runs: vec![run(5, "completed", RunOutcome::Failed)],
        releases: vec![ReleaseInfo {
            tag_name: "v1.0.0".into(),
            is_latest: true,
            published_at: "2026-01-01T00:00:00Z".into(),
            ..ReleaseInfo::default()
        }],
        ..GitHubContext::default()
    }
}

fn detail(number: u64) -> PullRequestDetail {
    PullRequestDetail {
        number,
        title: format!("Change {number}"),
        state: "OPEN".into(),
        head_ref: "feat/a".into(),
        base_ref: "main".into(),
        head_oid: format!("{number}").repeat(40),
        body: "Why".into(),
        mergeable: "MERGEABLE".into(),
        merge_state: "CLEAN".into(),
        repository: "o/r".into(),
        url: format!("https://github.com/o/r/pull/{number}"),
        ..PullRequestDetail::default()
    }
}

fn ready(number: Option<u64>) -> PrPreflightReport {
    PrPreflightReport {
        verdict: "ready".into(),
        number,
        working_tree_clean: true,
        ..PrPreflightReport::default()
    }
}

fn branch(name: &str, upstream: Option<&str>) -> BranchInfo {
    BranchInfo {
        name: name.into(),
        is_current: name == "feat/x",
        is_default: name == "main",
        upstream: upstream.map(String::from),
        ..BranchInfo::default()
    }
}

/// A repository with three pull requests, where everything answers.
fn world() -> Arc<MemoryBackend> {
    let b = MemoryBackend::default();
    b.say("context", context())
        .say(
            "branches",
            vec![
                branch("main", Some("origin/main")),
                branch("feat/x", Some("origin/feat/x")),
            ],
        )
        .say(
            "write_target",
            GitHubWriteTarget {
                repository: "o/r".into(),
                apart_from_origin: false,
            },
        )
        .say(
            "workflows",
            WorkflowsReport {
                available: true,
                workflows: vec![WorkflowInfo {
                    id: 9,
                    path: ".github/workflows/ci.yml".into(),
                    name: "CI".into(),
                    state: "active".into(),
                }],
                ..WorkflowsReport::default()
            },
        )
        .say("pr_order", PrOrderReport::default())
        .say("triage_batch", PrTriageBatchReport::default())
        .say("triage", PrTriageReport::default())
        .say("pr_threads", PullRequestThreadsReport::default())
        .say("firebase_status", FirebaseStatus::default())
        .say::<Option<ForgeRepoRef>>("forge_discover", None)
        .say("register_repository", "repository-1".to_string())
        .say("repository_tasks", Vec::<TaskCard>::new())
        .say("manvi_review_enabled", false)
        .say("ai_readiness", AiReadiness::default())
        .on::<PullRequestDetail, String>("pr_view", |a| Ok(detail(a[1].parse().unwrap())))
        .on::<PrPreflightReport, String>("preflight", |a| {
            let number = a[1].strip_prefix("Some(").and_then(|n| n.strip_suffix(')'));
            Ok(ready(number.map(|n| n.parse().unwrap())))
        });
    Arc::new(b)
}

fn open<'a>(b: &Arc<MemoryBackend>, cx: &'a mut TestAppContext) -> Page<'a> {
    open_with(b, MemoryPrefs::shared(), cx)
}

fn open_with<'a>(
    b: &Arc<MemoryBackend>,
    prefs: Arc<dyn Prefs>,
    cx: &'a mut TestAppContext,
) -> Page<'a> {
    let b = b.clone();
    testing::open(bind_keys, cx, move |window, cx| {
        GitHubView::new(b, prefs, PathBuf::from(REPO), window, cx)
    })
}

/// Scrolls `area` from its top until the middle of an element is on screen.
fn seek(ui: &mut Page, area: &'static str, selector: &'static str) {
    let room = ui.cx.debug_bounds(area).expect("the area is drawn");
    let (top, end) = (f32::from(room.top()), f32::from(room.bottom()));
    let seen = |ui: &mut Page| {
        let bounds = ui.cx.debug_bounds(selector)?;
        let y = f32::from(bounds.center().y);
        Some((top + 4. ..end - 4.).contains(&y))
    };
    if seen(ui) == Some(true) {
        return;
    }
    ui.scroll(area, 100_000.);
    for _ in 0..80 {
        if seen(ui) == Some(true) {
            return;
        }
        ui.scroll(area, -120.);
    }
    panic!("{selector} never came on screen");
}

fn press(ui: &mut Page, selector: &'static str) {
    seek(ui, "remote-list", selector);
    ui.click(selector);
}

fn press_side(ui: &mut Page, selector: &'static str) {
    seek(ui, "remote-side", selector);
    ui.click(selector);
}

fn show(ui: &mut Page, number: u64, tab: DetailTab) {
    ui.update(|view, window, cx| view.show_pull_request(number, tab, window, cx));
}

fn type_in(ui: &mut Page, selector: &'static str, text: &str) {
    press(ui, selector);
    ui.type_text(text);
}

// The list.

#[gpui::test]
fn the_page_reads_github_and_shows_every_section(cx: &mut TestAppContext) {
    let b = world();
    let mut ui = open(&b, cx);
    for part in ["workflows", "firebase", "runs", "releases"] {
        seek(&mut ui, "remote-side", part);
    }
    seek(&mut ui, "remote-list", "pr-open-1");
    seek(&mut ui, "remote-list", "issue-add-11");
    assert_eq!(b.calls_of("context").len(), 1);
    assert_eq!(b.calls_of("pr_order").len(), 1);
    assert!(b.calls_of("triage_batch")[0].contains("number: 3"));
    // Nothing is asked of Google, and nothing is changed, by looking.
    for quiet in ["firebase_backends", "pr_action", "push", "inbox"] {
        assert!(b.calls_of(quiet).is_empty(), "{quiet}");
    }
}

#[gpui::test]
fn a_failed_read_is_said_and_can_be_tried_again(cx: &mut TestAppContext) {
    let b = world();
    b.fail::<GitHubContext>("context", "gh is not signed in");
    let mut ui = open(&b, cx);
    assert!(ui.has("remote-failed"));
    assert!(!ui.has("prs-empty"));
    b.say("context", context());
    ui.click("remote-failed-retry");
    assert!(!ui.has("remote-failed"));
    seek(&mut ui, "remote-list", "pr-open-1");
}

#[gpui::test]
fn a_failed_refresh_keeps_the_list_and_says_so(cx: &mut TestAppContext) {
    let b = world();
    let mut ui = open(&b, cx);
    b.fail::<GitHubContext>("context", "network is down");
    ui.click("remote-refresh");
    assert!(ui.has("remote-problem"));
    seek(&mut ui, "remote-list", "pr-open-1");
}

#[gpui::test]
fn a_listing_that_failed_is_not_an_empty_one(cx: &mut TestAppContext) {
    let b = world();
    b.say(
        "context",
        GitHubContext {
            pull_requests: Vec::new(),
            prs_error: Some("rate limited".into()),
            issues: Vec::new(),
            issues_error: Some("rate limited".into()),
            ..context()
        },
    );
    let mut ui = open(&b, cx);
    assert!(ui.has("prs-failed") && !ui.has("prs-empty"));
    assert!(ui.has("issues-failed") && !ui.has("issues-empty"));
}

#[gpui::test]
fn the_keys_move_open_filter_and_close(cx: &mut TestAppContext) {
    let b = world();
    let mut ui = open(&b, cx);
    ui.keys("j j enter");
    assert_eq!(b.calls_of("pr_view"), ["pr_view(\"/repo\", 2)"]);
    assert!(ui.has("pull"));
    ui.keys("escape");
    assert!(!ui.has("pull"));
    ui.keys("k enter");
    assert_eq!(b.calls_of("pr_view").len(), 2);
    assert!(b.calls_of("pr_view")[1].ends_with("1)"));
    ui.keys("escape /");
    // The slash opens the field and is not typed into it.
    ui.type_text("fix/c");
    assert!(ui.has("pr-clear"));
    assert!(!ui.has("pr-row-1"));
    ui.type_text(" jk");
    assert!(ui.has("prs-none"));
    ui.keys("escape escape");
    assert!(!ui.has("pr-clear"));
}

#[gpui::test]
fn a_typed_number_opens_a_pull_request_the_list_does_not_hold(cx: &mut TestAppContext) {
    let b = world();
    let mut ui = open(&b, cx);
    ui.keys("/");
    ui.type_text("#74");
    ui.keys("enter");
    assert!(ui.has("pin"));
    assert_eq!(b.calls_of("pr_view"), ["pr_view(\"/repo\", 74)"]);
    ui.click("pin-close");
    assert!(!ui.has("pin"));
}

#[gpui::test]
fn the_search_goes_to_github_and_an_answer_for_an_older_query_is_dropped(cx: &mut TestAppContext) {
    let b = world();
    b.on::<PullRequestSearch, String>("pr_search", |a| {
        Ok(PullRequestSearch {
            pull_requests: vec![pr(if a[2].contains("old") { 8 } else { 9 }, "x", "main")],
            truncated: false,
        })
    });
    b.on::<PullRequestPage, String>("pr_page", |_| Ok(PullRequestPage::default()));
    let mut ui = open(&b, cx);
    ui.keys("/");
    ui.type_text("old author:zoe");
    ui.keys("enter");
    seek(&mut ui, "remote-list", "pr-row-8");
    ui.keys("/");
    ui.type_text(" x");
    // The query changed, so the answer does not speak for it.
    assert!(!ui.has("pr-row-8"));
    press(&mut ui, "pr-clear");
    press(&mut ui, "pr-preset-review_requested");
    assert!(b.calls_of("pr_search")[1].contains("review-requested:@me"));
    seek(&mut ui, "remote-list", "pr-row-9");
    press(&mut ui, "pr-clear");
    seek(&mut ui, "remote-list", "pr-row-1");
}

#[gpui::test]
fn other_states_are_read_by_page_and_a_failed_page_keeps_the_rows(cx: &mut TestAppContext) {
    let b = world();
    b.on::<PullRequestPage, String>("pr_page", |a| {
        if a[2] != "None" {
            return Err("timeout".into());
        }
        Ok(PullRequestPage {
            pull_requests: vec![pr(7, "done", "main")],
            has_next_page: true,
            end_cursor: Some("c1".into()),
            total_count: Some(60),
            state: PrState::Merged,
        })
    });
    let mut ui = open(&b, cx);
    press(&mut ui, "pr-state-merged");
    assert_eq!(
        b.calls_of("pr_page"),
        ["pr_page(\"/repo\", Merged, None, 50)"]
    );
    press(&mut ui, "prs-more");
    assert!(b.calls_of("pr_page")[1].contains("Some(\"c1\")"));
    seek(&mut ui, "remote-list", "prs-page-failed");
    seek(&mut ui, "remote-list", "pr-row-7");
    press(&mut ui, "pr-state-open");
    seek(&mut ui, "remote-list", "pr-row-1");
}

#[gpui::test]
fn another_github_repository_replaces_everything(cx: &mut TestAppContext) {
    let b = world();
    let mut first = context();
    first.remotes = vec![
        GitHubRemoteOption {
            name: "origin".into(),
            owner: "o".into(),
            repo: "r".into(),
            selected: true,
            ..GitHubRemoteOption::default()
        },
        GitHubRemoteOption {
            name: "upstream".into(),
            owner: "p".into(),
            repo: "r".into(),
            ..GitHubRemoteOption::default()
        },
    ];
    b.say("context", first)
        .say("set_default_remote", done("Now using upstream."));
    let mut ui = open(&b, cx);
    show(&mut ui, 1, DetailTab::Overview);
    assert!(ui.has("pull"));
    b.say(
        "context",
        GitHubContext {
            owner: "p".into(),
            pull_requests: vec![pr(40, "up", "main")],
            ..context()
        },
    );
    ui.click("remote-picker");
    ui.click("menu-row-1");
    assert_eq!(
        b.calls_of("set_default_remote"),
        ["set_default_remote(\"/repo\", \"upstream\")"]
    );
    assert!(!ui.has("pull") && !ui.has("pr-row-1"));
    assert!(ui.has("remote-said"));
    seek(&mut ui, "remote-list", "pr-row-40");
}

#[gpui::test]
fn the_page_looks_again_on_its_own_only_while_it_is_on_screen(cx: &mut TestAppContext) {
    let b = world();
    let mut ui = open(&b, cx);
    let minute = Duration::from_secs(61);
    ui.cx.executor().advance_clock(minute);
    ui.settle();
    assert_eq!(b.calls_of("context").len(), 2);
    b.fail::<GitHubContext>("context", "offline");
    ui.cx.executor().advance_clock(minute);
    ui.settle();
    assert!(ui.has("remote-background"));
    seek(&mut ui, "remote-list", "pr-row-1");
    ui.update(|view, _, cx| view.set_active(false, cx));
    let before = b.calls_of("context").len();
    ui.cx.executor().advance_clock(minute * 3);
    ui.settle();
    assert_eq!(b.calls_of("context").len(), before);
}

#[gpui::test]
fn a_narrow_page_puts_the_side_under_the_list(cx: &mut TestAppContext) {
    let b = world();
    let mut ui = open(&b, cx);
    assert!(ui.has("remote-side"));
    ui.cx
        .simulate_resize(gpui::size(gpui::px(700.), gpui::px(700.)));
    ui.settle();
    assert!(!ui.has("remote-side"));
    seek(&mut ui, "remote-list", "release-form");
}

#[gpui::test]
fn a_pull_request_is_checked_out_from_its_row(cx: &mut TestAppContext) {
    let b = world();
    b.fail::<Guarded<String>>("checkout_pr", "local changes would be lost");
    let mut ui = open(&b, cx);
    press(&mut ui, "pr-checkout-3");
    assert_eq!(
        b.calls_of("checkout_pr"),
        ["checkout_pr(\"/repo\", 3, \"o/r\")"]
    );
    seek(&mut ui, "remote-list", "remote-problem");
    b.say("checkout_pr", done(""));
    press(&mut ui, "pr-checkout-3");
    let moved = SurfaceEvent::RepositoryChanged(REPO.into());
    assert_eq!(ui.last_event(), Some(GitHubEvent::Surface(moved)));
}

#[gpui::test]
fn the_inbox_opens_a_checkout_that_is_known(cx: &mut TestAppContext) {
    let b = world();
    let item = |slug: &str, number: u64| CrossRepoPrItem {
        repo_slug: slug.into(),
        number,
        title: "x".into(),
        state: "OPEN".into(),
        url: format!("https://github.com/{slug}/pull/{number}"),
        ..CrossRepoPrItem::default()
    };
    b.say(
        "inbox",
        CrossRepoPrInbox {
            items: vec![item("O/R", 1), item("q/s", 2), item("z/z", 3)],
            ..CrossRepoPrInbox::default()
        },
    );
    b.on::<GitHubWriteTarget, String>("write_target", |a| {
        let repository = if a[0].contains("other") { "q/s" } else { "o/r" };
        Ok(GitHubWriteTarget {
            repository: repository.into(),
            apart_from_origin: false,
        })
    });
    let mut ui = open(&b, cx);
    ui.update(|view, _, cx| view.set_open_checkouts(&["/other".into(), REPO.into()], cx));
    press(&mut ui, "view-inbox");
    assert_eq!(b.calls_of("inbox"), ["inbox(Authored, 30)"]);
    assert!(!ui.has("inbox-open-2"));
    press(&mut ui, "inbox-open-1");
    let there = Destination::PullRequest {
        repo: "/other".into(),
        number: 2,
    };
    let there = GitHubEvent::Surface(SurfaceEvent::Go(there));
    assert_eq!(ui.last_event(), Some(there));
    press(&mut ui, "inbox-open-0");
    assert!(b.calls_of("pr_view")[0].ends_with("1)"));
    assert!(ui.has("pull"));
}

// One pull request.

#[gpui::test]
fn merging_checks_asks_and_sends_the_commit_on_screen(cx: &mut TestAppContext) {
    let b = world();
    b.say("pr_action", done("Merged #1."));
    let mut ui = open(&b, cx);
    show(&mut ui, 1, DetailTab::Overview);
    b.forget_calls();
    press(&mut ui, "merge");
    assert!(ui.has("dialog"));
    assert!(b.calls_of("pr_action").is_empty());
    ui.click("dialog-cancel");
    assert!(b.calls_of("pr_action").is_empty());
    press(&mut ui, "merge");
    ui.click("dialog-confirm");
    let sent = b.calls_of("pr_action");
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("Merge") && sent[0].contains(&"1".repeat(40)));
    assert!(sent[0].ends_with("\"o/r\")"));
    // The page reads again and then says what happened.
    assert_eq!(b.calls_of("context").len(), 1);
    seek(&mut ui, "remote-list", "remote-said");
}

#[gpui::test]
fn a_blocked_preflight_stops_a_merge_until_it_is_overridden(cx: &mut TestAppContext) {
    let b = world();
    b.on::<PrPreflightReport, String>("preflight", |_| {
        Ok(PrPreflightReport {
            verdict: "blocked".into(),
            blockers: vec!["CI failed".into()],
            head_oid: "1".repeat(40),
            ..ready(Some(1))
        })
    });
    b.say("pr_action", done("Merged."));
    let mut ui = open(&b, cx);
    show(&mut ui, 1, DetailTab::Overview);
    press(&mut ui, "merge");
    assert!(!ui.has("dialog"));
    press(&mut ui, "merge-override");
    press(&mut ui, "merge");
    ui.click("dialog-confirm");
    assert!(b.calls_of("pr_action")[0].contains("override_preflight: true"));
}

#[gpui::test]
fn a_refused_change_says_who_refused_it(cx: &mut TestAppContext) {
    let b = world();
    b.on::<Guarded<String>, WriteError>("pr_action", |_| {
        Err(WriteError {
            message: "refused".into(),
            manvi_rule: Some("no-review".into()),
        })
    });
    let mut ui = open(&b, cx);
    show(&mut ui, 1, DetailTab::Overview);
    press(&mut ui, "review-approve");
    ui.click("dialog-confirm");
    press(&mut ui, "pull-problem-page");
    let page = SurfaceEvent::OpenUrl("https://github.com/o/r/pull/1".into());
    assert_eq!(ui.last_event(), Some(GitHubEvent::Surface(page)));
}

#[gpui::test]
fn a_review_needs_words_and_keeps_them_until_it_is_sent(cx: &mut TestAppContext) {
    let b = world();
    b.fail::<Guarded<String>>("pr_action", "offline");
    let prefs = MemoryPrefs::shared();
    let mut ui = open_with(&b, prefs.clone(), cx);
    show(&mut ui, 1, DetailTab::Overview);
    press(&mut ui, "review-changes");
    assert!(!ui.has("dialog"));
    type_in(&mut ui, "review-1", "Needs a test");
    press(&mut ui, "review-changes");
    ui.click("dialog-confirm");
    assert!(b.calls_of("pr_action")[0].contains("Needs a test"));
    seek(&mut ui, "remote-list", "pull-problem");
    // The words survive the failure, and a folded row.
    b.say("pr_action", done("Reviewed."));
    ui.keys("escape escape");
    assert!(!ui.has("pull"));
    show(&mut ui, 1, DetailTab::Overview);
    press(&mut ui, "review-changes");
    ui.click("dialog-confirm");
    assert!(b.calls_of("pr_action")[1].contains("Needs a test"));
}

#[gpui::test]
fn an_answer_for_a_pull_request_that_was_closed_is_dropped(cx: &mut TestAppContext) {
    let b = world();
    let mut ui = open(&b, cx);
    ui.update(|view, window, cx| {
        view.show_pull_request(1, DetailTab::Overview, window, cx);
        view.show_pull_request(2, DetailTab::Overview, window, cx);
    });
    assert!(ui.has("pull"));
    seek(&mut ui, "remote-list", "review-2");
    assert!(!ui.has("review-1"));
}

#[gpui::test]
fn the_conversation_is_read_when_opened_and_a_comment_is_posted(cx: &mut TestAppContext) {
    let b = world();
    b.say("pr_timeline", PullRequestTimelinePage::default())
        .say("pr_action", done("Commented."));
    let mut ui = open(&b, cx);
    show(&mut ui, 1, DetailTab::Overview);
    assert!(b.calls_of("pr_timeline").is_empty());
    press(&mut ui, "tab-conversation");
    assert!(!b.calls_of("pr_timeline").is_empty());
    type_in(&mut ui, "comment-1", "Thanks");
    press(&mut ui, "talk-post");
    if ui.has("dialog") {
        ui.click("dialog-confirm");
    }
    let sent = b.calls_of("pr_action");
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("Comment") && sent[0].contains("Thanks"));
}

#[gpui::test]
fn the_files_are_read_when_their_tab_opens(cx: &mut TestAppContext) {
    let b = world();
    let text = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n";
    b.say(
        "pr_diff",
        PullRequestDiff {
            number: 1,
            head_oid: "1".repeat(40),
            patch: text.into(),
            ..PullRequestDiff::default()
        },
    )
    .say("viewed_files", PullRequestViewedFiles::default())
    .say("pr_commits", PullRequestCommitsReport::default());
    let mut ui = open(&b, cx);
    show(&mut ui, 1, DetailTab::Files);
    assert_eq!(b.calls_of("pr_diff"), ["pr_diff(\"/repo\", 1)"]);
}

// Making things.

#[gpui::test]
fn a_new_pull_request_pushes_its_branch_first(cx: &mut TestAppContext) {
    let b = world();
    b.say(
        "branches",
        vec![branch("main", Some("origin/main")), branch("feat/x", None)],
    )
    .say("pr_templates", Vec::<PrTemplateInfo>::new())
    .say(
        "push_destination",
        PushDestination {
            remote: "origin".into(),
            url: "https://github.com/o/r".into(),
        },
    )
    .on::<(), WriteError>("pr_create_check", |_| Ok(()))
    .say("push", done(""))
    .say("pr_action", done("Opened #50."));
    let mut ui = open(&b, cx);
    press(&mut ui, "pr-new");
    press(&mut ui, "create-open");
    assert!(!ui.has("dialog"), "a pull request needs a title");
    type_in(&mut ui, "create-title", "Add x");
    press(&mut ui, "create-open");
    assert!(ui.has("dialog"));
    assert!(b.calls_of("push").is_empty());
    ui.click("dialog-confirm");
    let order: Vec<String> = b
        .calls()
        .into_iter()
        .filter(|call| {
            ["push(", "pr_action(", "pr_create_check("]
                .iter()
                .any(|name| call.starts_with(name))
        })
        .collect();
    assert_eq!(order.len(), 3);
    assert!(order[0].starts_with("pr_create_check("));
    assert!(order[1].starts_with("push(\"/repo\", \"feat/x\""));
    assert!(order[2].contains("title: \"Add x\"") && order[2].contains("base: \"main\""));
    assert!(!ui.has("create-form"));
}

#[gpui::test]
fn a_failed_push_opens_no_pull_request_and_keeps_the_form(cx: &mut TestAppContext) {
    let b = world();
    b.say("branches", vec![branch("feat/x", None)])
        .say("pr_templates", Vec::<PrTemplateInfo>::new())
        .say("push_destination", PushDestination::default())
        .on::<(), WriteError>("pr_create_check", |_| Ok(()))
        .fail::<Guarded<String>>("push", "rejected");
    let mut ui = open(&b, cx);
    press(&mut ui, "pr-new");
    type_in(&mut ui, "create-title", "Add x");
    press(&mut ui, "create-open");
    ui.click("dialog-confirm");
    assert!(b.calls_of("pr_action").is_empty());
    seek(&mut ui, "remote-list", "create-failed");
}

#[gpui::test]
fn a_draft_from_commits_does_not_replace_words_unasked(cx: &mut TestAppContext) {
    let b = world();
    b.say("pr_templates", Vec::<PrTemplateInfo>::new()).say(
        "pr_fill_from_commits",
        PrDraftSuggestion {
            title: "From commits".into(),
            body: "- one".into(),
            commit_count: 1,
            ..PrDraftSuggestion::default()
        },
    );
    let mut ui = open(&b, cx);
    press(&mut ui, "pr-new");
    press(&mut ui, "create-fill");
    assert_eq!(
        b.calls_of("pr_fill_from_commits"),
        ["pr_fill_from_commits(\"/repo\", \"main\", \"feat/x\")"]
    );
    seek(&mut ui, "remote-list", "create-said");
    press(&mut ui, "create-fill");
    assert!(ui.has("dialog"));
    ui.click("dialog-cancel");
    assert_eq!(b.calls_of("pr_fill_from_commits").len(), 1);
}

#[gpui::test]
fn issues_become_tasks_once(cx: &mut TestAppContext) {
    let b = world();
    b.say("issue_texts", Vec::<IssueTextInfo>::new())
        .on::<TaskCard, String>("put_task", |a| {
            let number = if a[1].contains("#11]") { 11 } else { 12 };
            Ok(TaskCard {
                id: format!("t{number}"),
                title: format!("[#{number}] Issue {number}"),
                ..TaskCard::default()
            })
        });
    let mut ui = open(&b, cx);
    press(&mut ui, "issue-add-11");
    assert_eq!(b.calls_of("put_task").len(), 1);
    seek(&mut ui, "remote-list", "issue-task-11");
    press(&mut ui, "issue-add-all");
    ui.click("dialog-confirm");
    let made = b.calls_of("put_task");
    assert_eq!(made.len(), 2, "the one that has a task is left out");
    assert!(made[1].contains("#12]"));
    press(&mut ui, "issue-task-12");
    let board = Destination::View {
        view: "work",
        section: Some("tasks"),
    };
    let board = GitHubEvent::Surface(SurfaceEvent::Go(board));
    assert_eq!(ui.last_event(), Some(board));
}

#[gpui::test]
fn no_task_is_made_while_the_task_list_is_unread(cx: &mut TestAppContext) {
    let b = world();
    b.fail::<Vec<TaskCard>>("repository_tasks", "store is locked");
    let mut ui = open(&b, cx);
    seek(&mut ui, "remote-list", "issue-tasks-failed");
    press(&mut ui, "issue-add-11");
    press(&mut ui, "issue-add-all");
    assert!(!ui.has("dialog"));
    assert!(b.calls_of("put_task").is_empty());
}

#[gpui::test]
fn an_issue_is_reported_to_the_repository_that_is_named(cx: &mut TestAppContext) {
    let b = world();
    b.say("create_issue", done("https://github.com/o/r/issues/13"));
    let mut ui = open(&b, cx);
    press(&mut ui, "issue-report");
    type_in(&mut ui, "issue-title", "Broken");
    press(&mut ui, "issue-send");
    assert_eq!(
        b.calls_of("create_issue"),
        ["create_issue(\"/repo\", \"Broken\", \"\", [\"bug\"], \"o/r\")"]
    );
    let page = SurfaceEvent::OpenUrl("https://github.com/o/r/issues/13".into());
    assert!(ui.events().contains(&GitHubEvent::Surface(page)));
}

// The side column.

#[gpui::test]
fn a_workflow_is_started_at_the_branch_in_the_field(cx: &mut TestAppContext) {
    let b = world();
    b.say("trigger_workflow", done(""));
    let mut ui = open(&b, cx);
    press_side(&mut ui, "workflow-start-9");
    assert_eq!(
        b.calls_of("trigger_workflow"),
        ["trigger_workflow(\"/repo\", \".github/workflows/ci.yml\", \"feat/x\", \"o/r\")"]
    );
    assert!(ui.has("remote-said"));
}

#[gpui::test]
fn a_failed_run_shows_its_log_and_hands_it_over(cx: &mut TestAppContext) {
    let b = world();
    b.say(
        "run_failed_jobs",
        FailedRunJobsReport {
            available: true,
            jobs: vec![FailedRunJob {
                id: 77,
                name: "test".into(),
                failed_steps: vec!["cargo test".into()],
                ..FailedRunJob::default()
            }],
            failed_total: 1,
            ..FailedRunJobsReport::default()
        },
    )
    .say(
        "check_logs",
        CheckRunLogsReport {
            available: true,
            log_tail: "assertion failed\nexit 1".into(),
            ..CheckRunLogsReport::default()
        },
    );
    let mut ui = open(&b, cx);
    press_side(&mut ui, "run-failed-5");
    assert_eq!(b.calls_of("run_failed_jobs").len(), 1);
    assert!(b.calls_of("check_logs")[0].contains("77"));
    press_side(&mut ui, "job-agent-77");
    match ui.last_event() {
        Some(GitHubEvent::HandToAgent { text, to }) => {
            assert_eq!(to, AgentTarget::Terminal);
            assert!(text.contains("assertion failed"));
        }
        other => panic!("{other:?}"),
    }
}

#[gpui::test]
fn a_run_is_cancelled_only_after_a_yes(cx: &mut TestAppContext) {
    let b = world();
    b.say(
        "context",
        GitHubContext {
            workflow_runs: vec![run(6, "in_progress", RunOutcome::InFlight)],
            ..context()
        },
    )
    .say("cancel_run", done(""));
    let mut ui = open(&b, cx);
    press_side(&mut ui, "run-act-6");
    assert!(ui.has("dialog") && b.calls_of("cancel_run").is_empty());
    ui.click("dialog-confirm");
    assert_eq!(
        b.calls_of("cancel_run"),
        ["cancel_run(\"/repo\", 6, \"o/r\")"]
    );
}

#[gpui::test]
fn a_moving_run_is_looked_at_again_and_its_failure_is_said(cx: &mut TestAppContext) {
    let b = world();
    b.say(
        "context",
        GitHubContext {
            workflow_runs: vec![run(6, "in_progress", RunOutcome::InFlight)],
            ..context()
        },
    );
    let red = run(6, "completed", RunOutcome::Failed);
    b.say(
        "runs",
        GitHubRunsReport {
            available: true,
            checked: true,
            runs: vec![red.clone()],
            went_red: vec![red],
            ..GitHubRunsReport::default()
        },
    );
    let mut ui = open(&b, cx);
    ui.cx.executor().advance_clock(Duration::from_secs(30));
    ui.settle();
    assert_eq!(b.calls_of("runs").len(), 1);
    seek(&mut ui, "remote-side", "runs-red");
    // Nothing moves any more, so nothing is asked any more.
    ui.cx.executor().advance_clock(Duration::from_secs(25));
    ui.settle();
    assert_eq!(b.calls_of("runs").len(), 1);
}

#[gpui::test]
fn a_release_the_scan_stopped_needs_a_second_yes(cx: &mut TestAppContext) {
    let b = world();
    let tries = Arc::new(AtomicUsize::new(0));
    let seen = tries.clone();
    b.say(
        "tags",
        TagList {
            tags: vec![TagInfo {
                name: "v1.2.3".into(),
            }],
            truncated: false,
        },
    )
    .say("status", Vec::<FileStatus>::new())
    .on::<Publish, String>("publish_release", move |_| {
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(Publish::Blocked {
                message: "A key was found".into(),
                shown: ShownFindings(serde_json::json!(["k1"])),
            });
        }
        Ok(Publish::Done(Guarded::default()))
    });
    let mut ui = open(&b, cx);
    press_side(&mut ui, "release-form");
    press_side(&mut ui, "release-push");
    assert!(b.calls_of("publish_release").is_empty(), "not confirmed");
    press_side(&mut ui, "release-ready");
    press_side(&mut ui, "release-push");
    let sent = b.calls_of("publish_release");
    assert!(sent[0].contains("\"v1.2.4\", \"Release v1.2.4\", None, None"));
    press_side(&mut ui, "release-anyway");
    assert_eq!(tries.load(Ordering::SeqCst), 1);
    ui.click("dialog-confirm");
    assert!(b.calls_of("publish_release")[1].contains("k1"));
    assert!(ui.has("remote-said"));
}

fn firebase() -> FirebaseStatus {
    let mut status = FirebaseStatus {
        configured: true,
        projects: vec![FirebaseProjectAlias {
            alias: "default".into(),
            project_id: "p-1".into(),
        }],
        has_apphosting_config: true,
        ..FirebaseStatus::default()
    };
    status.cli.present = true;
    status.rollout_listing.available = true;
    status
}

#[gpui::test]
fn firebase_is_asked_only_on_a_press_and_a_deploy_asks_first(cx: &mut TestAppContext) {
    let b = world();
    b.say("firebase_status", firebase())
        .say(
            "firebase_backends",
            Guarded {
                output: FirebaseBackendsReport {
                    available: true,
                    checked: true,
                    project_id: "p-1".into(),
                    backends: vec![BackendInfo {
                        id: "web".into(),
                        ..BackendInfo::default()
                    }],
                    ..FirebaseBackendsReport::default()
                },
                ..Guarded::default()
            },
        )
        .say(
            "firebase_create_rollout",
            Guarded {
                output: RolloutCreateOutcome {
                    created: true,
                    git_commit: "c".repeat(40),
                    backend_id: "web".into(),
                    ..RolloutCreateOutcome::default()
                },
                ..Guarded::default()
            },
        );
    let mut ui = open(&b, cx);
    assert!(b.calls_of("firebase_backends").is_empty());
    press_side(&mut ui, "firebase-list");
    assert_eq!(b.calls_of("firebase_backends").len(), 1);
    press_side(&mut ui, "firebase-commit");
    ui.type_text("abc");
    press_side(&mut ui, "firebase-deploy");
    assert!(!ui.has("dialog"), "a short hash is not enough");
    press_side(&mut ui, "firebase-commit");
    ui.keys("backspace backspace backspace");
    ui.type_text(&"c".repeat(40));
    press_side(&mut ui, "firebase-deploy");
    assert!(ui.has("dialog"));
    assert!(b.calls_of("firebase_create_rollout").is_empty());
    ui.click("dialog-confirm");
    let sent = b.calls_of("firebase_create_rollout");
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("\"p-1\", \"web\""));
    seek(&mut ui, "remote-side", "firebase-deployed");
}

// This computer and other forges.

#[gpui::test]
fn ci_runs_locally_once_and_says_why_it_was_not_recorded(cx: &mut TestAppContext) {
    let b = world();
    b.say(
        "ci_local",
        CiLocalReport {
            not_recorded_reason: "the tree is dirty".into(),
            ..CiLocalReport::default()
        },
    );
    let mut ui = open(&b, cx);
    ui.click("remote-ci");
    assert_eq!(b.calls_of("ci_local").len(), 1);
    assert!(ui.has("ci-steps"));
    ui.click("ci-dismiss");
    assert!(!ui.has("ci-steps"));
}

#[gpui::test]
fn a_note_on_another_forge_is_posted_after_a_yes(cx: &mut TestAppContext) {
    let b = world();
    let forge = ForgeRepoRef {
        kind: ForgeKind::GitLab,
        host: "gitlab.com".into(),
        owner: "g".into(),
        name: "app".into(),
        full_path: "g/app".into(),
    };
    b.say("forge_discover", Some(forge))
        .say(
            "forge_context",
            GitHubContext {
                owner: "g".into(),
                repo: "app".into(),
                pull_requests: vec![pr(4, "mr", "main")],
                ..GitHubContext::default()
            },
        )
        .say("forge_post_note", Guarded::<ForgeNoteReceipt>::default());
    let mut ui = open(&b, cx);
    ui.click("forge-banner-open");
    assert!(ui.has("forge-modal") && ui.has("forge-pr-4"));
    ui.click("forge-note");
    ui.type_text("LGTM");
    ui.click("forge-post");
    assert!(b.calls_of("forge_post_note").is_empty());
    ui.click("dialog-confirm");
    let sent = b.calls_of("forge_post_note");
    assert!(sent[0].contains("g/app") && sent[0].ends_with("4, \"LGTM\")"));
    ui.click("forge-close");
    assert!(!ui.has("forge-modal"));
}

#[gpui::test]
fn a_plan_runs_only_with_a_receipt_and_a_yes(cx: &mut TestAppContext) {
    let b = world();
    b.say("cluster", PrClusterResult::default())
        .say(
            "plan",
            PrDryRunPlan {
                ok: true,
                plan_hash: "h".repeat(64),
                ready_to_merge: 1,
                actions: vec![PrPlanAction {
                    order: 1,
                    pr_number: 1,
                    head_sha: "1".repeat(40),
                    ..PrPlanAction::default()
                }],
                ..PrDryRunPlan::default()
            },
        )
        .say(
            "execute_plan",
            PrExecuteResult {
                ok: true,
                executed_count: 1,
                ..PrExecuteResult::default()
            },
        );
    let mut ui = open(&b, cx);
    press(&mut ui, "queue-plan");
    assert_eq!(b.calls_of("plan").len(), 1);
    press(&mut ui, "plan-execute");
    assert!(b.calls_of("execute_plan").is_empty());
    press(&mut ui, "plan-fill");
    press(&mut ui, "plan-confirm");
    press(&mut ui, "plan-execute");
    if ui.has("dialog") {
        ui.click("dialog-confirm");
    }
    let sent = b.calls_of("execute_plan");
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains(&"h".repeat(64)) && sent[0].ends_with("\"o/r\")"));
}

#[gpui::test]
fn two_presses_send_one_change(cx: &mut TestAppContext) {
    let b = world();
    let first = Arc::new(AtomicBool::new(true));
    let seen = first.clone();
    b.on::<Guarded<String>, String>("trigger_workflow", move |_| {
        assert!(seen.swap(false, Ordering::SeqCst), "sent twice");
        Ok(done("Started."))
    });
    let mut ui = open(&b, cx);
    seek(&mut ui, "remote-side", "workflow-start-9");
    let at = ui.cx.debug_bounds("workflow-start-9").unwrap().center();
    // Both presses come before the first answer.
    ui.cx.update(|window, cx| {
        for _ in 0..2 {
            let press = MouseDownEvent {
                position: at,
                click_count: 1,
                ..MouseDownEvent::default()
            };
            window.dispatch_event(press.to_platform_input(), cx);
            let release = MouseUpEvent {
                position: at,
                click_count: 1,
                ..MouseUpEvent::default()
            };
            window.dispatch_event(release.to_platform_input(), cx);
        }
    });
    ui.settle();
    assert!(!first.load(Ordering::SeqCst));
}

fn request(slug: &str, number: u64, url: &str) -> ReviewRequest {
    ReviewRequest {
        repo_slug: slug.into(),
        number,
        title: format!("Ask {number}"),
        url: url.into(),
        author: "ann".into(),
        ci_status: "success".into(),
        ..ReviewRequest::default()
    }
}

#[gpui::test]
fn review_requests_say_what_is_missing_and_open_only_web_pages(cx: &mut TestAppContext) {
    let b = Arc::new(MemoryBackend::default());
    b.fail::<ReviewRequestInbox>("review_requests", "gh is not signed in");
    let backend = b.clone();
    let mut ui: Ui<ReviewRequestsView, GitHubEvent> =
        testing::open(bind_keys, cx, move |window, cx| {
            ReviewRequestsView::new(backend, MemoryPrefs::shared(), window, cx)
        });
    assert!(ui.has("reviews-failed") && !ui.has("reviews-empty"));
    b.say(
        "review_requests",
        ReviewRequestInbox {
            pull_requests: vec![
                request("o/r", 7, "https://github.com/o/r/pull/7"),
                request("q/s", 7, "javascript:alert(1)"),
            ],
            total_count: 60,
            warning: Some("An organization needs single sign-on.".into()),
        },
    );
    ui.click("reviews-refresh");
    assert!(!ui.has("reviews-failed"));
    assert!(ui.has("reviews-warning") && ui.has("reviews-cut"));
    assert!(!ui.has("reviews-page-1"), "not a web address");
    ui.click("reviews-page-0");
    let page = SurfaceEvent::OpenUrl("https://github.com/o/r/pull/7".into());
    assert_eq!(ui.last_event(), Some(GitHubEvent::Surface(page)));
    ui.click("reviews-filter");
    ui.type_text("nothing like it");
    ui.click("reviews-clear");
    assert!(ui.has("reviews-page-0"));
    // A later failure keeps what was read.
    b.fail::<ReviewRequestInbox>("review_requests", "offline");
    ui.click("reviews-refresh");
    assert!(ui.has("reviews-failed") && ui.has("reviews-page-0"));
}

#[gpui::test]
fn the_buttons_of_the_header_work_with_the_keyboard(cx: &mut TestAppContext) {
    let b = world();
    let mut ui = open(&b, cx);
    // From the top: the repository page, compare, actions, then CI.
    for _ in 0..12 {
        ui.keys("tab enter");
        if !b.calls_of("ci_local").is_empty() || ui.has("menu-row-0") {
            return;
        }
    }
    panic!("the header could not be used with the keyboard");
}

#[gpui::test]
fn a_line_of_the_diff_is_commented_with_the_keys_and_sent_with_the_review(cx: &mut TestAppContext) {
    let b = world();
    let text =
        "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n same\n-old\n+new\n";
    b.say(
        "pr_diff",
        PullRequestDiff {
            number: 1,
            head_oid: "1".repeat(40),
            patch: text.into(),
            ..PullRequestDiff::default()
        },
    )
    .say("viewed_files", PullRequestViewedFiles::default())
    .say("pr_commits", PullRequestCommitsReport::default())
    .say("pr_action", done("Reviewed."));
    let mut ui = open(&b, cx);
    show(&mut ui, 1, DetailTab::Files);
    press(&mut ui, "patch-row-3");
    ui.keys("j j j enter");
    ui.type_text("Name it better");
    press(&mut ui, "note-add");
    press(&mut ui, "tab-overview");
    type_in(&mut ui, "review-1", "See the note");
    press(&mut ui, "review-comment");
    ui.click("dialog-confirm");
    let sent = b.calls_of("pr_action");
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("Name it better") && sent[0].contains("a.rs"));
    assert!(sent[0].contains(&"1".repeat(40)));
}

#[gpui::test]
fn issues_of_a_tracker_are_fetched_then_imported(cx: &mut TestAppContext) {
    let b = world();
    let found = WorkbenchImportedTask {
        title: "From Linear".into(),
        ..WorkbenchImportedTask::default()
    };
    b.say("import_linear", vec![found])
        .say("task_exists", false)
        .say("put_task", TaskCard::default());
    let mut ui = open(&b, cx);
    ui.click("remote-forge");
    ui.click("forge-tab-trackers");
    ui.click("tracker-fetch");
    assert_eq!(b.calls_of("import_linear"), ["import_linear(None, 20)"]);
    assert!(b.calls_of("put_task").is_empty(), "looking imports nothing");
    ui.click("tracker-import");
    let sent = b.calls_of("put_task");
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("repository-1") && sent[0].contains("From Linear"));
}

#[gpui::test]
fn every_change_to_a_pull_request_asks_first_and_sends_what_it_says(cx: &mut TestAppContext) {
    let b = world();
    b.on::<PullRequestDetail, String>("pr_view", |_| {
        Ok(PullRequestDetail {
            body: "- [ ] Write a test".into(),
            ..detail(1)
        })
    })
    .on::<PrPreflightReport, String>("preflight", |_| {
        Ok(PrPreflightReport {
            auto_merge_allowed: Some(true),
            head_oid: "1".repeat(40),
            ..ready(Some(1))
        })
    })
    .say("pr_action", done("Done."));
    let mut ui = open(&b, cx);
    show(&mut ui, 1, DetailTab::Overview);
    for (button, sent) in [
        ("pull-ready", "Ready { number: 1, undo: true }"),
        ("pull-update", "UpdateBranch { number: 1, rebase: false }"),
        ("pull-rebase", "UpdateBranch { number: 1, rebase: true }"),
        ("pull-auto-on", "EnableAutoMerge { number: 1"),
        ("task-0", "ToggleChecklistItem { number: 1, item_index: 0"),
        ("pull-close", "Close { number: 1 }"),
    ] {
        b.forget_calls();
        press(&mut ui, button);
        assert!(ui.has("dialog"), "{button} did not ask");
        assert!(b.calls_of("pr_action").is_empty(), "{button}");
        ui.click("dialog-confirm");
        let calls = b.calls_of("pr_action");
        assert_eq!(calls.len(), 1, "{button}");
        assert!(calls[0].contains(sent), "{button}: {}", calls[0]);
        assert!(calls[0].ends_with("\"o/r\")"), "{button}");
    }
    b.forget_calls();
    press(&mut ui, "pull-edit");
    press(&mut ui, "edit-save");
    assert!(!ui.has("dialog"), "nothing was changed");
    type_in(&mut ui, "edit-title", " again");
    press(&mut ui, "edit-save");
    ui.click("dialog-confirm");
    let calls = b.calls_of("pr_action");
    assert!(calls[0].contains("Edit(") && calls[0].contains("again"));
}

#[gpui::test]
fn a_thread_is_answered_and_resolved(cx: &mut TestAppContext) {
    let b = world();
    let thread = PullRequestReviewThread {
        id: "T1".into(),
        path: "a.rs".into(),
        line: Some(3),
        diff_side: "RIGHT".into(),
        comments: vec![PullRequestReviewComment {
            author: "ben".into(),
            body: "Why?".into(),
            ..PullRequestReviewComment::default()
        }],
        ..PullRequestReviewThread::default()
    };
    b.say(
        "pr_threads",
        PullRequestThreadsReport {
            number: 1,
            threads: vec![thread],
            total_count: 1,
            head_oid: "1".repeat(40),
            ..PullRequestThreadsReport::default()
        },
    )
    .say("pr_timeline", PullRequestTimelinePage::default())
    .say("pr_action", done("Done."));
    let mut ui = open(&b, cx);
    show(&mut ui, 1, DetailTab::Conversation);
    press(&mut ui, "reply-open-T1");
    type_in(&mut ui, "reply-T1", "Because");
    press(&mut ui, "reply-post-T1");
    ui.click("dialog-confirm");
    press(&mut ui, "thread-resolve-T1");
    ui.click("dialog-confirm");
    let sent = b.calls_of("pr_action");
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains("ReplyThread") && sent[0].contains("Because"));
    assert!(sent[1].contains("ResolveThread") && sent[1].contains("resolved: true"));
}
