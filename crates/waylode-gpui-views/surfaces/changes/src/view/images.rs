// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! An image before and after a change. Ported from `ImageDiffViewer.svelte`.

use std::sync::Arc;

use gpui::{
    canvas, div, fill, img, point, prelude::*, px, relative, size, App, Bounds, Context, Div,
    Entity, EventEmitter, FocusHandle, Focusable, Hsla, Image, ImageFormat, ObjectFit, Role,
    SharedString, Window,
};
use waylode_gpui_views::kit::widgets::{
    button, caption, empty, failure, loading, segment, segments, Tone,
};
use waylode_gpui_views::kit::{icon, Icon, Load, Theme};

use super::parts::Slider;
use crate::reads::{ImageSide, Picture};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Canvas {
    Light,
    Dark,
    Grid,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Comparison {
    TwoUp,
    #[default]
    Swipe,
    Onion,
}

/// The images have to be read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadAgain;

struct Side {
    image: Option<Arc<Image>>,
    error: Option<String>,
}

pub struct ImageDiff {
    path: SharedString,
    sides: Load<[Side; 2]>,
    comparison: Comparison,
    canvas: Option<Canvas>,
    swipe: Entity<Slider>,
    opacity: Entity<Slider>,
    focus: FocusHandle,
}

impl EventEmitter<ReadAgain> for ImageDiff {}

fn decode(picture: Picture) -> Result<Arc<Image>, String> {
    let format = match picture.mime.as_str() {
        "image/png" => ImageFormat::Png,
        "image/jpeg" | "image/jpg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::Webp,
        "image/gif" => ImageFormat::Gif,
        "image/svg+xml" => ImageFormat::Svg,
        "image/bmp" | "image/x-ms-bmp" => ImageFormat::Bmp,
        "image/tiff" => ImageFormat::Tiff,
        "image/x-icon" | "image/vnd.microsoft.icon" => ImageFormat::Ico,
        other => return Err(format!("{other} images can't be drawn here")),
    };
    Ok(Arc::new(Image::from_bytes(format, picture.bytes)))
}

impl ImageDiff {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let swipe = cx.new(|cx| Slider::new("image-swipe", "Swipe comparison divider", 50., cx));
        let opacity = cx.new(|cx| Slider::new("image-opacity", "After-image opacity", 50., cx));
        for slider in [&swipe, &opacity] {
            cx.subscribe_in(slider, window, |_, _, _, _, cx| cx.notify())
                .detach();
        }
        Self {
            path: SharedString::default(),
            sides: Load::Idle,
            comparison: Comparison::default(),
            canvas: None,
            swipe,
            opacity,
            focus: cx.focus_handle(),
        }
    }

    pub fn start(&mut self, path: &str, cx: &mut Context<Self>) {
        self.path = path.to_string().into();
        self.sides = Load::Idle;
        self.sides.start();
        cx.notify();
    }

    pub fn show(&mut self, sides: [ImageSide; 2], cx: &mut Context<Self>) {
        let sides = sides.map(|side| match side.picture.map(decode) {
            Some(Ok(image)) => Side {
                image: Some(image),
                error: None,
            },
            Some(Err(why)) => Side {
                image: None,
                error: Some(why),
            },
            None => Side {
                image: None,
                error: side.error,
            },
        });
        self.sides.finish(Ok(sides));
        cx.notify();
    }

    pub fn comparison(&self) -> Comparison {
        self.comparison
    }

    fn canvas_of(&self, theme: &Theme) -> Canvas {
        self.canvas.unwrap_or(if theme.is_dark {
            Canvas::Dark
        } else {
            Canvas::Light
        })
    }

    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.canvas_of(theme);
        let canvases = [
            (Canvas::Light, "image-canvas-light", "Light"),
            (Canvas::Dark, "image-canvas-dark", "Dark"),
            (Canvas::Grid, "image-canvas-grid", "Grid"),
        ];
        let modes = [
            (Comparison::TwoUp, "image-2up", "2-up"),
            (Comparison::Swipe, "image-mode-swipe", "Swipe"),
            (Comparison::Onion, "image-onion", "Onion skin"),
        ];
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme.border)
            .child(icon(Icon::Image, px(14.), theme.accent))
            .child(div().flex_1().min_w_0().truncate().child(self.path.clone()))
            .child(
                segments("image-canvas", "Image canvas surface", theme).children(canvases.map(
                    |(canvas, id, label)| {
                        segment(id, label, on == canvas, theme).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.canvas = Some(canvas);
                                cx.notify();
                            },
                        ))
                    },
                )),
            )
            .child(
                segments("image-modes", "Image comparison mode", theme).children(modes.map(
                    |(mode, id, label)| {
                        segment(id, label, self.comparison == mode, theme).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.comparison = mode;
                                cx.notify();
                            },
                        ))
                    },
                )),
            )
    }

    fn stage(&self, side: f32, theme: &Theme) -> Div {
        let on = self.canvas_of(theme);
        let dark = on == Canvas::Dark || (on == Canvas::Grid && theme.is_dark);
        let (ground, square): (Hsla, Hsla) = if dark {
            (gpui::hsla(0., 0., 0.08, 1.), gpui::white().opacity(0.12))
        } else {
            (gpui::white(), gpui::black().opacity(0.09))
        };
        div()
            .relative()
            .flex_none()
            .size(px(side))
            .overflow_hidden()
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .bg(ground)
            .text_color(if dark { gpui::white() } else { gpui::black() })
            .when(on == Canvas::Grid, |this| {
                this.child(
                    canvas(
                        |_, _, _| (),
                        move |at, (), window, _| squares(at, square, window),
                    )
                    .absolute()
                    .size_full(),
                )
            })
    }

    fn picture(&self, image: &Arc<Image>, when: &str, side: f32) -> impl IntoElement {
        let label = SharedString::from(format!("{when} version of {}", self.path));
        div()
            .id(SharedString::from(format!("image-{when}")))
            .role(Role::Image)
            .aria_label(label)
            .absolute()
            .top_0()
            .left_0()
            .size(px(side))
            .child(
                img(image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(|| {
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child("couldn't be read: the image is damaged")
                            .into_any_element()
                    }),
            )
    }
}

fn squares(at: Bounds<gpui::Pixels>, ink: Hsla, window: &mut Window) {
    const SQUARE: f32 = 8.;
    let across = (f32::from(at.size.width) / SQUARE).ceil() as usize;
    let down = (f32::from(at.size.height) / SQUARE).ceil() as usize;
    for row in 0..down {
        for column in (row % 2..across).step_by(2) {
            let corner = point(px(column as f32 * SQUARE), px(row as f32 * SQUARE));
            let square = Bounds::new(at.origin + corner, size(px(SQUARE), px(SQUARE)));
            window.paint_quad(fill(square, ink));
        }
    }
}

const ABSENT: [&str; 2] = [
    "No previous version (added)",
    "No current version (deleted)",
];

/// What stands for a side without a picture.
fn absent(at: usize, side: &Side, theme: &Theme) -> Option<Div> {
    if side.image.is_some() {
        return None;
    }
    let why = side.error.as_ref();
    Some(
        div()
            .flex()
            .flex_col()
            .items_center()
            .child(caption(ABSENT[at], theme))
            .children(why.map(|why| caption(format!("couldn't be read: {why}"), theme))),
    )
}

impl Focusable for ImageDiff {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ImageDiff {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        const STAGE: f32 = 320.;
        let theme = Theme::of(window, cx);
        let body = div()
            .id("image-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(20.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.));
        let body = match self.sides.value() {
            None => body.child(loading("image-loading", "Loading images…", &theme, cx)),
            Some([old, new]) if old.image.is_none() && new.image.is_none() => {
                match new.error.as_ref().or(old.error.as_ref()) {
                    Some(why) => body.child(failure(
                        "image-failed",
                        "Couldn't read this image",
                        why,
                        button("image-retry", "Try again", Tone::Neutral, &theme)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ReadAgain))),
                        &theme,
                    )),
                    None => body.child(empty(
                        "image-none",
                        "No image on either side",
                        "This change has no image data to compare.",
                        &theme,
                    )),
                }
            }
            Some(sides @ [old, new]) => {
                let notes = || {
                    sides
                        .iter()
                        .enumerate()
                        .filter_map(|(at, side)| absent(at, side, &theme))
                };
                match self.comparison {
                    Comparison::TwoUp => {
                        let one = |at: usize, side: &Side| {
                            let when = ["Before", "After"][at];
                            let title = ["Before (old)", "After (new)"][at];
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(6.))
                                .child(caption(title, &theme))
                                .child(
                                    self.stage(256., &theme).children(
                                        side.image
                                            .as_ref()
                                            .map(|image| self.picture(image, when, 256.)),
                                    ),
                                )
                                .children(absent(at, side, &theme))
                        };
                        body.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_center()
                                .gap(px(24.))
                                .child(one(0, old))
                                .child(one(1, new)),
                        )
                    }
                    Comparison::Swipe => {
                        let at = self.swipe.read(cx).value() / 100.;
                        let stage = self
                            .stage(STAGE, &theme)
                            .children(new.image.as_ref().map(|i| self.picture(i, "After", STAGE)))
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .h_full()
                                    .w(relative(at))
                                    .overflow_hidden()
                                    .border_r_2()
                                    .border_color(theme.accent)
                                    .children(
                                        old.image
                                            .as_ref()
                                            .map(|i| self.picture(i, "Before", STAGE)),
                                    ),
                            );
                        body.child(stage)
                            .children(notes())
                            .child(div().w(px(STAGE)).child(self.swipe.clone()))
                    }
                    Comparison::Onion => {
                        let share = self.opacity.read(cx).value() / 100.;
                        let stage = self
                            .stage(STAGE, &theme)
                            .children(old.image.as_ref().map(|i| self.picture(i, "Before", STAGE)))
                            .children(new.image.as_ref().map(|i| {
                                div()
                                    .absolute()
                                    .size_full()
                                    .opacity(share)
                                    .child(self.picture(i, "After", STAGE))
                            }));
                        body.child(stage)
                            .children(notes())
                            .child(div().w(px(STAGE)).child(self.opacity.clone()))
                    }
                }
            }
        };
        div()
            .id("image-diff")
            .debug_selector(|| "image-diff".into())
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(self.header(&theme, cx))
            .child(body)
    }
}
