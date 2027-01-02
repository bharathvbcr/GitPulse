// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A Markdown file as it reads: its text, its outline and what links to it.

use gpui::{
    div, list, prelude::*, px, AnyElement, App, ClipboardItem, Context, Entity, EventEmitter,
    FocusHandle, Focusable, ListAlignment, ListOffset, ListState, Role, Window,
};
use waylode_gpui_views::kit::format::bytes;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::markdown::{self, Block};
use waylode_gpui_views::kit::widgets::{
    button, caption, fact, icon_button, link, notice, toggle_chip, toolbar, Tone,
};
use waylode_gpui_views::kit::{Icon, Load, Theme};

use super::actions::Host;
use super::ask;
use super::find::{FindBar, FindEvent};
use super::keys::{ViewKey, ViewerEvent};
use super::pressable;
use crate::model::line_search::{step_match, LineMatch, SearchResult};
use crate::model::markdown::{
    blocks_with, document_stats, outline, resolve_link, slug, split_frontmatter, DocumentStats,
    LinkAction, OutlineEntry,
};
use crate::wire::Backlink;

pub struct NoteView {
    host: Host,
    path: String,
    text: String,
    blocks: Vec<Block>,
    frontmatter: Vec<(String, String)>,
    outline: Vec<OutlineEntry>,
    stats: DocumentStats,
    backlinks: Load<Vec<Backlink>>,
    show_outline: bool,
    /// A heading to go to once the text is laid out.
    wanted: Option<String>,
    find: Option<Entity<FindBar>>,
    found: Vec<usize>,
    current: usize,
    turn: Turn,
    list: ListState,
    focus: FocusHandle,
}

impl EventEmitter<ViewerEvent> for NoteView {}

impl Focusable for NoteView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl NoteView {
    pub fn new(host: Host, path: String, text: String, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            host,
            path,
            text: String::new(),
            blocks: Vec::new(),
            frontmatter: Vec::new(),
            outline: Vec::new(),
            stats: DocumentStats::default(),
            backlinks: Load::Idle,
            show_outline: true,
            wanted: None,
            find: None,
            found: Vec::new(),
            current: 0,
            turn: Turn::default(),
            list: ListState::new(0, ListAlignment::Top, px(600.)),
            focus: cx.focus_handle().tab_stop(true),
        };
        this.set_text(text, cx);
        this.read_backlinks(cx);
        this
    }

    pub fn outline(&self) -> &[OutlineEntry] {
        &self.outline
    }

    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.text = text.clone();
        ask(
            cx,
            move || {
                let (fields, rest) = split_frontmatter(&text);
                let (blocks, _) = markdown::parse(rest);
                (fields, outline(&blocks), blocks, document_stats(&text))
            },
            move |this, (fields, outline, blocks, stats), cx| {
                if !this.turn.is_current(turn) {
                    return;
                }
                let top = this.list.logical_scroll_top();
                this.frontmatter = fields;
                this.outline = outline;
                this.stats = stats;
                this.blocks = blocks;
                // One more for the links to this page.
                this.list.reset(this.blocks.len() + 1);
                this.list.scroll_to(top);
                if let Some(wanted) = this.wanted.take() {
                    this.go_to_heading(&wanted, cx);
                }
                this.search(cx);
                cx.notify();
            },
        );
    }

    fn read_backlinks(&mut self, cx: &mut Context<Self>) {
        if self.host.folder {
            return;
        }
        self.backlinks.start();
        let (host, path) = (self.host.clone(), self.path.clone());
        ask(
            cx,
            move || host.files.backlinks(&host.root_text(), &path),
            |this, answer, cx| {
                this.backlinks.finish(answer);
                this.list.remeasure();
                cx.notify();
            },
        );
    }

    /// Goes to a heading by its name in a link. Waits for text not read yet.
    pub fn go_to_heading(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        if self.blocks.is_empty() {
            self.wanted = Some(id.into());
            return true;
        }
        let wanted = slug(id);
        let at = self
            .outline
            .iter()
            .find(|it| it.id == id || it.id == wanted);
        let block = at.map(|it| it.block);
        if let Some(block) = block {
            self.go_to_block(block, cx);
        }
        block.is_some()
    }

    fn go_to_block(&mut self, block: usize, cx: &mut Context<Self>) {
        self.list.scroll_to(ListOffset {
            item_ix: block,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    pub fn open_find(&mut self, line: bool, window: &mut Window, cx: &mut Context<Self>) {
        let find = match &self.find {
            Some(find) => find.clone(),
            None => {
                let find =
                    cx.new(|cx| FindBar::new("note-find", "Find in document", false, window, cx));
                cx.subscribe_in(&find, window, |this, _, event, window, cx| {
                    this.find_event(*event, window, cx);
                })
                .detach();
                self.find.insert(find).clone()
            }
        };
        self.search(cx);
        find.update(cx, |find, cx| {
            if line {
                find.open_line(window, cx);
            } else {
                find.open(None, window, cx);
            }
        });
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.clone() else {
            return;
        };
        self.found = blocks_with(&self.blocks, &find.read(cx).query(cx));
        self.current = self.current.min(self.found.len().saturating_sub(1));
        self.show_found(cx);
    }

    fn show_found(&self, cx: &mut Context<Self>) {
        let result = SearchResult {
            matches: self
                .found
                .iter()
                .map(|&line| LineMatch {
                    line,
                    start: 0,
                    len: 0,
                })
                .collect(),
            ..Default::default()
        };
        if let Some(find) = &self.find {
            let (current, last) = (self.current, self.stats.lines);
            find.update(cx, |find, cx| find.show(&result, current, last, cx));
        }
    }

    fn find_event(&mut self, event: FindEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            FindEvent::Changed => {
                self.current = 0;
                self.search(cx);
                if let Some(&block) = self.found.first() {
                    self.go_to_block(block, cx);
                }
            }
            FindEvent::Step { back } => {
                if let Some(at) = step_match(self.current, self.found.len(), back) {
                    self.current = at;
                    self.go_to_block(self.found[at], cx);
                    self.show_found(cx);
                }
            }
            // Lines are of the source, so that is where one is shown.
            FindEvent::GoToLine(line) => cx.emit(ViewerEvent::GoTo { line, column: None }),
            FindEvent::Closed => {
                self.find = None;
                self.found.clear();
                let focus = self.focus.clone();
                window.focus(&focus, cx);
            }
            FindEvent::Replace | FindEvent::ReplaceAll => {}
        }
        cx.notify();
    }

    fn key(&mut self, key: &ViewKey, window: &mut Window, cx: &mut Context<Self>) {
        let line = px(40.);
        let page = self.list.viewport_bounds().size.height * 0.9;
        match key {
            ViewKey::Up => self.list.scroll_by(-line),
            ViewKey::Down => self.list.scroll_by(line),
            ViewKey::PageUp => self.list.scroll_by(-page),
            ViewKey::PageDown => self.list.scroll_by(page),
            ViewKey::Home | ViewKey::First => self.go_to_block(0, cx),
            ViewKey::End | ViewKey::Last => self.list.scroll_to_end(),
            ViewKey::Find => self.open_find(false, window, cx),
            _ => return,
        }
        cx.notify();
    }

    fn follow(&mut self, href: &str, cx: &mut Context<Self>) {
        match resolve_link(href, Some(&self.path)) {
            LinkAction::Fragment(id) if self.go_to_heading(&id, cx) => {}
            LinkAction::Fragment(id) => {
                let why = format!("This note has no section \"{id}\".");
                cx.emit(ViewerEvent::Follow(LinkAction::Refused(why)));
            }
            action => cx.emit(ViewerEvent::Follow(action)),
        }
    }

    fn draw_item(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let item = div().w_full().px(px(22.)).py(px(4.));
        let Some(block) = self.blocks.get(at) else {
            return item
                .pb(px(40.))
                .children(self.draw_backlinks(&theme, cx))
                .into_any_element();
        };
        let weak = cx.weak_entity();
        let body = markdown::render(
            format!("note-{at}"),
            std::slice::from_ref(block),
            &theme,
            move |href, _, cx| {
                let _ = weak.update(cx, |this, cx| this.follow(href, cx));
            },
        );
        let marked = self.found.binary_search(&at).is_ok();
        let current = self.found.get(self.current) == Some(&at);
        item.when(at == 0 && !self.frontmatter.is_empty(), |this| {
            this.child(
                div()
                    .id("frontmatter")
                    .debug_selector(|| "note-frontmatter".into())
                    .role(Role::Group)
                    .aria_label("Frontmatter")
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .mb(px(8.))
                    .p(px(8.))
                    .rounded(px(8.))
                    .bg(theme.surface)
                    .children(
                        self.frontmatter
                            .iter()
                            .map(|(key, value)| fact(key.clone(), value.clone(), &theme)),
                    ),
            )
        })
        .child(
            div()
                .when(marked, |this| {
                    this.rounded(px(4.))
                        .bg(theme.warn.opacity(if current { 0.28 } else { 0.1 }))
                })
                .child(body),
        )
        .into_any_element()
    }

    fn draw_backlinks(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let links = match &self.backlinks {
            Load::Failed { message, .. } => {
                let text = format!("Couldn't read which pages link here: {message}");
                return Some(
                    notice("note-backlinks-failed", text, Tone::Warn, theme).into_any_element(),
                );
            }
            links => links.value().filter(|it| !it.is_empty())?,
        };
        Some(
            div()
                .id("note-backlinks")
                .debug_selector(|| "note-backlinks".into())
                .role(Role::Region)
                .aria_label("Backlinks")
                .flex()
                .flex_col()
                .gap(px(4.))
                .pt(px(14.))
                .border_t_1()
                .border_color(theme.border)
                .child(caption(format!("Backlinks ({})", links.len()), theme))
                .children(links.iter().enumerate().map(|(i, it)| {
                    let (path, line) = (it.path.clone(), it.line as usize);
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(
                            link(format!("note-backlink-{i}"), it.path.clone(), theme).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    cx.emit(ViewerEvent::Open {
                                        path: path.clone(),
                                        line: (line > 0).then_some(line),
                                    });
                                }),
                            ),
                        )
                        .child(
                            caption(format!("— {}", it.context), theme)
                                .min_w_0()
                                .truncate(),
                        )
                }))
                .into_any_element(),
        )
    }

    fn draw_outline(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("note-outline")
            .debug_selector(|| "note-outline".into())
            .role(Role::Navigation)
            .aria_label("Document outline")
            .w(px(200.))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .p(px(8.))
            .border_r_1()
            .border_color(theme.border)
            .child(caption("Document outline", theme))
            .children(self.outline.iter().enumerate().map(|(i, entry)| {
                let block = entry.block;
                pressable(format!("note-heading-{i}"), entry.title.clone(), theme)
                    .pl(px((entry.level.saturating_sub(1) * 12 + 6) as f32))
                    .child(div().min_w_0().truncate().child(entry.title.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| this.go_to_block(block, cx)))
            }))
    }
}

impl Render for NoteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let omitted = self.text.len().saturating_sub(markdown::MAX_BYTES) as u64;
        let has_outline = !self.outline.is_empty();
        let bar = toolbar(&theme)
            .flex_wrap()
            .when(has_outline, |this| {
                let label = format!("Outline ({})", self.outline.len());
                this.child(
                    toggle_chip("note-outline-toggle", label, self.show_outline, &theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.show_outline = !this.show_outline;
                            cx.notify();
                        }),
                    ),
                )
            })
            .child(
                icon_button("note-open-find", Icon::Search, "Find in document", &theme)
                    .on_click(cx.listener(|this, _, window, cx| this.open_find(false, window, cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("note-stats")
                    .debug_selector(|| "note-stats".into())
                    .child(caption(
                        format!(
                            "{} words • ~{} min",
                            self.stats.words, self.stats.reading_minutes
                        ),
                        &theme,
                    )),
            )
            .child(
                button("note-copy", "Copy", Tone::Neutral, &theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(this.text.clone()));
                    },
                )),
            );
        let cut = (omitted > 0).then(|| {
            let text = format!("This note is longer than Waylode renders at once ({}): its last {} is not shown here. The Raw view shows all of it.", bytes(markdown::MAX_BYTES as u64), bytes(omitted));
            notice("note-cut", text, Tone::Warn, &theme)
        });
        div()
            .id("note")
            .debug_selector(|| "note".into())
            .key_context("FilesView")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::key))
            .role(Role::Document)
            .aria_label(self.path.clone())
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(bar)
            .children(self.find.clone())
            .children(cut)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(has_outline && self.show_outline, |this| {
                        this.child(self.draw_outline(&theme, cx))
                    })
                    .child(
                        list(self.list.clone(), cx.processor(Self::draw_item))
                            .flex_1()
                            .h_full(),
                    ),
            )
    }
}
