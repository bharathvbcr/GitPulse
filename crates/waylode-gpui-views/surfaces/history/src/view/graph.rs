// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The commit graph: reading it, choosing in it, and its rows.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    canvas, div, prelude::*, px, uniform_list, AnyElement, App, Bounds, ClickEvent, Context,
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role,
    ScrollEvent, ScrollStrategy, SharedString, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::load::{Load, Turn};
use waylode_gpui_views::kit::theme::{Density, CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, disclosure, empty, failure as failed, loading, row_id, tip, Tone,
};
use waylode_gpui_views::kit::{format, icon, Destination, Icon, MenuEntry, Theme};

use super::canvas::{author_color, branch, Scene};
use super::{
    suspect_chip, Expand, ExtendDown, ExtendUp, FirstCommit, HistoryView, LastCommit, Marks,
    NextCommit, OpenMenu, Options, PageDown, PageUp, PanLeft, PanRight, Pick, PreviousCommit,
    Target,
};
use crate::model::announce::{self, Around};
use crate::model::decorations::{self, RefItem, RefItemKind};
use crate::model::draw::{self, GraphIndex, Hit, HitKind, Metrics};
use crate::model::layout::{self, Layout, WidthMode};
use crate::model::scope::{self, CollapseRuns, RefCap};
use crate::model::words::{self, TimeStyle};
use crate::model::{current, failure, filter, interaction, pull, selection, short};
use crate::wire::{
    CommitGraphPayload, GraphOrder, GraphRequest, LaneLayout, RefDecoration, RefScope,
    SupernodeKind, VisualCommitRow,
};

/// The widest the chips of one row may be before the rest is only counted.
const ROW_REFS: usize = 4;
/// How many branch columns an arrow key passes.
const PAN_LANES: f32 = 3.;

/// A page of the graph with what is asked of it on every frame.
pub(super) struct Page {
    pub rows: Arc<Vec<VisualCommitRow>>,
    labels: Vec<RefDecoration>,
    pub refs: HashMap<String, Vec<RefItem>>,
    pub head: Option<String>,
    pub has_more: bool,
    notices: Vec<String>,
    pub mainline: Option<String>,
    token: Option<String>,
    index: Arc<GraphIndex>,
    /// The row a branch's last line joins, by the commit it leaves.
    pub joins: HashMap<String, usize>,
    pub authors: HashMap<String, usize>,
    /// The width of the lanes, compact and comfortable.
    lanes: [f32; 2],
    asked: GraphRequest,
}

impl Page {
    /// `old` is the page the host says is still right, when it says so.
    fn new(payload: CommitGraphPayload, asked: GraphRequest, old: Option<Old>) -> Self {
        let old = old.filter(|_| payload.window_unchanged);
        let (rows, index) = match old {
            Some(old) => (old.rows, old.index),
            None => {
                let index = Arc::new(GraphIndex::new(&payload.rows));
                (Arc::new(payload.rows), index)
            }
        };
        Self {
            refs: HashMap::new(),
            joins: decorations::close_targets(&rows),
            authors: decorations::commits_by_author(&rows),
            lanes: [&draw::COMPACT, &draw::COMFORTABLE]
                .map(|metrics| draw::measure(metrics, &rows, &index)),
            labels: payload.refs,
            head: payload.head_id,
            has_more: payload.has_more,
            notices: payload
                .warnings
                .into_iter()
                .chain(payload.notices)
                .collect(),
            mainline: payload.mainline_name.filter(|name| !name.trim().is_empty()),
            token: payload.graph_token,
            index,
            rows,
            asked,
        }
    }

    pub fn place(&self, id: &str) -> Option<usize> {
        self.rows.iter().position(|row| row.id == id)
    }

    /// Whether the rows are for the filter and branch of `request`.
    fn answers(&self, request: &GraphRequest) -> bool {
        self.asked.query == request.query && self.asked.revision == request.revision
    }
}

/// What a repeated question may keep.
struct Old {
    rows: Arc<Vec<VisualCommitRow>>,
    index: Arc<GraphIndex>,
}

/// The card with everything about what the pointer or the keyboard is on.
#[derive(Clone, Copy, Debug)]
pub(super) struct Card {
    pub hit: Hit,
    pub at: Point<Pixels>,
}

struct Press {
    from: Point<Pixels>,
    pan: f32,
    panning: bool,
}

pub(super) struct Graph {
    pub load: Load<Page>,
    turn: Turn,
    limit: usize,
    spans: Vec<String>,
    runs: Vec<String>,
    scroll: UniformListScrollHandle,
    pan: f32,
    press: Option<Press>,
    pub card: Option<Card>,
    notices_open: bool,
    /// Where the lanes were last drawn.
    area: Rc<Cell<Bounds<Pixels>>>,
    /// The width of the list, which decides how much the lanes may take.
    width: Rc<Cell<Pixels>>,
}

impl Default for Graph {
    fn default() -> Self {
        Self {
            load: Load::default(),
            turn: Turn::default(),
            limit: scope::DEFAULT_COMMITS,
            spans: Vec::new(),
            runs: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            pan: 0.,
            press: None,
            card: None,
            notices_open: false,
            area: Rc::default(),
            width: Rc::default(),
        }
    }
}

impl Graph {
    /// For another filter: the first page again, with nothing unfolded.
    pub fn restart(&mut self) {
        self.limit = scope::DEFAULT_COMMITS;
        self.pan = 0.;
        self.card = None;
        self.unfold_none();
    }

    pub fn unfold_none(&mut self) {
        self.spans.clear();
        self.runs.clear();
    }
}

fn metrics(theme: &Theme) -> Metrics {
    match theme.density {
        Density::Compact => draw::COMPACT,
        Density::Comfortable => draw::COMFORTABLE,
    }
}

impl HistoryView {
    fn request(&self) -> GraphRequest {
        let some = |list: &[String]| (!list.is_empty()).then(|| list.to_vec());
        let query = filter::normalized(&self.query);
        GraphRequest {
            max_commits: self.graph.limit,
            query: (!query.is_empty()).then_some(query),
            revision: self.branch.clone(),
            ref_scope: Some(self.options.ref_scope),
            known_token: None,
            coarsen_mode: Some(self.coarsen),
            expanded_span_ids: some(&self.graph.spans),
            max_refs: self.options.ref_cap.argument(),
            pinned_refs: None,
            collapse_linear_runs: self.options.collapse.argument(),
            expanded_runs: some(&self.graph.runs),
            graph_order: scope::order_argument(self.options.order),
            lane_layout: scope::lanes_argument(self.options.lanes),
        }
    }

    pub(super) fn load_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asked = self.request();
        let turn = self.graph.turn.next();
        let old = self
            .graph
            .load
            .value()
            .filter(|page| page.asked == asked && page.token.is_some());
        let mut request = asked.clone();
        request.known_token = old.and_then(|page| page.token.clone());
        let old = old.map(|page| Old {
            rows: page.rows.clone(),
            index: page.index.clone(),
        });
        self.graph.load.start();
        cx.notify();
        self.read(
            window,
            cx,
            move |backend, repo| {
                let payload = backend.commit_graph(repo, &request)?;
                if payload.unchanged && old.is_some() {
                    return Ok(None);
                }
                Ok(Some(Page::new(payload, asked, old)))
            },
            move |this, page, window, cx| {
                if this.graph.turn.is_current(turn) {
                    this.take_page(page, window, cx);
                }
            },
        );
    }

    fn take_page(
        &mut self,
        answer: Result<Option<Page>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        let page = match answer {
            Err(problem) => return self.graph.load.finish(Err(problem)),
            Ok(None) => {
                // The same page: put back what `start` set aside.
                if let Load::Loading { last } = std::mem::take(&mut self.graph.load) {
                    self.graph.load = last.map_or(Load::Idle, Load::Ready);
                }
                return;
            }
            Ok(Some(page)) => page,
        };
        let old = self.graph.load.value();
        let another = old.is_none_or(|old| !old.answers(&page.asked));
        let moved = old.is_some_and(|old| old.head.is_some() && old.head != page.head);
        self.graph.card = None;
        self.graph.load.finish(Ok(page));
        self.label_rows(cx);
        let Some(page) = self.graph.load.value() else {
            return;
        };
        self.chosen = selection::prune(&self.chosen, &page.rows);
        let pinned = self.pinned.as_ref().map(|pinned| pinned.commit.as_str());
        let current = current::after_load(self.current.as_deref(), pinned, &page.rows);
        if another {
            let place = current.as_deref().and_then(|id| page.place(id));
            self.graph
                .scroll
                .scroll_to_item(place.unwrap_or(0), ScrollStrategy::Center);
        }
        if current != self.current {
            self.current = current;
            self.read_details(window, cx);
        }
        if moved && self.list == crate::model::lists::HistoryList::Moves {
            self.load_moves(window, cx);
        }
    }

    /// Joins the references of the page with what is known about the tags.
    pub(super) fn label_rows(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = self.graph.load.value_mut() {
            page.refs = decorations::refs_by_commit(&page.labels, &self.tags);
            cx.notify();
        }
    }

    pub(super) fn page(&self) -> Option<&Page> {
        self.graph.load.value()
    }

    pub(super) fn current_row(&self) -> Option<(usize, &VisualCommitRow)> {
        let page = self.page()?;
        let place = page.place(self.current.as_deref()?)?;
        Some((place, &page.rows[place]))
    }

    pub(super) fn reveal_current(&self) {
        if let Some((place, _)) = self.current_row() {
            self.graph
                .scroll
                .scroll_to_item(place, ScrollStrategy::Nearest);
        }
    }

    fn load_older(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.graph.load.is_loading() {
            return;
        }
        if let Some(limit) = scope::next_limit(self.graph.limit) {
            self.graph.limit = limit;
            self.load_graph(window, cx);
        }
    }

    /// Chooses a row, or unfolds it when it stands for several commits.
    fn activate(
        &mut self,
        place: usize,
        keys: selection::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.graph.load.value() else {
            return;
        };
        let Some(row) = page.rows.get(place) else {
            return;
        };
        if let Some(folded) = &row.supernode {
            let span = folded.span_id.clone();
            if !self.graph.spans.contains(&span) {
                self.graph.spans.push(span);
                self.load_graph(window, cx);
            }
            return;
        }
        let id = row.id.clone();
        self.chosen =
            selection::click(&self.chosen, &page.rows, &id, keys, self.current.as_deref());
        self.go_to(id, Duration::ZERO, window, cx);
    }

    fn go_to(&mut self, id: String, wait: Duration, window: &mut Window, cx: &mut Context<Self>) {
        self.pinned = None;
        if self.current.as_deref() != Some(&id) {
            self.current = Some(id);
            self.read_details_after(wait, window, cx);
        }
        cx.notify();
    }

    /// Moves by rows, from the current one.
    fn step(&mut self, by: isize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.graph.load.value() else {
            return;
        };
        if page.rows.is_empty() {
            return;
        }
        let from = self.current.as_deref().and_then(|id| page.place(id));
        let last = page.rows.len() - 1;
        let to = match from {
            Some(from) => from.saturating_add_signed(by).min(last),
            None => 0,
        };
        let id = page.rows[to].id.clone();
        self.chosen = if extend {
            let keys = selection::Modifiers {
                shift: true,
                toggle: false,
            };
            let mut from = self.chosen.clone();
            if from.anchor.is_none() {
                from.anchor = self.current.clone();
            }
            selection::click(&from, &page.rows, &id, keys, self.current.as_deref())
        } else {
            Default::default()
        };
        self.graph
            .scroll
            .scroll_to_item(to, ScrollStrategy::Nearest);
        // A held key passes many commits; only the one it rests on is read.
        self.go_to(id, Duration::from_millis(60), window, cx);
        self.graph.card = self.card_for(to, window, cx);
    }

    /// The card of a row reached by key, beside its commit.
    fn card_for(&self, place: usize, window: &Window, cx: &App) -> Option<Card> {
        let metrics = metrics(&Theme::of(window, cx));
        let area = self.graph.area.get();
        let row = self.page()?.rows.get(place)?;
        let top = self.graph.scroll.0.borrow().base_handle.offset().y;
        let high = px(metrics.row);
        // The list scrolls to the row on the next frame, by no more than needed.
        let y = (px(metrics.row_y(place)) + top).clamp(high / 2., area.size.height - high / 2.);
        let x = px(metrics.lane_x(row.lane) - self.graph.pan).clamp(px(0.), area.size.width);
        Some(Card {
            hit: Hit {
                kind: HitKind::Node,
                row: place,
                joins: None,
            },
            at: area.origin + gpui::point(x, y + high / 2.),
        })
    }

    fn page_rows(&self, window: &Window, cx: &App) -> isize {
        let row = metrics(&Theme::of(window, cx)).row;
        let height = self.graph.area.get().size.height.as_f32();
        ((height / row) as isize - 1).max(1)
    }

    /// What is under a point of the window.
    fn hit(&self, at: Point<Pixels>, window: &Window, cx: &App) -> Option<Hit> {
        let theme = Theme::of(window, cx);
        let page = self.page()?;
        let (x, y) = self.local(at);
        let (_, avatar) = self.lanes(page, &theme, self.graph.width.get());
        draw::hit(&metrics(&theme), &page.rows, &page.index, x, y, avatar)
    }

    /// A point of the window in the whole graph.
    fn local(&self, at: Point<Pixels>) -> (f32, f32) {
        let area = self.graph.area.get();
        let top = self.graph.scroll.0.borrow().base_handle.offset().y;
        let at = at - area.origin;
        (at.x.as_f32() + self.graph.pan, (at.y - top).as_f32())
    }

    fn row_at(&self, at: Point<Pixels>, theme: &Theme) -> Option<usize> {
        let (_, y) = self.local(at);
        let place = (y / metrics(theme).row).floor();
        (place >= 0. && (place as usize) < self.page()?.rows.len()).then_some(place as usize)
    }

    /// How wide the lanes are, and the middle of the author column.
    fn lanes(&self, page: &Page, theme: &Theme, width: Pixels) -> (Layout, Option<f32>) {
        let metrics = metrics(theme);
        let lanes = page.lanes[usize::from(theme.density == Density::Comfortable)];
        let slot = if self.options.avatars {
            metrics.avatar_slot()
        } else {
            0.
        };
        let layout = layout::resolve(lanes, slot, width.as_f32(), self.options.width);
        let middle = self
            .options
            .avatars
            .then(|| (lanes + metrics.avatar_gap / 2. + metrics.avatar).min(layout.content));
        (layout, middle)
    }

    fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.rows_focus, cx);
        self.graph.press = Some(Press {
            from: event.position,
            pan: self.graph.pan,
            panning: false,
        });
        cx.stop_propagation();
    }

    fn hover(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(press) = &mut self.graph.press {
            let pair = |at: Point<Pixels>| (at.x.as_f32(), at.y.as_f32());
            press.panning |= interaction::is_pan(pair(press.from), pair(event.position));
            if press.panning {
                let pan = press.pan - (event.position.x - press.from.x).as_f32();
                self.graph.card = None;
                self.pan_to(pan, window, cx);
            }
            return;
        }
        let hit = self.hit(event.position, window, cx);
        let card = hit.map(|hit| Card {
            hit,
            at: event.position,
        });
        if card.is_some() || self.graph.card.is_some() {
            self.graph.card = card;
            cx.notify();
        }
    }

    fn pan_to(&mut self, pan: f32, window: &Window, cx: &mut Context<Self>) {
        let theme = Theme::of(window, cx);
        if let Some(page) = self.page() {
            let (layout, _) = self.lanes(page, &theme, self.graph.width.get());
            self.graph.pan = layout::clamp_scroll(pan, layout.viewport, layout.content);
            cx.notify();
        }
    }

    fn release(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(press) = self.graph.press.take() else {
            return;
        };
        cx.stop_propagation();
        if press.panning {
            return;
        }
        let place = match self.hit(event.position, window, cx) {
            Some(hit) => Some(hit.row),
            None => self.row_at(event.position, &Theme::of(window, cx)),
        };
        if let Some(place) = place {
            self.activate(place, held(event.modifiers, cx), window, cx);
        }
    }

    fn wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let theme = Theme::of(window, cx);
        let Some(page) = self.page() else {
            return;
        };
        let (layout, _) = self.lanes(page, &theme, self.graph.width.get());
        let delta = event.delta.pixel_delta(px(metrics(&theme).row));
        let by = interaction::wheel_pan(
            -delta.x.as_f32(),
            -delta.y.as_f32(),
            event.modifiers.shift,
            event.modifiers.control,
            layout.scrolls,
        );
        self.graph.card = None;
        if let Some(by) = by {
            self.pan_to(self.graph.pan + by, window, cx);
            cx.stop_propagation();
        }
    }

    /// The commit a row's actions work on, and the others chosen with it.
    fn row_target(&self, place: usize) -> Option<Target> {
        let page = self.page()?;
        let row = page
            .rows
            .get(place)
            .filter(|row| selection::is_selectable(row))?;
        let batch = if self.chosen.ids.len() > 1 && self.chosen.ids.contains(&row.id) {
            selection::replay_order(&page.rows, &self.chosen.ids)
        } else {
            Vec::new()
        };
        Some(Target {
            id: row.id.clone(),
            summary: row.summary.clone(),
            author: row.author_name.clone(),
            label: None,
            batch,
        })
    }

    fn open_row_menu(
        &mut self,
        place: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = self.row_target(place) {
            self.open_commit_menu(target, true, at, window, cx);
        }
    }

    fn open_current_menu(&mut self, _: &OpenMenu, window: &mut Window, cx: &mut Context<Self>) {
        let Some((place, _)) = self.current_row() else {
            return;
        };
        let metrics = metrics(&Theme::of(window, cx));
        let area = self.graph.area.get();
        let top = self.graph.scroll.0.borrow().base_handle.offset().y;
        let y = (px(metrics.row_y(place)) + top).clamp(px(0.), area.size.height);
        let at = area.origin + gpui::point(area.size.width, y);
        self.open_row_menu(place, at, window, cx);
    }

    pub(super) fn open_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.options;
        let row = |label: &'static str, next: Options| {
            MenuEntry::new(label, Pick::Options(next)).checked(next == now)
        };
        let width = |width| Options { width, ..now };
        let order = |order| Options { order, ..now };
        let cap = |ref_cap| Options { ref_cap, ..now };
        let collapse = |collapse| Options { collapse, ..now };
        let on_off = |label: &'static str, on: bool, next: Options| {
            MenuEntry::new(label, Pick::Options(next)).checked(on)
        };
        let absolute = now.time == TimeStyle::Absolute;
        let all = now.ref_scope == RefScope::All;
        let beside = now.lanes == LaneLayout::HeadBesideMain;
        let rows = vec![
            row("Graph width: balanced", width(WidthMode::Balanced)),
            row("Graph width: wide", width(WidthMode::Wide)),
            row("Graph width: full", width(WidthMode::Full)),
            on_off(
                "Author initials in the graph",
                now.avatars,
                Options {
                    avatars: !now.avatars,
                    ..now
                },
            )
            .apart(),
            on_off(
                "Dates instead of ages",
                absolute,
                Options {
                    time: if absolute {
                        TimeStyle::Relative
                    } else {
                        TimeStyle::Absolute
                    },
                    ..now
                },
            ),
            row("Order: branches together", order(GraphOrder::Topo)).apart(),
            row("Order: main line first", order(GraphOrder::MainlineFirst)),
            row("Order: by date", order(GraphOrder::Date)),
            on_off(
                "Current branch beside the main line",
                beside,
                Options {
                    lanes: if beside {
                        LaneLayout::Compact
                    } else {
                        LaneLayout::HeadBesideMain
                    },
                    ..now
                },
            ),
            row("Linear runs: fold when long", collapse(CollapseRuns::Auto)).apart(),
            row("Linear runs: always fold", collapse(CollapseRuns::On)),
            row("Linear runs: never fold", collapse(CollapseRuns::Off)),
            on_off(
                "References outside branches, remotes and tags",
                all,
                Options {
                    ref_scope: if all { RefScope::Named } else { RefScope::All },
                    ..now
                },
            )
            .apart(),
            row("Branch labels: automatic limit", cap(RefCap::Auto)),
            row("Branch labels: up to 32", cap(RefCap::Few)),
            row("Branch labels: up to 64", cap(RefCap::Some)),
            row("Branch labels: all", cap(RefCap::Unlimited)),
        ];
        let at = window.mouse_position();
        self.open_menu("Graph options", rows, at, window, cx);
    }

    fn render_notices(
        &self,
        page: &Page,
        layout: &Layout,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lane = metrics(theme).lane;
        let clipped = layout::clip_notice(layout.clipped, lane);
        let notices: Vec<&str> = page
            .notices
            .iter()
            .map(String::as_str)
            .chain(clipped.as_deref())
            .collect();
        let lead = *notices.first()?;
        let many = notices.len() > 1;
        let open = many && self.graph.notices_open;
        let capped = self.options.ref_cap != RefCap::Unlimited
            && notices
                .iter()
                .any(|said| said.contains("ref cap") || said.contains("capped to"));
        let said = if open {
            "Not drawn in this graph:"
        } else {
            lead
        };
        let line = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(icon(Icon::EyeOff, px(11.), theme.muted))
            .when(many, |this| {
                let name = if open {
                    "Collapse notices"
                } else {
                    "Expand notices"
                };
                this.child(
                    disclosure("graph-notices-open", name, open, theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.graph.notices_open = !this.graph.notices_open;
                            cx.notify();
                        },
                    )),
                )
            })
            .child(
                div()
                    .id("graph-notices-lead")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip(tip(notices.join("\n\n")))
                    .child(said.to_string()),
            )
            .when(many && !open, |this| {
                this.child(format!("+{} more", notices.len() - 1))
            })
            .when(capped, |this| {
                this.child(
                    button(
                        "graph-all-branches",
                        "Show all branches",
                        Tone::Neutral,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let options = Options {
                            ref_cap: RefCap::Unlimited,
                            ..this.options
                        };
                        this.set_options(options, window, cx);
                    })),
                )
            })
            .child(
                button("graph-settings", "Settings", Tone::Neutral, theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.emit_go(Destination::Settings { section: None }, cx);
                    },
                )),
            );
        Some(
            div()
                .id("graph-notices")
                .debug_selector(|| "graph-notices".into())
                .role(Role::Status)
                .aria_label(notices.join(" "))
                .flex_none()
                .px(px(10.))
                .py(px(3.))
                .text_size(TEXT_META)
                .text_color(theme.muted)
                .child(line)
                .when(open, |this| {
                    this.children(
                        notices
                            .iter()
                            .map(|said| div().pl(px(26.)).child(said.to_string())),
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn render_graph(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let problem = self.graph.load.error().map(str::to_string);
        let reading = self.graph.load.is_loading();
        let retry = |cx: &mut Context<Self>| {
            button("graph-retry", "Try again", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, window, cx| this.load_graph(window, cx)))
        };
        let Some(page) = self.graph.load.value() else {
            return match problem {
                Some(problem) => div()
                    .p(px(12.))
                    .child(failed(
                        "graph-failed",
                        "Couldn't load commits",
                        failure::one_line(&problem, failure::DETAIL_MAX),
                        retry(cx),
                        theme,
                    ))
                    .into_any_element(),
                None => loading("graph-loading", "Loading commits", theme, cx).into_any_element(),
            };
        };
        let request = self.request();
        let another = !page.answers(&request);
        let filtered = page.asked.query.is_some() || page.asked.revision.is_some();
        if self.graph.width.get() == px(0.) {
            self.graph.width.set(window.viewport_size().width);
        }
        let width = self.graph.width.get();
        let (layout, _) = self.lanes(page, theme, width);
        let count = page.rows.len();
        let notices = self.render_notices(page, &layout, theme, cx);
        let body = if count == 0 {
            if filtered {
                empty(
                    "graph-empty",
                    "No commits match the filters",
                    "Clear the search or the branch filter to see the full history.",
                    theme,
                )
                .child(
                    button("graph-clear", "Clear filters", Tone::Neutral, theme).on_click(
                        cx.listener(|this, _, window, cx| this.clear_filters(window, cx)),
                    ),
                )
                .into_any_element()
            } else {
                empty(
                    "graph-empty",
                    "No commits yet",
                    "This repository has no commits. Make one and it shows up here.",
                    theme,
                )
                .into_any_element()
            }
        } else {
            self.render_rows(count, &layout, theme, window, cx)
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(notices)
            .when_some(problem, |this, problem| {
                let what = if another {
                    "Showing the previous filter's results — the new filter failed to load"
                } else {
                    "Couldn't load commits"
                };
                this.child(div().px(px(10.)).py(px(4.)).child(failed(
                    "graph-failed",
                    what,
                    failure::one_line(&problem, failure::DETAIL_MAX),
                    retry(cx),
                    theme,
                )))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .when(another, |this| this.opacity(0.6))
                    .child(body),
            )
            .children(self.render_older(reading, theme, cx))
            .into_any_element()
    }

    fn render_older(
        &self,
        reading: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let page = self.page().filter(|page| !page.rows.is_empty())?;
        let shown = page
            .rows
            .iter()
            .map(|row| {
                let folded = row.supernode.as_ref().map(|folded| folded.commit_count);
                let run = row.collapsed_run.as_ref().map_or(0, |run| run.count);
                folded.unwrap_or(1) + run
            })
            .sum::<usize>();
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .py(px(3.))
            .border_t_1()
            .border_color(theme.border)
            .when(self.chosen.ids.len() > 1, |this| {
                this.child(
                    div()
                        .id("graph-chosen")
                        .debug_selector(|| "graph-chosen".into())
                        .role(Role::Status)
                        .child(caption(
                            format!("{} commits selected", self.chosen.ids.len()),
                            theme,
                        )),
                )
            })
            .child(div().flex_1());
        let bar = if !page.has_more {
            bar.child(caption("All loaded history shown", theme))
        } else if reading {
            let older = self.graph.limit > page.asked.max_commits;
            let said = if older {
                "Loading older history…"
            } else {
                "Loading commits…"
            };
            bar.child(caption(said, theme))
        } else if scope::next_limit(self.graph.limit).is_none() {
            bar.child(caption(
                format!(
                    "The newest {} commits are shown, the most this view loads.",
                    format::grouped(shown as u64)
                ),
                theme,
            ))
        } else {
            bar.child(
                button(
                    "graph-older",
                    format!(
                        "Load older history ({} commits)",
                        format::grouped(shown as u64)
                    ),
                    Tone::Neutral,
                    theme,
                )
                .on_click(cx.listener(|this, _, window, cx| this.load_older(window, cx))),
            )
        };
        Some(bar.into_any_element())
    }

    fn render_rows(
        &self,
        count: usize,
        layout: &Layout,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(page) = self.page() else {
            return div().into_any_element();
        };
        let (_, avatar) = self.lanes(page, theme, self.graph.width.get());
        let place = |id: &str| page.place(id);
        let scene = Scene {
            rows: page.rows.clone(),
            index: page.index.clone(),
            metrics: metrics(theme),
            layout: *layout,
            avatar,
            pan: layout::clamp_scroll(self.graph.pan, layout.viewport, layout.content),
            current: self.current.as_deref().and_then(place),
            chosen: if self.chosen.ids.len() > 1 {
                self.chosen.ids.iter().filter_map(|id| place(id)).collect()
            } else {
                HashSet::new()
            },
            hovered: self.graph.card.map(|card| card.hit.row),
            head: page.head.as_deref().and_then(place),
            scroll: self.graph.scroll.clone(),
            theme: *theme,
        };
        let lanes_wide = layout.viewport;
        let rows = uniform_list(
            "commit-rows",
            count,
            cx.processor(move |this, shown: Range<usize>, window, cx| {
                this.draw_rows(shown, lanes_wide, window, cx)
            }),
        )
        .track_scroll(&self.graph.scroll)
        .size_full();
        let area = self.graph.area.clone();
        let wide = self.graph.width.clone();
        let view = cx.entity_id();
        let measure = canvas(
            move |bounds: Bounds<Pixels>, _, cx: &mut App| {
                area.set(Bounds::new(
                    bounds.origin,
                    gpui::size(px(lanes_wide), bounds.size.height),
                ));
                if wide.replace(bounds.size.width) != bounds.size.width {
                    cx.defer(move |cx| cx.notify(view));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        let lanes = div()
            .id("commit-lanes")
            .debug_selector(|| "commit-lanes".into())
            .absolute()
            .top_0()
            .left_0()
            .h_full()
            .w(px(lanes_wide))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    let hit = this.hit(event.position, window, cx).map(|hit| hit.row);
                    let theme = Theme::of(window, cx);
                    if let Some(place) = hit.or_else(|| this.row_at(event.position, &theme)) {
                        this.open_row_menu(place, event.position, window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_move(cx.listener(Self::hover))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.graph.press = None),
            )
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if !over && this.graph.card.take().is_some() {
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(Self::wheel))
            .child(scene.element());
        let focused = self.rows_focus.is_focused(window);
        div()
            .id("commits")
            .debug_selector(|| "commits".into())
            .key_context(super::LIST)
            .track_focus(&self.rows_focus)
            .role(Role::ListBox)
            .aria_label("Commits")
            .border_1()
            .border_color(if focused {
                theme.accent
            } else {
                gpui::transparent_black()
            })
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &NextCommit, window, cx| {
                this.step(1, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousCommit, window, cx| {
                this.step(-1, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FirstCommit, window, cx| {
                this.step(isize::MIN, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &LastCommit, window, cx| {
                this.step(isize::MAX, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PanLeft, window, cx| {
                let by = PAN_LANES * metrics(&Theme::of(window, cx)).lane;
                this.pan_to(this.graph.pan - by, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PanRight, window, cx| {
                let by = PAN_LANES * metrics(&Theme::of(window, cx)).lane;
                this.pan_to(this.graph.pan + by, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PageDown, window, cx| {
                let rows = this.page_rows(window, cx);
                this.step(rows, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PageUp, window, cx| {
                let rows = this.page_rows(window, cx);
                this.step(-rows, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendDown, window, cx| {
                this.step(1, true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendUp, window, cx| {
                this.step(-1, true, window, cx);
            }))
            .on_action(cx.listener(Self::open_current_menu))
            .on_action(cx.listener(|this, _: &Expand, window, cx| {
                let current = this.current_row().map(|(place, row)| {
                    (place, row.supernode.is_some(), row.collapsed_run.is_some())
                });
                match current {
                    Some((place, true, _)) => {
                        this.activate(place, selection::Modifiers::default(), window, cx);
                    }
                    Some((place, _, true)) => this.unfold_run(place, window, cx),
                    _ => {}
                }
            }))
            .child(measure)
            .child(rows)
            .child(lanes)
            .into_any_element()
    }

    fn unfold_run(&mut self, place: usize, window: &mut Window, cx: &mut Context<Self>) {
        let run = self
            .page()
            .and_then(|page| page.rows.get(place)?.collapsed_run.as_ref())
            .map(|run| run.start_id.clone());
        if let Some(run) = run.filter(|run| !self.graph.runs.contains(run)) {
            self.graph.runs.push(run);
            self.load_graph(window, cx);
        }
    }

    fn draw_rows(
        &mut self,
        shown: Range<usize>,
        lanes: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = Theme::of(window, cx);
        let now = format::now_seconds();
        let marks = self.suspects.marks.clone();
        let Some(page) = self.graph.load.value() else {
            return Vec::new();
        };
        let drawing = Drawing {
            page,
            theme,
            lanes,
            now,
            time: self.options.time,
            marks: &marks,
            metrics: metrics(&theme),
        };
        shown
            .filter_map(|place| {
                let row = page.rows.get(place)?;
                let current = self.current.as_deref() == Some(&row.id);
                let chosen = self.chosen.ids.len() > 1 && self.chosen.ids.contains(&row.id);
                let pr = pull::find(self.pulls.as_ref(), &row.id, &row.summary);
                let line = pr.map(|pr| pr.line());
                Some(drawing.row(place, row, current, chosen, line.as_deref(), cx))
            })
            .collect()
    }
}

fn held(keys: Modifiers, cx: &App) -> selection::Modifiers {
    selection::Modifiers {
        shift: keys.shift,
        toggle: keys.secondary(cx),
    }
}

struct Drawing<'a> {
    page: &'a Page,
    theme: Theme,
    lanes: f32,
    now: i64,
    time: TimeStyle,
    marks: &'a Marks,
    metrics: Metrics,
}

impl Drawing<'_> {
    fn row(
        &self,
        place: usize,
        row: &VisualCommitRow,
        current: bool,
        chosen: bool,
        pull_request: Option<&str>,
        cx: &mut Context<HistoryView>,
    ) -> AnyElement {
        let theme = &self.theme;
        let when = self.time.text(row.timestamp, self.now);
        let joins = self.page.joins.get(&row.id).map(|at| &self.page.rows[*at]);
        let said = announce::announce(
            row,
            &when,
            Around {
                mainline: self.page.mainline.as_deref(),
                joins,
                has_more: self.page.has_more,
                author_commits: decorations::author_count(
                    &self.page.authors,
                    &row.author_name,
                    &row.author_email,
                ),
                pull_request,
            },
        );
        let over = theme.hover;
        let who = format!(
            "{}{}",
            if row.author_name.is_empty() {
                "Unknown"
            } else {
                &row.author_name
            },
            if row.author_email.is_empty() {
                String::new()
            } else {
                format!(" <{}>", row.author_email)
            }
        );
        let id = row_id("commit", place);
        div()
            .id(id.clone())
            .debug_selector(move || id.to_string())
            .role(Role::ListBoxOption)
            .aria_label(said)
            .aria_selected(current || chosen)
            .aria_position_in_set(place + 1)
            .aria_size_of_set(self.page.rows.len())
            .when(current, |this| this.aria_active_descendant())
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .h(px(self.metrics.row))
            .pl(px(self.lanes + 4.))
            .pr(px(10.))
            .overflow_hidden()
            .cursor_pointer()
            .when(current, |this| this.bg(theme.selection))
            .when(chosen && !current, |this| {
                this.bg(theme.selection.opacity(0.6))
            })
            .when(!current && !chosen, |this| {
                this.hover(move |style| style.bg(over))
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.rows_focus, cx);
                this.activate(place, held(event.modifiers(), cx), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_row_menu(place, event.position, window, cx);
                }),
            )
            .child(self.hash(place, row, cx))
            .child(self.words(place, row, joins, cx))
            .child(
                div()
                    .flex_none()
                    .w(px(120.))
                    .truncate()
                    .text_size(TEXT_META)
                    .text_color(theme.muted)
                    .child(row.author_name.clone()),
            )
            .child(
                div()
                    .id(row_id("commit-when", place))
                    .flex_none()
                    .w(px(78.))
                    .truncate()
                    .text_size(TEXT_META)
                    .text_color(theme.muted)
                    .tooltip(tip(self.time.title(row.timestamp, self.now)))
                    .child(when),
            )
            .child(avatar(row_id("commit-author", place), row, who))
            .into_any_element()
    }

    fn hash(
        &self,
        place: usize,
        row: &VisualCommitRow,
        cx: &mut Context<HistoryView>,
    ) -> AnyElement {
        let theme = &self.theme;
        let cell = div().flex_none().w(px(58.));
        if let Some(folded) = &row.supernode {
            return cell
                .child(
                    div()
                        .id(row_id("commit-folded", place))
                        .tooltip(tip(format!(
                            "Expand {} collapsed commits",
                            folded.commit_count
                        )))
                        .child(chip(
                            format!("+{}", folded.commit_count),
                            Tone::Primary,
                            theme,
                        )),
                )
                .into_any_element();
        }
        let id = row_id("commit-hash", place);
        let full = row.id.clone();
        let over = theme.hover;
        // Not a Tab stop: the menu of the row copies the hash by keyboard.
        cell.child(
            div()
                .id(id.clone())
                .debug_selector(move || id.to_string())
                .role(Role::Button)
                .aria_label(format!("Copy full SHA {}", row.id))
                .px(px(2.))
                .rounded(px(3.))
                .font_family(CODE_FONT)
                .text_size(TEXT_META)
                .text_color(theme.muted)
                .hover(move |style| style.bg(over))
                .tooltip(tip(format!("Click to copy full SHA ({})", row.id)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.copy_hash(&full, cx);
                }))
                .child(short(&row.id, 7).to_string()),
        )
        .into_any_element()
    }

    fn words(
        &self,
        place: usize,
        row: &VisualCommitRow,
        joins: Option<&VisualCommitRow>,
        cx: &mut Context<HistoryView>,
    ) -> AnyElement {
        let theme = &self.theme;
        let refs = self.page.refs.get(&row.id).map_or(&[][..], Vec::as_slice);
        let shown = refs.len().min(ROW_REFS);
        let hidden = &refs[shown..];
        let folded = row.supernode.as_ref().map(|folded| {
            let word = match folded.kind {
                SupernodeKind::MergedSideBranch => "collapsed branch",
                SupernodeKind::LinearRun => "collapsed run",
            };
            div()
                .id(row_id("commit-span", place))
                .tooltip(tip(format!(
                    "Click to expand {} commits ({}..{})",
                    folded.commit_count,
                    short(&folded.head_commit_id, 7),
                    short(&folded.tail_commit_id, 7)
                )))
                .child(chip(word, Tone::Primary, theme))
        });
        let run = row.collapsed_run.as_ref().map(|run| {
            button(
                row_id("commit-run", place),
                format!("+{} linear", run.count),
                Tone::Info,
                theme,
            )
            .tab_stop(false)
            .h(px(18.))
            .text_size(TEXT_MICRO)
            .tooltip(tip(format!(
                "Expand {} collapsed linear commits ({}..{})",
                run.count,
                short(&run.start_id, 7),
                short(&run.end_id, 7)
            )))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.unfold_run(place, window, cx);
            }))
        });
        let summary = if row.summary.is_empty() {
            "No commit message".to_string()
        } else {
            row.summary.clone()
        };
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(5.))
            .children(folded)
            .children(words::conventional(&row.summary).map(|(kind, tone)| chip(kind, tone, theme)))
            .children(
                self.marks
                    .get(&row.id)
                    .map(|mark| suspect_chip(mark, theme)),
            )
            .when(row.is_merge, |this| {
                this.child(chip("merge", Tone::Primary, theme))
            })
            .children(
                refs[..shown]
                    .iter()
                    .enumerate()
                    .map(|(at, item)| label(place, at, item, row.color_index, theme)),
            )
            .when(!hidden.is_empty(), |this| {
                let names: Vec<String> = hidden.iter().map(full_name).collect();
                this.child(
                    div()
                        .id(row_id("commit-refs-hidden", place))
                        .tooltip(tip(names.join("\n")))
                        .child(chip(format!("+{}", hidden.len()), Tone::Neutral, theme)),
                )
            })
            .children(run)
            .child(
                div()
                    .id(row_id("commit-summary", place))
                    .min_w_0()
                    .truncate()
                    .tooltip(tip(summary.clone()))
                    .child(summary),
            )
            .children(joins.map(|target| {
                let summary = if target.summary.is_empty() {
                    "no commit message"
                } else {
                    &target.summary
                };
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(TEXT_MICRO)
                    .text_color(theme.muted)
                    .child(format!("Merges into {} — {summary}", short(&target.id, 7)))
            }))
            .into_any_element()
    }
}

fn full_name(item: &RefItem) -> String {
    match item.kind {
        RefItemKind::Other => format!("refs/{}", item.name),
        _ => item.name.clone(),
    }
}

/// The initials of an author on their colour.
pub(super) fn avatar(
    id: SharedString,
    row: &VisualCommitRow,
    who: String,
) -> gpui::Stateful<gpui::Div> {
    disc(id, &row.author_name, &row.author_email).tooltip(tip(who))
}

pub(super) fn disc(id: SharedString, name: &str, email: &str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(16.))
        .rounded_full()
        .bg(author_color(name, email))
        .text_color(gpui::white())
        .text_size(px(8.))
        .child(crate::model::author::identity(name, email).initials)
}

/// The icon, tone and words of a reference.
pub(super) fn label_parts(item: &RefItem) -> (Icon, Tone, String, String) {
    let name = item.name.clone();
    match item.kind {
        RefItemKind::Head => (Icon::Compass, Tone::Primary, "HEAD".into(), "HEAD".into()),
        RefItemKind::CurrentBranch | RefItemKind::LocalBranch => {
            (Icon::GitBranch, Tone::Neutral, name.clone(), name)
        }
        RefItemKind::RemoteBranch => (Icon::Cloud, Tone::Info, name.clone(), name),
        RefItemKind::Tag => {
            let title = match (&item.compared_to, item.ahead_of_base) {
                (Some(base), Some(ahead)) if ahead > 0 => {
                    format!("Tag {name} — {ahead} commits not in {base}")
                }
                (Some(base), _) => format!("Tag {name} — every commit is already in {base}"),
                (None, _) => format!("Tag {name}"),
            };
            (Icon::Tag, Tone::Warn, name, title)
        }
        RefItemKind::Other => (
            Icon::Hash,
            Tone::Neutral,
            scope::short_ref_label(&name, scope::REF_LABEL_MAX),
            format!("refs/{name} — outside branches, remotes and tags"),
        ),
    }
}

/// How many commits a tag has that its base does not.
pub(super) fn ahead(item: &RefItem) -> Option<String> {
    item.compared_to.as_ref()?;
    item.ahead_of_base
        .filter(|ahead| *ahead > 0)
        .map(|ahead| format!("+{ahead}"))
}

fn label(place: usize, at: usize, item: &RefItem, lane: u32, theme: &Theme) -> AnyElement {
    let (shape, tone, text, title) = label_parts(item);
    let ink = if item.kind == RefItemKind::CurrentBranch {
        branch(lane, theme)
    } else {
        tone.ink(theme)
    };
    let id = SharedString::from(format!("ref-{place}-{at}"));
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .tooltip(tip(title))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(3.))
        .h(px(17.))
        .max_w(px(180.))
        .px(px(6.))
        .rounded_full()
        .bg(theme.tint(ink))
        .text_color(ink)
        .text_size(TEXT_MICRO)
        .when(item.kind == RefItemKind::CurrentBranch, |this| {
            this.border_1().border_color(ink)
        })
        .child(icon(shape, px(10.), ink))
        .child(div().min_w_0().truncate().child(text))
        .children(ahead(item))
        .into_any_element()
}
