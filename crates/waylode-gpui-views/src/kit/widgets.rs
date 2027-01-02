// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Controls. Each is a function that returns an element, so the caller adds
//! its handler: `button("save", "Save", Tone::Primary, &theme).on_click(...)`.
//!
//! Every control has a role, a name, a place in the Tab order, a visible focus
//! ring and a `debug_selector` equal to its id, which tests click by.

use gpui::{
    actions, canvas, div, fill, point, prelude::*, px, relative, size, Animation, AnimationExt,
    AnyElement, App, Bounds, Div, Hsla, Pixels, Role, SharedString, Stateful, Toggled, Window,
};
use std::time::Duration;

use super::icon::{icon, Icon};
use super::theme::{Theme, CODE_FONT, TEXT_BODY, TEXT_HEAD, TEXT_META, TEXT_MICRO, UI_FONT};

actions!(
    waylode_kit,
    [
        /// Moves to the next control.
        FocusNext,
        /// Moves to the previous control.
        FocusPrevious
    ]
);

/// The key context of a view that moves through its controls with Tab.
pub const SURFACE: &str = "Surface";

pub(super) fn bind_keys(cx: &mut App) {
    super::bind(
        cx,
        SURFACE,
        vec![
            ("tab", Box::new(FocusNext)),
            ("shift-tab", Box::new(FocusPrevious)),
        ],
    );
}

/// The outermost element of a view: its font, colours and Tab order.
pub fn surface(id: &'static str, label: impl Into<SharedString>, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .key_context(SURFACE)
        .role(Role::Region)
        .aria_label(label.into())
        .on_action(|_: &FocusNext, window: &mut Window, cx: &mut App| window.focus_next(cx))
        .on_action(|_: &FocusPrevious, window: &mut Window, cx: &mut App| window.focus_prev(cx))
        .size_full()
        .flex()
        .flex_col()
        .min_h_0()
        .min_w_0()
        .bg(theme.bg)
        .text_color(theme.text)
        .text_size(TEXT_BODY)
        .font_family(UI_FONT)
}

/// What a control means, which picks its colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Neutral,
    Primary,
    Ok,
    Warn,
    Danger,
    Info,
    Muted,
}

impl Tone {
    /// The colour of its text or icon on the page.
    pub fn ink(self, theme: &Theme) -> Hsla {
        match self {
            Self::Neutral => theme.text,
            Self::Primary => theme.accent,
            Self::Ok => theme.ok,
            Self::Warn => theme.warn,
            Self::Danger => theme.danger,
            Self::Info => theme.info,
            Self::Muted => theme.muted,
        }
    }
}

/// An id made from a word and a number or name, for rows of a list.
pub fn row_id(prefix: &str, key: impl std::fmt::Display) -> SharedString {
    format!("{prefix}-{key}").into()
}

/// What every control starts from: an id that tests click by, a name, a place
/// in the Tab order and a focus ring. Give it a role.
pub fn control(id: impl Into<SharedString>, label: SharedString, theme: &Theme) -> Stateful<Div> {
    let id = id.into();
    let accent = theme.accent;
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .aria_label(label)
        .focusable()
        .tab_stop(true)
        .flex()
        .flex_none()
        .items_center()
        .cursor_pointer()
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(move |style| style.border_color(accent))
}

/// A button with words. `Tone::Primary` and `Tone::Danger` are filled.
pub fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    tone: Tone,
    theme: &Theme,
) -> Stateful<Div> {
    let label = label.into();
    let (ground, ink) = match tone {
        Tone::Primary => (theme.accent, theme.on_accent),
        Tone::Danger => (theme.tint(theme.danger), theme.danger),
        _ => (theme.surface, tone.ink(theme)),
    };
    let edge = match tone {
        Tone::Primary => theme.accent,
        Tone::Danger => theme.danger.opacity(0.5),
        _ => theme.border,
    };
    let over = if tone == Tone::Primary {
        theme.accent.opacity(0.85)
    } else if tone == Tone::Danger {
        theme.danger.opacity(0.28)
    } else {
        theme.hover
    };
    let ring = if tone == Tone::Primary {
        theme.text
    } else {
        theme.accent
    };
    control(id, label.clone(), theme)
        .role(Role::Button)
        .gap(px(5.))
        .h(px(24.))
        .px(px(10.))
        .rounded_full()
        .border_color(edge)
        .bg(ground)
        .text_color(ink)
        .text_size(TEXT_BODY)
        .hover(move |style| style.bg(over))
        .focus_visible(move |style| style.border_color(ring))
        .child(label)
}

/// A button that cannot be pressed, and why: the reason is its tooltip and is
/// read out. Give this instead of leaving the control out.
pub fn disabled_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    why: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let (id, label, why) = (id.into(), label.into(), why.into());
    let ring = theme.accent;
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        // It keeps the keyboard, which a button loses when its press turns it off.
        .focusable()
        .focus_visible(move |style| style.border_color(ring))
        .role(Role::Button)
        .aria_label(format!("{label}, unavailable: {why}"))
        .flex()
        .flex_none()
        .items_center()
        .h(px(24.))
        .px(px(10.))
        .rounded_full()
        .border_1()
        .border_color(theme.border)
        .text_color(theme.muted)
        .text_size(TEXT_BODY)
        .opacity(0.6)
        .tooltip(tip(why))
        .child(label)
}

/// A square button with only an icon. `label` is its name and tooltip.
pub fn icon_button(
    id: impl Into<SharedString>,
    shape: Icon,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let label = label.into();
    icon_button_with_tip(id, shape, label.clone(), label, theme)
}

/// An [`icon_button`] whose tooltip says more than its name. An element takes
/// one tooltip only: a second `.tooltip(...)` panics.
pub fn icon_button_with_tip(
    id: impl Into<SharedString>,
    shape: Icon,
    label: impl Into<SharedString>,
    words: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let over = theme.hover;
    control(id, label.into(), theme)
        .role(Role::Button)
        .justify_center()
        .size(px(24.))
        .rounded(px(6.))
        .hover(move |style| style.bg(over))
        .tooltip(tip(words))
        .child(icon(shape, px(14.), theme.muted))
}

/// Words that act like a link inside a view.
pub fn link(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let label = label.into();
    control(id, label.clone(), theme)
        .role(Role::Link)
        .rounded(px(3.))
        .text_color(theme.accent)
        .hover(|style| style.underline())
        .child(label)
}

/// A small label: a state, a count, a kind.
pub fn chip(label: impl Into<SharedString>, tone: Tone, theme: &Theme) -> Div {
    let ink = tone.ink(theme);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(3.))
        .h(px(17.))
        .px(px(6.))
        .rounded_full()
        .bg(theme.tint(ink))
        .text_color(ink)
        .text_size(TEXT_MICRO)
        .whitespace_nowrap()
        .child(label.into())
}

/// A chip that filters or toggles, with its state in colour and for screen
/// readers.
pub fn toggle_chip(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let label = label.into();
    let over = theme.hover;
    control(id, label.clone(), theme)
        .role(Role::Button)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .gap(px(4.))
        .h(px(22.))
        .px(px(8.))
        .rounded_full()
        .text_size(TEXT_META)
        .border_color(if on { theme.accent } else { theme.border })
        .text_color(if on { theme.accent } else { theme.muted })
        .when(on, |this| this.bg(theme.tint(theme.accent)))
        .hover(move |style| style.bg(over))
        .child(label)
}

/// An on and off switch with its words beside it.
pub fn switch(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let label = label.into();
    control(id, label.clone(), theme)
        .role(Role::Switch)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .gap(px(8.))
        .rounded(px(6.))
        .p(px(2.))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .w(px(28.))
                .h(px(16.))
                .p(px(2.))
                .rounded_full()
                .bg(if on { theme.accent } else { theme.border })
                .when(on, |this| this.justify_end())
                .child(div().size(px(12.)).rounded_full().bg(if on {
                    theme.on_accent
                } else {
                    theme.text
                })),
        )
        .child(div().min_w_0().child(label))
}

/// A box to tick. `None` is the mixed state.
pub fn checkbox(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: Option<bool>,
    theme: &Theme,
) -> Stateful<Div> {
    let label = label.into();
    let filled = on != Some(false);
    control(id, label.clone(), theme)
        .role(Role::CheckBox)
        .aria_toggled(match on {
            Some(true) => Toggled::True,
            Some(false) => Toggled::False,
            None => Toggled::Mixed,
        })
        .gap(px(7.))
        .rounded(px(4.))
        .p(px(2.))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(14.))
                .rounded(px(3.))
                .border_1()
                .border_color(if filled { theme.accent } else { theme.border })
                .when(filled, |this| this.bg(theme.accent))
                .when(on == Some(true), |this| {
                    this.child(icon(Icon::Check, px(10.), theme.on_accent))
                })
                .when(on.is_none(), |this| {
                    this.child(div().w(px(7.)).h(px(2.)).bg(theme.on_accent))
                }),
        )
        .child(div().min_w_0().child(label))
}

/// One of several choices joined in a bar. Put them in [`segments`].
pub fn segment(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let label = label.into();
    let over = theme.hover;
    control(id, label.clone(), theme)
        .role(Role::Tab)
        .aria_selected(on)
        .gap(px(4.))
        .h(px(22.))
        .px(px(10.))
        .rounded_full()
        .text_color(if on { theme.text } else { theme.muted })
        .when(on, |this| this.bg(theme.bg).shadow_sm())
        .when(!on, |this| this.hover(move |style| style.bg(over)))
        .child(label)
}

/// A choice from a list: its name, what is chosen, and an arrow. Open a
/// [`super::menu::OpenMenu`] on click, with the chosen row `checked`.
pub fn select(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    chosen: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let (label, chosen) = (label.into(), chosen.into());
    let over = theme.hover;
    control(id, format!("{label}: {chosen}").into(), theme)
        .role(Role::ComboBox)
        .gap(px(5.))
        .h(px(24.))
        .max_w(px(320.))
        .px(px(8.))
        .rounded(px(6.))
        .border_color(theme.border)
        .bg(theme.surface)
        .hover(move |style| style.bg(over))
        .child(div().min_w_0().truncate().child(chosen))
        .child(icon(Icon::ChevronDown, px(12.), theme.muted))
}

/// The bar [`segment`]s sit in.
pub fn segments(id: &'static str, label: impl Into<SharedString>, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::TabList)
        .aria_label(label.into())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded_full()
        .bg(theme.hover)
}

/// The bar over a view: its name on the left, its controls after it.
pub fn toolbar(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .min_h(px(36.))
        .px(px(10.))
        .py(px(5.))
        .border_b_1()
        .border_color(theme.border)
}

/// A heading that screen readers can jump to. Levels start at 1.
pub fn heading(text: impl Into<SharedString>, level: usize, _: &Theme) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(SharedString::from(format!("heading-{text}")))
        .role(Role::Heading)
        .aria_level(level)
        .aria_label(text.clone())
        .text_size(match level {
            1 => TEXT_HEAD,
            2 => super::theme::TEXT_TITLE,
            _ => TEXT_BODY,
        })
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text)
}

/// A rounded box that groups what belongs together.
pub fn card(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(12.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface)
}

/// Words in the code font.
pub fn code(text: impl Into<SharedString>) -> Div {
    div().font_family(CODE_FONT).child(text.into())
}

/// Muted small words: a date, a caption, an explanation.
pub fn caption(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(TEXT_META)
        .text_color(theme.muted)
        .child(text.into())
}

/// Something the person should know, with a line of actions after it. It is
/// announced, and its words are its name.
pub fn notice(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    tone: Tone,
    theme: &Theme,
) -> Stateful<Div> {
    let (id, text, ink) = (id.into(), text.into(), tone.ink(theme));
    let shape = match tone {
        Tone::Danger => Icon::AlertCircle,
        Tone::Warn => Icon::AlertTriangle,
        Tone::Ok => Icon::CheckCircle2,
        _ => Icon::Info,
    };
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .role(if tone == Tone::Danger {
            Role::Alert
        } else {
            Role::Status
        })
        .aria_label(text.clone())
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .py(px(6.))
        .rounded(px(8.))
        .bg(theme.tint(ink))
        .child(icon(shape, px(14.), ink))
        .child(div().flex_1().min_w(px(120.)).child(text))
}

/// A pane with nothing in it, and what that means. Never use it for a read that
/// failed: that is [`failure`].
pub fn empty(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let (id, title, detail) = (id.into(), title.into(), detail.into());
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .role(Role::Status)
        .aria_label(format!("{title}. {detail}"))
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .p(px(24.))
        .text_center()
        .child(div().text_color(theme.text).child(title))
        .child(caption(detail, theme).max_w(px(420.)))
}

/// A read that failed, with its reason and a button to try again. The caller
/// gives the button its handler.
pub fn failure(
    id: impl Into<SharedString>,
    what: impl std::fmt::Display,
    why: impl std::fmt::Display,
    retry: Stateful<Div>,
    theme: &Theme,
) -> Stateful<Div> {
    let why = why.to_string();
    let why = super::format::without_trailing_period(&why);
    notice(id, format!("{what}: {why}."), Tone::Danger, theme).child(retry)
}

/// A turning ring, still when the person asked for less motion.
pub fn spinner(id: impl Into<SharedString>, side: Pixels, theme: &Theme, cx: &App) -> AnyElement {
    let ring = icon(Icon::LoaderCircle, side, theme.muted);
    if cx.reduce_motion() {
        return ring.into_any_element();
    }
    ring.with_animation(
        gpui::ElementId::Name(id.into()),
        Animation::new(Duration::from_millis(900)).repeat(),
        |ring, at| ring.with_transformation(gpui::Transformation::rotate(gpui::percentage(at))),
    )
    .into_any_element()
}

/// A pane that is being read for the first time.
pub fn loading(
    id: impl Into<SharedString>,
    what: impl Into<SharedString>,
    theme: &Theme,
    cx: &App,
) -> Stateful<Div> {
    let (id, what) = (id.into(), what.into());
    let ring = spinner(format!("{id}-ring"), px(14.), theme, cx);
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .role(Role::Status)
        .aria_label(what.clone())
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .p(px(24.))
        .text_color(theme.muted)
        .child(ring)
        .child(what)
}

/// How much of something is done or used, from 0 to 1.
pub fn meter(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    part: f32,
    tone: Tone,
    theme: &Theme,
) -> Stateful<Div> {
    let part = if part.is_finite() {
        part.clamp(0., 1.)
    } else {
        0.
    };
    div()
        .id(id.into())
        .role(Role::Meter)
        .aria_label(label.into())
        .aria_min_numeric_value(0.)
        .aria_max_numeric_value(100.)
        .aria_numeric_value(f64::from(part * 100.))
        .flex_none()
        .h(px(5.))
        .w_full()
        .rounded_full()
        .overflow_hidden()
        .bg(theme.hover)
        .child(
            div()
                .h_full()
                .w(relative(part))
                .rounded_full()
                .bg(tone.ink(theme)),
        )
}

/// A name and its value on one line.
pub fn fact(name: impl Into<SharedString>, value: impl IntoElement, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .min_w_0()
        .child(div().flex_none().text_color(theme.muted).child(name.into()))
        .child(div().min_w_0().truncate().child(value))
}

/// A row of a list that can be chosen. The caller adds the click handler.
pub fn list_row(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let id = id.into();
    let over = theme.hover;
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .role(Role::ListBoxOption)
        .aria_label(label.into())
        .aria_selected(selected)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .min_w_0()
        .h(theme.row_height())
        .px(px(8.))
        .rounded(px(6.))
        .cursor_pointer()
        .when(selected, |this| this.bg(theme.selection))
        .when(!selected, |this| this.hover(move |style| style.bg(over)))
}

/// The head of a part that folds.
pub fn disclosure(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    open: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let label = label.into();
    let shape = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let over = theme.hover;
    control(id, label.clone(), theme)
        .role(Role::Button)
        .aria_expanded(open)
        .gap(px(5.))
        .h(px(24.))
        .px(px(4.))
        .rounded(px(6.))
        .hover(move |style| style.bg(over))
        .child(icon(shape, px(12.), theme.muted))
        .child(
            div()
                .font_weight(gpui::FontWeight::MEDIUM)
                .min_w_0()
                .truncate()
                .child(label),
        )
}

/// A dot of one colour. Say what it means in words beside it or in the name of
/// the row.
pub fn dot(color: Hsla) -> Div {
    div().flex_none().size(px(7.)).rounded_full().bg(color)
}

/// A thin line between two parts.
pub fn divider(theme: &Theme) -> Div {
    div().flex_none().h(px(1.)).w_full().bg(theme.border)
}

/// Part of the way along a bar, drawn from several parts that add up to the
/// whole. Zero parts are left out.
pub fn stacked_bar(parts: Vec<(f32, Hsla)>, height: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let sum: f32 = parts.iter().map(|(part, _)| part.max(0.)).sum();
            if sum <= 0. {
                return;
            }
            let mut left = bounds.left();
            for (part, color) in &parts {
                let width = bounds.size.width * (part.max(0.) / sum);
                let area = Bounds::new(point(left, bounds.top()), size(width, bounds.size.height));
                window.paint_quad(fill(area, *color));
                left += width;
            }
        },
    )
    .w_full()
    .h(height)
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        div()
            .max_w(px(360.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_color(theme.text)
            .text_size(TEXT_META)
            .font_family(UI_FONT)
            .shadow_md()
            .child(self.0.clone())
    }
}

/// A tooltip of plain words, for `.tooltip(...)`.
pub fn tip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Tip(text.clone())).into()
}
