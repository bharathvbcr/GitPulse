// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use gpui::{div, prelude::*, px, AnyElement, Role};
use waylode_gpui_views::kit::widgets::{chip, tip, Tone};
use waylode_gpui_views::kit::Theme;

use super::badge::{freshness_badge, session_badge, BadgeTone, Kind};
use crate::text::with_unseen_shown;
use crate::wire::ProvenanceFreshness;

/// What is recorded for a commit, and who wrote it. Nothing for a commit that is
/// known to carry no record.
pub fn freshness_chip(id: &str, row: &ProvenanceFreshness, theme: &Theme) -> Option<AnyElement> {
    let badge = freshness_badge(row);
    if !badge.kind.is_noteworthy() {
        return None;
    }
    let tone = match badge.kind.tone() {
        BadgeTone::Good => Tone::Ok,
        BadgeTone::Warn => Tone::Warn,
        BadgeTone::Bad => Tone::Danger,
        BadgeTone::Muted => Tone::Neutral,
    };
    let part = |key: &str, label: String, detail: String, tone: Tone| {
        let (id, detail) = (format!("{key}-{id}"), with_unseen_shown(&detail));
        let label = with_unseen_shown(&label);
        div()
            .id(id.clone())
            .debug_selector(move || id.clone())
            .role(Role::Label)
            .aria_label(format!("{label}: {detail}"))
            .flex_none()
            .tooltip(tip(detail))
            .child(chip(label, tone, theme))
    };
    // That one names the session itself.
    let session = session_badge(row).filter(|_| badge.kind != Kind::Agent);
    let session = session.map(|it| part("session", it.label, it.detail, Tone::Primary));
    let chips = div().flex().flex_none().gap(px(6.));
    let chips = chips
        .child(part("freshness", badge.label, badge.detail, tone))
        .children(session);
    Some(chips.into_any_element())
}
