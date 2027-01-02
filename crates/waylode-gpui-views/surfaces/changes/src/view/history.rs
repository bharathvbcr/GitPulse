// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The commit history beside a diff. Ported from `CommitGraphRail.svelte`
//! and `DiffHistoryGraph.svelte`.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    actions, anchored, canvas, deferred, div, point, prelude::*, px, uniform_list, App, Bounds,
    ClickEvent, Context, Div, EventEmitter, FocusHandle, Focusable, PathBuilder, Pixels, Role,
    ScrollStrategy, SharedString, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::format::{date_time, now_seconds, plural, relative_time, short_hash};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO, UI_FONT};
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, empty, failure, icon_button, list_row, loading, notice, tip, Tone,
};
use waylode_gpui_views::kit::{icon, markdown, Icon, Load, Theme};

use crate::backend::{ChangesBackend, GraphQuery};
use crate::model::graph_rows::{next_load_limit, Edge, GraphRows, DEFAULT_MAX_COMMITS};
use crate::model::history_rail::{
    commit_label, compare_label, gutter_layout, lane_x, resolve_row_action, same_commit,
    should_load_more, step_row, Move, RowAction, LINE_WIDTH, MERGE_NODE_RADIUS, NODE_RADIUS,
    ROW_HEIGHT,
};
use crate::model::provenance::{attribution_label, badge};
use crate::wire::{ProvenanceFreshness, VisualCommitRow};

const KEY_CONTEXT: &str = "ChangesHistory";
const CARD_DELAY: Duration = Duration::from_millis(250);
const KEPT_CARDS: usize = 200;

actions!(
    changes_history,
    [RowDown, RowUp, PageDown, PageUp, First, Last, Open, Compare, Leave]
);

pub(super) fn bind_keys(cx: &mut App) {
    waylode_gpui_views::kit::bind(
        cx,
        KEY_CONTEXT,
        vec![
            ("down", Box::new(RowDown)),
            ("up", Box::new(RowUp)),
            ("pagedown", Box::new(PageDown)),
            ("pageup", Box::new(PageUp)),
            ("home", Box::new(First)),
            ("end", Box::new(Last)),
            ("enter", Box::new(Open)),
            ("space", Box::new(Open)),
            ("shift-enter", Box::new(Compare)),
            ("shift-space", Box::new(Compare)),
            ("escape", Box::new(Leave)),
        ],
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryEvent {
    Open(String),
    Compare { base: String, target: String },
    ExitCompare,
    WorkingTree,
    ClearFilters,
}

/// What the card of a commit says. Each part is read on its own, so that one
/// that fails does not take the others with it.
#[derive(Clone, Default)]
struct Card {
    body: Load<String>,
    note: Load<Option<String>>,
    checked: Load<ProvenanceFreshness>,
}

pub struct History {
    backend: Arc<dyn ChangesBackend>,
    repo: String,
    query: Option<String>,
    revision: Option<String>,
    graph: Load<Arc<GraphRows>>,
    asked: usize,
    more: Load<()>,
    turn: Turn,
    more_turn: Turn,
    /// The commit on screen; `None` is the working tree.
    selected: Option<String>,
    compare_base: Option<String>,
    /// Files with changes; `None` when they are not counted.
    uncommitted: Option<usize>,
    cursor: Option<usize>,
    armed: Option<String>,
    width: f32,
    pointer_row: Option<usize>,
    /// The commit whose card is drawn.
    card: Option<String>,
    card_turn: Turn,
    cards: HashMap<String, Card>,
    card_order: VecDeque<String>,
    scroll: UniformListScrollHandle,
    list_focus: FocusHandle,
    focus: FocusHandle,
}

impl EventEmitter<HistoryEvent> for History {}

impl History {
    pub fn new(
        backend: Arc<dyn ChangesBackend>,
        repo: String,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            backend,
            repo,
            query: None,
            revision: None,
            graph: Load::Idle,
            asked: DEFAULT_MAX_COMMITS,
            more: Load::Idle,
            turn: Turn::default(),
            more_turn: Turn::default(),
            selected: None,
            compare_base: None,
            uncommitted: None,
            cursor: None,
            armed: None,
            width: 248.,
            pointer_row: None,
            card: None,
            card_turn: Turn::default(),
            cards: HashMap::new(),
            card_order: VecDeque::new(),
            scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            focus: cx.focus_handle(),
        }
    }

    pub fn is_loaded(&self) -> bool {
        self.graph.value().is_some()
    }

    pub fn set_repository(&mut self, repo: String, cx: &mut Context<Self>) {
        if self.repo == repo {
            return;
        }
        self.repo = repo;
        self.graph = Load::Idle;
        self.more = Load::Idle;
        self.turn.next();
        self.more_turn.next();
        self.card_turn.next();
        self.asked = DEFAULT_MAX_COMMITS;
        self.cards.clear();
        self.card_order.clear();
        (self.cursor, self.armed, self.card, self.pointer_row) = (None, None, None, None);
        cx.notify();
    }

    /// Shows only what the filters of the history view let through.
    pub fn set_filters(
        &mut self,
        query: Option<String>,
        revision: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if (&self.query, &self.revision) != (&query, &revision) {
            (self.query, self.revision) = (query, revision);
            self.cursor = None;
            self.refresh(cx);
        }
    }

    pub fn set_selection(
        &mut self,
        selected: Option<String>,
        compare_base: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if (&self.selected, &self.compare_base) == (&selected, &compare_base) {
            return;
        }
        self.selected = selected;
        self.compare_base = compare_base;
        self.follow();
        cx.notify();
    }

    pub fn set_uncommitted(&mut self, files: Option<usize>, cx: &mut Context<Self>) {
        self.uncommitted = files;
        cx.notify();
    }

    pub fn set_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.width = width;
        cx.notify();
    }

    /// Puts the cursor on the commit that is on screen.
    fn follow(&mut self) {
        let graph = self.graph.value();
        let row = graph
            .zip(self.selected.as_ref())
            .and_then(|(graph, id)| graph.index_of(id));
        if let Some(row) = row {
            self.cursor = Some(row);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    fn read(
        &self,
        max_commits: usize,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<Arc<GraphRows>, String>> {
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let query = GraphQuery {
            max_commits,
            query: self.query.clone(),
            revision: self.revision.clone(),
            known_token: None,
            viewport_rows: None,
        };
        cx.background_spawn(async move {
            let payload = backend.get_commit_graph(&repo, &query)?;
            Ok(Arc::new(GraphRows::new(payload)))
        })
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.graph.start();
        self.more = Load::Idle;
        self.more_turn.next();
        let turn = self.turn.next();
        let read = self.read(self.asked, cx);
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if this.turn.is_current(turn) {
                    let first = this.graph.value().is_none();
                    this.graph.finish(answer);
                    if first {
                        this.follow();
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        let Some(limit) = next_load_limit(self.asked).filter(|_| !self.more.is_loading()) else {
            return;
        };
        self.more.start();
        let turn = self.more_turn.next();
        let read = self.read(limit, cx);
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if !this.more_turn.is_current(turn) {
                    return;
                }
                match answer {
                    Ok(graph) => {
                        this.asked = limit;
                        this.more.finish(Ok(()));
                        this.graph.finish(Ok(graph));
                    }
                    Err(why) => this.more.finish(Err(why)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn rows(&self) -> &[VisualCommitRow] {
        self.graph.value().map_or(&[], |graph| &graph.rows)
    }

    /// The commit a comparison starts from, while it is still in the list.
    fn armed(&self) -> Option<&str> {
        let armed = self.armed.as_deref()?;
        self.rows()
            .iter()
            .any(|row| row.id == armed)
            .then_some(armed)
    }

    fn resolve(&self, row: usize, compare: bool) -> Option<RowAction> {
        let graph = self.graph.value()?;
        let id = &graph.rows.get(row)?.id;
        Some(resolve_row_action(id, self.armed(), compare, |id| {
            graph.index_of(id)
        }))
    }

    fn press(&mut self, row: usize, compare: bool, cx: &mut Context<Self>) {
        let Some(action) = self.resolve(row, compare) else {
            return;
        };
        self.cursor = Some(row);
        self.armed = None;
        match action {
            RowAction::Arm(id) => self.armed = Some(id),
            RowAction::Disarm => {}
            RowAction::Compare { base, target } => cx.emit(HistoryEvent::Compare { base, target }),
            RowAction::Open(id) => cx.emit(HistoryEvent::Open(id)),
        }
        cx.notify();
    }

    fn go(&mut self, by: Move, cx: &mut Context<Self>) {
        let height = f32::from(self.scroll.0.borrow().base_handle.bounds().size.height);
        let page = ((height / ROW_HEIGHT) as usize).saturating_sub(1).max(1);
        let Some(row) = step_row(self.cursor, by, self.rows().len(), page) else {
            return;
        };
        self.cursor = Some(row);
        self.pointer_row = None;
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.show_card(Some(row), cx);
        cx.notify();
    }

    fn leave(&mut self, cx: &mut Context<Self>) {
        if self.armed().is_some() {
            self.armed = None;
            cx.notify();
        } else if self.compare_base.is_some() {
            cx.emit(HistoryEvent::ExitCompare);
        } else {
            cx.propagate();
        }
    }

    /// Draws the card of a row once the pointer or cursor has rested on it.
    fn show_card(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        let id = row.and_then(|row| Some(self.rows().get(row)?.id.clone()));
        if id.is_some() && id == self.card {
            return;
        }
        self.card = None;
        let turn = self.card_turn.next();
        cx.notify();
        let Some(id) = id else { return };
        let wait = cx.background_executor().timer(CARD_DELAY);
        cx.spawn(async move |this, cx| {
            wait.await;
            this.update(cx, |this, cx| {
                if this.card_turn.is_current(turn) {
                    this.card = Some(id.clone());
                    this.read_card(id, cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn read_card(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.cards.contains_key(&id) {
            self.card_order.push_back(id.clone());
            if self.card_order.len() > KEPT_CARDS {
                if let Some(oldest) = self.card_order.pop_front() {
                    self.cards.remove(&oldest);
                }
            }
        }
        let card = self.cards.entry(id.clone()).or_default();
        // What was read stays; what failed is asked again.
        if !matches!(card.body, Load::Ready(_) | Load::Loading { .. }) {
            card.body.start();
            self.read_part(
                id.clone(),
                cx,
                |backend, repo, id| {
                    let bodies = backend.get_commit_bodies(repo, &[id.to_string()])?;
                    let body = bodies.into_iter().find(|body| body.commit_id == id);
                    Ok(body.map(|body| body.body).unwrap_or_default())
                },
                |card| &mut card.body,
            );
        }
        let card = self.cards.entry(id.clone()).or_default();
        if !matches!(card.note, Load::Ready(_) | Load::Loading { .. }) {
            card.note.start();
            self.read_part(
                id.clone(),
                cx,
                |backend, repo, id| {
                    let notes = backend.get_commit_notes(repo, &[id.to_string()])?;
                    Ok(notes
                        .into_iter()
                        .find(|note| note.commit_id == id)
                        .and_then(|note| note.note))
                },
                |card| &mut card.note,
            );
        }
        let card = self.cards.entry(id.clone()).or_default();
        if !matches!(card.checked, Load::Ready(_) | Load::Loading { .. }) {
            card.checked.start();
            self.read_part(
                id,
                cx,
                |backend, repo, id| backend.provenance_freshness(repo, id, None),
                |card| &mut card.checked,
            );
        }
    }

    fn read_part<T: Send + 'static>(
        &self,
        id: String,
        cx: &mut Context<Self>,
        read: fn(&dyn ChangesBackend, &str, &str) -> Result<T, String>,
        part: fn(&mut Card) -> &mut Load<T>,
    ) {
        let (backend, repo, of) = (self.backend.clone(), self.repo.clone(), id.clone());
        let at = repo.clone();
        let read = cx.background_spawn(async move { read(&*backend, &repo, &of) });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if this.repo == at {
                    if let Some(card) = this.cards.get_mut(&id) {
                        part(card).finish(answer);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let theme = Theme::of(window, cx);
        let Some(graph) = self.graph.value().cloned() else {
            return Vec::new();
        };
        let loading = self.more.is_loading() || self.more.error().is_some();
        let more = graph.has_more && next_load_limit(self.asked).is_some();
        if should_load_more(range.end.saturating_sub(1), graph.rows.len(), more, loading) {
            let this = cx.entity();
            window.defer(cx, move |_, cx| {
                this.update(cx, |this, cx| this.load_more(cx))
            });
        }
        let (gutter, _) = gutter_layout(graph.lanes_width(), self.width);
        let now = now_seconds();
        let armed = self.armed().map(str::to_string);
        range
            .filter(|at| *at < graph.rows.len())
            .map(|at| {
                let row = &graph.rows[at];
                let is =
                    |id: &Option<String>| id.as_ref().is_some_and(|id| same_commit(&row.id, id));
                let active = is(&self.selected);
                let is_armed = armed.as_deref() == Some(&row.id);
                let base = is(&self.compare_base) || is_armed;
                let refs = graph.refs_of(&row.id);
                let author = match row.author_name.as_str() {
                    "" => "unknown",
                    name => name,
                };
                let label = format!(
                    "{}, {} by {author}{}{}",
                    commit_label(&row.summary),
                    short_hash(&row.id),
                    if row.is_merge { ", merge commit" } else { "" },
                    if active { ", on screen" } else { "" }
                );
                let group = SharedString::from(format!("history-{at}"));
                let compare = match (&armed, is_armed) {
                    (Some(_), false) => "Compare with the commit picked first",
                    (_, true) => "Cancel the comparison",
                    _ => "Compare from this commit (Shift+click)",
                };
                let arms = armed.is_none() || is_armed;
                let lanes = graph.clone();
                let (selected, head) = (active, graph.head.as_deref() == Some(&row.id));
                let inks = theme;
                list_row(format!("history-row-{at}"), label, active, &theme)
                    .group(group.clone())
                    .relative()
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .pl(px(gutter))
                    .rounded_none()
                    .border_1()
                    .border_color(if self.cursor == Some(at) {
                        theme.accent.opacity(0.4)
                    } else {
                        gpui::transparent_black()
                    })
                    .when(base && !active, |this| this.bg(theme.tint(theme.accent)))
                    .text_color(if active { theme.accent } else { theme.text })
                    .text_size(TEXT_META)
                    .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                        if *over {
                            this.pointer_row = Some(at);
                            this.show_card(Some(at), cx);
                        } else if this.pointer_row == Some(at) {
                            this.pointer_row = None;
                            this.show_card(None, cx);
                        }
                    }))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        window.focus(&this.list_focus, cx);
                        this.press(at, event.modifiers().shift, cx);
                    }))
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, _| {
                                paint_lanes(&lanes, at, bounds, selected, head, &inks, window);
                            },
                        )
                        .absolute()
                        .top(px(-1.))
                        .left(px(-1.))
                        .w(px(gutter))
                        .h(px(ROW_HEIGHT)),
                    )
                    .when(base, |this| this.child(chip("base", Tone::Info, &theme)))
                    .when_some(refs.first(), |this, first| {
                        let more = match refs.len() - 1 {
                            0 => String::new(),
                            more => format!(" +{more}"),
                        };
                        this.child(
                            div()
                                .id(SharedString::from(format!("history-refs-{at}")))
                                .max_w(px(96.))
                                .overflow_hidden()
                                .tooltip(tip(refs.join(", ")))
                                .child(chip(format!("{first}{more}"), Tone::Neutral, &theme)),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(commit_label(&row.summary).to_string())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(TEXT_MICRO)
                            .text_color(theme.muted)
                            .child(relative_time(row.timestamp, now)),
                    )
                    .child(
                        icon_button(
                            format!("history-compare-{at}"),
                            Icon::GitCompareArrows,
                            compare,
                            &theme,
                        )
                        // Shift+Enter on the row does the same.
                        .tab_stop(false)
                        .size(px(18.))
                        .opacity(if armed.is_some() { 1. } else { 0. })
                        .group_hover(group, |style| style.opacity(1.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.press(at, arms, cx);
                        })),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_card(&self, theme: &Theme) -> Option<impl IntoElement> {
        let graph = self.graph.value()?;
        let id = self.card.as_ref()?;
        let at = graph.rows.iter().position(|row| row.id == *id)?;
        let row = &graph.rows[at];
        let card = self.cards.get(id)?;
        let list = self.scroll.0.borrow().base_handle.clone();
        let top = list.bounds().origin.y + list.offset().y + px(at as f32 * ROW_HEIGHT);
        if top < list.bounds().top() - px(1.) || top > list.bounds().bottom() {
            return None;
        }
        let kind = match (row.is_merge, row.is_root) {
            (true, _) => "Merge commit",
            (_, true) => "Root commit",
            _ => "Commit",
        };
        let muted = |text: String| caption(text, theme);
        let missing = graph.missing_parents(row);
        let compare = match self.resolve(at, false) {
            Some(RowAction::Compare { base, target }) => {
                format!("Click to compare {}", compare_label(&base, &target))
            }
            _ => "Click to open · Shift+click to compare".into(),
        };
        let author = match row.author_name.as_str() {
            "" => "Unknown",
            name => name,
        };
        let body = match &card.body {
            Load::Ready(body) if body.trim().is_empty() => muted("No message body.".into()),
            Load::Ready(body) => {
                let (blocks, _) = markdown::parse(body);
                div()
                    .max_h(px(112.))
                    .overflow_hidden()
                    .child(markdown::render(
                        "history-body",
                        &blocks,
                        theme,
                        |_, _, _| (),
                    ))
            }
            Load::Failed { message, .. } => div()
                .text_color(theme.warn)
                .child(format!("Couldn't read the message body. {message}")),
            _ => muted("Reading the commit message…".into()),
        };
        let note = match &card.note {
            Load::Ready(Some(note)) => Some(
                div()
                    .p(px(6.))
                    .rounded(px(6.))
                    .bg(theme.bg)
                    .child(muted("Note".into()))
                    .child(SharedString::from(note.clone())),
            ),
            Load::Failed { message, .. } => Some(
                div()
                    .text_color(theme.warn)
                    .child(format!("Couldn't read the notes. {message}")),
            ),
            _ => None,
        };
        let checked = match &card.checked {
            Load::Ready(checked) => {
                let badge = badge(checked);
                let session = checked.session.as_ref().map(|session| {
                    let actor = match session.actor_kind.trim() {
                        "" => "agent",
                        actor => actor,
                    };
                    muted(format!(
                        "Session ({actor}): {} · {}",
                        session.session_id,
                        attribution_label(session)
                    ))
                });
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(div().flex().child(chip(badge.label, badge.tone, theme)))
                        .child(muted(badge.detail))
                        .children(session),
                )
            }
            Load::Failed { message, .. } => Some(muted(format!(
                "Couldn't read how it was checked. {message}"
            ))),
            _ => None,
        };
        let refs = graph.refs_of(&row.id);
        let card = div()
            .id("history-card")
            .debug_selector(|| "history-card".into())
            .role(Role::Tooltip)
            .aria_label(format!("About {}", short_hash(&row.id)))
            .flex()
            .flex_col()
            .gap(px(6.))
            .w(px(320.))
            .p(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_color(theme.text)
            .text_size(TEXT_META)
            .font_family(UI_FONT)
            .shadow_lg()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .line_clamp(4)
                    .child(SharedString::from(commit_label(&row.summary).to_string())),
            )
            .child(
                div()
                    .font_family(CODE_FONT)
                    .text_size(TEXT_MICRO)
                    .text_color(theme.muted)
                    .child(SharedString::from(row.id.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .child(chip(kind, Tone::Neutral, theme))
                    .children(
                        refs.iter()
                            .take(6)
                            .map(|name| chip(name.clone(), Tone::Neutral, theme)),
                    )
                    .when(refs.len() > 6, |this| {
                        this.child(chip(
                            format!("+{} more", refs.len() - 6),
                            Tone::Neutral,
                            theme,
                        ))
                    }),
            )
            .child(muted(format!(
                "{author}, {} · {} in the loaded history",
                date_time(row.timestamp),
                plural(graph.commits_by_author_of(row), "commit", "commits")
            )))
            .children(graph.merged_by(&row.id).map(|merge| {
                muted(format!(
                    "Merges into {} · {}",
                    short_hash(&merge.id),
                    commit_label(&merge.summary)
                ))
            }))
            .when_some(missing.first(), |this, first| {
                let more = match missing.len() - 1 {
                    0 => "is".to_string(),
                    more => format!("and {more} more are"),
                };
                let hint = if graph.has_more {
                    " · load older history to follow it"
                } else {
                    ""
                };
                this.child(muted(format!(
                    "Parent {} {more} outside the loaded history{hint}",
                    short_hash(first)
                )))
            })
            .child(body)
            .children(note)
            .children(checked)
            .child(muted(compare));
        let place = point(list.bounds().right() + px(6.), (top - px(20.)).max(px(0.)));
        Some(
            deferred(
                anchored()
                    .position(place)
                    .snap_to_window_with_margin(px(8.))
                    .child(card),
            )
            .with_priority(1),
        )
    }

    fn render_working_tree(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.selected.is_none();
        let count = match self.uncommitted {
            Some(0) => Some("clean".to_string()),
            Some(files) => Some(files.to_string()),
            None => None,
        };
        let label = match &count {
            Some(count) => format!("Uncommitted changes, {count}"),
            None => "Uncommitted changes".into(),
        };
        let accent = theme.accent;
        list_row("history-working-tree", label, on, theme)
            .role(Role::Button)
            .focusable()
            .tab_stop(true)
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(move |style| style.border_color(accent))
            .text_size(TEXT_META)
            .child(icon(Icon::Pencil, px(11.), theme.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child("Uncommitted changes"),
            )
            .children(count.map(|count| caption(count, theme)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.armed = None;
                cx.emit(HistoryEvent::WorkingTree);
                cx.notify();
            }))
    }

    fn render_end(&self, graph: &GraphRows, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let line = div().flex_none().px(px(8.)).py(px(4.));
        if let Some(why) = self.more.error() {
            return line.child(failure(
                "history-more-failed",
                "Couldn't load older history",
                why,
                button("history-more-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                theme,
            ));
        }
        if self.more.is_loading() {
            return line.child(loading("history-more", "Loading older history…", theme, cx));
        }
        if !graph.has_more {
            return line.child(caption("Start of the loaded history.", theme));
        }
        if next_load_limit(self.asked).is_none() {
            let text = format!(
                "The newest {} are loaded; older ones are not shown.",
                plural(graph.rows.len(), "commit", "commits")
            );
            return line.child(caption(text, theme));
        }
        div()
    }
}

/// The part of the lanes that falls on one row. Each row paints its own, so
/// the list may scroll them like any other part of it.
fn paint_lanes(
    graph: &GraphRows,
    at: usize,
    bounds: Bounds<Pixels>,
    selected: bool,
    head: bool,
    theme: &Theme,
    window: &mut Window,
) {
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        let y = |row: usize| (row as f32 - at as f32 + 0.5) * ROW_HEIGHT;
        let place = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
        let ink = |color: u32| theme.series(color as usize);
        for (lane, color) in graph.passing(at) {
            let mut line = PathBuilder::stroke(px(LINE_WIDTH));
            line.move_to(place(lane_x(lane), 0.));
            line.line_to(place(lane_x(lane), ROW_HEIGHT));
            if let Ok(line) = line.build() {
                window.paint_path(line, ink(color));
            }
        }
        for edge in graph.edges(at..at + 1) {
            if let Ok(line) = connector(&edge, y, &place).build() {
                window.paint_path(line, ink(edge.color));
            }
        }
        for (lane, color) in graph.stubs(at) {
            for (from, to, share) in [(0.5, 0.74, 0.55), (0.74, 0.9, 0.22)] {
                let mut line = PathBuilder::stroke(px(LINE_WIDTH));
                line.move_to(place(lane_x(lane), from * ROW_HEIGHT));
                line.line_to(place(lane_x(lane), to * ROW_HEIGHT));
                if let Ok(line) = line.build() {
                    window.paint_path(line, ink(color).opacity(share));
                }
            }
        }
        let row = &graph.rows[at];
        let radius = if row.is_merge {
            MERGE_NODE_RADIUS
        } else {
            NODE_RADIUS
        };
        let mut disc = |radius: f32, ink: gpui::Hsla| {
            let corner = place(lane_x(row.lane) - radius, ROW_HEIGHT / 2. - radius);
            let side = px(radius * 2.);
            let area = Bounds::new(corner, gpui::size(side, side));
            window.paint_quad(gpui::fill(area, ink).corner_radii(px(radius)));
        };
        if head {
            disc(radius + 3., theme.text);
            disc(radius + 2., theme.bg);
        } else if selected {
            disc(radius + 3., theme.accent);
            disc(radius + 1.5, theme.bg);
        }
        disc(radius, ink(row.color_index));
        if row.is_merge {
            disc(radius - LINE_WIDTH, theme.bg);
        }
    });
}

/// A line from a commit to its parent: a merge turns at its start, a branch
/// where it joins.
fn connector(
    edge: &Edge,
    y: impl Fn(usize) -> f32,
    place: &impl Fn(f32, f32) -> gpui::Point<Pixels>,
) -> PathBuilder {
    let mut line = PathBuilder::stroke(px(LINE_WIDTH));
    let ((x0, from), (x1, to)) = (edge.from, edge.to);
    let (y0, y1) = (y(from), y(to));
    let radius = (ROW_HEIGHT / 2.)
        .min((x1 - x0).abs() / 2.)
        .min((y1 - y0).abs() / 2.);
    let turn = radius * (x1 - x0).signum();
    line.move_to(place(x0, y0));
    if radius < 0.75 {
        line.line_to(place(x1, y1));
    } else if edge.merge {
        line.line_to(place(x1 - turn, y0));
        line.curve_to(place(x1, y0 + radius), place(x1, y0));
        line.line_to(place(x1, y1));
    } else {
        line.line_to(place(x0, y1 - radius));
        line.curve_to(place(x0 + turn, y1), place(x0, y1));
        line.line_to(place(x1, y1));
    }
    line
}

impl Focusable for History {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        // The list is not drawn before there are commits.
        let empty = self.graph.value().is_none_or(|graph| graph.rows.is_empty());
        if empty { &self.focus } else { &self.list_focus }.clone()
    }
}

impl Render for History {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let graph = self.graph.value().cloned();
        let count = graph.as_ref().map_or(0, |graph| graph.rows.len());
        if count > 0 && self.focus.is_focused(window) {
            cx.defer_in(window, |this, window, cx| {
                window.focus(&this.list_focus, cx);
            });
        }
        let clipped = graph
            .as_ref()
            .is_some_and(|graph| gutter_layout(graph.lanes_width(), self.width).1);
        let armed = self.armed().map(|id| short_hash(id).to_string());
        let filtered = self.query.is_some() || self.revision.is_some();
        let accent = theme.accent;
        let root = div()
            .id("history")
            .debug_selector(|| "history".into())
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(self.render_working_tree(&theme, cx))
            .children(armed.map(|id| {
                div()
                    .id("history-armed")
                    .debug_selector(|| "history-armed".into())
                    .role(Role::Status)
                    .aria_label(format!("Comparing from {id}. Pick the other commit."))
                    .flex()
                    .flex_none()
                    .items_center()
                    .px(px(8.))
                    .bg(theme.tint(theme.accent))
                    .child(div().flex_1().min_w_0().truncate().child(caption(
                        format!("Comparing from {id} — pick the other commit"),
                        &theme,
                    )))
                    .child(
                        icon_button(
                            "history-disarm",
                            Icon::X,
                            "Cancel the comparison (Esc)",
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.armed = None;
                            cx.notify();
                        })),
                    )
            }))
            .when(clipped, |this| {
                this.child(div().px(px(8.)).child(caption(
                    "Some branches are cut off — widen this column or open Graph to see them all.",
                    &theme,
                )))
            })
            .children(self.graph.error().map(|why| {
                failure(
                    "history-failed",
                    "Couldn't load commits",
                    why,
                    button("history-retry", "Try again", Tone::Neutral, &theme)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    &theme,
                )
            }))
            .children(graph.iter().flat_map(|graph| {
                graph.warnings.iter().enumerate().map(|(at, warning)| {
                    notice(
                        format!("history-warning-{at}"),
                        warning.clone(),
                        Tone::Warn,
                        &theme,
                    )
                })
            }));
        let Some(graph) = graph.filter(|_| count > 0) else {
            let failed = self.graph.error().is_some();
            return root
                .when(!failed && self.graph.is_loading(), |this| {
                    this.child(loading("history-loading", "Loading commits", &theme, cx))
                })
                .when(!failed && !self.graph.is_loading(), |this| {
                    if filtered {
                        this.child(empty(
                            "history-none",
                            "No commits match the filters",
                            "Clear the search or the branch filter to see the full history.",
                            &theme,
                        ))
                        .child(
                            div().flex().justify_center().child(
                                button("history-clear", "Clear filters", Tone::Neutral, &theme)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.emit(HistoryEvent::ClearFilters);
                                        this.set_filters(None, None, cx);
                                    })),
                            ),
                        )
                    } else {
                        this.child(empty("history-none", "No commits loaded yet.", "", &theme))
                    }
                })
                .into_any_element();
        };
        let list = uniform_list(
            "history-rows",
            count,
            cx.processor(|this, range, window, cx| this.render_rows(range, window, cx)),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let card = self.render_card(&theme);
        root.child(
            div()
                .id("history-list")
                .debug_selector(|| "history-list".into())
                .key_context(KEY_CONTEXT)
                .track_focus(&self.list_focus)
                .role(Role::ListBox)
                .aria_label(
                    "Commit history — Enter opens a commit, Shift+Enter starts a comparison",
                )
                .on_action(cx.listener(|this, _: &RowDown, _, cx| this.go(Move::Down, cx)))
                .on_action(cx.listener(|this, _: &RowUp, _, cx| this.go(Move::Up, cx)))
                .on_action(cx.listener(|this, _: &PageDown, _, cx| this.go(Move::PageDown, cx)))
                .on_action(cx.listener(|this, _: &PageUp, _, cx| this.go(Move::PageUp, cx)))
                .on_action(cx.listener(|this, _: &First, _, cx| this.go(Move::First, cx)))
                .on_action(cx.listener(|this, _: &Last, _, cx| this.go(Move::Last, cx)))
                .on_action(cx.listener(|this, _: &Leave, _, cx| this.leave(cx)))
                .on_action(cx.listener(|this, _: &Open, _, cx| {
                    if let Some(row) = this.cursor {
                        this.press(row, false, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &Compare, _, cx| {
                    if let Some(row) = this.cursor {
                        this.press(row, true, cx);
                    }
                }))
                .flex_1()
                .min_h_0()
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(move |style| style.border_color(accent))
                .child(list),
        )
        .child(self.render_end(&graph, &theme, cx))
        .children(card)
        .into_any_element()
    }
}
