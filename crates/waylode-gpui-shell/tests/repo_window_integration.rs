// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The repository strip over real repositories, in a headless window.

/// The test home, set up before `main`: this target links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use gpui::{Modifiers, TestAppContext, VisualTestContext};
use waylode_gpui_shell::repo_window::{open_repositories, RepoWindow};
use waylode_gpui_views::repo_tabs::model::StripItem;
use waylode_gpui_views::sidebar::Read;
use waylode_gpui_views::{explorer, repo_tabs, sidebar};

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(repo)
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

fn repository(path: PathBuf) -> PathBuf {
    fs::create_dir_all(&path).expect("mkdir");
    git(&path, &["init", "-q", "-b", "trunk"]);
    fs::write(path.join("a.txt"), "one\n").expect("write");
    git(&path, &["add", "."]);
    git(&path, &["commit", "-qm", "first"]);
    path
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector);
    let at = bounds
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
        .center();
    cx.simulate_click(at, Modifiers::default());
    cx.run_until_parked();
}

#[gpui::test]
fn it_shows_names_stacks_and_marks_and_opens_what_is_chosen(cx: &mut TestAppContext) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let first = repository(dir.path().join("one/api"));
    let second = repository(dir.path().join("two/api"));
    let agent = second.join(".claude/worktrees/fix-it");
    let agent_text = agent.to_str().expect("utf-8");
    git(&second, &["worktree", "add", "-q", "-b", "fix", agent_text]);
    fs::write(agent.join("a.txt"), "two\n").expect("write");

    let paths = [first.clone(), second.clone(), agent, first];
    let state = open_repositories(&paths).expect("open");
    assert_eq!(state.tabs.len(), 3, "one named twice is opened once");

    cx.update(|cx| {
        explorer::bind_keys(cx);
        repo_tabs::bind_keys(cx);
    });
    let (view, cx) = cx.add_window_view(|window, cx| RepoWindow::new(state, window, cx));
    cx.run_until_parked();

    view.read_with(cx, |view, _| {
        let state = view.state();
        let [first, second, agent] = &state.tabs[..] else {
            panic!("three tabs");
        };
        assert_eq!([&*first.label, &*second.label], ["one/api", "two/api"]);
        assert_eq!(first.branch.as_deref(), Some("trunk"));
        assert_eq!(agent.branch.as_deref(), Some("fix"));
        assert!(agent.dirty && !first.dirty, "{agent:?}");
        assert!(state.tabs.iter().all(|tab| tab.error.is_none()));

        // The worktree shares a head with the repository it belongs to.
        let layout = state.layout();
        let [StripItem::Tab { tab: 0, .. }, StripItem::Stack(stack)] = &layout.items[..] else {
            panic!("{:?}", layout.items);
        };
        assert_eq!(stack.members, [1, 2]);
        assert_eq!(state.checkout_name(stack, 2), ("fix-it", false));
        assert!(state.checkout_name(stack, 1).1, "the primary checkout");
    });

    let before = view.read_with(cx, |view, _| view.explorer().cloned());
    click(cx, "repo-tab-1");
    view.read_with(cx, |view, _| {
        let active = view.state().active();
        assert_eq!(active, Some(1), "the primary checkout");
        assert!(view.explorer().is_some() && view.explorer() != before.as_ref());
    });

    // Closing the active tab opens the one beside it.
    click(cx, "repo-stack-unfold-1");
    click(cx, "repo-tab-close-2");
    view.read_with(cx, |view, _| {
        assert_eq!(view.state().tabs.len(), 2);
        assert_eq!(view.state().active(), Some(1));
        assert!(view.state().tabs[1].agent_slug.is_some());
    });
}

#[gpui::test]
fn a_repository_that_goes_says_so(cx: &mut TestAppContext) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let repo = repository(dir.path().join("gone"));
    let state = open_repositories(std::slice::from_ref(&repo)).expect("open");
    fs::remove_dir_all(&repo).expect("remove");
    let (view, cx) = cx.add_window_view(|window, cx| RepoWindow::new(state, window, cx));
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(view.state().tabs[0].error.is_some());
        assert!(!view.state().tabs[0].dirty);
    });
}

#[gpui::test]
fn the_sidebar_lists_the_active_repository_and_opens_its_changes(cx: &mut TestAppContext) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let first = repository(dir.path().join("first"));
    let second = repository(dir.path().join("second"));
    git(&second, &["checkout", "-qb", "feat/one"]);
    fs::write(second.join("a.txt"), "one\ntwo\n").expect("write");
    git(&second, &["commit", "-qam", "more"]);
    git(&second, &["tag", "v1"]);
    fs::write(second.join("a.txt"), "one\ntwo\nthree\n").expect("write");

    let state = open_repositories(&[first, second]).expect("open");
    cx.update(|cx| {
        explorer::bind_keys(cx);
        repo_tabs::bind_keys(cx);
        sidebar::bind_keys(cx);
    });
    let (view, cx) = cx.add_window_view(|window, cx| RepoWindow::new(state, window, cx));
    cx.run_until_parked();
    let before = view.read_with(cx, |view, _| view.sidebar().cloned());
    click(cx, "repo-tab-1");

    let side = view.read_with(cx, |view, _| view.sidebar().cloned());
    assert_ne!(side, before);
    side.expect("sidebar").read_with(cx, |side, _| {
        let state = side.state();
        let (Read::Ready(files), Read::Ready(branches), Read::Ready(tags)) =
            (&state.changes, &state.branches, &state.tags)
        else {
            panic!("{state:?}");
        };
        assert_eq!((files.len(), files[0].unstaged), (1, (1, 0)));
        let names: Vec<_> = branches.iter().map(|b| (&*b.name, b.is_current)).collect();
        assert!(names.contains(&("feat/one", true)) && names.contains(&("trunk", false)));
        assert_eq!(tags[0].name, "v1");
    });

    // Changes, then the file.
    click(cx, "sidebar-row-1");
    view.read_with(cx, |view, cx| {
        let explorer = view.explorer().expect("explorer").read(cx);
        let group = explorer.groups().active_group().id();
        assert!(explorer.diff(group, "a.txt").is_some());
    });
}

#[gpui::test]
fn a_repository_shows_its_own_logo(cx: &mut TestAppContext) {
    // One red pixel.
    const PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0x90, 0x77, 0x53, 0xde, 0, 0, 0, 12, b'I', b'D', b'A',
        b'T', 8, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0, 0, 3, 1, 1, 0, 0x18, 0xdd, 0x8d, 0xb0, 0, 0, 0,
        0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
    ];
    const SVG: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'/>";
    let dir = tempfile::TempDir::new().expect("tempdir");
    let [png, svg, none] = ["png", "svg", "none"].map(|name| repository(dir.path().join(name)));
    fs::write(png.join("logo.png"), PNG).expect("write");
    fs::write(svg.join("logo.svg"), SVG).expect("write");
    let state = open_repositories(&[png, svg, none]).expect("open");
    let (view, cx) = cx.add_window_view(|window, cx| RepoWindow::new(state, window, cx));
    cx.run_until_parked();
    let formats = view.read_with(cx, |view, cx| {
        let tabs = view.state().tabs.iter();
        let strip = view.strip().read(cx);
        tabs.map(|tab| strip.logo(&tab.logo_key()).map(|logo| logo.format))
            .collect::<Vec<_>>()
    });
    use gpui::ImageFormat::{Png, Svg};
    assert_eq!(formats, [Some(Png), Some(Svg), None]);
}
