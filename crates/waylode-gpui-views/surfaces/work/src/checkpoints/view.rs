// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Ported from `TurnCheckpointsPanel.svelte`.

use std::collections::HashSet;

use gpui::{
    actions, div, prelude::*, px, AnyElement, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, KeyBinding, Window,
};
use waylode_gpui_views::kit::drag::keep_focus;
use waylode_gpui_views::kit::format::{now_seconds, plural, short_hash};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, disclosure, empty, failure, heading, loading, notice, row_id, segment,
    segments, surface, toolbar, Tone,
};
use waylode_gpui_views::kit::{
    icon, Destination, DialogSpec, Icon, Load, SurfaceEvent, TextField, TextFieldEvent, Theme,
};

use super::model::{
    filter_turns, omission_notes, omitted_files, patch_files, previous_turn, turn_time, PatchFile,
};
use crate::backend::Host;
use crate::text::{failure as couldnt, with_unseen_shown};
use crate::ui::{
    button_if, confirm, copy, patch_lines, press_area, run, Asking, Asks, Page, PATCH_BLOCK,
};
use crate::wire::{
    RestoreRefused, TurnCheckpointDiff, TurnCheckpointList, TurnCheckpointRestore,
    TurnCheckpointSettingsView, TurnCheckpointSummary,
};

actions!(checkpoints, [Back]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", Back, Some("Checkpoints"))]);
}

/// Turns read at once.
const LIMIT: usize = 60;
/// Files of a patch that start open.
const OPEN_FILES: usize = 4;
const AVAILABILITY: &str =
    "Automatic turn checkpoint capture is available on macOS, Linux and Windows only.";
const DIRECT: &str = "On this system the agent's hook writes the checkpoint itself. A repository too slow to snapshot in 3 seconds is skipped.";

struct Shown {
    diff: TurnCheckpointDiff,
    files: Vec<PatchFile>,
}

/// One turn, and its changes against the turn before it or the commit it was on.
struct Selected {
    turn: TurnCheckpointSummary,
    against_previous: bool,
    diff: Load<Shown>,
    open: HashSet<usize>,
    restored: Option<TurnCheckpointRestore>,
    problem: Option<String>,
}

enum Block {
    Loading,
    Failed(String),
    Empty,
    Turn(usize),
    Cut,
    Detail,
    Diff,
    File(usize),
    Lines(usize, usize),
}

pub struct CheckpointsView {
    host: Host,
    focus: FocusHandle,
    asking: Asking,
    page: Page,
    blocks: Vec<Block>,
    list: Load<TurnCheckpointList>,
    turn: Turn,
    settings: Option<TurnCheckpointSettingsView>,
    enabling: bool,
    enable_problem: Option<String>,
    query: Entity<TextField>,
    selected: Option<Selected>,
    diff_turn: Turn,
    restoring: bool,
}

impl EventEmitter<SurfaceEvent> for CheckpointsView {}

impl Focusable for CheckpointsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Asks for CheckpointsView {
    fn asking(&mut self) -> &mut Asking {
        &mut self.asking
    }
}

impl CheckpointsView {
    pub fn new(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            TextField::new("checkpoints-filter", "Filter turn checkpoints", cx)
                .placeholder("Filter turns\u{2026}")
        });
        cx.subscribe(&query, |_, _, event, cx| {
            if matches!(event, TextFieldEvent::Changed) {
                cx.notify();
            }
        })
        .detach();
        keep_focus(window, cx);
        let mut view = Self {
            host,
            focus: cx.focus_handle(),
            asking: Asking::default(),
            page: Page::default(),
            blocks: Vec::new(),
            list: Load::Idle,
            turn: Turn::default(),
            settings: None,
            enabling: false,
            enable_problem: None,
            query,
            selected: None,
            diff_turn: Turn::default(),
            restoring: false,
        };
        view.reload(window, cx);
        view
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.list.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                (
                    backend.list_turn_checkpoints(&repo, Some(LIMIT)),
                    backend.turn_checkpoint_settings(),
                )
            },
            move |view, (list, settings), _, _| {
                if !view.turn.is_current(turn) {
                    return;
                }
                view.list.finish(list);
                if let Ok(settings) = settings {
                    view.settings = Some(settings);
                }
                // A turn that is gone cannot be restored any more.
                let listed = view
                    .turns()
                    .iter()
                    .map(|turn| turn.id.clone())
                    .collect::<HashSet<_>>();
                let fresh = matches!(view.list, Load::Ready(_));
                if fresh
                    && view
                        .selected
                        .as_ref()
                        .is_some_and(|it| !listed.contains(&it.turn.id))
                {
                    view.selected = None;
                }
            },
        );
        cx.notify();
    }

    fn turns(&self) -> &[TurnCheckpointSummary] {
        self.list
            .value()
            .map_or(&[], |list| list.entries.as_slice())
    }

    fn enable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.enabling {
            return;
        }
        self.enabling = true;
        self.enable_problem = None;
        run(
            &self.host.backend.clone(),
            window,
            cx,
            |backend| backend.turn_checkpoint_settings_save(true),
            |view, saved, _, _| {
                view.enabling = false;
                match saved {
                    Ok(settings) => view.settings = Some(settings),
                    Err(error) => {
                        view.enable_problem = Some(couldnt("enable", "turn checkpoints", &error));
                    }
                }
            },
        );
        cx.notify();
    }

    fn select(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(turn) = self.turns().get(at).cloned() else {
            return;
        };
        let against_previous = previous_turn(self.turns(), &turn.id).is_some();
        self.selected = Some(Selected {
            turn,
            against_previous,
            diff: Load::Idle,
            open: HashSet::new(),
            restored: None,
            problem: None,
        });
        self.page.to_top();
        // The row that had the focus is gone, and Escape must still be heard.
        window.focus(&self.focus, cx);
        self.read_diff(window, cx);
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A restore that runs reports to the turn it was started from.
        if self.restoring || self.selected.take().is_none() {
            return;
        }
        self.diff_turn.next();
        self.page.to_top();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn read_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.diff_turn.next();
        let Some(selected) = &mut self.selected else {
            return;
        };
        let all = self
            .list
            .value()
            .map_or(&[][..], |list| list.entries.as_slice());
        let previous = previous_turn(all, &selected.turn.id).filter(|_| selected.against_previous);
        let against = previous.map(str::to_string);
        if against.is_none() && selected.turn.parent.is_none() {
            return cx.notify();
        }
        selected.diff = Load::Idle;
        selected.diff.start();
        let (repo, id) = (self.host.repo.clone(), selected.turn.id.clone());
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let diff = backend.diff_turn_checkpoint(&repo, &id, against.as_deref())?;
                let files = patch_files(&diff.patch);
                Ok(Shown { diff, files })
            },
            move |view, shown: Result<Shown, String>, _, _| {
                let current = view.diff_turn.is_current(turn);
                if let Some(selected) = view.selected.as_mut().filter(|_| current) {
                    let files = shown.as_ref().map_or(0, |shown| shown.files.len());
                    let open = if files <= OPEN_FILES { files } else { 2 };
                    selected.open = (0..open).collect();
                    selected.diff.finish(shown);
                }
            },
        );
        cx.notify();
    }

    fn compare(&mut self, previous: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(selected) = &mut self.selected {
            selected.against_previous = previous;
            self.read_diff(window, cx);
        }
    }

    fn ask_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selected) = self.selected.as_ref().filter(|_| !self.restoring) else {
            return;
        };
        let turn = selected.turn.clone();
        let message = format!(
            "Replaces tracked files in the working tree of {} with snapshot {}.\nA pre-restore snapshot is recorded under refs/gitpulse/ops/ before any files change.",
            with_unseen_shown(&self.host.repo),
            short_hash(&turn.commit)
        );
        let spec = DialogSpec::confirm("Restore this turn checkpoint?", message, "Confirm restore");
        confirm(self, spec, window, cx, move |view, window, cx| {
            view.restore(turn, false, window, cx)
        });
    }

    fn restore(
        &mut self,
        turn: TurnCheckpointSummary,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.restoring {
            return;
        }
        self.restoring = true;
        if let Some(selected) = &mut self.selected {
            (selected.restored, selected.problem) = (None, None);
        }
        let (repo, name) = (self.host.repo.clone(), turn.ref_name.clone());
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.restore_turn_checkpoint(&repo, None, &name, Some(force)),
            move |view, done, window, cx| {
                view.restoring = false;
                let problem = match done {
                    Ok(Ok(done)) => {
                        cx.emit(SurfaceEvent::success(format!(
                            "Restored snapshot {}",
                            short_hash(&done.commit)
                        )));
                        cx.emit(SurfaceEvent::RepositoryChanged(
                            view.host.repo.clone().into(),
                        ));
                        if let Some(selected) = &mut view.selected {
                            selected.restored = Some(done);
                        }
                        return view.reload(window, cx);
                    }
                    // Only this refusal may be answered with "overwrite".
                    Ok(Err(RestoreRefused::RestoreWouldOverwrite(_))) if !force => {
                        return view.ask_overwrite(turn, window, cx);
                    }
                    Ok(Err(
                        RestoreRefused::RestoreWouldOverwrite(why) | RestoreRefused::Other(why),
                    ))
                    | Err(why) => why,
                };
                let text = with_unseen_shown(&couldnt("restore", "the checkpoint", &problem));
                match &mut view.selected {
                    Some(selected) => selected.problem = Some(text),
                    None => cx.emit(SurfaceEvent::error(text)),
                }
            },
        );
        cx.notify();
    }

    fn ask_overwrite(
        &mut self,
        turn: TurnCheckpointSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = "Working tree has uncommitted changes. Confirm overwrite to replace them (a pre-restore undo snapshot will still be recorded).";
        let spec = DialogSpec::confirm(
            "Uncommitted changes detected",
            message,
            "Overwrite uncommitted changes",
        )
        .destructive();
        confirm(self, spec, window, cx, move |view, window, cx| {
            view.restore(turn, true, window, cx)
        });
    }

    fn lay_out(&self, cx: &App) -> Vec<Block> {
        if let Some(selected) = &self.selected {
            let mut out = vec![Block::Detail, Block::Diff];
            let files = selected
                .diff
                .value()
                .map_or(&[][..], |shown| shown.files.as_slice());
            for (at, file) in files.iter().enumerate() {
                out.push(Block::File(at));
                if selected.open.contains(&at) {
                    out.extend(
                        (0..file.lines)
                            .step_by(PATCH_BLOCK)
                            .map(|from| Block::Lines(at, from)),
                    );
                }
            }
            return out;
        }
        let mut out = Vec::new();
        match &self.list {
            Load::Idle | Load::Loading { last: None } => return vec![Block::Loading],
            Load::Failed { message, .. } => out.push(Block::Failed(message.clone())),
            _ => {}
        }
        let Some(list) = self.list.value() else {
            return out;
        };
        let found = filter_turns(&list.entries, &self.query.read(cx).text());
        out.extend(found.is_empty().then_some(Block::Empty));
        out.extend(found.into_iter().map(Block::Turn));
        out.extend(list.truncated.then_some(Block::Cut));
        out
    }

    fn draw_block(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = &Theme::of(window, cx);
        let Some(block) = self.blocks.get(at) else {
            return div().into_any_element();
        };
        let content = match block {
            Block::Loading => loading(
                "checkpoints-loading",
                "Loading turn checkpoints\u{2026}",
                theme,
                cx,
            )
            .into_any_element(),
            Block::Failed(why) => {
                let retry = button("checkpoints-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|view, _, window, cx| view.reload(window, cx)));
                failure(
                    "checkpoints-failed",
                    "Couldn't read the turn checkpoints",
                    with_unseen_shown(why),
                    retry,
                    theme,
                )
                .into_any_element()
            }
            Block::Empty => self.draw_empty(theme, cx),
            Block::Turn(at) => self.draw_turn(*at, theme, cx),
            Block::Cut => {
                let list = self.list.value();
                let (shown, all) = list.map_or((0, 0), |list| (list.entries.len(), list.total));
                caption(format!("Showing {shown} of {all} checkpoints."), theme).into_any_element()
            }
            Block::Detail => self.draw_detail(theme, cx),
            Block::Diff => self.draw_diff_state(theme, cx),
            Block::File(at) => self.draw_file(*at, theme, cx),
            Block::Lines(file, from) => {
                let shown = self
                    .selected
                    .as_ref()
                    .and_then(|selected| selected.diff.value());
                let text = shown
                    .and_then(|shown| shown.diff.patch.get(shown.files.get(*file)?.text.clone()));
                let lines = text.unwrap_or("").lines().skip(*from).take(PATCH_BLOCK);
                return div()
                    .px(px(28.))
                    .child(patch_lines(lines, theme))
                    .into_any_element();
            }
        };
        div()
            .px(px(16.))
            .pb(px(6.))
            .child(content)
            .into_any_element()
    }

    fn draw_empty(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if !self.turns().is_empty() {
            return empty("checkpoints-no-match", "No turns match filter.", "", theme)
                .into_any_element();
        }
        let Some(settings) = self.settings.as_ref().filter(|settings| !settings.enabled) else {
            let detail = "Waiting for the next agent turn snapshot under refs/gitpulse/turns/.";
            return empty(
                "checkpoints-empty",
                "No turn checkpoints recorded yet.",
                detail,
                theme,
            )
            .into_any_element();
        };
        let detail = if settings.supported {
            let direct = if settings.direct {
                format!(" {DIRECT}")
            } else {
                String::new()
            };
            format!("Enable capture to snapshot the working tree under refs/gitpulse/turns/ at agent turn boundaries.{direct}")
        } else {
            format!("{AVAILABILITY} Existing checkpoints still appear here when present.")
        };
        let blocked = if self.enabling {
            Some("Capture is being enabled.")
        } else {
            (!settings.supported).then_some(AVAILABILITY)
        };
        let label = if self.enabling {
            "Enabling\u{2026}"
        } else {
            "Enable turn checkpoints"
        };
        let enable = cx.listener(|view, _, window, cx| view.enable(window, cx));
        let open = button(
            "checkpoints-settings",
            "Open Settings",
            Tone::Neutral,
            theme,
        )
        .on_click(cx.listener(|_, _, _, cx| {
            cx.emit(SurfaceEvent::Go(Destination::Settings {
                section: Some("agents".into()),
            }))
        }));
        let problem = self.enable_problem.as_ref().map(|text| {
            notice(
                "checkpoints-enable-failed",
                with_unseen_shown(text),
                Tone::Danger,
                theme,
            )
        });
        empty(
            "checkpoints-off",
            "Turn checkpoint capture is off by default.",
            detail,
            theme,
        )
        .child(
            div()
                .flex()
                .gap(px(8.))
                .child(button_if(
                    "checkpoints-enable",
                    label,
                    Tone::Primary,
                    blocked,
                    theme,
                    enable,
                ))
                .child(open),
        )
        .children(problem)
        .into_any_element()
    }

    fn draw_turn(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(turn) = self.turns().get(at) else {
            return div().into_any_element();
        };
        let name = turn_name(turn);
        let branch = turn
            .branch
            .as_ref()
            .map(|branch| format!(" \u{b7} {}", with_unseen_shown(branch)));
        let files = format!(
            "{}{}",
            plural(turn.files, "file", "files"),
            branch.unwrap_or_default()
        );
        let omitted = omitted_files(&turn.omissions);
        let time = turn_time(turn.created_at, now_seconds());
        press_area(
            row_id("checkpoint", at),
            format!("{name}, {time}, {files}"),
            theme,
        )
        .w_full()
        .px(px(8.))
        .py(px(5.))
        .border_color(theme.border)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name))
                .child(caption(files, theme).truncate()),
        )
        .when(omitted > 0, |this| {
            this.child(chip(
                format!("{} left out", plural(omitted, "file", "files")),
                Tone::Warn,
                theme,
            ))
        })
        .child(stats(turn, theme))
        .child(caption(time, theme).flex_none())
        .on_click(cx.listener(move |view, _, window, cx| view.select(at, window, cx)))
        .into_any_element()
    }

    fn draw_detail(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(selected) = &self.selected else {
            return div().into_any_element();
        };
        let turn = &selected.turn;
        let has_previous = previous_turn(self.turns(), &turn.id).is_some();
        let quiet = |text: &str| caption(with_unseen_shown(text), theme);
        let facts = [turn.branch.as_deref(), turn.event.as_deref()]
            .into_iter()
            .flatten();
        let session = turn.session_id.as_deref().filter(|id| !id.is_empty());
        let notes = omission_notes(&turn.omissions);
        let left_out = (!notes.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(notice(
                    "checkpoint-omissions",
                    "Checkpoint omissions",
                    Tone::Warn,
                    theme,
                ))
                .children(notes.iter().map(|note| quiet(note).px(px(28.))))
        });
        let restored = selected.restored.as_ref().map(|done| {
            let undo = done.op_snapshot_ref.clone();
            let text = format!(
                "Restored snapshot {}. Undo reference: {}",
                short_hash(&done.commit),
                with_unseen_shown(&undo)
            );
            notice("checkpoint-restored", text, Tone::Ok, theme).child(
                button(
                    "checkpoint-copy-undo",
                    "Copy reference",
                    Tone::Neutral,
                    theme,
                )
                .on_click(move |_, _, cx| copy(&undo, cx)),
            )
        });
        let problem = selected
            .problem
            .as_ref()
            .map(|text| notice("checkpoint-problem", text.clone(), Tone::Danger, theme));
        let choice = (has_previous && turn.parent.is_some()).then(|| {
            let side =
                |id: &'static str, label: &'static str, previous: bool, cx: &mut Context<Self>| {
                    segment(id, label, selected.against_previous == previous, theme).on_click(
                        cx.listener(move |view, _, window, cx| view.compare(previous, window, cx)),
                    )
                };
            let first = side("checkpoint-previous", "Previous turn", true, cx);
            let second = side("checkpoint-head", "Since HEAD", false, cx);
            div().flex().child(
                segments("checkpoint-base", "Diff base", theme)
                    .child(first)
                    .child(second),
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(problem)
            .children(restored)
            .child(div().font_weight(FontWeight::MEDIUM).child(turn_name(turn)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .child(caption(turn_time(turn.created_at, now_seconds()), theme))
                    .children(facts.map(quiet))
                    .children(session.map(|id| quiet(&format!("session {id}"))))
                    .child(stats(turn, theme)),
            )
            .children(choice)
            .children(left_out)
            .into_any_element()
    }

    fn draw_diff_state(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(selected) = &self.selected else {
            return div().into_any_element();
        };
        match &selected.diff {
            Load::Idle => {
                let text =
                    "Initial checkpoint has no parent commit or earlier turn to diff against.";
                notice("checkpoint-first", text, Tone::Neutral, theme).into_any_element()
            }
            Load::Loading { .. } => loading(
                "checkpoint-diff-loading",
                "Loading turn diff\u{2026}",
                theme,
                cx,
            )
            .into_any_element(),
            Load::Failed { message, .. } => {
                let retry = button("checkpoint-diff-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|view, _, window, cx| view.read_diff(window, cx)));
                let why = with_unseen_shown(message);
                failure(
                    "checkpoint-diff-failed",
                    "Couldn't read the turn's changes",
                    why,
                    retry,
                    theme,
                )
                .into_any_element()
            }
            Load::Ready(shown) => {
                let diff = &shown.diff;
                let mut notes = Vec::new();
                if diff.redacted {
                    let text =
                        "Potential secrets/env values were redacted before rendering this diff.";
                    notes.push(notice("checkpoint-redacted", text, Tone::Warn, theme));
                }
                if diff.truncated {
                    let text = "Diff output exceeded the inline preview cap and was truncated.";
                    notes.push(notice("checkpoint-cut", text, Tone::Warn, theme));
                }
                let range = format!(
                    "{} \u{2192} {}",
                    short_hash(&diff.base_commit),
                    short_hash(&diff.commit)
                );
                let files = if shown.files.is_empty() {
                    "No textual diff recorded for this turn.".to_string()
                } else {
                    plural(shown.files.len(), "file", "files")
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .children(notes)
                    .child(caption(format!("{range} \u{b7} {files}"), theme))
                    .into_any_element()
            }
        }
    }

    fn draw_file(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected.as_ref();
        let Some(file) = selected.and_then(|selected| selected.diff.value()?.files.get(at)) else {
            return div().into_any_element();
        };
        let open = selected.is_some_and(|selected| selected.open.contains(&at));
        let name = if file.path.is_empty() {
            "(unnamed file)".into()
        } else {
            with_unseen_shown(&file.path)
        };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(TEXT_META)
            .child(
                disclosure(row_id("checkpoint-file", at), name, open, theme)
                    .flex_shrink(1.)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(selected) = &mut view.selected {
                            if !selected.open.remove(&at) {
                                selected.open.insert(at);
                            }
                        }
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(theme.ok)
                    .child(format!("+{}", file.added)),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(theme.danger)
                    .child(format!("\u{2212}{}", file.removed)),
            )
            .into_any_element()
    }
}

fn turn_name(turn: &TurnCheckpointSummary) -> String {
    with_unseen_shown(if turn.label.is_empty() {
        &turn.id
    } else {
        &turn.label
    })
}

/// Counts that were cut at capture are marked as such.
fn stats(turn: &TurnCheckpointSummary, theme: &Theme) -> gpui::Div {
    let about = (!turn.stats_complete).then(|| div().text_color(theme.muted).child("at least"));
    div()
        .flex()
        .flex_none()
        .gap(px(5.))
        .text_size(TEXT_META)
        .font_family(CODE_FONT)
        .children(about)
        .child(
            div()
                .text_color(theme.ok)
                .child(format!("+{}", turn.additions)),
        )
        .child(
            div()
                .text_color(theme.danger)
                .child(format!("\u{2212}{}", turn.deletions)),
        )
}

impl Render for CheckpointsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        self.blocks = self.lay_out(cx);
        let blocks = self.blocks.len();
        let bar = toolbar(&theme).child(icon(Icon::History, px(16.), theme.accent));
        let bar = match &self.selected {
            Some(selected) => {
                let busy = self.restoring.then_some("A checkpoint is being restored.");
                let label = if self.restoring {
                    "Restoring\u{2026}"
                } else {
                    "Restore"
                };
                let back = cx.listener(|view, _, window, cx| view.back(window, cx));
                let restore = cx.listener(|view, _, window, cx| view.ask_restore(window, cx));
                bar.child(button_if(
                    "checkpoints-back",
                    "Turns",
                    Tone::Neutral,
                    busy,
                    &theme,
                    back,
                ))
                .child(
                    caption(short_hash(&selected.turn.commit).to_string(), &theme)
                        .font_family(CODE_FONT),
                )
                .child(div().flex_1())
                .child(button_if(
                    "checkpoint-restore",
                    label,
                    Tone::Neutral,
                    busy,
                    &theme,
                    restore,
                ))
            }
            None => {
                let reading = self
                    .list
                    .is_loading()
                    .then_some("The checkpoints are being read.");
                let reload = cx.listener(|view, _, window, cx| view.reload(window, cx));
                bar.child(heading("Turn checkpoints", 2, &theme))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .max_w(px(360.))
                            .child(self.query.clone()),
                    )
                    .child(div().flex_1())
                    .child(button_if(
                        "checkpoints-refresh",
                        "Refresh",
                        Tone::Neutral,
                        reading,
                        &theme,
                        reload,
                    ))
            }
        };
        surface("checkpoints", "Turn checkpoints", &theme)
            .track_focus(&self.focus)
            .key_context("Surface Checkpoints")
            .on_action(cx.listener(|view, _: &Back, window, cx| view.back(window, cx)))
            .child(bar)
            .child(div().h(px(8.)).flex_none())
            .child(self.page.draw(blocks, cx, Self::draw_block))
            .children(self.asking.dialog())
    }
}
