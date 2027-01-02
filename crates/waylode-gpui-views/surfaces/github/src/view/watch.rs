// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs and rollouts over time: a strip with their outcome and length, and the
//! clock that looks again while one of them moves.

use std::time::Duration;

use gpui::{div, prelude::*, px, Context, Div, Hsla, Task, Window};
use waylode_gpui_views::kit::format::{now_seconds, short_hash};
use waylode_gpui_views::kit::theme::TEXT_META;
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, dot, empty, list_row, notice, stacked_bar, tip, Tone,
};
use waylode_gpui_views::kit::Theme;

use super::desk::Seat;
use super::parts::{column, line, more_rows, panel, section_title};
use crate::model::delivery::{
    bar_part, format_seconds, longest, median, verdict_rate, Poll, PollStep, TimelineRow,
};
use crate::model::runs::{preview_len, Phase};
use crate::model::text::{failure, web_address};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Live {
    #[default]
    Idle,
    On,
    /// Looking again stopped, and why.
    Paused(String),
}

#[derive(Default)]
pub struct Watch {
    poll: Poll,
    pub live: Live,
    moving: bool,
    asking: bool,
    timer: Option<Task<()>>,
    clock: Option<Task<()>>,
}

/// A view that looks again on its own while something in it moves.
pub trait Watches: Seat {
    fn watch(&mut self) -> &mut Watch;
    /// Whether something is still on its way.
    fn moving(&self) -> bool;
    /// Whether the view is on screen. Nothing is asked while it is not.
    fn is_active(&self) -> bool;
    /// Asks once and calls [`Self::looked`] with whether an answer came.
    fn look(&mut self, cx: &mut Context<Self>);

    /// Call when the rows changed or the view came back on screen.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let (moving, active) = (self.moving(), self.is_active());
        let watch = self.watch();
        if watch.moving && !moving {
            watch.poll.reset();
        }
        watch.moving = moving;
        let wait = match watch.poll.next(moving, now_seconds()) {
            PollStep::Wait(wait) => wait,
            step => {
                watch.timer = None;
                watch.live = match step {
                    PollStep::Paused(why) => Live::Paused(why),
                    _ => Live::Idle,
                };
                return;
            }
        };
        watch.live = Live::On;
        if !active {
            watch.timer = None;
            return;
        }
        if watch.timer.is_none() && !watch.asking {
            watch.timer = Some(cx.spawn(async move |this, cx| {
                let wait = Duration::from_millis(wait);
                cx.background_executor().timer(wait).await;
                // An error here means that the view is gone.
                let _ = this.update(cx, |this, cx| {
                    this.watch().timer = None;
                    if this.is_active() {
                        this.watch().asking = true;
                        this.look(cx);
                    }
                });
            }));
        }
        if self.watch().clock.is_none() {
            self.watch().clock = Some(cx.spawn(async move |this, cx| loop {
                let second = Duration::from_secs(1);
                cx.background_executor().timer(second).await;
                let on = this.update(cx, |this, cx| {
                    cx.notify();
                    let on = this.is_active() && this.watch().live == Live::On;
                    if !on {
                        this.watch().clock = None;
                    }
                    on
                });
                if !on.unwrap_or(false) {
                    return;
                }
            }));
        }
    }

    fn looked(&mut self, ok: bool, cx: &mut Context<Self>) {
        let watch = self.watch();
        watch.asking = false;
        watch.poll.polled(ok, now_seconds());
        self.follow(cx);
    }

    /// A person asked for a new read, so a pause is over.
    fn start_over(&mut self, cx: &mut Context<Self>) {
        self.watch().poll.reset();
        self.follow(cx);
    }
}

pub fn phase_ink(phase: Phase, theme: &Theme) -> Hsla {
    match phase {
        Phase::SettledOk => theme.ok,
        Phase::SettledBad => theme.danger,
        Phase::InFlight => theme.warn,
        Phase::Unknown => theme.muted,
    }
}

pub struct Strip<'a> {
    pub title: &'static str,
    pub rows: &'a [TimelineRow],
    pub now: i64,
    pub checked: bool,
    pub truncated: bool,
    pub error: Option<&'a str>,
    /// Many of them, such as `runs`.
    pub noun: &'static str,
    pub live: &'a Live,
    pub expanded: bool,
}

/// `key` names the strip and is open on the desk when all of it shows.
pub fn timeline<V: Seat>(
    key: &'static str,
    strip: Strip,
    theme: &Theme,
    cx: &mut Context<V>,
    rescan: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> Div {
    let (rows, now, noun) = (strip.rows, strip.now, strip.noun);
    let mut out = panel(theme).child(
        line()
            .child(section_title(strip.title))
            .when(*strip.live == Live::On, |this| {
                this.child(chip("Live", Tone::Info, theme))
            }),
    );
    if let Live::Paused(why) = strip.live {
        let text = format!("Live updates paused — {why}");
        out = out.child(notice(format!("{key}-paused"), text, Tone::Warn, theme));
    }
    if !strip.checked {
        let why = failure("read", noun, strip.error.unwrap_or_default());
        let text = format!("{why} This is not an absence of {noun}.");
        return out.child(
            notice(format!("{key}-unread"), text, Tone::Muted, theme).child(
                button(format!("{key}-rescan"), "Rescan", Tone::Neutral, theme)
                    .on_click(cx.listener(move |this, _, window, cx| rescan(this, window, cx))),
            ),
        );
    }
    if rows.is_empty() {
        let title = format!("No {noun} recorded for this repository");
        let hint = "They appear here once one has finished.";
        return out.child(empty(format!("{key}-empty"), title, hint, theme));
    }
    let rate = verdict_rate(rows);
    let passed = match rate.percent {
        None => format!("Passed: no judged {noun}"),
        Some(percent) => format!(
            "Passed: {percent}% ({}/{})",
            rate.passed,
            rate.passed + rate.failed
        ),
    };
    let middle = match median(rows, now) {
        Some((seconds, count)) => {
            format!("Median: {} (n={count})", format_seconds(Some(seconds)))
        }
        None => format!("Median: {} (n=0)", format_seconds(None)),
    };
    let capped = if strip.truncated {
        " (capped — more exist)"
    } else {
        ""
    };
    out = out
        .child(
            line()
                .gap(px(12.))
                .child(caption(passed, theme))
                .child(caption(middle, theme))
                .when(rate.unjudged > 0, |this| {
                    this.child(caption(format!("Unjudged: {}", rate.unjudged), theme))
                })
                .child(caption(
                    format!("Sample: last {}{capped}", rows.len()),
                    theme,
                )),
        )
        .child(stacked_bar(
            rows.iter()
                .map(|row| (1., phase_ink(row.phase, theme)))
                .collect(),
            px(6.),
        ));
    let longest = longest(rows, now);
    let shown = preview_len(rows.len(), strip.expanded);
    let mut tiles = div().flex().flex_wrap().gap(px(6.));
    for (at, row) in rows.iter().take(shown).enumerate() {
        let (ink, seconds) = (phase_ink(row.phase, theme), row.seconds(now));
        let (name, length) = (row.glance_name(), format_seconds(seconds));
        let part = bar_part(seconds, longest);
        let label = format!("{name} {} {length}", row.phase.glance());
        let (id, url) = (
            format!("{key}-row-{at}"),
            web_address(&row.url).map(str::to_string),
        );
        let body = column()
            .gap(px(3.))
            .flex_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(TEXT_META)
                    .child(dot(ink))
                    .child(div().text_color(ink).child(row.phase.glance()))
                    .child(div().flex_1())
                    .child(length),
            )
            .child(
                div()
                    .h(px(3.))
                    .rounded(px(2.))
                    .bg(theme.border)
                    .children(part.map(|part| {
                        div()
                            .h_full()
                            .rounded(px(2.))
                            .w(gpui::relative(part))
                            .bg(ink)
                    })),
            )
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .text_size(TEXT_META)
                    .text_color(theme.muted)
                    .child(div().truncate().child(name))
                    .when(!row.commit_sha.is_empty(), |this| {
                        this.child(short_hash(&row.commit_sha).to_string())
                    }),
            );
        let frame = match url {
            Some(url) => list_row(id, label, false, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.open_url(&url, cx))),
            None => div().id(gpui::SharedString::from(id)),
        };
        tiles = tiles.child(
            frame
                .flex()
                .w(px(108.))
                .p(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border)
                .tooltip(tip(row.glance_title()))
                .child(body),
        );
    }
    out.child(tiles)
        .children(more_rows(key, rows.len(), strip.expanded, noun, theme, cx))
}
