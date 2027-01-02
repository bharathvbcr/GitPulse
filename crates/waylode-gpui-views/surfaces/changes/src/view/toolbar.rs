// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The two bars over a diff: what is on screen, and how it is read.

use gpui::{
    div, prelude::*, px, ClickEvent, ClipboardItem, Context, Div, FontWeight, SharedString,
    Stateful, Window,
};
use waylode_gpui_views::diff::row_model::Step;
use waylode_gpui_views::kit::format::{grouped, plural};
use waylode_gpui_views::kit::menu::MenuEvent;
use waylode_gpui_views::kit::theme::{TEXT_META, TEXT_TITLE};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, chip, disabled_button, icon_button, segment, segments, tip,
    toggle_chip, Tone,
};
use waylode_gpui_views::kit::{icon, Icon, Menu, MenuEntry, Theme, ToastKind};

use super::review::ReviewEvent;
use super::{AiReviewPanel, ChangesView};
use crate::model::ai_review::{describe_target, review_target};
use crate::model::blast::hedged_count;
use crate::model::document::{churn_summary, section_status};
use crate::model::history_rail::RailTab;
use crate::model::selection::Selection;
use crate::model::symbols::{rung_line, Rung};

impl ChangesView {
    pub(super) fn title(&self) -> String {
        let fallback = self.selection.fallback_title();
        self.document()
            .map_or(fallback.clone(), |doc| doc.title(&fallback))
    }

    pub(super) fn render_title(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let title = self.title();
        let doc = self.document();
        let single = doc.and_then(|doc| doc.single());
        let copied = title.clone();
        let accent = theme.accent;
        let name = div()
            .id("diff-title")
            .debug_selector(|| "diff-title".into())
            .role(gpui::Role::Button)
            .aria_label(format!("{title}, copy"))
            .focusable()
            .tab_stop(true)
            .min_w_0()
            .truncate()
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(move |style| style.border_color(accent))
            .cursor_pointer()
            .text_size(TEXT_TITLE)
            .font_weight(FontWeight::MEDIUM)
            .tooltip(tip(format!("{title} — click to copy")))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                this.emit_toast(ToastKind::Success, format!("Copied {copied}"), cx);
            }))
            .child(title.clone());
        let status = single.map(|section| {
            let letter = section_status(section);
            let tone = match letter {
                "A" => Tone::Ok,
                "D" => Tone::Danger,
                "R" => Tone::Info,
                _ => Tone::Warn,
            };
            let old = section.old_path.as_ref();
            div()
                .id("diff-status")
                .when_some(old, |this, old| {
                    this.tooltip(tip(format!("renamed from {old}")))
                })
                .child(chip(letter, tone, theme))
        });
        let churn = doc.map(|doc| {
            let (added, removed) = (doc.outline.additions, doc.outline.deletions);
            churn_summary(added as usize, removed as usize)
        });
        let lines = doc.map_or(0, |doc| doc.code_lines);
        let worktree = self.is_working_tree_file();
        let staged = self.selection.is_staged();
        let side = worktree.then(|| {
            if staged {
                chip("Staged", Tone::Ok, theme)
            } else {
                chip("Unstaged", Tone::Neutral, theme)
            }
        });
        let bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(6.))
            .child(icon(Icon::FileCode, px(15.), theme.accent))
            .child(name)
            .children(status)
            .children(
                churn
                    .filter(|churn| !churn.is_empty())
                    .map(|churn| caption(churn, theme)),
            )
            .children(
                (lines > 0).then(|| caption(format!("{} lines", grouped(lines as u64)), theme)),
            )
            .children(side)
            .children(self.render_impact(theme, cx))
            .child(div().flex_1())
            .children(self.render_stepper(theme, cx));
        let blocked = self.staging_blocked();
        bar.when(worktree && !staged && blocked.is_none(), |this| {
            this.child(
                button("file-discard", "Discard file", Tone::Danger, theme)
                    .tooltip(tip("Discard every unstaged change to this file"))
                    .on_click(cx.listener(|this, _, window, cx| this.discard_file(window, cx))),
            )
        })
        .when(worktree, |this| {
            let label = if staged { "Unstage file" } else { "Stage file" };
            this.child(
                button("file-stage", label, Tone::Primary, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_file_staged(cx))),
            )
        })
    }

    fn render_stepper(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if self.rail.entries.len() < 2 {
            return None;
        }
        let (path, staged) = (self.selection.path(), self.selection.is_staged());
        let (at, total) = self.rail.position(path, staged);
        let step = |id: &'static str, shape: Icon, name: &'static str, hint: &'static str, by| {
            let can = self.rail.step(path, staged, by).is_some();
            if can {
                icon_button(id, shape, hint, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.step_file(by, cx)))
            } else {
                let why = format!("{name}: there is no other file on this side");
                icon_button(id, shape, why, theme).opacity(0.4)
            }
        };
        let back = step(
            "file-previous",
            Icon::ChevronUp,
            "Previous file",
            "Previous file (Alt+↑)",
            -1,
        );
        let on = step(
            "file-next",
            Icon::ChevronDown,
            "Next file",
            "Next file (Alt+↓)",
            1,
        );
        let at = if at == 0 {
            "–".to_string()
        } else {
            grouped(at as u64)
        };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(3.))
                .child(back)
                .child(caption(format!("{at}/{}", grouped(total as u64)), theme))
                .child(on),
        )
    }

    /// How many symbols depend on this file, as far as the code map knows.
    fn render_impact(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let unavailable = |why: String| {
            div().child(
                div()
                    .id("impact-unavailable")
                    .debug_selector(|| "impact-unavailable".into())
                    .tooltip(tip(why))
                    .child(chip("Impact unavailable", Tone::Muted, theme)),
            )
        };
        if let Some(why) = self.impact.answer.error() {
            return Some(unavailable(format!("impact request failed: {why}")));
        }
        let answer = self.impact.answer.value()?;
        if !answer.available {
            let why = answer.reason.clone();
            return Some(unavailable(
                why.unwrap_or_else(|| "The code map gave no reason".into()),
            ));
        }
        let count = u64::from(answer.total);
        let cut = answer.walk_incomplete.as_ref();
        let edges = (count > 0).then(|| {
            let many = if count == 1 {
                "1 downstream caller/dependency".to_string()
            } else {
                format!("{} downstream callers/dependencies", grouped(count))
            };
            let mut hint = format!("{many} affected by this file in the code map — the panel below counts the whole change set");
            if let Some(why) = cut {
                hint.push_str(&format!(" · walk incomplete: {why}"));
            }
            let text = hedged_count(count, cut.is_some(), "caller", "callers");
            div()
                .id("impact-edges")
                .debug_selector(|| "impact-edges".into())
                .tooltip(tip(hint))
                .child(chip(format!("{text} · this file"), Tone::Primary, theme))
        });
        let rungs = answer.rungs.unwrap_or_default();
        let hint = rung_line(&rungs);
        let out = rungs.filtered_out;
        let filter = button(
            "impact-rung",
            format!("Min confidence: {}", self.impact.rung.label()),
            Tone::Neutral,
            theme,
        )
        .h(px(20.))
        .text_size(TEXT_META)
        .aria_label(format!(
            "Minimum confidence for impact results, {}",
            self.impact.rung.label()
        ))
        .when(!hint.is_empty(), |this| this.tooltip(tip(hint)))
        .on_click(cx.listener(Self::open_rungs));
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .children(edges)
                .child(filter)
                .children((out > 0).then(|| caption(format!("−{}", grouped(out as u64)), theme))),
        )
    }

    fn open_rungs(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = Rung::EACH
            .into_iter()
            .map(|rung| MenuEntry::new(rung.label(), rung).checked(rung == self.impact.rung))
            .collect();
        let at = event.position();
        let menu = cx.new(|cx| Menu::open("Minimum confidence", rows, at, window, cx));
        cx.subscribe_in(&menu, window, |this, _, event, _, cx| {
            if let MenuEvent::Chose(rung) = event {
                this.impact.rung = *rung;
                this.read_impact(cx);
            }
            this.impact.menu = None;
            cx.notify();
        })
        .detach();
        self.impact.menu = Some(menu);
        cx.notify();
    }

    pub(super) fn render_toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .px(px(12.))
            .pb(px(6.))
            .border_b_1()
            .border_color(theme.border);
        let open = self.rail_state.open;
        let tab = |tab| open && self.rail_state.tab == tab;
        let history = tab(RailTab::History);
        let turns = tab(RailTab::Turns);
        let image = self.shows_image();
        let svg = self.is_text_svg();
        let empty = self.document().is_none_or(|doc| doc.is_empty());
        bar.when(!open, |this| {
            this.child(
                button("toolbar-files", "Files", Tone::Neutral, theme)
                    .tooltip(tip("Show the file list"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.rail_state.open = true;
                        cx.notify();
                    })),
            )
        })
        .child(
            toggle_chip("toolbar-history", "History", history, theme)
                .tooltip(tip(if history {
                    "Back to the file list (Alt+H)"
                } else {
                    "Commit history — pick or compare commits (Alt+H)"
                }))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_tab(RailTab::History, window, cx);
                })),
        )
        .child(
            toggle_chip("toolbar-turns", "Turns", turns, theme)
                .tooltip(tip(if turns {
                    "Back to the file list (Alt+T)"
                } else {
                    "Agent turn checkpoints (Alt+T)"
                }))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_tab(RailTab::Turns, window, cx);
                })),
        )
        .when(!image && !empty, |this| {
            let on = self.search.open;
            this.child(
                toggle_chip("toolbar-find", "Find", on, theme)
                    .tooltip(tip("Find in this diff"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.search.open {
                            this.close_find(window, cx);
                        } else {
                            this.open_find(window, cx);
                        }
                    })),
            )
            .child(
                icon_button(
                    "change-previous",
                    Icon::ArrowUpWideNarrow,
                    "Previous change (Alt+PageUp)",
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.step_change(Step::Back, cx))),
            )
            .child(
                icon_button(
                    "change-next",
                    Icon::ArrowDownWideNarrow,
                    "Next change (Alt+PageDown)",
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.step_change(Step::Forward, cx))),
            )
        })
        .child(div().flex_1())
        .children(svg.then(|| self.render_svg_choice(theme, cx)))
        .children((!empty && (!image || svg)).then(|| self.render_copy(theme, cx)))
        .children((!image).then(|| self.render_reading(theme, cx)))
    }

    fn render_svg_choice(&self, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let one = |id: &'static str, label: &'static str, hint: &'static str, code: bool| {
            segment(id, label, self.svg_as_code == code, theme)
                .tooltip(tip(hint))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.svg_as_code = code;
                    this.read_images(cx);
                    cx.notify();
                }))
        };
        segments("svg-view", "SVG diff view", theme)
            .child(one(
                "svg-visual",
                "Visual",
                "Compare rendered SVG artwork",
                false,
            ))
            .child(one(
                "svg-code",
                "Code",
                "Compare SVG XML diff and stage hunks",
                true,
            ))
    }

    fn render_copy(&self, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let cut = self.document().and_then(|doc| doc.cut());
        let label = match (self.shows_copied, cut) {
            (true, _) => "Copied",
            (_, Some(_)) => "Copy partial patch",
            _ => "Copy patch",
        };
        let hint = match cut {
            Some(why) => format!("Copy the first part of this patch — this diff {why}"),
            None => "Copy the whole patch as unified diff text".to_string(),
        };
        button("copy-patch", label, Tone::Neutral, theme)
            .tooltip(tip(hint))
            .on_click(cx.listener(|this, _, _, cx| this.copy_patch(cx)))
    }

    /// The controls of a diff that is read as rows.
    fn render_reading(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let doc = self.document();
        let count = self.comment_list().len();
        let line_total = doc.map_or(0, |doc| doc.diff.lines.len());
        let has_path = self.only_path().is_some() || doc.is_some_and(|doc| !doc.is_empty());
        let syntax = if self.can_colour() {
            let hint = match &self.colour_error {
                Some(why) => format!("Some code has no colors: {why}"),
                None => "Color the code by language".to_string(),
            };
            toggle_chip("toggle-syntax", "Syntax", self.syntax, theme)
                .tooltip(tip(hint))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.syntax = !this.syntax;
                    this.read_colours(cx);
                    cx.notify();
                }))
        } else {
            let why = format!(
                "Syntax coloring is off above 60,000 lines — this diff has {}.",
                grouped(line_total as u64)
            );
            disabled_button("toggle-syntax", "Syntax", why, theme)
        };
        let viewed = self
            .only_path()
            .filter(|_| line_total > 0)
            .map(str::to_string);
        let viewed = viewed.map(|path| {
            let on = self.viewed_paths().contains(&path);
            checkbox("toggle-viewed", "Viewed", Some(on), theme)
                .aria_label(format!("Mark {path} as viewed"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_viewed(path.clone(), !on, cx);
                }))
        });
        let layout = |id: &'static str, label: &'static str, split: bool| {
            segment(id, label, self.split == split, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.set_split(split, cx)))
        };
        let layouts = segments("diff-layout", "Diff layout", theme)
            .child(layout("layout-unified", "Unified", false))
            .child(layout("layout-split", "Split", true));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .when(has_path, |this| {
                this.child(
                    button("open-editor", "Editor", Tone::Neutral, theme)
                        .tooltip(tip("Open in preferred editor (O)"))
                        .on_click(cx.listener(|this, _, _, cx| this.open_in_editor(cx))),
                )
            })
            .children(
                self.reviews_working_tree()
                    .then(|| self.render_review_button(theme, cx)),
            )
            .when(count > 0, |this| {
                let label = plural(count, "comment", "comments");
                this.child(
                    toggle_chip("toggle-comments", label, self.drawer, theme)
                        .tooltip(tip("Show or hide anchored review comments"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.drawer = !this.drawer;
                            cx.notify();
                        })),
                )
                .children(self.render_send("toolbar-send", theme, cx))
            })
            .child(syntax)
            .child(
                toggle_chip("toggle-wrap", "Wrap", self.wrap, theme)
                    .tooltip(tip("Wrap long lines"))
                    .on_click(cx.listener(|this, _, _, cx| this.set_wrap(!this.wrap, cx))),
            )
            .children(self.render_parents(theme, cx))
            .child(
                checkbox(
                    "toggle-blanks",
                    "Ignore whitespace",
                    Some(self.ignore_whitespace),
                    theme,
                )
                .aria_label("Ignore whitespace-only changes")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ignore_whitespace = !this.ignore_whitespace;
                    this.forget_place(cx);
                    this.diff = Default::default();
                    this.read_diff(cx);
                })),
            )
            .children(viewed)
            .child(layouts)
    }

    /// A merge has a diff for each parent.
    fn render_parents(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let Selection::Commit { oid, path, parent } = &self.selection else {
            return None;
        };
        let parents = &self.files.value()?.parents;
        if parents.len() < 2 {
            return None;
        }
        let mut bar = segments("merge-parents", "Merge parent", theme);
        for (at, id) in parents.iter().enumerate() {
            let number = at + 1;
            let short = id.get(..8).unwrap_or(id);
            let next = Selection::Commit {
                oid: oid.clone(),
                path: path.clone(),
                parent: Some(number),
            };
            bar = bar.child(
                segment(
                    SharedString::from(format!("parent-{number}")),
                    format!("Parent {number}"),
                    parent.unwrap_or(1) == number,
                    theme,
                )
                .tooltip(tip(format!("Diff against Parent {number} ({short})")))
                .on_click(cx.listener(move |this, _, _, cx| this.set_selection(next.clone(), cx))),
            );
        }
        Some(bar)
    }

    fn render_review_button(&self, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let (id, label) = ("review-with-ai", "Review with AI");
        if let Some(ready) = self.readiness.value().filter(|ready| ready.ready) {
            let hint = format!(
                "Review all uncommitted changes with {}",
                describe_target(ready)
            );
            return button(id, label, Tone::Neutral, theme)
                .tooltip(tip(hint))
                .on_click(cx.listener(|this, _, window, cx| this.start_review(window, cx)));
        }
        let none = "No model is available to review these changes.";
        let why = match (self.readiness.error(), self.readiness.value()) {
            (Some(why), _) => why.to_string(),
            (_, Some(ready)) if !ready.reason.is_empty() => ready.reason.clone(),
            (_, Some(_)) => none.to_string(),
            _ => "Looking for a model that can review.".to_string(),
        };
        disabled_button(id, label, why, theme)
    }

    fn start_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((target, subject)) = review_target(&self.selection) else {
            return;
        };
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        // A press while one is open asks again.
        if let Some(open) = &self.review {
            return open.update(cx, |panel, cx| panel.start(window, cx));
        }
        let panel = cx.new(|cx| AiReviewPanel::new(backend, repo, target, subject, window, cx));
        cx.subscribe_in(&panel, window, |this, _, event, _, cx| {
            match event {
                ReviewEvent::Jump(finding) => this.jump_to_finding(finding, cx),
                ReviewEvent::Close => this.review = None,
            }
            cx.notify();
        })
        .detach();
        self.review = Some(panel);
        cx.notify();
    }

    pub(super) fn render_find(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if !self.search.open || self.shows_image() {
            return None;
        }
        let search = &self.search;
        let asked = !search.field.read(cx).text().trim().is_empty();
        let option = |id: &'static str, label: &'static str, hint: &'static str, on: bool| {
            toggle_chip(id, label, on, theme)
                .aria_label(hint)
                .tooltip(tip(hint))
        };
        let can_step = !search.result.matches.is_empty();
        let step = |id: &'static str, shape: Icon, name: &'static str, by: isize| {
            icon_button(id, shape, name, theme)
                .when(!can_step, |this| {
                    this.opacity(0.4)
                        .aria_label(format!("{name}, not available"))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.step_match(by, cx)))
        };
        let label = search.result.label(search.current);
        let bad = search.result.invalid || search.result.matches.is_empty();
        Some(
            div()
                .debug_selector(|| "diff-find-bar".into())
                .key_context("ChangesFind")
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .px(px(12.))
                .py(px(4.))
                .border_b_1()
                .border_color(theme.border)
                .child(icon(Icon::Search, px(13.), theme.muted))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .max_w(px(360.))
                        .child(search.field.clone()),
                )
                .child(
                    option(
                        "find-case",
                        "Aa",
                        "Match case",
                        search.options.case_sensitive,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let options = &mut this.search.options;
                        options.case_sensitive = !options.case_sensitive;
                        this.run_search(cx);
                    })),
                )
                .child(
                    option(
                        "find-regex",
                        ".*",
                        "Use a regular expression",
                        search.options.regex,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let options = &mut this.search.options;
                        options.regex = !options.regex;
                        this.run_search(cx);
                    })),
                )
                .children(asked.then(|| {
                    let ink = if bad { theme.warn } else { theme.muted };
                    div()
                        .id("find-label")
                        .debug_selector(|| "find-label".into())
                        .role(gpui::Role::Status)
                        .aria_label(label.clone())
                        .text_size(TEXT_META)
                        .text_color(ink)
                        .child(label)
                }))
                .child(step("find-previous", Icon::ChevronUp, "Previous match", -1))
                .child(step("find-next", Icon::ChevronDown, "Next match", 1))
                .child(
                    icon_button("find-close", Icon::X, "Close find", theme)
                        .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                ),
        )
    }
}
