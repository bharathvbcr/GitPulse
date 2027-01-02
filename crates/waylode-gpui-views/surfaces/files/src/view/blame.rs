// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Who wrote each line of a file and when, with the age of the whole file.

use std::collections::HashMap;
use std::ops::Range;

use gpui::{
    div, prelude::*, px, relative, uniform_list, AnyElement, App, Context, Entity, EventEmitter,
    FocusHandle, Focusable, HighlightStyle, Hsla, Role, ScrollStrategy, StyledText,
    UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::format::{
    date, date_time, now_seconds, plural, relative_time, short_hash,
};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, empty, failure, icon_button, loading, notice, row_id, tip, toggle_chip,
    Tone,
};
use waylode_gpui_views::kit::{icon, Destination, Icon, Load, SurfaceEvent, Theme};

use super::actions::Host;
use super::ask;
use super::find::{FindBar, FindEvent};
use super::keys::ViewKey;
use crate::model::blame::{
    age_ticks, band_of, column_height, format_share, is_uncommitted, timeline, AgeBand, AgeTick,
    Selection, Timeline, Tone as AgeTone, MAX_TICKS,
};
use crate::model::line_search::{find_matches, first_match_from, step_match, SearchResult};
use crate::wire::BlameLine;

const AXIS: f32 = 44.;

/// One step back in time: the file as the parent of a commit had it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    revision: String,
    path: String,
    /// The commit whose parent this is.
    from: String,
}

pub struct BlamePanel {
    host: Host,
    path: String,
    trail: Vec<Step>,
    ignore_whitespace: bool,
    ignore_revs: bool,
    lines: Load<Vec<BlameLine>>,
    /// A read runs; `again` asks for one more with what is set then.
    reading: bool,
    again: bool,
    hits: HashMap<usize, u64>,
    coverage_failed: bool,
    timeline: Option<Timeline>,
    ticks: Vec<AgeTick>,
    selection: Option<Selection>,
    /// Lines shown, as places in `lines`.
    shown: Vec<usize>,
    target: Option<usize>,
    find: Option<Entity<FindBar>>,
    found: SearchResult,
    current: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<SurfaceEvent> for BlamePanel {}

impl Focusable for BlamePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl BlamePanel {
    pub fn new(host: Host, path: String, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            host,
            path,
            trail: Vec::new(),
            ignore_whitespace: false,
            ignore_revs: false,
            lines: Load::Idle,
            reading: false,
            again: false,
            hits: HashMap::new(),
            coverage_failed: false,
            timeline: None,
            ticks: Vec::new(),
            selection: None,
            shown: Vec::new(),
            target: None,
            find: None,
            found: SearchResult::default(),
            current: 0,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
        };
        this.read(cx);
        this
    }

    pub fn shown(&self) -> usize {
        self.shown.len()
    }

    /// The commit blamed, or `None` for the working tree.
    pub fn revision(&self) -> Option<&str> {
        self.trail.last().map(|it| it.revision.as_str())
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.read(cx);
    }

    /// Git blame is slow on a long history, so one runs at a time and only the
    /// newest of the requests made meanwhile follows it.
    fn read(&mut self, cx: &mut Context<Self>) {
        self.lines.start();
        cx.notify();
        if std::mem::replace(&mut self.reading, true) {
            self.again = true;
            return;
        }
        let step = self.trail.last().cloned();
        let (whitespace, revs) = (self.ignore_whitespace, self.ignore_revs);
        let (host, path) = (self.host.clone(), self.path.clone());
        ask(
            cx,
            move || {
                let root = host.root_text();
                let (path, revision) = match &step {
                    Some(step) => (step.path.as_str(), Some(step.revision.as_str())),
                    None => (path.as_str(), None),
                };
                let lines = host.files.blame(&root, path, revision, whitespace, revs);
                // Coverage is of the file as it is now, so an old one has none.
                let hits = match (&lines, revision) {
                    (Ok(_), None) => host.files.file_coverage(&root, path).map(Some),
                    _ => Ok(None),
                };
                (lines, hits)
            },
            |this, (lines, hits), cx| {
                this.reading = false;
                if std::mem::take(&mut this.again) {
                    this.read(cx);
                    return;
                }
                this.coverage_failed = hits.is_err();
                this.hits = match hits {
                    Ok(Some(found)) => found.lines.iter().map(|it| (it.line_no, it.hits)).collect(),
                    _ => HashMap::new(),
                };
                this.timeline = lines.as_ref().ok().map(|it| timeline(it, now_seconds()));
                if lines.is_err() {
                    // Lines of another revision must not stand under a failure.
                    this.lines = Load::default();
                }
                this.lines.finish(lines);
                this.selection = this.selection.filter(|&it| {
                    let timeline = this.timeline.as_ref();
                    timeline.is_some_and(|timeline| timeline.label(it).is_some())
                });
                this.filter(cx);
            },
        );
    }

    fn all(&self) -> &[BlameLine] {
        self.lines.value().map_or(&[], Vec::as_slice)
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let all = self.lines.value().map_or(&[][..], Vec::as_slice);
        self.shown = match (self.selection, &self.timeline) {
            (Some(selection), Some(timeline)) => {
                let holds = |&i: &usize| timeline.holds(selection, &all[i]);
                (0..all.len()).filter(holds).collect()
            }
            _ => (0..all.len()).collect(),
        };
        let kept: Vec<BlameLine> = self.shown.iter().map(|&i| all[i].clone()).collect();
        self.ticks = age_ticks(&kept, now_seconds(), MAX_TICKS);
        self.search(cx);
        cx.notify();
    }

    fn toggle(&mut self, selection: Selection, cx: &mut Context<Self>) {
        self.selection = (self.selection != Some(selection)).then_some(selection);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.filter(cx);
    }

    // The trail back in time

    fn step_to_parent(&mut self, line: &BlameLine, cx: &mut Context<Self>) {
        let Some(revision) = line.previous_commit.clone() else {
            return;
        };
        let path = match (&line.previous_path, self.trail.last()) {
            (Some(path), _) => path.clone(),
            (None, Some(step)) => step.path.clone(),
            (None, None) => self.path.clone(),
        };
        self.trail.push(Step {
            revision,
            path,
            from: line.commit_id.clone(),
        });
        self.selection = None;
        self.read(cx);
    }

    fn step_back(&mut self, all: bool, cx: &mut Context<Self>) {
        if all {
            self.trail.clear();
        } else {
            self.trail.pop();
        }
        self.selection = None;
        self.read(cx);
    }

    // Find

    pub fn open_find(&mut self, line: bool, window: &mut Window, cx: &mut Context<Self>) {
        let find = match &self.find {
            Some(find) => find.clone(),
            None => {
                let find =
                    cx.new(|cx| FindBar::new("blame-find", "Find in blame", false, window, cx));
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
        let (query, options) = (find.read(cx).query(cx), find.read(cx).options());
        let (all, shown) = (self.all(), &self.shown);
        self.found = find_matches(
            shown.len(),
            |i| all[shown[i]].content.as_str().into(),
            &query,
            options,
        );
        self.current = self.current.min(self.found.matches.len().saturating_sub(1));
        let (found, current, last) = (self.found.clone(), self.current, self.all().len());
        find.update(cx, |find, cx| find.show(&found, current, last, cx));
    }

    fn find_event(&mut self, event: FindEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            FindEvent::Changed => {
                self.current = 0;
                self.search(cx);
                let top = self.scroll.logical_scroll_top_index();
                self.current = first_match_from(&self.found.matches, top).unwrap_or(0);
                self.show_match(cx);
            }
            FindEvent::Step { back } => {
                if let Some(at) = step_match(self.current, self.found.matches.len(), back) {
                    self.current = at;
                    self.show_match(cx);
                }
            }
            FindEvent::GoToLine(line) => self.go_to_line(line, cx),
            FindEvent::Closed => {
                self.find = None;
                self.found = SearchResult::default();
                let focus = self.focus.clone();
                window.focus(&focus, cx);
            }
            FindEvent::Replace | FindEvent::ReplaceAll => {}
        }
        cx.notify();
    }

    fn show_match(&mut self, cx: &mut Context<Self>) {
        if let Some(found) = self.found.matches.get(self.current) {
            self.scroll
                .scroll_to_item(found.line, ScrollStrategy::Center);
        }
        let (found, current, last) = (self.found.clone(), self.current, self.all().len());
        if let Some(find) = &self.find {
            find.update(cx, |find, cx| find.show(&found, current, last, cx));
        }
    }

    /// A line the age filter hides brings the whole file back.
    pub fn go_to_line(&mut self, line: usize, cx: &mut Context<Self>) {
        let at = |this: &Self| {
            let all = this.all();
            this.shown.iter().position(|&i| all[i].line_no == line)
        };
        if at(self).is_none() {
            self.selection = None;
            self.filter(cx);
        }
        self.target = Some(line);
        if let Some(row) = at(self) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn key(&mut self, key: &ViewKey, window: &mut Window, cx: &mut Context<Self>) {
        let all = self.all();
        let Some(last) = self.shown.len().checked_sub(1) else {
            return;
        };
        let at = self.target.and_then(|line| {
            let mut rows = self.shown.iter();
            rows.position(|&i| all[i].line_no == line)
        });
        let to = match (key, at) {
            (ViewKey::Up, Some(at)) => at.saturating_sub(1),
            (ViewKey::Down, Some(at)) => (at + 1).min(last),
            (ViewKey::PageUp, Some(at)) => at.saturating_sub(20),
            (ViewKey::PageDown, Some(at)) => (at + 20).min(last),
            (ViewKey::End, _) => last,
            (ViewKey::Enter, Some(at)) => {
                let commit = all[self.shown[at]].clone();
                return self.open_commit(&commit, cx);
            }
            (ViewKey::Find, _) => return self.open_find(false, window, cx),
            _ => 0,
        };
        self.target = Some(all[self.shown[to]].line_no);
        self.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn open_commit(&self, line: &BlameLine, cx: &mut Context<Self>) {
        if !is_uncommitted(line) {
            cx.emit(SurfaceEvent::Go(Destination::Commit {
                repo: self.host.root.clone(),
                oid: line.commit_id.clone(),
            }));
        }
    }

    // Drawing

    fn draw_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = Theme::of(window, cx);
        let now = self.timeline.as_ref().map_or(0, |it| it.now);
        range
            .filter(|&row| row < self.shown.len())
            .map(|row| self.draw_row(row, now, &theme, cx))
            .collect()
    }

    fn draw_row(&self, row: usize, now: i64, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let all = self.all();
        let line = &all[self.shown[row]];
        let before = row.checked_sub(1).map(|it| &all[self.shown[it]]);
        let grouped = before.is_some_and(|it| it.commit_id == line.commit_id);
        let uncommitted = is_uncommitted(line);
        let number = line.line_no;
        let is_target = self.target == Some(number);
        let tint = match band_of(line, now) {
            Some(band) => band_ink(band, theme).opacity(0.07),
            None => gpui::transparent_black(),
        };
        let cell = |width: f32| div().w(px(width)).flex_none().truncate();
        let hash = if uncommitted {
            let text = if grouped { "" } else { "uncommitted" };
            cell(84.)
                .text_color(theme.warn)
                .child(text)
                .into_any_element()
        } else {
            let (shown, clicked) = (line.clone(), line.clone());
            let short = short_hash(&line.commit_id).to_string();
            let at = date_time(shown.timestamp);
            let about = format!("{short} — {}, {at}", shown.author_name);
            div()
                .id(("hash", number))
                .debug_selector(move || format!("blame-hash-{number}"))
                .role(Role::Button)
                .aria_label(about.clone())
                .tooltip(tip(about))
                .w(px(84.))
                .flex_none()
                .cursor_pointer()
                .text_color(if grouped { theme.muted } else { theme.accent })
                .child(short)
                .on_click(cx.listener(move |this, _, _, cx| this.open_commit(&clicked, cx)))
                .into_any_element()
        };
        let parent = line
            .previous_commit
            .as_ref()
            .filter(|_| !grouped)
            .map(|previous| {
                let label = format!(
                    "Blame the parent of commit {} ({})",
                    short_hash(&line.commit_id),
                    short_hash(previous)
                );
                let line = line.clone();
                icon_button(
                    format!("blame-parent-{number}"),
                    Icon::CornerLeftUp,
                    label,
                    theme,
                )
                .tab_stop(false)
                .on_click(cx.listener(move |this, _, _, cx| this.step_to_parent(&line, cx)))
            });
        let hits = self.hits.get(&number);
        let marks: Vec<(Range<usize>, HighlightStyle)> = self
            .found
            .matches
            .iter()
            .enumerate()
            .skip(self.found.matches.partition_point(|it| it.line < row))
            .take_while(|(_, it)| it.line == row)
            .map(|(i, it)| {
                let strength = if i == self.current { 0.7 } else { 0.3 };
                let style = HighlightStyle {
                    background_color: Some(theme.warn.opacity(strength)),
                    ..Default::default()
                };
                (it.start..it.start + it.len, style)
            })
            .collect();
        div()
            .id(("blame", number))
            .debug_selector(move || format!("blame-line-{number}"))
            .role(Role::ListItem)
            .aria_label(format!(
                "Line {number}, {}, {}",
                if uncommitted {
                    "not committed"
                } else {
                    &line.author_name
                },
                date(line.timestamp)
            ))
            .aria_selected(is_target)
            .h(theme.row_height())
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .whitespace_nowrap()
            .bg(if is_target { theme.selection } else { tint })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.target = Some(number);
                cx.notify();
            }))
            .child(hash)
            .child(div().w(px(22.)).flex_none().children(parent))
            .child(cell(110.).text_color(theme.muted).child(if grouped {
                String::new()
            } else {
                line.author_name.clone()
            }))
            .child(
                cell(74.)
                    .text_color(theme.muted)
                    .child(if grouped || uncommitted {
                        String::new()
                    } else {
                        relative_time(line.timestamp, now)
                    }),
            )
            .child(
                cell(44.)
                    .text_right()
                    .text_color(theme.muted)
                    .child(number.to_string()),
            )
            .child(
                cell(34.)
                    .text_right()
                    .text_color(match hits {
                        Some(0) => theme.danger,
                        Some(_) => theme.ok,
                        None => theme.muted,
                    })
                    .child(hits.map_or("·".to_string(), u64::to_string)),
            )
            .child(div().flex_none().child(
                StyledText::new(line.content.replace(['\t', '\r'], " ")).with_highlights(marks),
            ))
            .into_any_element()
    }

    fn draw_head(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let step = self.trail.last().map(|step| {
            let short = short_hash(&step.revision);
            let moved = if step.path == self.path {
                String::new()
            } else {
                format!(" · {}", step.path)
            };
            let about = format!(
                "Blaming {} as it stood at {}, the parent of {}",
                step.path,
                step.revision,
                short_hash(&step.from)
            );
            div()
                .id("blame-revision")
                .debug_selector(|| "blame-revision".into())
                .tooltip(tip(about))
                .child(chip(format!("at {short}{moved}"), Tone::Info, theme))
        });
        let option = |id: &'static str, label: &'static str, about, on| {
            toggle_chip(id, label, on, theme).tooltip(tip(about))
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(6.))
            .child(icon(Icon::GitCommit, px(13.), theme.muted))
            .child(div().min_w_0().truncate().child(self.path.clone()))
            .when(step.is_some(), |this| {
                this.children(step)
                    .child(
                        button("blame-back", "Back", Tone::Neutral, theme)
                            .on_click(cx.listener(|this, _, _, cx| this.step_back(false, cx))),
                    )
                    .when(self.trail.len() > 1, |this| {
                        this.child(
                            button("blame-working-tree", "Working tree", Tone::Neutral, theme)
                                .on_click(cx.listener(|this, _, _, cx| this.step_back(true, cx))),
                        )
                    })
            })
            .child(div().flex_1())
            .child(
                option(
                    "blame-whitespace",
                    "Ignore whitespace",
                    "Credit a line to its last change other than whitespace",
                    self.ignore_whitespace,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ignore_whitespace = !this.ignore_whitespace;
                    this.read(cx);
                })),
            )
            .child(
                option(
                    "blame-skip-listed",
                    "Skip listed commits",
                    "Look past the commits listed in .git-blame-ignore-revs, such as reformats",
                    self.ignore_revs,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ignore_revs = !this.ignore_revs;
                    this.read(cx);
                })),
            )
            .child(
                icon_button("blame-open-find", Icon::Search, "Find in blame", theme)
                    .on_click(cx.listener(|this, _, window, cx| this.open_find(false, window, cx))),
            )
            .child(
                icon_button("blame-open-line", Icon::Hash, "Go to line", theme)
                    .on_click(cx.listener(|this, _, window, cx| this.open_find(true, window, cx))),
            )
    }

    fn draw_ages(&self, timeline: &Timeline, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let chosen = self.selection;
        let axis = div()
            .id("blame-axis")
            .role(Role::Group)
            .aria_label("Code age timeline: share of the file by when each line last changed")
            .flex()
            .items_end()
            .gap(px(2.))
            .h(px(AXIS))
            .children(timeline.periods.iter().enumerate().map(|(i, period)| {
                let selection = Selection::Period(period.start);
                let on = chosen == Some(selection);
                let high = column_height(period.percent, timeline.peak_percent, AXIS as f64);
                let has_lines = period.lines > 0;
                let accent = theme.accent;
                div()
                    .id(("period", i))
                    .debug_selector(move || format!("blame-period-{i}"))
                    .role(Role::Button)
                    .aria_label(period.describe())
                    .aria_toggled(on.into())
                    .tooltip(tip(period.describe()))
                    .flex_1()
                    .min_w(px(4.))
                    .h_full()
                    .flex()
                    .items_end()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .when(on, |this| this.bg(theme.selection))
                    .when(has_lines, |this| {
                        this.focusable()
                            .tab_stop(true)
                            .cursor_pointer()
                            .focus_visible(move |style| style.border_color(accent))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle(selection, cx);
                            }))
                            .child(
                                div()
                                    .w_full()
                                    .h(px(high as f32))
                                    .rounded(px(2.))
                                    .bg(band_ink(period.band, theme)),
                            )
                    })
                    .when(!has_lines, |this| {
                        this.child(div().w_full().h(px(1.)).bg(theme.border))
                    })
            }));
        let ends = match (timeline.periods.first(), timeline.periods.last()) {
            (Some(first), Some(last)) => {
                let older = if first.folded_older {
                    "older"
                } else {
                    first.label.as_str()
                };
                let middle = format!(
                    "{} peak · {}",
                    format_share(timeline.peak_percent),
                    timeline.granularity.label()
                );
                div()
                    .flex()
                    .justify_between()
                    .child(caption(older.to_string(), theme))
                    .child(caption(middle, theme))
                    .child(caption(last.label.clone(), theme))
            }
            _ => div().child(caption("No dated lines to place on a timeline.", theme)),
        };
        let bands = timeline
            .bands
            .iter()
            .filter(|it| it.1 > 0)
            .map(|(band, lines, percent)| {
                let selection = Selection::Band(*band);
                let words = format!("{} {}", band.label(), format_share(*percent));
                let about = format!("{}: {}", band.label(), plural(*lines, "line", "lines"));
                let id = row_id("blame-band", band.label());
                toggle_chip(id, words, chosen == Some(selection), theme)
                    .tooltip(tip(about))
                    .child(
                        div()
                            .size(px(7.))
                            .rounded(px(4.))
                            .bg(band_ink(*band, theme)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(selection, cx)))
            });
        let extras = timeline.extras.iter().map(|(extra, _, percent)| {
            let selection = Selection::Extra(*extra);
            let words = format!("{} {}", extra.label(), format_share(*percent));
            let id = row_id("blame-extra", extra.label());
            toggle_chip(id, words, chosen == Some(selection), theme)
                .tooltip(tip(extra.explanation()))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(selection, cx)))
        });
        let active = chosen.and_then(|it| timeline.label(it)).map(|label| {
            let text = format!(
                "Showing {} of {} — {label}",
                plural(self.shown.len(), "line", "lines"),
                timeline.total_lines
            );
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .id("blame-showing")
                        .debug_selector(|| "blame-showing".into())
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .child(text),
                )
                .child(
                    button("blame-clear", "Clear", Tone::Neutral, theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.selection = None;
                            this.filter(cx);
                        },
                    )),
                )
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(4.))
            .px(px(8.))
            .pb(px(6.))
            .text_size(TEXT_MICRO)
            .child(caption(timeline.summary(), theme))
            .when(!timeline.periods.is_empty(), |this| this.child(axis))
            .child(ends)
            .child(
                div()
                    .id("blame-bands")
                    .role(Role::Group)
                    .aria_label("Filter by code age")
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .children(bands)
                    .children(extras),
            )
            .children(active)
    }

    fn draw_rail(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.shown.len();
        div()
            .id("blame-rail")
            .debug_selector(|| "blame-rail".into())
            .relative()
            .w(px(12.))
            .h_full()
            .flex_none()
            .bg(theme.surface)
            .tooltip(tip("Code age map — press a tick to go there"))
            .children(self.ticks.iter().enumerate().map(|(i, tick)| {
                let ink = match tick.tone {
                    AgeTone::Band(band) => band_ink(band, theme),
                    AgeTone::Uncommitted => theme.warn,
                    _ => theme.muted,
                };
                let line = (tick.top * count as f32) as usize;
                div()
                    .id(("tick", i))
                    .absolute()
                    .left_0()
                    .w_full()
                    .top(relative(tick.top))
                    .h(relative(tick.height))
                    .bg(ink.opacity(0.25 + 0.6 * tick.weight))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.scroll.scroll_to_item(line, ScrollStrategy::Top);
                        cx.notify();
                    }))
            }))
    }
}

/// From warm for new to cold for old, as the margin of the editor has it.
fn band_ink(band: AgeBand, theme: &Theme) -> Hsla {
    match band {
        AgeBand::Fresh => theme.danger,
        AgeBand::Recent => theme.warn,
        AgeBand::Settled => theme.info,
        AgeBand::Old => theme.muted,
    }
}

impl Render for BlamePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let has_lines = !self.all().is_empty();
        let ages = self.timeline.as_ref().filter(|_| has_lines);
        let ages = ages.map(|timeline| self.draw_ages(timeline, &theme, cx));
        let body = match &self.lines {
            Load::Failed { message, .. } => failure(
                "blame-failed",
                "Couldn't load blame",
                message,
                button("blame-retry", "Try again", Tone::Neutral, &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.read(cx))),
                &theme,
            )
            .into_any_element(),
            _ if has_lines => div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(
                    uniform_list(
                        "blame-rows",
                        self.shown.len(),
                        cx.processor(Self::draw_rows),
                    )
                    .track_scroll(&self.scroll)
                    .with_horizontal_sizing_behavior(
                        gpui::ListHorizontalSizingBehavior::Unconstrained,
                    )
                    .flex_1()
                    .h_full()
                    .font_family(CODE_FONT)
                    .text_size(TEXT_MICRO),
                )
                .child(self.draw_rail(&theme, cx))
                .into_any_element(),
            Load::Ready(_) => empty(
                "blame-empty",
                "Empty file",
                "This file has no lines to annotate.",
                &theme,
            )
            .into_any_element(),
            _ => {
                let what = format!("Loading blame for {}…", self.path);
                loading("blame-loading", what, &theme, cx).into_any_element()
            }
        };
        div()
            .id("blame")
            .debug_selector(|| "blame".into())
            .key_context("FilesView")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::key))
            .role(Role::Region)
            .aria_label(format!("Blame of {}", self.path))
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(self.draw_head(&theme, cx))
            .children(self.find.clone())
            .when(self.coverage_failed && has_lines, |this| {
                this.child(notice(
                    "blame-coverage",
                    "Coverage unavailable. Coverage data couldn't be loaded, so lines have no hit counts.",
                    Tone::Warn,
                    &theme,
                ))
            })
            .children(ages)
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
    }
}
