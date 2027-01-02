// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The folder that is open, and files that more than one worktree changes.

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Role};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_TITLE};
use waylode_gpui_views::kit::widgets::{button, caption, card, chip, link, notice, tip, Tone};
use waylode_gpui_views::kit::{icon, Destination, Icon, Load, SurfaceEvent, Theme};

use super::view::DashboardView;
use crate::operation::model::{headline, kind_title};
use crate::text::{base_name, clause, count, with_unseen_shown};
use crate::ui::{button_if, press_area};
use crate::wire::{EntityCollisionKind, EntityCollisionVerdict, SharedWorktree};

const UNCHECKED: &str = "Couldn't check for a parked merge or rebase here \u{2014} this line is not \u{201c}nothing is parked\u{201d}.";
/// Overlapping paths that are written out.
const OVERLAPS: usize = 8;
/// Shared worktrees that are written out.
const SHARED: usize = 20;

impl DashboardView {
    pub(super) fn draw_here(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let repo = self.host.repo.clone();
        let name = with_unseen_shown(base_name(&repo));
        let changed = self.here.staged + self.here.unstaged > 0;
        let bare = self.is_bare();
        let stuck = !bare && (self.here.conflicted > 0 || self.is_waiting());
        let conflicts = cx.listener(|view, _, _, cx| view.show_conflicts(cx));
        let first = if stuck {
            Some(
                button("here-resolve", "Resolve conflicts", Tone::Primary, theme)
                    .on_click(conflicts),
            )
        } else if changed && !bare {
            let old = self.statuses.error().is_some();
            let old = old.then_some("The files could not be read again, so this list may be old.");
            let press = cx.listener(|view, _, _, cx| {
                let repo = view.host.repo.clone();
                view.preview(&repo, false, cx);
            });
            Some(button_if(
                "here-review",
                "Review changes",
                Tone::Primary,
                old,
                theme,
                press,
            ))
        } else {
            None
        };
        let drafts = (!stuck && !bare && self.drafts > 0).then(|| {
            let label = format!("Resolve conflicts ({})", count(self.drafts, "saved draft"));
            button("here-drafts", label, Tone::Warn, theme)
                .on_click(cx.listener(|view, _, _, cx| view.show_conflicts(cx)))
        });
        let door = |id: &'static str,
                    label: &'static str,
                    view: &'static str,
                    section: &'static str,
                    cx: &mut Context<Self>| {
            button(id, label, Tone::Neutral, theme).on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(SurfaceEvent::Go(Destination::View {
                    view,
                    section: Some(section),
                }));
            }))
        };
        let browse = door("here-files", "Browse files", "code", "explorer", cx);
        let history = door("here-history", "View history", "history", "graph", cx);
        let line = if bare {
            caption("Bare repository", theme).into_any_element()
        } else {
            self.draw_branch(theme, cx).into_any_element()
        };
        card(theme)
            .id("here")
            .debug_selector(|| "here".into())
            .role(Role::Group)
            .aria_label("Current repository")
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(Icon::Layers, px(20.), theme.accent))
                    .child(
                        div()
                            .id("here-name")
                            .flex_1()
                            .min_w(px(160.))
                            .tooltip(tip(with_unseen_shown(&repo)))
                            .child(
                                div()
                                    .text_size(TEXT_TITLE)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(name),
                            )
                            .child(
                                caption(with_unseen_shown(&repo), theme)
                                    .font_family(CODE_FONT)
                                    .truncate(),
                            ),
                    )
                    .children(first)
                    .children(drafts)
                    .child(browse)
                    .child(history),
            )
            .child(line)
            .children(self.draw_parked(bare, theme, cx))
            .into_any_element()
    }

    /// The one thing here that cannot go on by itself.
    fn draw_parked(&self, bare: bool, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, title) = match &self.operation.operation {
            Some(op) if !bare => {
                let kind = kind_title(op.kind).to_lowercase();
                (
                    headline(op),
                    format!("Open the conflict editor to finish or abort the {kind}"),
                )
            }
            _ if self.operation.probe_failed => {
                (UNCHECKED.into(), "Open the conflict editor".into())
            }
            _ => return None,
        };
        if bare {
            return Some(notice("here-parked", text, Tone::Warn, theme).into_any_element());
        }
        let label = format!("{text}. {title}");
        Some(
            warn_banner("here-parked", label, text, theme)
                .on_click(cx.listener(|view, _, _, cx| view.show_conflicts(cx)))
                .into_any_element(),
        )
    }

    fn draw_branch(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let here = &self.here;
        let quiet = |text: String| caption(with_unseen_shown(&text), theme);
        let sync = match (&here.branch, &here.upstream) {
            (None, _) => quiet("No tracking branch".into()),
            _ if here.unmeasured => quiet("sync not measured yet".into()),
            (_, None) => quiet("no upstream".into()),
            (_, Some(up)) if up.gone => chip(
                format!("upstream gone: {}", with_unseen_shown(&up.name)),
                Tone::Danger,
                theme,
            ),
            (_, Some(up)) if up.ahead + up.behind > 0 => {
                let (ahead, behind) = (up.ahead, up.behind);
                let words = match (ahead, behind) {
                    (_, 0) => format!("{ahead} ahead of {}", up.name),
                    (0, _) => format!("{behind} behind {}", up.name),
                    _ => format!("{ahead} ahead of and {behind} behind {}", up.name),
                };
                quiet(words).when(behind > 0, |this| this.text_color(theme.warn))
            }
            (_, Some(up)) => quiet(format!("in sync with {}", up.name)),
        };
        let base = here.compared_to.as_ref().filter(|base| {
            !here.unmeasured && here.behind_base > 0 && Some(*base) != here.branch.as_ref()
        });
        let base = base.map(|base| {
            quiet(format!("{} behind {base}", here.behind_base)).text_color(theme.warn)
        });
        let branch = here
            .branch
            .as_deref()
            .map_or("Detached HEAD".into(), with_unseen_shown);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(theme.bg)
            .child(icon(Icon::GitBranch, px(14.), theme.accent))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(branch),
            )
            .child(chip("HEAD", Tone::Primary, theme))
            .child(sync)
            .children(base)
            .child(div().flex_1())
            .children(self.draw_files(theme, cx))
    }

    fn draw_files(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let again = |label: &'static str, cx: &mut Context<Self>| {
            let busy = self.is_loading().then_some("The dashboard is being read.");
            let press = cx.listener(|view, _, window, cx| view.reload(window, cx));
            button_if("here-again", label, Tone::Neutral, busy, theme, press).into_any_element()
        };
        let state = |id: &'static str, text: &'static str, tone: Tone| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .role(Role::Status)
                .aria_label(text)
                .text_size(TEXT_META)
                .text_color(tone.ink(theme))
                .child(text)
                .into_any_element()
        };
        match &self.statuses {
            Load::Failed { last: None, .. } => {
                let why = self.statuses.error().map(clause).unwrap_or_default();
                let why = caption(with_unseen_shown(why), theme)
                    .truncate()
                    .into_any_element();
                return vec![
                    state("here-status-error", "Status unavailable", Tone::Danger),
                    why,
                    again("Try again", cx),
                ];
            }
            Load::Idle | Load::Loading { last: None } => {
                return vec![state("here-status-loading", "Status loading", Tone::Muted)];
            }
            _ => {}
        }
        let mut out = Vec::new();
        if self.here.conflicted > 0 {
            let text = format!("{} conflicted", self.here.conflicted);
            let open = link("here-conflicted", text, theme).text_color(theme.danger);
            out.push(
                open.on_click(cx.listener(|view, _, _, cx| view.show_conflicts(cx)))
                    .into_any_element(),
            );
        }
        let parts = [
            ("here-staged", self.here.staged, "staged", true, theme.ok),
            (
                "here-unstaged",
                self.here.unstaged,
                "unstaged",
                false,
                theme.warn,
            ),
        ];
        for (id, files, word, staged, ink) in parts.into_iter().filter(|(_, files, ..)| *files > 0)
        {
            let open = link(id, format!("{files} {word}"), theme).text_color(ink);
            let open = open.on_click(cx.listener(move |view, _, _, cx| {
                let repo = view.host.repo.clone();
                view.preview(&repo, staged, cx);
            }));
            out.push(open.into_any_element());
        }
        if matches!(self.statuses, Load::Failed { .. }) {
            out.push(state("here-status-stale", "Status stale", Tone::Warn));
            out.push(again("Refresh", cx));
        } else if self.here.changed() == 0 {
            out.push(caption("working tree clean", theme).into_any_element());
        }
        out
    }

    fn rescan(&self, id: &'static str, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_loading().then_some("The dashboard is being read.");
        let press = cx.listener(|view, _, window, cx| view.reload(window, cx));
        button_if(id, "Rescan", Tone::Neutral, busy, theme, press)
    }

    pub(super) fn draw_collision_error(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let why = self.collisions.1.as_deref().map(clause).unwrap_or_default();
        let text = format!(
            "Couldn't check overlapping files \u{2014} {}. Absence of a list is not \u{201c}no collisions\u{201d}.",
            with_unseen_shown(why)
        );
        notice("collisions-failed", text, Tone::Warn, theme)
            .child(self.rescan("collisions-rescan", theme, cx))
            .into_any_element()
    }

    pub(super) fn draw_degraded(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let text = self
            .projection
            .as_ref()
            .map(|p| p.sources.summary())
            .unwrap_or_default();
        notice("work-degraded", with_unseen_shown(&text), Tone::Warn, theme)
            .child(self.rescan("work-rescan", theme, cx))
            .into_any_element()
    }

    pub(super) fn draw_shared(&self, theme: &Theme) -> AnyElement {
        let shared = self
            .collisions
            .0
            .as_ref()
            .map_or(&[][..], |risk| risk.shared_worktrees.as_slice());
        let text = "Live agent sessions are sharing a worktree. Every dirty file there is open to all of them.";
        let mut lines: Vec<String> = shared.iter().take(SHARED).map(shared_line).collect();
        if shared.len() > SHARED {
            lines.push(format!(
                "Showing {SHARED} of {} shared worktrees.",
                shared.len()
            ));
        }
        warning("collisions-shared", text.into(), lines, theme)
    }

    pub(super) fn draw_overlap(&self, theme: &Theme) -> AnyElement {
        let Some(risk) = &self.collisions.0 else {
            return div().into_any_element();
        };
        let text = if risk.overlapping_files > 0 {
            let files = count(risk.overlapping_files as usize, "file");
            format!(
                "{files} dirty in more than one worktree ({} worktrees).",
                risk.worktrees_involved
            )
        } else {
            "Overlap results are incomplete.".into()
        };
        let mut lines: Vec<String> = Vec::new();
        lines.extend(
            risk.items
                .first()
                .and_then(|item| item.entity.as_ref())
                .map(entity_line),
        );
        if risk.failed_worktrees > 0 || risk.unscanned_worktrees > 0 || risk.truncated {
            lines.push(format!(
                "{} scanned \u{b7} {} failed \u{b7} {} unscanned{}",
                risk.scanned_worktrees,
                risk.failed_worktrees,
                risk.unscanned_worktrees,
                if risk.truncated {
                    " \u{b7} results truncated"
                } else {
                    ""
                }
            ));
        }
        lines.extend(risk.items.iter().take(OVERLAPS).map(|item| {
            let who = item.worktrees.iter().map(|party| {
                let branch = party.branch.as_deref().unwrap_or("");
                let names = [party.agent_kind.as_str(), branch, &party.path];
                names
                    .into_iter()
                    .find(|name| !name.is_empty())
                    .unwrap_or_default()
            });
            format!(
                "{} \u{2014} {}",
                item.path,
                who.collect::<Vec<_>>().join(", ")
            )
        }));
        if risk.items.len() > OVERLAPS {
            lines.push(format!(
                "Showing {OVERLAPS} of {} reported overlapping paths.",
                risk.items.len()
            ));
        }
        warning("collisions-overlap", text, lines, theme)
    }
}

fn shared_line(shared: &SharedWorktree) -> String {
    let files = if shared.scanned {
        let cut = if shared.truncated {
            " (list truncated)"
        } else {
            ""
        };
        format!("{}{cut}", count(shared.files.len(), "dirty file"))
    } else {
        "dirty files not scanned".into()
    };
    format!(
        "{} \u{2014} {} \u{b7} {files}",
        shared.path,
        count(shared.sessions.len(), "session")
    )
}

fn entity_line(entity: &EntityCollisionVerdict) -> String {
    let path = &entity.path;
    match entity.kind {
        EntityCollisionKind::SharedSymbol => {
            let names = entity.shared_symbols.join(", ");
            let names = if names.is_empty() { "unknown" } else { &names };
            let word = if entity.shared_symbols.len() == 1 {
                "symbol"
            } else {
                "symbols"
            };
            format!("Shared {word} on {path}: {names} \u{2014} real collision when these branches meet.")
        }
        EntityCollisionKind::ContendedLine => {
            let spans = entity.contended_lines.iter().map(|(from, to)| {
                if from == to {
                    from.to_string()
                } else {
                    format!("{from}-{to}")
                }
            });
            let spans = spans.collect::<Vec<_>>().join(", ");
            let spans = if spans.is_empty() {
                spans
            } else {
                format!(" ({spans})")
            };
            format!("{path}: edits touch at adjacent or overlapping lines{spans} \u{2014} different symbols, but git merges this as a conflict.")
        }
        EntityCollisionKind::DisjointSymbols => {
            format!("{path}: same file, distinct symbols on the old-side ranges \u{2014} file overlap, not a merge promise.")
        }
        EntityCollisionKind::FileLevel => {
            let why = clause(&entity.reason);
            let why = if why.is_empty() {
                String::new()
            } else {
                format!(" ({why})")
            };
            format!("{path}: file-level overlap{why}.")
        }
    }
}

/// A notice with lines under it.
fn warning(id: &'static str, text: String, lines: Vec<String>, theme: &Theme) -> AnyElement {
    let lines = lines
        .into_iter()
        .map(|line| caption(with_unseen_shown(&line), theme));
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(notice(id, text, Tone::Warn, theme))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .px(px(28.))
                .children(lines),
        )
        .into_any_element()
}

/// A line that waits for the person and leads to where it is finished.
pub(super) fn warn_banner(
    id: impl Into<gpui::SharedString>,
    label: String,
    text: String,
    theme: &Theme,
) -> gpui::Stateful<Div> {
    press_area(id, label, theme)
        .w_full()
        .px(px(10.))
        .py(px(6.))
        .bg(theme.tint(theme.warn))
        .text_color(theme.warn)
        .text_size(TEXT_META)
        .child(icon(Icon::GitMerge, px(12.), theme.warn))
        .child(div().flex_1().min_w_0().child(with_unseen_shown(&text)))
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::MEDIUM)
                .child("Resolve conflicts"),
        )
        .child(icon(Icon::ChevronRight, px(12.), theme.warn))
}
