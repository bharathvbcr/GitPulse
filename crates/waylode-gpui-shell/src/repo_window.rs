// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A window with the native repository strip over the native file explorer,
//! for the repositories named on the command line.
//!
//! This is the strip's host while the app's own list of open repositories is
//! in the Svelte store: nothing done here is saved.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{div, prelude::*, AsyncApp, Context, Entity, Task, WeakEntity, Window};
use waylode_gpui_views::explorer::{ExplorerView, WaylodeExplorerBackend};
use waylode_gpui_views::repo_tabs::waylode::{
    open_tab, read_logo, TabStatus, CASE_INSENSITIVE_PATHS,
};
use waylode_gpui_views::repo_tabs::{RepoTab, RepoTabsEvent, RepoTabsView, StripState};
use waylode_gpui_views::sidebar::waylode::{read_churn, read_state};
use waylode_gpui_views::sidebar::{SidebarEvent, SidebarView};

/// How often each open repository's marks are read again.
const STATUS_INTERVAL: Duration = Duration::from_secs(5);

/// How many repositories are read at once. Enough that one slow repository
/// does not hold up the rest, few enough not to load a busy machine further.
const STATUS_READS_AT_ONCE: usize = 4;

/// Reads `--repo-tabs REPO...`; `None` when it is not there.
pub fn parse_repo_tabs_args(args: &[String]) -> Option<Result<Vec<PathBuf>, String>> {
    let (flag, paths) = args.split_first()?;
    if flag != "--repo-tabs" {
        let is_later = paths.iter().any(|arg| arg == "--repo-tabs");
        return is_later.then(|| Err("--repo-tabs must come first".to_owned()));
    }
    if paths.is_empty() {
        return Some(Err(
            "--repo-tabs expects one or more repositories".to_owned()
        ));
    }
    if let Some(option) = paths.iter().find(|arg| arg.starts_with('-')) {
        return Some(Err(format!("unexpected argument {option:?}")));
    }
    Some(Ok(paths.iter().map(PathBuf::from).collect()))
}

/// The strip's state for these repositories, the first one active. A
/// repository named twice is opened once.
pub fn open_repositories(paths: &[PathBuf]) -> Result<StripState, String> {
    let mut state = StripState {
        stacking: true,
        case_insensitive_paths: CASE_INSENSITIVE_PATHS,
        ..StripState::default()
    };
    let mut seen = HashSet::new();
    for path in paths {
        let tab = open_repository(path)?;
        if seen.insert(tab.id.clone()) {
            state.tabs.push(tab);
        }
    }
    state.relabel();
    if let Some(first) = state.tabs.first().map(|tab| tab.id.clone()) {
        state.activate(&first);
    }
    Ok(state)
}

fn open_repository(path: &Path) -> Result<RepoTab, String> {
    let absolute = path
        .canonicalize()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let text = absolute
        .to_str()
        .ok_or_else(|| format!("{}: the path is not valid UTF-8", path.display()))?;
    open_tab(text).map_err(|error| format!("{}: {error}", path.display()))
}

/// The open repositories, and the views of them.
pub struct RepoWindow {
    state: StripState,
    strip: Entity<RepoTabsView>,
    /// Made when a repository is first shown, and kept while it is open.
    explorers: HashMap<String, Entity<ExplorerView>>,
    sidebars: HashMap<String, Entity<SidebarView>>,
    /// Reads the active sidebar; replaced, and so stopped, by the next one.
    reading: Task<()>,
    _status: Task<()>,
    _logos: Task<()>,
}

impl RepoWindow {
    pub fn new(state: StripState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let strip = cx.new(|cx| RepoTabsView::new(state.clone(), cx));
        cx.subscribe_in(&strip, window, |this, _, event, window, cx| {
            this.answer(event, window, cx);
        })
        .detach();
        let mut this = Self {
            state,
            strip,
            explorers: HashMap::new(),
            sidebars: HashMap::new(),
            reading: Task::ready(()),
            _status: cx.spawn(async move |this, cx| keep_status(this, cx).await),
            _logos: cx.spawn(async move |this, cx| load_logos(this, cx).await),
        };
        this.show_active(window, cx);
        this
    }

    pub fn state(&self) -> &StripState {
        &self.state
    }

    pub fn strip(&self) -> &Entity<RepoTabsView> {
        &self.strip
    }

    /// The explorer of the active repository.
    pub fn explorer(&self) -> Option<&Entity<ExplorerView>> {
        self.explorers.get(self.state.active_id()?)
    }

    /// The branches and changed files of the active repository.
    pub fn sidebar(&self) -> Option<&Entity<SidebarView>> {
        self.sidebars.get(self.state.active_id()?)
    }

    fn answer(&mut self, event: &RepoTabsEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.state.apply(event);
        let open: HashSet<&String> = self.state.tabs.iter().map(|tab| &tab.id).collect();
        self.explorers.retain(|id, _| open.contains(id));
        self.sidebars.retain(|id, _| open.contains(id));
        self.show_active(window, cx);
        self.redraw(cx);
    }

    fn show_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.state.active_id() else {
            return;
        };
        if !self.explorers.contains_key(id) {
            let backend = Arc::new(WaylodeExplorerBackend::new(id.clone()));
            let view = cx.new(|cx| ExplorerView::new(backend, window, cx));
            self.explorers.insert(id.clone(), view);
        }
        if !self.sidebars.contains_key(id) {
            let id = id.clone();
            let view = cx.new(SidebarView::new);
            cx.subscribe_in(&view, window, |this, view, event, window, cx| {
                this.answer_sidebar(view, event, window, cx);
            })
            .detach();
            self.sidebars.insert(id, view);
            self.read_sidebar(cx);
        }
    }

    fn answer_sidebar(
        &mut self,
        view: &Entity<SidebarView>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::OpenChange { path, .. } => {
                if let Some(explorer) = self.explorer().cloned() {
                    explorer.update(cx, |explorer, cx| explorer.open_changes(path, window, cx));
                }
            }
            SidebarEvent::SetPinned { name, pinned } => view.update(cx, |view, cx| {
                view.set_pinned(name, *pinned, cx);
            }),
            // There is no history view in this window to narrow to it.
            SidebarEvent::SelectRef { .. } => {}
        }
    }

    /// Reads the active repository's branches and files, then the size of any
    /// branch that is new, which can take seconds.
    fn read_sidebar(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(view)) = (self.state.active_id().cloned(), self.sidebar()) else {
            return;
        };
        let view = view.downgrade();
        self.reading = cx.spawn(async move |_, cx| {
            let path = id.clone();
            let read = cx.background_spawn(async move { read_state(&path) }).await;
            let shown = view.update(cx, |view, cx| {
                view.set_state(read, cx);
                view.needs_churn()
            });
            if !matches!(shown, Ok(true)) {
                return;
            }
            let churn = cx.background_spawn(async move { read_churn(&id) }).await;
            // The repository was closed meanwhile: there is nothing to show it in.
            let _ = view.update(cx, |view, cx| view.set_churn(churn, cx));
        });
    }

    /// Not while one runs: on a loaded machine a read can outlast the interval,
    /// and starting again each time would never finish.
    fn read_sidebar_if_idle(&mut self, cx: &mut Context<Self>) {
        if self.reading.is_ready() {
            self.read_sidebar(cx);
        }
    }

    fn redraw(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        self.strip
            .update(cx, |strip, cx| strip.set_state(state, cx));
        cx.notify();
    }

    fn set_status(&mut self, id: &str, status: Result<TabStatus, String>, cx: &mut Context<Self>) {
        if let Some(tab) = self.state.tabs.iter_mut().find(|tab| tab.id == id) {
            tab.set_status(status);
            self.redraw(cx);
        }
    }
}

/// Looks for each repository's logo once, one repository at a time.
async fn load_logos(window: WeakEntity<RepoWindow>, cx: &mut AsyncApp) {
    let open = window.read_with(cx, |this, _| {
        let mut seen = HashSet::new();
        let tabs = this.state.tabs.iter();
        let tabs = tabs.map(|tab| (tab.logo_key(), tab.id.clone()));
        tabs.filter(|(key, _)| seen.insert(key.clone()))
            .collect::<Vec<_>>()
    });
    for (key, path) in open.unwrap_or_default() {
        let found = cx.background_spawn(async move { read_logo(&path) }).await;
        let Some(logo) = found else {
            continue;
        };
        let shown = window.update(cx, |this, cx| {
            this.strip
                .update(cx, |strip, cx| strip.set_logo(key, logo, cx));
        });
        if shown.is_err() {
            return;
        }
    }
}

/// Reads each repository, a few at a time, and shows the results in order.
/// `false` when `show` says there is nothing left to show them in.
async fn read_each<T: 'static>(
    ids: Vec<String>,
    read: impl Fn(String) -> Task<T>,
    mut show: impl FnMut(&str, T) -> bool,
) -> bool {
    let mut waiting = ids.into_iter();
    let mut running = VecDeque::with_capacity(STATUS_READS_AT_ONCE);
    loop {
        let free = STATUS_READS_AT_ONCE - running.len();
        running.extend(waiting.by_ref().take(free).map(|id| (id.clone(), read(id))));
        let Some((id, task)) = running.pop_front() else {
            return true;
        };
        if !show(&id, task.await) {
            return false;
        }
    }
}

/// Keeps every repository's marks current until the window is gone.
async fn keep_status(window: WeakEntity<RepoWindow>, cx: &mut AsyncApp) {
    loop {
        let open = window.read_with(cx, |this, _| {
            let tabs = this.state.tabs.iter();
            tabs.map(|tab| tab.id.clone()).collect::<Vec<_>>()
        });
        let Ok(open) = open else {
            return;
        };
        let background = cx.background_executor().clone();
        let read = |path: String| background.spawn(async move { TabStatus::read(&path) });
        let show = |id: &str, status| {
            let shown = window.update(cx, |this, cx| this.set_status(id, status, cx));
            shown.is_ok()
        };
        if !read_each(open, read, show).await {
            return;
        }
        let shown = window.update(cx, |this, cx| this.read_sidebar_if_idle(cx));
        if shown.is_err() {
            return;
        }
        cx.background_executor().timer(STATUS_INTERVAL).await;
    }
}

impl Render for RepoWindow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.strip.clone())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .children(self.sidebar().cloned())
                    .child(div().flex_1().min_w_0().children(self.explorer().cloned())),
            )
    }
}

/// Opens the window and returns when it is closed.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(
        target_os = "linux",
        any(feature = "native-window", feature = "native-webview")
    )
))]
pub fn launch_repo_window(paths: &[PathBuf]) -> Result<(), String> {
    use gpui::Focusable;
    use waylode_gpui_views::{explorer, repo_tabs, sidebar};

    let state = open_repositories(paths)?;
    crate::explorer::run_window("Waylode", move |window, cx| {
        explorer::bind_keys(cx);
        repo_tabs::bind_keys(cx);
        sidebar::bind_keys(cx);
        cx.new(|cx| {
            let view = RepoWindow::new(state, window, cx);
            let focus = view.strip.focus_handle(cx);
            window.focus(&focus, cx);
            view
        })
    })
}

/// The default Linux build links no display server.
#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    all(
        target_os = "linux",
        any(feature = "native-window", feature = "native-webview")
    )
)))]
pub fn launch_repo_window(_paths: &[PathBuf]) -> Result<(), String> {
    Err("this build has no window support; build with `--features native-window`".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gpui::TestAppContext;

    fn parse(args: &[&str]) -> Option<Result<Vec<PathBuf>, String>> {
        parse_repo_tabs_args(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn repositories_parse_and_mistakes_are_named() {
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&["--headless-bridge"]), None);
        assert_eq!(
            parse(&["--repo-tabs", "/a", "/b"]),
            Some(Ok(vec!["/a".into(), "/b".into()]))
        );
        for bad in [
            &["--repo-tabs"][..],
            &["--repo-tabs", "/a", "--open"],
            &["/a", "--repo-tabs"],
        ] {
            assert!(matches!(parse(bad), Some(Err(_))), "{bad:?}");
        }
    }

    #[test]
    fn a_missing_repository_is_an_error() {
        assert!(open_repositories(&["/no/such/repository".into()]).is_err());
    }

    /// Reads `count` repositories that each take a second, and answers how many
    /// ran at once, how many started, and what was shown before `stop_after`.
    fn read_slowly(
        cx: &mut TestAppContext,
        count: usize,
        stop_after: usize,
    ) -> (usize, usize, Vec<String>, Option<bool>) {
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let started = Arc::new(AtomicUsize::new(0));
        let shown = Rc::new(RefCell::new(Vec::new()));
        let finished = Rc::new(RefCell::new(None));

        let background = cx.executor();
        let read = {
            let (now, most, started) = (now.clone(), most.clone(), started.clone());
            let background = background.clone();
            move |id: String| {
                let (now, most, started) = (now.clone(), most.clone(), started.clone());
                let timer = background.clone();
                background.spawn(async move {
                    started.fetch_add(1, Ordering::SeqCst);
                    most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    timer.timer(Duration::from_secs(1)).await;
                    now.fetch_sub(1, Ordering::SeqCst);
                    id
                })
            }
        };
        let ids = (0..count).map(|n| n.to_string()).collect();
        let (list, end) = (shown.clone(), finished.clone());
        let task = cx.foreground_executor().spawn(async move {
            let show = |id: &str, read: String| {
                assert_eq!(id, read);
                list.borrow_mut().push(read);
                list.borrow().len() < stop_after
            };
            let all = read_each(ids, read, show).await;
            *end.borrow_mut() = Some(all);
        });
        for _ in 0..=count {
            background.run_until_parked();
            background.advance_clock(Duration::from_secs(1));
        }
        background.run_until_parked();
        drop(task);
        let (list, end) = (shown.borrow().clone(), *finished.borrow());
        (
            most.load(Ordering::SeqCst),
            started.load(Ordering::SeqCst),
            list,
            end,
        )
    }

    #[gpui::test]
    fn repositories_are_read_four_at_a_time_and_shown_in_order(cx: &mut TestAppContext) {
        let (most, started, shown, finished) = read_slowly(cx, 10, usize::MAX);
        assert_eq!(most, 4);
        assert_eq!(started, 10);
        let expected: Vec<String> = (0..10).map(|n| n.to_string()).collect();
        assert_eq!(shown, expected);
        assert_eq!(finished, Some(true));
    }

    #[gpui::test]
    fn no_repositories_is_done_at_once(cx: &mut TestAppContext) {
        let (most, _, shown, finished) = read_slowly(cx, 0, usize::MAX);
        assert_eq!((most, shown.len(), finished), (0, 0, Some(true)));
    }

    #[gpui::test]
    fn reading_stops_when_the_window_is_gone(cx: &mut TestAppContext) {
        let (_, started, shown, finished) = read_slowly(cx, 10, 1);
        assert_eq!((started, shown.len(), finished), (4, 1, Some(false)));
    }
}
