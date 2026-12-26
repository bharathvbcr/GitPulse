// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Turning file text into what is drawn: tabs, colours per line, base64.

use std::ops::Range;

use gpui::{font, px, FontStyle, FontWeight, Hsla, SharedString, TextRun, UnderlineStyle};

use super::backend::HighlightSpan;
use super::theme::{Palette, TokenKind};

/// Bytes of one line that are drawn. Shaping a megabyte line would stall every
/// frame; the rest is counted on the line itself, as VS Code does.
pub const MAX_DRAWN_LINE_BYTES: usize = 10_000;

pub const TAB_WIDTH: usize = 4;

/// The font of everything that is not code.
pub const UI_FONT: &str = ".SystemUIFont";

#[cfg(target_os = "macos")]
pub const CODE_FONT: &str = "SF Mono";
#[cfg(target_os = "windows")]
pub const CODE_FONT: &str = "Cascadia Mono";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const CODE_FONT: &str = "DejaVu Sans Mono";

/// A line as drawn: tabs become spaces, and an overlong line ends in a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawnLine {
    pub text: String,
    /// Bytes of the source line that are drawn.
    pub shown: usize,
    /// `(source byte of a tab, spaces drawn for it)`.
    tabs: Vec<(usize, usize)>,
}

impl DrawnLine {
    pub fn new(line: &str) -> Self {
        let mut shown = line.len().min(MAX_DRAWN_LINE_BYTES);
        while !line.is_char_boundary(shown) {
            shown -= 1;
        }
        let body = &line[..shown];
        let mut tabs = Vec::new();
        let mut text = if body.contains('\t') {
            let mut text = String::with_capacity(body.len() + 16);
            let mut column = 0;
            for (at, c) in body.char_indices() {
                if c == '\t' {
                    let width = TAB_WIDTH - column % TAB_WIDTH;
                    tabs.push((at, width));
                    text.extend(std::iter::repeat_n(' ', width));
                    column += width;
                } else {
                    text.push(c);
                    column += 1;
                }
            }
            text
        } else {
            body.to_string()
        };
        if shown < line.len() {
            let hidden = line[shown..].chars().count();
            text.push_str(&format!(" \u{2026} {hidden} more characters not shown"));
        }
        Self { text, shown, tabs }
    }

    /// Byte offset in the drawn text of a source byte column.
    pub fn to_drawn(&self, column: usize) -> usize {
        let column = column.min(self.shown);
        let extra: usize = self
            .tabs
            .iter()
            .take_while(|(at, _)| *at < column)
            .map(|(_, width)| width - 1)
            .sum();
        column + extra
    }

    /// The source byte column a drawn offset stands for.
    pub fn from_drawn(&self, offset: usize) -> usize {
        let mut extra = 0;
        for &(at, width) in &self.tabs {
            let start = at + extra;
            if offset <= start {
                break;
            }
            if offset < start + width {
                // Inside a tab: the nearer side.
                return if offset - start > width / 2 {
                    at + 1
                } else {
                    at
                };
            }
            extra += width - 1;
        }
        offset.saturating_sub(extra).min(self.shown)
    }
}

pub type LineColours = Vec<(Range<usize>, TokenKind)>;

/// Splits document-wide UTF-16 spans into byte ranges within each line.
/// `text` has `\n` breaks only.
pub fn colours_by_line(text: &str, spans: &[HighlightSpan]) -> Vec<LineColours> {
    struct Row<'a> {
        walk: Utf16Walk<'a>,
        start: u32,
        end: u32,
    }
    let mut unit = 0u32;
    let mut rows: Vec<Row> = text
        .split('\n')
        .map(|line| {
            let start = unit;
            let end = start + utf16_len(line);
            unit = end + 1;
            Row {
                walk: Utf16Walk {
                    line,
                    byte: 0,
                    unit: 0,
                },
                start,
                end,
            }
        })
        .collect();
    let mut sorted: Vec<&HighlightSpan> = spans.iter().filter(|s| s.end > s.start).collect();
    sorted.sort_by_key(|span| span.start);

    let mut lines = vec![LineColours::new(); rows.len()];
    let mut first = 0;
    for span in sorted {
        // Starts only go up, so this row and each row's walk only go forward.
        while rows.get(first).is_some_and(|row| row.end < span.start) {
            first += 1;
        }
        let Some(kind) = TokenKind::parse(&span.kind) else {
            continue;
        };
        for (at, row) in rows.iter_mut().enumerate().skip(first) {
            if row.start >= span.end {
                break;
            }
            let from = row.walk.byte_at(span.start.saturating_sub(row.start));
            let to = row.walk.clone().byte_at(span.end - row.start);
            if to > from {
                lines[at].push((from..to, kind));
            }
        }
    }
    lines
}

fn utf16_len(text: &str) -> u32 {
    if text.is_ascii() {
        text.len() as u32
    } else {
        text.encode_utf16().count() as u32
    }
}

#[derive(Clone)]
struct Utf16Walk<'a> {
    line: &'a str,
    byte: usize,
    unit: u32,
}

impl Utf16Walk<'_> {
    /// The byte at a unit offset at or after the last one asked for.
    fn byte_at(&mut self, unit: u32) -> usize {
        for c in self.line[self.byte..].chars() {
            if self.unit >= unit {
                break;
            }
            self.unit += c.len_utf16() as u32;
            self.byte += c.len_utf8();
        }
        self.byte
    }
}

/// Decoration on top of the token colours, in source byte columns.
#[derive(Default)]
pub struct Decoration {
    /// Text an input method is still composing.
    pub marked: Option<Range<usize>>,
    /// Ranges drawn on a tinted background.
    pub tinted: Vec<Range<usize>>,
    pub tint: Option<Hsla>,
}

/// The runs that colour a drawn line. They always cover it exactly: a stale
/// colour range left by an edit is clipped, never trusted.
pub fn text_runs(
    line: &DrawnLine,
    colours: &[(Range<usize>, TokenKind)],
    decoration: &Decoration,
    palette: &Palette,
) -> Vec<TextRun> {
    let clip = |range: &Range<usize>| {
        let snap = |column: usize| {
            let mut at = line.to_drawn(column);
            while !line.text.is_char_boundary(at) {
                at -= 1;
            }
            at
        };
        snap(range.start)..snap(range.end)
    };
    let coloured: Vec<(Range<usize>, TokenKind)> = colours
        .iter()
        .map(|(range, kind)| (clip(range), *kind))
        .collect();
    let marked = decoration.marked.as_ref().map(clip);
    let tinted: Vec<Range<usize>> = decoration.tinted.iter().map(clip).collect();
    let body_end = line.to_drawn(line.shown);

    let mut cuts = vec![0, body_end, line.text.len()];
    for range in coloured
        .iter()
        .map(|(range, _)| range)
        .chain(&marked)
        .chain(&tinted)
    {
        cuts.extend([range.start, range.end]);
    }
    cuts.sort_unstable();
    cuts.dedup();

    let base = font(CODE_FONT);
    let mut next = 0;
    cuts.windows(2)
        .map(|cut| {
            let at = cut[0];
            while coloured.get(next).is_some_and(|(range, _)| range.end <= at) {
                next += 1;
            }
            let kind = coloured[next..]
                .iter()
                .take_while(|(range, _)| range.start <= at)
                .find(|(range, _)| range.contains(&at))
                .map(|(_, kind)| *kind);
            let inside = |range: &Range<usize>| range.contains(&at);
            TextRun {
                len: cut[1] - at,
                font: gpui::Font {
                    style: if kind == Some(TokenKind::Comment) {
                        FontStyle::Italic
                    } else {
                        FontStyle::Normal
                    },
                    weight: FontWeight::NORMAL,
                    ..base.clone()
                },
                color: if at >= body_end {
                    palette.muted
                } else {
                    kind.map_or(palette.text, |kind| palette.token(kind))
                },
                background_color: decoration.tint.filter(|_| tinted.iter().any(inside)),
                underline: marked
                    .as_ref()
                    .filter(|r| inside(r))
                    .map(|_| UnderlineStyle {
                        color: Some(palette.accent),
                        thickness: px(1.),
                        wavy: false,
                    }),
                strikethrough: None,
            }
        })
        .collect()
}

/// Standard base64, whitespace ignored. `None` for anything malformed.
pub fn decode_base64(data: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    let mut bits = 0u32;
    let mut count = 0u32;
    let mut padding = 0;
    for byte in data.bytes().filter(|b| !b.is_ascii_whitespace()) {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padding += 1;
                continue;
            }
            _ => return None,
        };
        if padding > 0 {
            return None;
        }
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    (padding <= 2 && count < 6).then_some(out)
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// `12345` as `12,345`.
pub fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub fn plural(count: usize, one: &str, many: &str) -> SharedString {
    if count == 1 {
        format!("1 {one}").into()
    } else {
        format!("{} {many}", grouped(count)).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_map_both_ways_and_reach_the_next_stop() {
        let line = DrawnLine::new("a\tb\t\tc");
        assert_eq!(line.text, "a   b       c");
        for (source, drawn) in [(0, 0), (1, 1), (2, 4), (3, 5), (4, 8), (5, 12), (6, 13)] {
            assert_eq!(line.to_drawn(source), drawn, "source {source}");
            assert_eq!(line.from_drawn(drawn), source, "drawn {drawn}");
        }
        assert_eq!(line.from_drawn(2), 1);
        assert_eq!(line.from_drawn(3), 2);
    }

    #[test]
    fn an_overlong_line_says_how_much_is_missing() {
        // A two-byte character straddles the cut.
        let source = format!("{}{}", "x".repeat(MAX_DRAWN_LINE_BYTES - 1), "é".repeat(5));
        let line = DrawnLine::new(&source);
        assert_eq!(line.shown, MAX_DRAWN_LINE_BYTES - 1);
        assert!(line.text.ends_with(" 5 more characters not shown"));
        assert_eq!(line.from_drawn(line.text.len()), line.shown);
        assert_eq!(line.to_drawn(source.len()), line.shown);
    }

    #[test]
    fn colours_land_on_bytes_across_lines_and_wide_characters() {
        let text = "é𝄞fn\nab\n\ncd";
        let span = |start, end, kind: &str| HighlightSpan {
            start,
            end,
            kind: kind.to_string(),
        };
        // The comment runs from `b` over two breaks to `c`.
        let lines = colours_by_line(
            text,
            &[
                span(7, 11, "comment"),
                span(3, 5, "keyword"),
                span(5, 5, "keyword"),
                span(0, 1, "no such kind"),
            ],
        );
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], [(6..8, TokenKind::Keyword)]);
        assert_eq!(lines[1], [(1..2, TokenKind::Comment)]);
        assert!(lines[2].is_empty());
        assert_eq!(lines[3], [(0..1, TokenKind::Comment)]);
    }

    #[test]
    fn runs_cover_the_line_even_with_stale_colours() {
        let palette = Palette::dark();
        let line = DrawnLine::new("\té = 1");
        let runs = text_runs(
            &line,
            // Left over from longer text, and splitting the `é`.
            &[(1..2, TokenKind::Variable), (4..90, TokenKind::Number)],
            &Decoration {
                marked: Some(5..6),
                tinted: vec![2..3, 3..200],
                tint: Some(palette.added),
            },
            &palette,
        );
        assert_eq!(
            runs.iter().map(|run| run.len).sum::<usize>(),
            line.text.len()
        );
        let mut at = 0;
        for run in &runs {
            at += run.len;
            assert!(line.text.is_char_boundary(at));
        }
        assert!(runs.iter().any(|run| run.underline.is_some()));
    }

    #[test]
    fn base64_round_trips_known_values_and_refuses_junk() {
        for (encoded, plain) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9v\nYmFy", "foobar"),
        ] {
            assert_eq!(decode_base64(encoded).as_deref(), Some(plain.as_bytes()));
        }
        for bad in ["Z", "Zg==Zg", "Zm9v!", "===="] {
            assert_eq!(decode_base64(bad), None, "{bad}");
        }
    }

    #[test]
    fn numbers_read_the_way_people_write_them() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(plural(1, "file", "files").as_ref(), "1 file");
        assert_eq!(plural(2000, "file", "files").as_ref(), "2,000 files");
    }
}
