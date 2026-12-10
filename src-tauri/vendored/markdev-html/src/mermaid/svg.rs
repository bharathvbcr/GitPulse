//! Safe SVG builder primitives shared across all six Mermaid diagram engines.
//!
//! All shapes and arrows are emitted as inline static geometry (no `<defs>`,
//! `<marker id="...">`, or `url(#...)`), eliminating ID collisions across
//! multiple diagrams on a page and keeping the SVG allowlist strictly free of
//! `url(...)` attribute values.

use std::fmt::Write as _;

/// Maximum characters kept in a single rendered text label.
pub const MAX_LABEL_CHARS: usize = 160;

/// Escapes text for safe inclusion inside XML/SVG element bodies or double-quoted attributes.
pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\0' => {}
            _ => out.push(ch),
        }
    }
    out
}

/// Normalizes a diagram label: trims whitespace, collapses control chars, and
/// caps length at [`MAX_LABEL_CHARS`] with an ellipsis if truncated.
pub fn clean_label(raw: &str) -> String {
    let trimmed = raw.trim();
    // Strip surrounding matching quotes if present.
    let unquoted = if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    let mut out = String::new();
    let mut count = 0usize;
    for ch in unquoted.chars() {
        if ch.is_control() {
            if ch == '\n' || ch == '\t' {
                out.push(' ');
                count += 1;
            }
            continue;
        }
        if count >= MAX_LABEL_CHARS {
            out.push('…');
            break;
        }
        out.push(ch);
        count += 1;
    }
    out.trim().to_owned()
}

/// Estimates the rendered width of `text` in SVG pixels for a given font size.
pub fn estimate_text_width(text: &str, font_size: f64) -> f64 {
    let mut units = 0.0_f64;
    for ch in text.chars() {
        let factor = match ch {
            'i' | 'l' | 'I' | '!' | '.' | ',' | ':' | ';' | '|' | '\'' => 0.34,
            'f' | 'j' | 'r' | 't' | '(' | ')' | '[' | ']' | ' ' => 0.42,
            'm' | 'w' | 'M' | 'W' => 0.85,
            c if c.is_ascii_uppercase() => 0.68,
            c if c.is_ascii() => 0.58,
            _ => 0.9,
        };
        units += factor;
    }
    (units * font_size).ceil()
}

/// Formats a floating-point coordinate cleanly to at most one decimal place.
pub fn fmt_num(v: f64) -> String {
    let rounded = (v * 10.0).round() / 10.0;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{}", rounded.round() as i64)
    } else {
        format!("{rounded:.1}")
    }
}

/// Accumulates static SVG elements into a `<svg>` root.
pub struct SvgBuilder {
    width: f64,
    height: f64,
    aria_label: String,
    body: String,
}

impl SvgBuilder {
    pub fn new(width: f64, height: f64, aria_label: impl Into<String>) -> Self {
        Self {
            width: width.max(120.0),
            height: height.max(60.0),
            aria_label: clean_label(&aria_label.into()),
            body: String::with_capacity(2048),
        }
    }

    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64, rx: f64, class: &str) {
        let _ = write!(
            self.body,
            r#"<rect x="{}" y="{}" width="{}" height="{}" rx="{}" class="{}" />"#,
            fmt_num(x),
            fmt_num(y),
            fmt_num(w),
            fmt_num(h),
            fmt_num(rx),
            class
        );
    }

    pub fn circle(&mut self, cx: f64, cy: f64, r: f64, class: &str) {
        let _ = write!(
            self.body,
            r#"<circle cx="{}" cy="{}" r="{}" class="{}" />"#,
            fmt_num(cx),
            fmt_num(cy),
            fmt_num(r),
            class
        );
    }

    pub fn line(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, class: &str) {
        let _ = write!(
            self.body,
            r#"<line x1="{}" y1="{}" x2="{}" y2="{}" class="{}" />"#,
            fmt_num(x1),
            fmt_num(y1),
            fmt_num(x2),
            fmt_num(y2),
            class
        );
    }

    pub fn path(&mut self, d: &str, class: &str) {
        let _ = write!(self.body, r#"<path d="{}" class="{}" />"#, d, class);
    }

    pub fn polygon(&mut self, points: &[(f64, f64)], class: &str) {
        let mut pts = String::new();
        for (idx, (x, y)) in points.iter().enumerate() {
            if idx > 0 {
                pts.push(' ');
            }
            let _ = write!(pts, "{},{}", fmt_num(*x), fmt_num(*y));
        }
        let _ = write!(
            self.body,
            r#"<polygon points="{}" class="{}" />"#,
            pts, class
        );
    }

    pub fn text(&mut self, x: f64, y: f64, content: &str, anchor: &str, class: &str) {
        let _ = write!(
            self.body,
            r#"<text x="{}" y="{}" text-anchor="{}" dominant-baseline="central" class="{}">{}</text>"#,
            fmt_num(x),
            fmt_num(y),
            anchor,
            class,
            escape_xml(content)
        );
    }

    /// Draws a filled triangular arrowhead whose tip is at `(x2, y2)` pointing
    /// along the direction from `(x1, y1)` to `(x2, y2)`.
    pub fn arrowhead(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, size: f64, class: &str) {
        let dx = x2 - x1;
        let dy = y2 - y1;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.001 {
            return;
        }
        let ux = dx / len;
        let uy = dy / len;
        let px = -uy;
        let py = ux;
        let base_x = x2 - ux * size;
        let base_y = y2 - uy * size;
        let half_w = size * 0.45;
        self.polygon(
            &[
                (x2, y2),
                (base_x + px * half_w, base_y + py * half_w),
                (base_x - px * half_w, base_y - py * half_w),
            ],
            class,
        );
    }

    /// Draws an open (hollow) UML triangle arrowhead for inheritance / realization.
    pub fn hollow_triangle(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, size: f64, class: &str) {
        let dx = x2 - x1;
        let dy = y2 - y1;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.001 {
            return;
        }
        let ux = dx / len;
        let uy = dy / len;
        let px = -uy;
        let py = ux;
        let base_x = x2 - ux * size;
        let base_y = y2 - uy * size;
        let half_w = size * 0.55;
        self.polygon(
            &[
                (x2, y2),
                (base_x + px * half_w, base_y + py * half_w),
                (base_x - px * half_w, base_y - py * half_w),
            ],
            class,
        );
    }

    /// Draws a UML diamond marker at `(x2, y2)` oriented from `(x1, y1)`.
    pub fn diamond_marker(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, size: f64, class: &str) {
        let dx = x2 - x1;
        let dy = y2 - y1;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.001 {
            return;
        }
        let ux = dx / len;
        let uy = dy / len;
        let px = -uy;
        let py = ux;
        let mid_x = x2 - ux * (size * 0.6);
        let mid_y = y2 - uy * (size * 0.6);
        let tail_x = x2 - ux * (size * 1.2);
        let tail_y = y2 - uy * (size * 1.2);
        let half_w = size * 0.42;
        self.polygon(
            &[
                (x2, y2),
                (mid_x + px * half_w, mid_y + py * half_w),
                (tail_x, tail_y),
                (mid_x - px * half_w, mid_y - py * half_w),
            ],
            class,
        );
    }

    /// Draws a small centered pill badge for an edge label.
    pub fn edge_label(&mut self, cx: f64, cy: f64, label: &str) {
        if label.is_empty() {
            return;
        }
        let tw = estimate_text_width(label, 11.5);
        let w = tw + 12.0;
        let h = 20.0;
        self.rect(cx - w / 2.0, cy - h / 2.0, w, h, 4.0, "md-edge-label-bg");
        self.text(cx, cy, label, "middle", "md-edge-label");
    }

    pub fn finish(self) -> String {
        let w = fmt_num(self.width);
        let h = fmt_num(self.height);
        let mut out = String::with_capacity(self.body.len() + 192);
        let _ = write!(
            out,
            r#"<svg xmlns="http://www.w3.org/2000/svg" role="img" aria-label="{}" viewBox="0 0 {} {}" width="{}" height="{}" class="mermaid-svg">{}</svg>"#,
            escape_xml(&self.aria_label),
            w,
            h,
            w,
            h,
            self.body
        );
        out
    }
}
