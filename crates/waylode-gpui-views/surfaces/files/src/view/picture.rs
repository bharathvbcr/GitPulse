// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pictures: photographs at any size, and SVG drawn from its text.

use std::fmt::Write;
use std::sync::Arc;

use gpui::{
    canvas, checkerboard, div, img, prelude::*, px, rgb, AnyElement, App, ClipboardItem, Context,
    DragMoveEvent, EventEmitter, FocusHandle, Focusable, Image, ImageFormat, MouseButton,
    MouseDownEvent, ObjectFit, Pixels, Point, Role, ScrollHandle, Size, Window,
};
use serde::{Deserialize, Serialize};
use waylode_gpui_views::kit::format::bytes;
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, empty, fact, icon_button, notice, segment, segments, toggle_chip,
    toolbar, Tone,
};
use waylode_gpui_views::kit::{Icon, Prefs, Theme};

use super::keys::{ViewKey, ViewerEvent};
use crate::model::svg::{display_size, prepare, step_zoom, Prepared};

const LEAST_ZOOM: f32 = 25.;
const MOST_ZOOM: f32 = 500.;
const ZOOM_STEP: f32 = 25.;
/// The key the Svelte app keeps the same choices under.
const SVG_PREFS: &str = "gitpulse_svg_preview_prefs";

fn undecoded(theme: &Theme) -> impl Fn() -> AnyElement + 'static {
    let theme = *theme;
    move || {
        empty(
            "picture-broken",
            "This picture could not be decoded.",
            "The file may be damaged or be another format than its name says.",
            &theme,
        )
        .into_any_element()
    }
}

pub struct PictureView {
    name: String,
    mime: String,
    image: Arc<Image>,
    /// `None` fits the picture to the room there is.
    zoom: Option<f32>,
    focus: FocusHandle,
}

impl Focusable for PictureView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PictureView {
    pub fn new(name: String, mime: String, image: Arc<Image>, cx: &mut Context<Self>) -> Self {
        Self {
            name,
            mime,
            image,
            zoom: None,
            focus: cx.focus_handle().tab_stop(true),
        }
    }

    pub fn zoom(&self) -> Option<f32> {
        self.zoom
    }

    fn set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        self.zoom = zoom.map(|it| it.clamp(LEAST_ZOOM, MOST_ZOOM));
        cx.notify();
    }

    fn zoom_by(&mut self, by: f32, cx: &mut Context<Self>) {
        self.set_zoom(Some(self.zoom.unwrap_or(100.) + by), cx);
    }

    fn key(&mut self, key: &ViewKey, _: &mut Window, cx: &mut Context<Self>) {
        match key {
            ViewKey::ZoomIn => self.zoom_by(ZOOM_STEP, cx),
            ViewKey::ZoomOut => self.zoom_by(-ZOOM_STEP, cx),
            ViewKey::Fit => self.set_zoom(None, cx),
            ViewKey::Actual => self.set_zoom(Some(100.), cx),
            _ => {}
        }
    }
}

impl Render for PictureView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let drawn = self.image.clone().get_render_image(window, cx);
        let size = drawn.map(|it| {
            let size = it.size(0);
            (i32::from(size.width) as f32, i32::from(size.height) as f32)
        });
        let facts = match size {
            Some((width, height)) => format!("{} • {width} × {height} px", self.mime),
            None => self.mime.clone(),
        };
        let percent = format!("{}%", self.zoom.unwrap_or(100.));
        let bar = toolbar(&theme)
            .flex_wrap()
            .child(
                div()
                    .id("picture-facts")
                    .debug_selector(|| "picture-facts".into())
                    .child(caption(facts, &theme)),
            )
            .child(div().flex_1())
            .child(
                toggle_chip("picture-fit", "Fit screen", self.zoom.is_none(), &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.set_zoom(None, cx))),
            )
            .child(
                toggle_chip(
                    "picture-actual",
                    "1:1 actual",
                    self.zoom == Some(100.),
                    &theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.set_zoom(Some(100.), cx))),
            )
            .child(
                icon_button("picture-smaller", Icon::Minus, "Zoom out", &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_by(-ZOOM_STEP, cx))),
            )
            .child(caption(percent, &theme))
            .child(
                icon_button("picture-larger", Icon::Plus, "Zoom in", &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_by(ZOOM_STEP, cx))),
            );
        let picture = img(self.image.clone()).with_fallback(undecoded(&theme));
        let picture = match (self.zoom, size) {
            (Some(zoom), Some((width, height))) => picture
                .w(px(width * zoom / 100.))
                .h(px(height * zoom / 100.))
                .flex_none(),
            _ => picture
                .max_w_full()
                .max_h_full()
                .object_fit(ObjectFit::ScaleDown),
        };
        div()
            .id("picture")
            .debug_selector(|| "picture".into())
            .key_context("FilesView")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::key))
            .role(Role::Image)
            .aria_label(self.name.clone())
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(bar)
            .child(
                div()
                    .id("picture-stage")
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .flex()
                    .p(px(16.))
                    .child(picture.m_auto()),
            )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Surface {
    Light,
    Dark,
    #[default]
    Grid,
    DarkGrid,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SvgPrefs {
    canvas_surface: Surface,
    show_bounds: bool,
}

/// The drawing is moved by hand.
struct Pan;

struct NoLabel;

impl Render for NoLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub struct SvgView {
    name: String,
    text: String,
    prepared: Prepared,
    image: Option<Arc<Image>>,
    /// Edits are drawn as they are made.
    live: bool,
    /// The text changed while it was not live.
    behind: bool,
    zoom: Option<f32>,
    prefs: Arc<dyn Prefs>,
    kept: SvgPrefs,
    details: bool,
    stage: Size<Pixels>,
    /// Where a hand took hold, and how far it was scrolled then.
    grabbed: Option<(Point<Pixels>, Point<Pixels>)>,
    scroll: ScrollHandle,
    focus: FocusHandle,
}

impl EventEmitter<ViewerEvent> for SvgView {}

impl Focusable for SvgView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The picture as an address other tools take.
fn data_uri(xml: &str) -> String {
    let mut out = String::from("data:image/svg+xml;charset=utf-8,");
    for byte in xml.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

impl SvgView {
    pub fn new(name: String, text: String, prefs: Arc<dyn Prefs>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            name,
            text,
            prepared: prepare(""),
            image: None,
            live: true,
            behind: false,
            zoom: None,
            kept: prefs.get(SVG_PREFS).unwrap_or_default(),
            prefs,
            details: false,
            stage: Size::default(),
            grabbed: None,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle().tab_stop(true),
        };
        this.draw(cx);
        this
    }

    pub fn prepared(&self) -> &Prepared {
        &self.prepared
    }

    pub fn is_behind(&self) -> bool {
        self.behind
    }

    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        if self.text == text {
            return;
        }
        self.text = text;
        if self.live {
            self.draw(cx);
        } else {
            self.behind = true;
            cx.notify();
        }
    }

    fn draw(&mut self, cx: &mut Context<Self>) {
        self.behind = false;
        self.prepared = prepare(&self.text);
        if let Some(old) = self.image.take() {
            // Every edit makes a new picture; the old ones would pile up.
            old.remove_asset(cx);
        }
        self.image = self.prepared.xml.as_ref().ok().map(|xml| {
            Arc::new(Image::from_bytes(
                ImageFormat::Svg,
                xml.clone().into_bytes(),
            ))
        });
        cx.notify();
    }

    fn set_live(&mut self, live: bool, cx: &mut Context<Self>) {
        self.live = live;
        if live && self.behind {
            self.draw(cx);
        }
        cx.notify();
    }

    fn keep(&mut self, change: impl FnOnce(&mut SvgPrefs), cx: &mut Context<Self>) {
        change(&mut self.kept);
        // The choice still holds here when it cannot be stored.
        let _ = self.prefs.set(SVG_PREFS, &self.kept);
        cx.notify();
    }

    fn shown(&self) -> (f32, f32, f32) {
        let stats = &self.prepared.stats;
        let stage = (f32::from(self.stage.width), f32::from(self.stage.height));
        display_size((stats.width, stats.height), stage, self.zoom)
    }

    fn step(&mut self, closer: bool, cx: &mut Context<Self>) {
        self.zoom = Some(step_zoom(self.shown().2, closer));
        cx.notify();
    }

    fn key(&mut self, key: &ViewKey, _: &mut Window, cx: &mut Context<Self>) {
        match key {
            ViewKey::ZoomIn => self.step(true, cx),
            ViewKey::ZoomOut => self.step(false, cx),
            ViewKey::Fit => self.zoom = None,
            ViewKey::Actual => self.zoom = Some(100.),
            ViewKey::Bounds => self.keep(|it| it.show_bounds = !it.show_bounds, cx),
            _ => return,
        }
        cx.notify();
    }

    fn draw_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let stats = &self.prepared.stats;
        let percent = self.shown().2;
        let surfaces = [
            ("svg-canvas-light", Surface::Light, "Light"),
            ("svg-canvas-dark", Surface::Dark, "Dark"),
            ("svg-canvas-grid", Surface::Grid, "Grid"),
            ("svg-canvas-dark-grid", Surface::DarkGrid, "Dark grid"),
        ]
        .map(|(id, surface, label)| {
            segment(id, label, self.kept.canvas_surface == surface, theme).on_click(
                cx.listener(move |this, _, _, cx| this.keep(|it| it.canvas_surface = surface, cx)),
            )
        });
        let (live, about) = if self.live {
            (Icon::Pause, "Pause live updates while editing")
        } else {
            (Icon::Play, "Resume live updates while editing")
        };
        toolbar(theme)
            .flex_wrap()
            .child(
                toggle_chip("svg-zoom-fit", "Fit", self.zoom.is_none(), theme).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.zoom = None;
                        cx.notify();
                    }),
                ),
            )
            .child(
                toggle_chip("svg-zoom-actual", "1:1", self.zoom == Some(100.), theme).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.zoom = Some(100.);
                        cx.notify();
                    }),
                ),
            )
            .child(
                icon_button("svg-zoom-out", Icon::Minus, "Zoom out SVG", theme)
                    .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
            )
            .child(
                div()
                    .id("svg-percent")
                    .debug_selector(|| "svg-percent".into())
                    .child(caption(format!("{percent}%"), theme)),
            )
            .child(
                icon_button("svg-zoom-in", Icon::Plus, "Zoom in SVG", theme)
                    .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
            )
            .child(caption(
                format!("{} × {} px", stats.width, stats.height),
                theme,
            ))
            .child(
                toggle_chip("svg-bounds", "Bounds", self.kept.show_bounds, theme).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.keep(|it| it.show_bounds = !it.show_bounds, cx);
                    }),
                ),
            )
            .child(segments("svg-canvas", "SVG canvas surface", theme).children(surfaces))
            .child(
                toggle_chip("svg-details", "Details", self.details, theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.details = !this.details;
                        cx.notify();
                    },
                )),
            )
            .when(stats.outside > 0, |this| {
                let what = if stats.outside == 1 { "item" } else { "items" };
                this.child(
                    div()
                        .id("svg-stripped")
                        .debug_selector(|| "svg-stripped".into())
                        .child(chip(
                            format!("{} {what} stripped", stats.outside),
                            Tone::Warn,
                            theme,
                        )),
                )
            })
            .child(div().flex_1())
            .child(
                icon_button("svg-live", live, about, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.set_live(!this.live, cx))),
            )
            .child(
                button("svg-copy", "Copy", Tone::Neutral, theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(this.text.clone()));
                    },
                )),
            )
            .when(self.image.is_some(), |this| {
                this.child(
                    button("svg-copy-uri", "Data URI", Tone::Neutral, theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Ok(xml) = &this.prepared.xml {
                                let uri = data_uri(xml);
                                cx.write_to_clipboard(ClipboardItem::new_string(uri));
                            }
                        },
                    )),
                )
            })
    }

    fn draw_details(&self, theme: &Theme) -> impl IntoElement {
        let stats = &self.prepared.stats;
        let yes = |it: bool| if it { "Yes" } else { "No" };
        let view_box = stats.view_box.map_or("None".to_string(), |it| {
            it.map(|it| it.to_string()).join(" ")
        });
        div()
            .id("svg-facts")
            .debug_selector(|| "svg-facts".into())
            .flex()
            .flex_none()
            .flex_wrap()
            .gap(px(14.))
            .p(px(8.))
            .border_b_1()
            .border_color(theme.border)
            .child(fact(
                "Size",
                format!("{}, {} lines", bytes(stats.bytes as u64), stats.lines),
                theme,
            ))
            .child(fact("Sized by", stats.sized_by, theme))
            .child(fact("View box", view_box, theme))
            .child(fact("Elements", stats.elements.to_string(), theme))
            .child(fact("Paths", stats.paths.to_string(), theme))
            .child(fact("Scripts, never run", yes(stats.has_script), theme))
            .child(fact(
                "Animation, not played",
                yes(stats.has_animation),
                theme,
            ))
            .child(fact(
                "Left out from outside the file",
                stats.outside.to_string(),
                theme,
            ))
    }

    fn draw_stage(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(image) = &self.image else {
            let why = self
                .prepared
                .xml
                .as_ref()
                .err()
                .cloned()
                .unwrap_or_default();
            let (title, detail) = if self.text.trim().is_empty() {
                (
                    "Empty SVG document",
                    "Add an <svg> element in Code or Split view to render a live preview."
                        .to_string(),
                )
            } else {
                ("Couldn't render SVG markup", why)
            };
            return empty("svg-problem", title, detail, theme).into_any_element();
        };
        let (width, height, _) = self.shown();
        let dark = matches!(self.kept.canvas_surface, Surface::Dark | Surface::DarkGrid);
        let grid = matches!(self.kept.canvas_surface, Surface::Grid | Surface::DarkGrid);
        let paper = if dark { rgb(0x16181d) } else { rgb(0xffffff) };
        let squares = if dark { rgb(0x23262d) } else { rgb(0xe9ebef) };
        let weak = cx.weak_entity();
        let known = self.stage;
        let measure = canvas(
            move |bounds, window, cx| {
                // A change noted while drawing would not draw again.
                if bounds.size != known {
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.stage = bounds.size;
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        );
        div()
            .id("svg-stage")
            .debug_selector(|| "svg-stage".into())
            .relative()
            .size_full()
            .bg(paper)
            .when(grid, |this| {
                this.child(div().absolute().inset_0().bg(checkerboard(squares, 10.)))
            })
            .child(measure.absolute().size_full())
            .child(
                div()
                    .id("svg-scroll")
                    .size_full()
                    .overflow_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .cursor_grab()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, _| {
                            this.grabbed = Some((event.position, this.scroll.offset()));
                        }),
                    )
                    .on_drag(Pan, |_, _, _, cx| cx.new(|_| NoLabel))
                    .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Pan>, _, cx| {
                        if let Some((start, before)) = this.grabbed {
                            this.scroll
                                .set_offset(before + (event.event.position - start));
                            cx.notify();
                        }
                    }))
                    .child(
                        img(image.clone())
                            .w(px(width))
                            .h(px(height))
                            .flex_none()
                            .m_auto()
                            .when(self.kept.show_bounds, |this| {
                                this.border_1().border_color(theme.accent)
                            })
                            .with_fallback(undecoded(theme)),
                    ),
            )
            .into_any_element()
    }
}

impl Render for SvgView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let behind = self.behind.then(|| {
            let text = "Live preview is paused — edits are not yet reflected.";
            notice("svg-paused", text, Tone::Warn, &theme)
                .child(
                    button("svg-refresh", "Refresh now", Tone::Neutral, &theme)
                        .on_click(cx.listener(|this, _, _, cx| this.draw(cx))),
                )
                .child(
                    button("svg-resume", "Resume live", Tone::Primary, &theme)
                        .on_click(cx.listener(|this, _, _, cx| this.set_live(true, cx))),
                )
        });
        div()
            .id("svg")
            .debug_selector(|| "svg".into())
            .key_context("FilesView")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::key))
            .role(Role::Image)
            .aria_label(self.name.clone())
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(self.draw_bar(&theme, cx))
            .children(behind)
            .children(self.details.then(|| self.draw_details(&theme)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(self.draw_stage(&theme, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_data_uri_escapes_what_would_end_it() {
        assert_eq!(
            data_uri("<svg a=\"#1\"/>"),
            "data:image/svg+xml;charset=utf-8,%3Csvg%20a%3D%22%231%22%2F%3E"
        );
    }

    #[test]
    fn the_kept_choices_have_the_names_of_the_svelte_app() {
        let kept: SvgPrefs =
            serde_json::from_str(r#"{"canvasSurface":"dark-grid","showBounds":true,"preferredSplitDirection":"vertical"}"#)
                .unwrap();
        assert_eq!(kept.canvas_surface, Surface::DarkGrid);
        assert!(kept.show_bounds);
    }
}
