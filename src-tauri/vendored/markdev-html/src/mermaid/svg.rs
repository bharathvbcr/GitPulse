//! Safe SVG builder primitives shared across all six Mermaid diagram engines.
//!
//! All shapes and arrows are emitted as inline static geometry (no `<defs>`,
//! `<marker id="...">`, or `url(#...)`), eliminating ID collisions across
//! multiple diagrams on a page and keeping the SVG allowlist strictly free of
//! `url(...)` attribute values.

use std::fmt::Write as _;

/// Maximum characters kept in a single rendered text label.
pub const MAX_LABEL_CHARS: usize = 160;

/// Allowlisted benign inline HTML formatting tags that are stripped from
/// Mermaid labels so authors' `<b>` / `<code>` / `<i>` formatting does not
/// leak as escaped `&lt;b&gt;` text. Tags with attributes (e.g.
/// `<b onclick=...>`) and non-allowlisted tags (e.g. `<script>`, `<img>`) are
/// never stripped and remain XML-escaped by [`escape_xml`].
const SAFE_INLINE_TAGS: &[&str] = &[
    "b", "strong", "i", "em", "u", "s", "code", "small", "sub", "sup", "mark",
];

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

/// Converts `<br>`, `<br/>`, `<br />` (case-insensitive) to `\n` and strips
/// strictly allowlisted bare inline formatting tags (`<b>`, `</b>`, `<code>`,
/// `</code>`, etc.), while leaving all other tags (such as `<script>` or
/// `<img>`) intact so [`escape_xml`] renders them inertly as escaped text.
fn strip_safe_html_formatting(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(rel_end) = input[i + 1..].find('>') {
                let raw_inner = &input[i + 1..i + 1 + rel_end];
                let inner = raw_inner.trim();
                // Reject any tag containing nested `<` or attributes (spaces, `=`, etc.).
                if !inner.contains('<') {
                    // Check `<br>`, `<br/>`, `<br />`.
                    let br_candidate = inner.trim_end_matches('/').trim();
                    if br_candidate.eq_ignore_ascii_case("br") {
                        out.push('\n');
                        i += rel_end + 2;
                        continue;
                    }
                    // Check bare opening or closing allowlisted formatting tag.
                    let tag_name = inner.strip_prefix('/').unwrap_or(inner).trim();
                    if !tag_name.is_empty()
                        && tag_name.bytes().all(|b| b.is_ascii_alphabetic())
                        && SAFE_INLINE_TAGS
                            .iter()
                            .any(|allowed| tag_name.eq_ignore_ascii_case(allowed))
                    {
                        i += rel_end + 2;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Normalizes a diagram label: strips surrounding matching quotes, converts
/// `<br/>` tags and escaped `\n` sequences into line breaks, strips strictly
/// allowlisted formatting tags (`<b>`, `<code>`, `<i>`, …) while preserving
/// unsafe tags for XML escaping, and caps length at [`MAX_LABEL_CHARS`].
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

    let formatted = strip_safe_html_formatting(unquoted);
    let mut out = String::with_capacity(formatted.len());
    let mut count = 0usize;
    let mut chars = formatted.chars().peekable();

    while let Some(ch) = chars.next() {
        // Treat literal `\n` escape inside Mermaid labels as a line break.
        if ch == '\\' && chars.peek() == Some(&'n') {
            chars.next();
            if count >= MAX_LABEL_CHARS {
                out.push('…');
                break;
            }
            out.push('\n');
            count += 1;
            continue;
        }
        if ch == '\n' {
            if count >= MAX_LABEL_CHARS {
                out.push('…');
                break;
            }
            out.push('\n');
            count += 1;
            continue;
        }
        if ch.is_control() {
            if ch == '\t' {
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

    // Trim each line individually and collapse empty leading/trailing lines.
    let lines: Vec<&str> = out
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines.join("\n")
}

/// Splits a normalized label into non-empty lines for multiline `<tspan>` layout.
pub fn split_label_lines(text: &str) -> Vec<&str> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        vec![""]
    } else {
        lines
    }
}

/// Estimates the rendered width of a single line of `text` in SVG pixels.
pub fn estimate_text_width(text: &str, font_size: f64) -> f64 {
    text.split('\n')
        .map(|line| estimate_single_line_width(line.trim(), font_size))
        .fold(0.0_f64, f64::max)
}

fn estimate_single_line_width(text: &str, font_size: f64) -> f64 {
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

/// Estimates `(max_width, total_height)` for a possibly multiline label.
pub fn estimate_multiline_text_size(text: &str, font_size: f64, line_height: f64) -> (f64, f64) {
    let lines = split_label_lines(text);
    let max_w = lines
        .iter()
        .map(|l| estimate_single_line_width(l, font_size))
        .fold(0.0_f64, f64::max);
    let total_h = (lines.len() as f64) * line_height;
    (max_w, total_h)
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
            aria_label: clean_label(&aria_label.into()).replace('\n', " "),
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

    /// Emits a single-line `<text>` element or, when `content` spans multiple
    /// lines, a `<text>` containing vertically centered `<tspan>` children.
    pub fn text(&mut self, x: f64, y: f64, content: &str, anchor: &str, class: &str) {
        let lines = split_label_lines(content);
        if lines.len() <= 1 {
            let line = lines.first().copied().unwrap_or("");
            let _ = write!(
                self.body,
                r#"<text x="{}" y="{}" text-anchor="{}" dominant-baseline="central" class="{}">{}</text>"#,
                fmt_num(x),
                fmt_num(y),
                anchor,
                class,
                escape_xml(line)
            );
            return;
        }

        let line_h = if class.contains("edge-label") || class.contains("subgraph-title") {
            15.0
        } else {
            17.0
        };
        let first_y = y - ((lines.len() - 1) as f64) * line_h / 2.0;
        let x_s = fmt_num(x);
        let _ = write!(
            self.body,
            r#"<text x="{}" y="{}" text-anchor="{}" dominant-baseline="central" class="{}">"#,
            x_s,
            fmt_num(first_y),
            anchor,
            class
        );
        for (idx, line) in lines.iter().enumerate() {
            if idx == 0 {
                let _ = write!(
                    self.body,
                    r#"<tspan x="{}" dy="0">{}</tspan>"#,
                    x_s,
                    escape_xml(line)
                );
            } else {
                let _ = write!(
                    self.body,
                    r#"<tspan x="{}" dy="{}">{}</tspan>"#,
                    x_s,
                    fmt_num(line_h),
                    escape_xml(line)
                );
            }
        }
        self.body.push_str("</text>");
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
        let (tw, th) = estimate_multiline_text_size(label, 11.5, 15.0);
        let w = tw + 12.0;
        let h = (th + 6.0).max(20.0);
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

struct StandalonePalette {
    canvas: &'static str,
    node_bg: &'static str,
    node_stroke: &'static str,
    accent_stroke: &'static str,
    muted_stroke: &'static str,
    border: &'static str,
    subtle: &'static str,
    text: &'static str,
    muted: &'static str,
    edge: &'static str,
    edge_accent: &'static str,
    note_bg: &'static str,
    gantt_bg: &'static str,
    gantt_done: &'static str,
    gantt_active: &'static str,
    gantt_crit: &'static str,
}

/// Injects inert, allowlisted SVG presentation attributes (`fill`, `stroke`,
/// `font-family`, `font-size`, etc.) derived from `class="..."` so standalone
/// SVG consumers (such as macOS `NSImage` over C FFI) render properly themed
/// light or dark diagrams without requiring an external CSS stylesheet or
/// disallowed `<style>` tags.
pub fn apply_standalone_theme(svg: &str, dark: bool) -> String {
    let p = if dark {
        StandalonePalette {
            canvas: "#18181b",
            node_bg: "#27272a",
            node_stroke: "#38bdf8",
            accent_stroke: "#34d399",
            muted_stroke: "#52525b",
            border: "#3f3f46",
            subtle: "#202024",
            text: "#f4f4f5",
            muted: "#a1a1aa",
            edge: "#38bdf8",
            edge_accent: "#34d399",
            note_bg: "#2e2a1f",
            gantt_bg: "#202024",
            gantt_done: "#34d399",
            gantt_active: "#38bdf8",
            gantt_crit: "#f87171",
        }
    } else {
        StandalonePalette {
            canvas: "#fafbfc",
            node_bg: "#ffffff",
            node_stroke: "#0969da",
            accent_stroke: "#0a8f8c",
            muted_stroke: "#8c959f",
            border: "#d0d7de",
            subtle: "#f3f4f6",
            text: "#1f2328",
            muted: "#59636e",
            edge: "#0969da",
            edge_accent: "#1a7f37",
            note_bg: "#fff8c5",
            gantt_bg: "#f6f8fa",
            gantt_done: "#1a7f37",
            gantt_active: "#0969da",
            gantt_crit: "#cf222e",
        }
    };

    let sans = "-apple-system, Helvetica, Arial, sans-serif";
    let mono = "Menlo, Consolas, monospace";

    let mut out = String::with_capacity(svg.len() + svg.len() / 2);
    let mut i = 0usize;
    let bytes = svg.as_bytes();
    let mut inserted_bg = false;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel_end) = svg[i..].find('>') else {
                out.push_str(&svg[i..]);
                break;
            };
            let end = i + rel_end;
            let tag = &svg[i..=end];

            if !inserted_bg && tag.starts_with("<svg ") {
                out.push_str(tag);
                // Insert a themed background rect matching the root width/height.
                let w = extract_attr(tag, "width").unwrap_or("120");
                let h = extract_attr(tag, "height").unwrap_or("60");
                let _ = write!(
                    out,
                    r#"<rect x="0" y="0" width="{w}" height="{h}" fill="{}" />"#,
                    p.canvas
                );
                inserted_bg = true;
                i = end + 1;
                continue;
            }

            if let Some(classes) = extract_attr(tag, "class") {
                if !tag.starts_with("<svg ") {
                    let attrs = standalone_attrs_for_classes(classes, &p, sans, mono);
                    if !attrs.is_empty() {
                        if let Some(before_self_close) = tag.strip_suffix("/>") {
                            out.push_str(before_self_close);
                            out.push(' ');
                            out.push_str(&attrs);
                            out.push_str(" />");
                        } else if let Some(before_close) = tag.strip_suffix('>') {
                            out.push_str(before_close);
                            out.push(' ');
                            out.push_str(&attrs);
                            out.push('>');
                        } else {
                            out.push_str(tag);
                        }
                        i = end + 1;
                        continue;
                    }
                }
            }

            out.push_str(tag);
            i = end + 1;
        } else {
            let next = svg[i..].find('<').map_or(svg.len(), |n| i + n);
            out.push_str(&svg[i..next]);
            i = next;
        }
    }

    out
}

fn extract_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(r#"{name}=""#);
    let pos = tag.find(&needle)?;
    let rest = &tag[pos + needle.len()..];
    let close = rest.find('"')?;
    Some(&rest[..close])
}

fn standalone_attrs_for_classes(
    classes: &str,
    p: &StandalonePalette,
    sans: &str,
    mono: &str,
) -> String {
    let has = |c: &str| classes.split_whitespace().any(|tok| tok == c);
    if has("md-node") {
        let stroke = if has("md-node-accent") {
            p.accent_stroke
        } else if has("md-node-muted") {
            p.muted_stroke
        } else {
            p.node_stroke
        };
        let sw = if has("md-node-muted") { "1" } else { "1.35" };
        return format!(
            r#"fill="{}" stroke="{stroke}" stroke-width="{sw}""#,
            p.node_bg
        );
    }
    if has("md-node-divider") {
        return format!(r#"fill="none" stroke="{}" stroke-width="1""#, p.border);
    }
    if has("md-subgraph") {
        return format!(
            r#"fill="{}" fill-opacity="0.55" stroke="{}" stroke-width="1" stroke-dasharray="4 3""#,
            p.subtle, p.border
        );
    }
    if has("md-subgraph-title") {
        return format!(
            r#"fill="{}" font-size="11" font-weight="600" font-family="{mono}""#,
            p.muted
        );
    }
    if has("md-label") {
        let fill = if has("md-label-muted") {
            p.muted
        } else {
            p.text
        };
        let size = if has("md-label-muted") { "12" } else { "13" };
        let weight = if has("md-label-bold") { "650" } else { "500" };
        return format!(
            r#"fill="{fill}" font-size="{size}" font-weight="{weight}" font-family="{sans}""#
        );
    }
    if has("md-edge") {
        let stroke = if has("md-edge-accent") {
            p.edge_accent
        } else {
            p.edge
        };
        let sw = if has("md-edge-thick") { "2.6" } else { "1.5" };
        let dash = if has("md-edge-dashed") {
            r#" stroke-dasharray="5 3""#
        } else {
            ""
        };
        return format!(
            r#"fill="none" stroke="{stroke}" stroke-width="{sw}" stroke-linecap="round" stroke-linejoin="round"{dash}"#
        );
    }
    if has("md-lifeline") {
        return format!(
            r#"fill="none" stroke="{}" stroke-width="1" stroke-dasharray="4 4""#,
            p.border
        );
    }
    if has("md-arrow") {
        return format!(r#"fill="{}" stroke="none""#, p.edge);
    }
    if has("md-uml-hollow") {
        return format!(
            r#"fill="{}" stroke="{}" stroke-width="1.4""#,
            p.canvas, p.edge
        );
    }
    if has("md-edge-label-bg") {
        return format!(
            r#"fill="{}" stroke="{}" stroke-width="0.75""#,
            p.canvas, p.border
        );
    }
    if has("md-edge-label") {
        return format!(
            r#"fill="{}" font-size="11.5" font-family="{mono}""#,
            p.muted
        );
    }
    if has("md-note-box") {
        return format!(
            r#"fill="{}" stroke="{}" stroke-width="1""#,
            p.note_bg, p.border
        );
    }
    if has("md-er-key") {
        let fill = if has("md-er-key-accent") {
            p.accent_stroke
        } else {
            p.node_stroke
        };
        return format!(r#"fill="{fill}" font-size="11" font-weight="600" font-family="{mono}""#);
    }
    if has("md-er-type") {
        return format!(
            r#"fill="{}" font-size="11.5" font-family="{mono}""#,
            p.muted
        );
    }
    if has("md-er-name") {
        return format!(r#"fill="{}" font-size="12" font-family="{mono}""#, p.text);
    }
    if has("md-er-circle") {
        return format!(
            r#"fill="{}" stroke="{}" stroke-width="1.5""#,
            p.canvas, p.edge_accent
        );
    }
    if has("md-state-start") {
        return format!(r#"fill="{}" stroke="none""#, p.node_stroke);
    }
    if has("md-state-end-outer") {
        return format!(
            r#"fill="{}" stroke="{}" stroke-width="1.5""#,
            p.canvas, p.node_stroke
        );
    }
    if has("md-gantt-bg") {
        return format!(
            r#"fill="{}" stroke="{}" stroke-width="1""#,
            p.gantt_bg, p.border
        );
    }
    if has("md-gantt-grid") {
        return format!(
            r#"fill="none" stroke="{}" stroke-width="0.75" stroke-dasharray="3 3""#,
            p.border
        );
    }
    if has("md-gantt-section") {
        return format!(r#"fill="{}" fill-opacity="0.28" stroke="none""#, p.border);
    }
    if has("md-gantt-bar") {
        return format!(
            r#"fill="{}" fill-opacity="0.82" stroke="{}" stroke-width="1""#,
            p.node_stroke, p.node_stroke
        );
    }
    if has("md-gantt-done") {
        return format!(
            r#"fill="{}" fill-opacity="0.75" stroke="{}" stroke-width="1""#,
            p.gantt_done, p.gantt_done
        );
    }
    if has("md-gantt-active") {
        return format!(
            r#"fill="{}" fill-opacity="0.92" stroke="{}" stroke-width="1.2""#,
            p.gantt_active, p.gantt_active
        );
    }
    if has("md-gantt-crit") {
        return format!(
            r#"fill="{}" fill-opacity="0.85" stroke="{}" stroke-width="1.2""#,
            p.gantt_crit, p.gantt_crit
        );
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mermaid::sanitizer::sanitize_svg;

    #[test]
    fn strips_safe_formatting_tags_and_splits_br_lines() {
        let cleaned = clean_label(r#""<b>Work</b> (<code>work</code>)<br/>Overview · Remote""#);
        assert_eq!(cleaned, "Work (work)\nOverview · Remote");

        let mut svg = SvgBuilder::new(200.0, 100.0, "Test");
        svg.text(100.0, 50.0, &cleaned, "middle", "md-label");
        let out = svg.finish();
        assert!(out.contains("<tspan x=\"100\" dy=\"0\">Work (work)</tspan>"));
        assert!(out.contains("<tspan x=\"100\" dy=\"17\">Overview · Remote</tspan>"));
        assert!(!out.contains("&lt;b&gt;"));
        assert!(!out.contains("&lt;code&gt;"));
        assert!(!out.contains("&lt;br"));
        assert!(sanitize_svg(&out, 64 * 1024).is_some());
    }

    #[test]
    fn preserves_unsafe_tags_for_xml_escaping() {
        let cleaned = clean_label(
            r#""<script>alert(1)</script><img src=x onerror=alert(1)><b onclick=x>hi</b>""#,
        );
        assert!(cleaned.contains("<script>alert(1)</script>"));
        assert!(cleaned.contains("<img src=x onerror=alert(1)>"));
        assert!(cleaned.contains("<b onclick=x>"));

        let mut svg = SvgBuilder::new(200.0, 100.0, "Test");
        svg.text(100.0, 50.0, &cleaned, "middle", "md-label");
        let out = svg.finish();
        assert!(!out.contains("<script>"));
        assert!(!out.contains("<img "));
        assert!(out.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(sanitize_svg(&out, 64 * 1024).is_some());
    }

    #[test]
    fn standalone_theme_passes_sanitizer() {
        let mut svg = SvgBuilder::new(200.0, 100.0, "Themed");
        svg.rect(10.0, 10.0, 80.0, 40.0, 5.0, "md-node");
        svg.text(50.0, 30.0, "Hello", "middle", "md-label");
        let raw = svg.finish();

        for dark in [false, true] {
            let themed = apply_standalone_theme(&raw, dark);
            assert!(
                sanitize_svg(&themed, 64 * 1024).is_some(),
                "themed SVG (dark={dark}) must pass sanitizer: {themed}"
            );
            assert!(themed.contains("fill=\"#"));
        }
    }
}
