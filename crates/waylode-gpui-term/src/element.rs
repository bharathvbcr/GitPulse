//! Custom GPUI `Element` (`TerminalElement`) that lays out, shapes, and paints
//! the `waylode-vt` cell grid directly on the GPU without a webview or WebGL.

use crate::state::TerminalState;
use crate::view::TerminalView;
use gpui::{
    fill, point, px, relative, rgb, rgba, size, App, Bounds, Element, ElementId,
    ElementInputHandler, Entity, GlobalElementId, InspectorElementId, LayoutId, PaintQuad, Pixels,
    ShapedLine, SharedString, Style, TextAlign, TextRun, UnderlineStyle, Window,
};
use std::time::Instant;

/// Custom GPUI element rendering the visible terminal grid, selection
/// highlights, search match highlights, block cursor, and IME preedit underline.
pub struct TerminalElement {
    view: Entity<TerminalView>,
}

impl TerminalElement {
    pub fn new(view: Entity<TerminalView>) -> Self {
        Self { view }
    }
}

pub struct TerminalPrepaintState {
    rows: Vec<ShapedLine>,
    quads: Vec<PaintQuad>,
    cell_width: Pixels,
    cell_height: Pixels,
    preedit_line: Option<(ShapedLine, gpui::Point<Pixels>)>,
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalPrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let view = self.view.read(cx);
        let style = window.text_style();
        let font = style.font();
        let font_size = px(view.font_size());
        let cell_height = (font_size * 1.35).ceil();

        // Measure monospace advance using 'M' so cell geometry is deterministic.
        let sample_run = TextRun {
            len: 1,
            font: font.clone(),
            color: rgb(0xcdd6f4).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let sample_line = window.text_system().shape_line(
            SharedString::from("M"),
            font_size,
            &[sample_run],
            None,
        );
        let cell_width = sample_line.width.max(px(7.0));

        let visible_rows = view.state().visible_rows();
        let selection = view.state().selection();
        let search = view.state().search_state();
        let (cursor_row, cursor_col) = view.state().cursor_pos();
        let display_offset = view.state().display_offset();

        let mut shaped_rows = Vec::with_capacity(visible_rows.len());
        let mut quads = Vec::new();

        for (screen_r, vrow) in visible_rows.iter().enumerate() {
            let y = bounds.top() + cell_height * (screen_r as f32);

            // Highlight search matches on this row.
            for (match_idx, m) in search.matches.iter().enumerate() {
                if m.row == vrow.abs_row {
                    let is_active = search.active_index == Some(match_idx);
                    let color = if is_active {
                        rgba(0x809eff88)
                    } else {
                        rgba(0xb7953866)
                    };
                    let x0 = bounds.left() + cell_width * (m.start_col as f32);
                    let w = cell_width * (m.end_col.saturating_sub(m.start_col).max(1) as f32);
                    quads.push(fill(Bounds::new(point(x0, y), size(w, cell_height)), color));
                }
            }

            // Build text + runs for this row and collect selection/bg quads.
            let mut row_text = String::with_capacity(vrow.cells.len());
            let mut runs: Vec<TextRun> = Vec::new();

            for (col, cell) in vrow.cells.iter().enumerate() {
                if cell.width == 0 {
                    continue;
                }
                if let Some(sel) = selection {
                    if sel.contains(vrow.abs_row, col) {
                        let x0 = bounds.left() + cell_width * (col as f32);
                        let w = cell_width * (cell.width as f32);
                        quads.push(fill(
                            Bounds::new(point(x0, y), size(w, cell_height)),
                            rgba(0x89b4fa44),
                        ));
                    }
                }

                let (fg_rgb, bg_rgb) = if cell.inverse {
                    (
                        TerminalState::resolve_rgb(cell.bg, false),
                        TerminalState::resolve_rgb(cell.fg, true),
                    )
                } else {
                    (
                        TerminalState::resolve_rgb(cell.fg, true),
                        TerminalState::resolve_rgb(cell.bg, false),
                    )
                };

                if bg_rgb != (0x11, 0x11, 0x1b) {
                    let bg_hex =
                        ((bg_rgb.0 as u32) << 16) | ((bg_rgb.1 as u32) << 8) | (bg_rgb.2 as u32);
                    let x0 = bounds.left() + cell_width * (col as f32);
                    let w = cell_width * (cell.width as f32);
                    quads.push(fill(
                        Bounds::new(point(x0, y), size(w, cell_height)),
                        rgb(bg_hex),
                    ));
                }

                let start_len = row_text.len();
                row_text.push(cell.c);
                for &zw in &cell.zerowidth {
                    row_text.push(zw);
                }
                let added = row_text.len() - start_len;
                let fg_hex =
                    ((fg_rgb.0 as u32) << 16) | ((fg_rgb.1 as u32) << 8) | (fg_rgb.2 as u32);
                let underline = cell.underline.then(|| UnderlineStyle {
                    color: Some(rgb(fg_hex).into()),
                    thickness: px(1.0),
                    wavy: false,
                });

                if let Some(last) = runs.last_mut() {
                    if last.color == rgb(fg_hex).into() && last.underline == underline {
                        last.len += added;
                        continue;
                    }
                }
                runs.push(TextRun {
                    len: added,
                    font: font.clone(),
                    color: rgb(fg_hex).into(),
                    background_color: None,
                    underline,
                    strikethrough: None,
                });
            }

            let shaped = window.text_system().shape_line(
                SharedString::from(row_text),
                font_size,
                &runs,
                None,
            );
            shaped_rows.push(shaped);
        }

        // Cursor block when pinned to live bottom.
        if display_offset == 0 {
            let cx_px = bounds.left() + cell_width * (cursor_col as f32);
            let cy_px = bounds.top() + cell_height * (cursor_row as f32);
            quads.push(fill(
                Bounds::new(point(cx_px, cy_px), size(cell_width, cell_height)),
                rgba(0xcdd6f455),
            ));
        }

        // IME preedit composition overlay at cursor position.
        let preedit_line = view.state().ime_preedit().map(|preedit| {
            let run = TextRun {
                len: preedit.len(),
                font: font.clone(),
                color: rgb(0xf9e2af).into(),
                background_color: Some(rgba(0x313244ee).into()),
                underline: Some(UnderlineStyle {
                    color: Some(rgb(0xf9e2af).into()),
                    thickness: px(1.5),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                SharedString::from(preedit.to_owned()),
                font_size,
                &[run],
                None,
            );
            let origin = point(
                bounds.left() + cell_width * (cursor_col as f32),
                bounds.top() + cell_height * (cursor_row as f32),
            );
            (shaped, origin)
        });

        TerminalPrepaintState {
            rows: shaped_rows,
            quads,
            cell_width,
            cell_height,
            preedit_line,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let paint_start = Instant::now();
        let focus_handle = self.view.read(cx).focus_handle_clone();

        // Register manual IME input handler on every paint frame.
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        for quad in prepaint.quads.drain(..) {
            window.paint_quad(quad);
        }

        for (idx, line) in prepaint.rows.iter().enumerate() {
            let origin = point(
                bounds.left(),
                bounds.top() + prepaint.cell_height * (idx as f32),
            );
            let _ = line.paint(
                origin,
                prepaint.cell_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        if let Some((preedit, origin)) = prepaint.preedit_line.take() {
            let _ = preedit.paint(
                origin,
                prepaint.cell_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        let elapsed = paint_start.elapsed();
        let cell_width = prepaint.cell_width;
        let cell_height = prepaint.cell_height;
        self.view.update(cx, |view, _cx| {
            view.record_layout_and_paint(bounds, cell_width, cell_height, elapsed);
        });
    }
}
