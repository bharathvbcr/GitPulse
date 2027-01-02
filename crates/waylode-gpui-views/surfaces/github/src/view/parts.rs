// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Small pieces that more than one of these views draws.

use gpui::{div, prelude::*, px, AnyElement, Context, Div, Hsla, SharedString, Stateful};
use waylode_gpui_views::kit::format::{date_time, now_seconds, parse_rfc3339, relative_time};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{button, caption, card, chip, icon_button, link, tip, Tone};
use waylode_gpui_views::kit::{Icon, Theme};

use super::desk::Seat;
use crate::model::facts::{author_name, Fact};
use crate::model::text::{expand_label, web_address, LIST_PREVIEW_ROWS};

pub fn column() -> Div {
    div().flex().flex_col().gap(px(6.)).min_w_0()
}

/// Things beside each other that wrap when there is no room.
pub fn line() -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .min_w_0()
}

pub fn panel(theme: &Theme) -> Div {
    card(theme)
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(10.))
        .min_w_0()
}

pub fn fact_chip(fact: &Fact, theme: &Theme) -> Div {
    chip(fact.label.clone(), fact.tone.widget(), theme)
}

pub fn ink(text: impl Into<SharedString>, color: Hsla) -> Div {
    div().flex_none().text_color(color).child(text.into())
}

/// `+12 −3`
pub fn churn(added: u64, removed: u64, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .gap(px(4.))
        .text_size(TEXT_META)
        .child(ink(format!("+{added}"), theme.ok))
        .child(ink(format!("−{removed}"), theme.danger))
}

/// How long ago, with the exact time in a tip.
pub fn when(
    id: impl Into<SharedString>,
    before: &str,
    at: &str,
    theme: &Theme,
) -> Option<AnyElement> {
    let at = parse_rfc3339(at)?;
    let said = format!("{before}{}", relative_time(at, now_seconds()));
    Some(
        caption(said, theme)
            .id(id.into())
            .tooltip(tip(date_time(at)))
            .into_any_element(),
    )
}

/// Who wrote something, when, and a link to it.
#[allow(clippy::too_many_arguments)]
pub fn byline<V: Seat>(
    key: &str,
    author: &str,
    at: &str,
    url: &str,
    what: &str,
    extra: Vec<AnyElement>,
    theme: &Theme,
    cx: &mut Context<V>,
) -> Div {
    let name = match author_name(author) {
        "" => "ghost",
        name => name,
    };
    let page = web_address(url).map(|url| {
        let url = url.to_string();
        link(format!("page-{key}"), "Open on GitHub", theme)
            .aria_label(format!("Open this {what} on GitHub"))
            .text_size(TEXT_META)
            .on_click(cx.listener(move |this, _, _, cx| this.open_url(&url, cx)))
    });
    line()
        .child(
            div()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(name.to_string()),
        )
        .children(extra)
        .children(when(format!("when-{key}"), "", at, theme))
        .child(div().flex_1())
        .children(page)
}

/// Lines of plain outside text, such as a log or a draft, in a box that scrolls.
pub fn text_box(
    id: impl Into<SharedString>,
    name: impl Into<SharedString>,
    text: &str,
    theme: &Theme,
) -> Stateful<Div> {
    let id = id.into();
    let lines = text.split('\n').map(|line| {
        let line = if line.is_empty() { "\u{a0}" } else { line };
        div().child(SharedString::from(line.to_string()))
    });
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .role(gpui::Role::Group)
        .aria_label(name.into())
        .max_h(px(260.))
        .overflow_y_scroll()
        .p(px(8.))
        .rounded(px(6.))
        .bg(theme.bg)
        .border_1()
        .border_color(theme.border)
        .font_family(CODE_FONT)
        .text_size(TEXT_META)
        .children(lines)
}

/// A name above some controls.
pub fn section_title(text: impl Into<SharedString>) -> Div {
    div()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn labelled(name: impl Into<SharedString>, field: impl IntoElement, theme: &Theme) -> Div {
    column()
        .gap(px(3.))
        .child(caption(name, theme))
        .child(field)
}

pub fn tone_of_bucket(bucket: &str) -> Tone {
    match bucket {
        "pass" => Tone::Ok,
        "fail" => Tone::Danger,
        "pending" => Tone::Warn,
        _ => Tone::Muted,
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// Shows the rest of a list, or folds it again. `key` is open on the desk when
/// all of it shows.
pub fn more_rows<V: Seat>(
    key: &'static str,
    total: usize,
    expanded: bool,
    noun: &str,
    theme: &Theme,
    cx: &mut Context<V>,
) -> Option<Stateful<Div>> {
    (total > LIST_PREVIEW_ROWS).then(|| {
        button(
            key,
            expand_label(total, expanded, noun),
            Tone::Neutral,
            theme,
        )
        .aria_expanded(expanded)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.desk().toggle(key);
            cx.notify();
        }))
    })
}

/// A button that opens a page of the web; nothing when it is not one.
pub fn page_button<V: Seat>(
    id: impl Into<SharedString>,
    name: impl Into<SharedString>,
    url: &str,
    theme: &Theme,
    cx: &mut Context<V>,
) -> Option<Stateful<Div>> {
    let url = web_address(url)?.to_string();
    Some(
        icon_button(id, Icon::ExternalLink, name, theme)
            .on_click(cx.listener(move |this, _, _, cx| this.open_url(&url, cx))),
    )
}

/// Names separated by commas.
pub fn split_names(raw: &str) -> Vec<String> {
    let names = raw.split(',').map(str::trim);
    names
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect()
}
