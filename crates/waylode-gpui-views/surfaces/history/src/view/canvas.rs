// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Paints the branch lines and commits of the rows on screen.

use std::collections::HashSet;
use std::sync::Arc;

use gpui::{
    canvas, fill, font, point, prelude::*, px, quad, rgb, size, App, Bounds, ContentMask, Hsla,
    PathBuilder, Pixels, Point, SharedString, TextAlign, TextRun, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::theme::UI_FONT;
use waylode_gpui_views::kit::Theme;

use crate::model::author;
use crate::model::draw::{self, GraphIndex, LaneRun, Metrics, Step};
use crate::model::layout::{self, Layout};
use crate::wire::VisualCommitRow;

/// Everything a frame of the graph needs.
pub(super) struct Scene {
    pub rows: Arc<Vec<VisualCommitRow>>,
    pub index: Arc<GraphIndex>,
    pub metrics: Metrics,
    pub layout: Layout,
    /// The middle of the author column, when it is drawn.
    pub avatar: Option<f32>,
    pub pan: f32,
    pub current: Option<usize>,
    pub chosen: HashSet<usize>,
    pub hovered: Option<usize>,
    pub head: Option<usize>,
    pub scroll: UniformListScrollHandle,
    pub theme: Theme,
}

pub(super) fn branch(index: u32, theme: &Theme) -> Hsla {
    rgb(draw::branch_color(index, theme.is_dark)).into()
}

pub(super) fn author_color(name: &str, email: &str) -> Hsla {
    gpui::hsla(author::identity(name, email).hue / 360., 0.62, 0.45, 1.)
}

impl Scene {
    pub fn element(self) -> impl IntoElement {
        canvas(
            |_, _, _| {},
            move |bounds, (), window, cx| self.paint(bounds, window, cx),
        )
        .size_full()
    }

    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let top = -self.scroll.0.borrow().base_handle.offset().y.as_f32();
        let row = self.metrics.row;
        let first = (top / row).floor().max(0.) as usize;
        let last = ((top + bounds.size.height.as_f32()) / row).ceil().max(0.) as usize;
        let shown = first.min(self.rows.len())..last.min(self.rows.len());
        let origin = bounds.origin - point(px(self.pan), px(top));
        let at = |x: f32, y: f32| origin + point(px(x), px(y));
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for LaneRun {
                lane,
                color,
                first,
                last,
            } in draw::lane_runs(&self.rows, shown.clone())
            {
                let x = self.metrics.lane_x(lane);
                let from = self.metrics.row_y(first) - row / 2.;
                let to = self.metrics.row_y(last) + row / 2.;
                self.vertical(at(x, from), at(x, to), branch(color, &self.theme), window);
            }
            for edge in self.index.edges(&self.rows, shown.clone()) {
                let from = (
                    self.metrics.lane_x(edge.from),
                    self.metrics.row_y(edge.child),
                );
                let to = (
                    self.metrics.lane_x(edge.to),
                    self.metrics.row_y(edge.target),
                );
                let color = branch(edge.color, &self.theme);
                if from.0 == to.0 {
                    self.vertical(at(from.0, from.1), at(to.0, to.1), color, window);
                    continue;
                }
                let mut path = PathBuilder::stroke(px(self.metrics.line));
                for step in draw::connector(from, to, edge.merge, row) {
                    match step {
                        Step::Move(to) => path.move_to(at(to.0, to.1)),
                        Step::Line(to) => path.line_to(at(to.0, to.1)),
                        Step::Curve(a, b, to) => {
                            path.cubic_bezier_to(at(to.0, to.1), at(a.0, a.1), at(b.0, b.1));
                        }
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            }
            let (strong, end) = draw::stub_reach(&self.metrics);
            for (ix, lane, color) in draw::stubs(&self.rows, shown.clone()) {
                let (x, y) = (self.metrics.lane_x(lane), self.metrics.row_y(ix));
                let color = branch(color, &self.theme);
                self.vertical(at(x, y), at(x, y + strong), color.opacity(0.55), window);
                self.vertical(
                    at(x, y + strong),
                    at(x, y + end),
                    color.opacity(0.22),
                    window,
                );
            }
            for ix in shown {
                let commit = &self.rows[ix];
                let middle = at(self.metrics.lane_x(commit.lane), self.metrics.row_y(ix));
                self.node(ix, commit, middle, window, cx);
                if let Some(x) = self.avatar {
                    self.avatar(commit, at(x, self.metrics.row_y(ix)), window, cx);
                }
            }
            let (left, right) =
                layout::overflow(self.pan, self.layout.viewport, self.layout.content);
            let edge = size(px(1.), bounds.size.height);
            if left {
                window.paint_quad(fill(Bounds::new(bounds.origin, edge), self.theme.border));
            }
            if right {
                let at = point(bounds.right() - px(1.), bounds.top());
                window.paint_quad(fill(Bounds::new(at, edge), self.theme.border));
            }
        });
    }

    fn vertical(&self, from: Point<Pixels>, to: Point<Pixels>, color: Hsla, window: &mut Window) {
        let wide = px(self.metrics.line);
        window.paint_quad(fill(
            Bounds::new(
                point(from.x - wide / 2., from.y),
                size(wide, (to.y - from.y).max(px(0.))),
            ),
            color,
        ));
    }

    fn node(
        &self,
        ix: usize,
        commit: &VisualCommitRow,
        middle: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let color = branch(commit.color_index, &self.theme);
        let current = self.current == Some(ix);
        if let Some(pill) = self.metrics.pill(commit) {
            let area = Bounds::centered_at(middle, size(px(pill.width), px(pill.height)));
            let round = px(pill.height / 2.);
            window.paint_quad(quad(
                area.dilate(px(2.)),
                round + px(2.),
                self.theme.bg,
                px(if current { 1.5 } else { 0. }),
                self.theme.accent,
                Default::default(),
            ));
            window.paint_quad(fill(area, self.theme.surface).corner_radii(round));
            window.paint_quad(quad(
                area,
                round,
                color.opacity(0.22),
                px(1.4),
                color,
                Default::default(),
            ));
            words(&pill.label, pill.font, self.theme.text, middle, window, cx);
            return;
        }
        let r = self.metrics.radius(commit);
        disc(middle, r + 2.5, self.theme.bg, window);
        if commit.is_merge {
            ring(middle, r, (r * 0.42).max(1.4), color, window);
        } else {
            disc(middle, r, color, window);
        }
        if commit.is_root {
            ring(middle, r + 2., 1., color, window);
        }
        if self.head == Some(ix) {
            let out = if current { 6. } else { 5.5 };
            ring(middle, r + out, 1.5, self.theme.accent, window);
        }
        if current || self.chosen.contains(&ix) {
            ring(middle, r + 3.5, 1.5, self.theme.accent, window);
        } else if self.hovered == Some(ix) {
            ring(middle, r + 3.5, 1., self.theme.muted, window);
        }
    }

    fn avatar(
        &self,
        commit: &VisualCommitRow,
        middle: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if commit.supernode.is_some() {
            return;
        }
        let r = self.metrics.avatar;
        let who = author::identity(&commit.author_name, &commit.author_email);
        disc(middle, r + 1.25, self.theme.bg, window);
        disc(
            middle,
            r,
            author_color(&commit.author_name, &commit.author_email),
            window,
        );
        words(&who.initials, r + 1., gpui::white(), middle, window, cx);
    }
}

fn around(middle: Point<Pixels>, r: f32) -> Bounds<Pixels> {
    Bounds::centered_at(middle, size(px(r * 2.), px(r * 2.)))
}

fn disc(middle: Point<Pixels>, r: f32, color: Hsla, window: &mut Window) {
    window.paint_quad(fill(around(middle, r), color).corner_radii(px(r)));
}

fn ring(middle: Point<Pixels>, r: f32, wide: f32, color: Hsla, window: &mut Window) {
    window.paint_quad(quad(
        around(middle, r),
        px(r),
        gpui::transparent_black(),
        px(wide),
        color,
        Default::default(),
    ));
}

/// Short bold words around a point.
fn words(
    text: &str,
    letters: f32,
    color: Hsla,
    middle: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let run = TextRun {
        len: text.len(),
        font: font(UI_FONT).bold(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        px(letters),
        &[run],
        None,
    );
    let high = px(letters * 1.3);
    let at = middle - point(line.width() / 2., high / 2.);
    // A glyph that cannot be drawn leaves the disc without letters.
    let _ = line.paint(at, high, TextAlign::Left, None, window, cx);
}
