// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The whole surface: one tab for each part.

use gpui::{
    div, prelude::*, px, AnyView, App, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Window,
};
use waylode_gpui_views::kit::drag::keep_focus;
use waylode_gpui_views::kit::widgets::{segment, segments, surface, toolbar};
use waylode_gpui_views::kit::{SurfaceEvent, Theme};

use crate::backend::Host;
use crate::campaigns::{CampaignsView, Tab};
use crate::checkpoints::CheckpointsView;
use crate::cleanup::CleanupView;
use crate::conflict::ConflictsView;
use crate::dashboard::{DashboardView, Open};
use crate::section::Section;
use crate::stack::StackView;
use crate::worktrees::{WorktreeEvent, WorktreesView};

/// Each part is made when its tab is first opened, so none reads before that.
/// It is kept afterwards: work that runs in it goes on, and its state stays.
pub struct WorkView {
    host: Host,
    focus: FocusHandle,
    section: Section,
    pub dashboard: Option<Entity<DashboardView>>,
    pub worktrees: Option<Entity<WorktreesView>>,
    pub conflicts: Option<Entity<ConflictsView>>,
    pub stack: Option<Entity<StackView>>,
    pub campaigns: Option<Entity<CampaignsView>>,
    pub checkpoints: Option<Entity<CheckpointsView>>,
    pub cleanup: Option<Entity<CleanupView>>,
}

impl EventEmitter<SurfaceEvent> for WorkView {}
/// What the host must do for a worktree that moved or went. `OpenProposal` is
/// answered here.
impl EventEmitter<WorktreeEvent> for WorkView {}

impl Focusable for WorkView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl WorkView {
    pub fn new(host: Host, section: Section, window: &mut Window, cx: &mut Context<Self>) -> Self {
        keep_focus(window, cx);
        let mut view = Self {
            host,
            focus: cx.focus_handle(),
            section,
            dashboard: None,
            worktrees: None,
            conflicts: None,
            stack: None,
            campaigns: None,
            checkpoints: None,
            cleanup: None,
        };
        view.make(section, window, cx);
        view
    }

    pub fn section(&self) -> Section {
        self.section
    }

    pub fn open(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.section = section;
        self.make(section, window, cx);
        // The control that was pressed may be on the page that left.
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// A landing was held: shows its proposed resolution.
    pub fn open_proposal(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open(Section::Conflicts, window, cx);
        if let Some(conflicts) = self.conflicts.clone() {
            conflicts.update(cx, |view, cx| view.open_proposal(name, window, cx));
        }
    }

    /// Sends what a part says on, and reads the other parts again after it
    /// changed the repository.
    fn hear<V>(&self, part: &Entity<V>, from: Section, window: &mut Window, cx: &mut Context<Self>)
    where
        V: EventEmitter<SurfaceEvent>,
    {
        cx.subscribe_in(
            part,
            window,
            move |view, _, event: &SurfaceEvent, window, cx| {
                if matches!(event, SurfaceEvent::RepositoryChanged(_)) {
                    view.reload_but(Some(from), window, cx);
                }
                cx.emit(event.clone());
            },
        )
        .detach();
    }

    fn make(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host.clone();
        match section {
            Section::Dashboard if self.dashboard.is_none() => {
                let part = cx.new(|cx| DashboardView::new(host, window, cx));
                self.hear(&part, section, window, cx);
                cx.subscribe_in(&part, window, |view, _, Open(section), window, cx| {
                    view.open(*section, window, cx);
                })
                .detach();
                self.dashboard = Some(part);
            }
            Section::Worktrees if self.worktrees.is_none() => {
                let part = cx.new(|cx| WorktreesView::new(host, window, cx));
                self.hear(&part, section, window, cx);
                cx.subscribe_in(
                    &part,
                    window,
                    |view, _, event: &WorktreeEvent, window, cx| match event {
                        WorktreeEvent::OpenProposal(name) => view.open_proposal(name, window, cx),
                        other => cx.emit(other.clone()),
                    },
                )
                .detach();
                self.worktrees = Some(part);
            }
            Section::Conflicts if self.conflicts.is_none() => {
                let part = cx.new(|cx| ConflictsView::new(host, window, cx));
                self.hear(&part, section, window, cx);
                self.conflicts = Some(part);
            }
            Section::Stack if self.stack.is_none() => {
                let part = cx.new(|cx| StackView::new(host, window, cx));
                self.hear(&part, section, window, cx);
                self.stack = Some(part);
            }
            Section::Campaigns if self.campaigns.is_none() => {
                let part = cx.new(|cx| CampaignsView::new(host, Tab::default(), window, cx));
                self.hear(&part, section, window, cx);
                self.campaigns = Some(part);
            }
            Section::Checkpoints if self.checkpoints.is_none() => {
                let part = cx.new(|cx| CheckpointsView::new(host, window, cx));
                self.hear(&part, section, window, cx);
                self.checkpoints = Some(part);
            }
            Section::Cleanup if self.cleanup.is_none() => {
                let part = cx.new(|cx| CleanupView::new(host, window, cx));
                self.hear(&part, section, window, cx);
                self.cleanup = Some(part);
            }
            _ => {}
        }
    }

    /// Reads every part that is open again. The host calls it when something
    /// outside changed the repository.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_but(None, window, cx);
    }

    /// The cleanup plans stay: they are only built when asked for, and deleting
    /// checks each branch again.
    fn reload_but(&mut self, but: Option<Section>, window: &mut Window, cx: &mut Context<Self>) {
        macro_rules! again {
            ($($section:ident $part:ident),+) => {$(
                if let Some(part) = self.$part.clone().filter(|_| but != Some(Section::$section)) {
                    part.update(cx, |view, cx| view.reload(window, cx));
                }
            )+};
        }
        again!(Dashboard dashboard, Worktrees worktrees, Conflicts conflicts, Stack stack);
        again!(Campaigns campaigns, Checkpoints checkpoints);
    }

    fn current(&self) -> Option<AnyView> {
        match self.section {
            Section::Dashboard => self.dashboard.clone().map(Into::into),
            Section::Worktrees => self.worktrees.clone().map(Into::into),
            Section::Conflicts => self.conflicts.clone().map(Into::into),
            Section::Stack => self.stack.clone().map(Into::into),
            Section::Campaigns => self.campaigns.clone().map(Into::into),
            Section::Checkpoints => self.checkpoints.clone().map(Into::into),
            Section::Cleanup => self.cleanup.clone().map(Into::into),
        }
    }
}

impl Render for WorkView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let tabs = Section::ALL.map(|section| {
            let id = format!("section-{}", section.key());
            segment(id, section.label(), section == self.section, &theme)
                .on_click(cx.listener(move |view, _, window, cx| view.open(section, window, cx)))
        });
        surface("work", "Work", &theme)
            .track_focus(&self.focus)
            .child(
                toolbar(&theme).child(
                    segments("work-sections", "Parts of the work view", &theme).children(tabs),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.))
                    .children(self.current()),
            )
    }
}
