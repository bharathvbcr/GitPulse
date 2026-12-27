// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unicode 15+ grapheme clustering and display-width rules for DEC Private Mode 2027.
//!
//! Zero external crate dependencies: keeps `waylode-vt`'s dependency graph and
//! `Cargo.lock` minimal while delivering cross-engine parity with
//! `@xterm/addon-unicode-graphemes` (`"15-graphemes"`).

/// DEC Private Mode number for Unicode grapheme clustering (Mitchell Hashimoto / Ghostty / Contour).
pub const MODE_GRAPHEME_CLUSTERING: u16 = 2027;

/// How an incoming scalar relates to the preceding terminal cell's grapheme cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinAction {
    /// Starts a new terminal cell.
    Break,
    /// Attaches to the preceding cell's zero-width buffer without changing its width.
    AttachKeepWidth,
    /// Attaches to the preceding cell's zero-width buffer and widens a 1-cell base to 2 cells.
    AttachAndWidenTo2,
}

#[inline]
pub fn is_zwj(c: char) -> bool {
    c == '\u{200D}'
}

#[inline]
pub fn is_vs16(c: char) -> bool {
    c == '\u{FE0F}'
}

#[inline]
pub fn is_vs15(c: char) -> bool {
    c == '\u{FE0E}'
}

#[inline]
pub fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

#[inline]
pub fn is_fitzpatrick_skin_tone(c: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

#[inline]
pub fn is_keycap_base(c: char) -> bool {
    matches!(c, '#' | '*' | '0'..='9')
}

#[inline]
pub fn is_combining_enclosing_keycap(c: char) -> bool {
    c == '\u{20E3}'
}

#[inline]
pub fn is_tag_spec_char(c: char) -> bool {
    ('\u{E0020}'..='\u{E007E}').contains(&c)
}

#[inline]
pub fn is_cancel_tag(c: char) -> bool {
    c == '\u{E007F}'
}

/// Unicode 15.1 `Extended_Pictographic` check covering emoji & pictographic symbols
/// used in ZWJ sequences (GB11).
pub fn is_extended_pictographic(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x00A9
            | 0x00AE
            | 0x203C
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x2199
            | 0x21A9..=0x21AA
            | 0x231A..=0x231B
            | 0x2328
            | 0x2388
            | 0x23CF
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x24C2
            | 0x25AA..=0x25AB
            | 0x25B6
            | 0x25C0
            | 0x25FB..=0x25FE
            | 0x2600..=0x27BF
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
            | 0x1F000..=0x1FAFF
            | 0x1FC00..=0x1FFFD
    )
}

/// Unicode 15.1 `Emoji_Modifier_Base` check for Fitzpatrick skin-tone modifiers.
pub fn is_emoji_modifier_base(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x261D
            | 0x26F9
            | 0x270A..=0x270D
            | 0x1F385
            | 0x1F3C2..=0x1F3C4
            | 0x1F3C7
            | 0x1F3CA..=0x1F3CC
            | 0x1F442..=0x1F443
            | 0x1F446..=0x1F450
            | 0x1F466..=0x1F478
            | 0x1F47C
            | 0x1F481..=0x1F483
            | 0x1F485..=0x1F487
            | 0x1F48F
            | 0x1F491
            | 0x1F4AA
            | 0x1F574..=0x1F575
            | 0x1F57A
            | 0x1F590
            | 0x1F595..=0x1F596
            | 0x1F645..=0x1F647
            | 0x1F64B..=0x1F64F
            | 0x1F6A3
            | 0x1F6B4..=0x1F6B6
            | 0x1F6C0
            | 0x1F6CC
            | 0x1F90C
            | 0x1F90F
            | 0x1F918..=0x1F91F
            | 0x1F926
            | 0x1F930..=0x1F939
            | 0x1F93C..=0x1F93E
            | 0x1F977
            | 0x1F9B5..=0x1F9B6
            | 0x1F9B8..=0x1F9B9
            | 0x1F9BB
            | 0x1F9CD..=0x1F9CF
            | 0x1F9D1..=0x1F9DD
            | 0x1FAC3..=0x1FAC5
            | 0x1FAF0..=0x1FAF8
    )
}

/// Text-presentation emoji bases that widen from 1 cell to 2 cells when followed by VS16 (`U+FE0F`).
pub fn is_vs16_widenable(c: char) -> bool {
    is_extended_pictographic(c)
}

/// Decides whether `next` joins the grapheme cluster stored in `(prev_base, prev_zw)`.
pub fn classify_join(prev_base: char, prev_zw: &[char], next: char) -> JoinAction {
    // GB11: Extended_Pictographic × ZWJ × Extended_Pictographic
    if prev_zw.last().copied().is_some_and(is_zwj) && is_extended_pictographic(next) {
        return JoinAction::AttachAndWidenTo2;
    }

    // ZWJ attaches to an Extended_Pictographic / emoji cluster so the following emoji joins.
    if is_zwj(next) {
        return JoinAction::AttachKeepWidth;
    }

    // VS16 widens text-presentation emoji bases (e.g. U+2764 + U+FE0F -> ❤️).
    if is_vs16(next) {
        let anchor = prev_zw
            .iter()
            .rev()
            .copied()
            .find(|&ch| !is_vs16(ch) && !is_vs15(ch))
            .unwrap_or(prev_base);
        return if is_vs16_widenable(anchor) {
            JoinAction::AttachAndWidenTo2
        } else {
            JoinAction::AttachKeepWidth
        };
    }

    // VS15 attaches without widening.
    if is_vs15(next) {
        return JoinAction::AttachKeepWidth;
    }

    // Fitzpatrick skin-tone modifiers attach to an Emoji_Modifier_Base and ensure width 2.
    if is_fitzpatrick_skin_tone(next) {
        let anchor = prev_zw
            .iter()
            .rev()
            .copied()
            .find(|&ch| !is_vs16(ch) && !is_vs15(ch))
            .unwrap_or(prev_base);
        if is_emoji_modifier_base(anchor) {
            return JoinAction::AttachAndWidenTo2;
        }
        return JoinAction::Break;
    }

    // GB12 / GB13: Pair Regional Indicator symbols into a 2-cell flag.
    if is_regional_indicator(next) && is_regional_indicator(prev_base) {
        let ri_count = 1 + prev_zw
            .iter()
            .filter(|&&ch| is_regional_indicator(ch))
            .count();
        if ri_count % 2 == 1 {
            return JoinAction::AttachAndWidenTo2;
        }
        return JoinAction::Break;
    }

    // Keycap sequence: [#*0-9] + optional VS16 + U+20E3 -> width 2.
    if is_combining_enclosing_keycap(next) && is_keycap_base(prev_base) {
        return JoinAction::AttachAndWidenTo2;
    }

    // Emoji tag sequences (subdivision flags starting with U+1F3F4).
    if prev_base == '\u{1F3F4}' && (is_tag_spec_char(next) || is_cancel_tag(next)) {
        return JoinAction::AttachAndWidenTo2;
    }

    JoinAction::Break
}

/// Computes the terminal cell width (`0`, `1`, or `2`) of a single grapheme cluster.
///
/// When `mode_2027` is `true`, applies Unicode 15+ grapheme clustering widening rules
/// (ZWJ sequences, VS16 widened emoji, regional indicator pairs, Fitzpatrick modifiers,
/// keycaps, and subdivision flag tag sequences).
/// When `mode_2027` is `false`, falls back to single-scalar Unicode 11 display width
/// matching `@xterm/addon-unicode11` and raw `alacritty_terminal`.
pub fn grapheme_width(cluster: &str, mode_2027: bool) -> u8 {
    let mut chars = cluster.chars();
    let Some(first) = chars.next() else {
        return 0;
    };

    let mut width = single_scalar_width(first);
    if !mode_2027 {
        return width;
    }

    let mut zw = Vec::new();
    for ch in chars {
        match classify_join(first, &zw, ch) {
            JoinAction::AttachAndWidenTo2 => {
                width = 2;
                zw.push(ch);
            }
            JoinAction::AttachKeepWidth => {
                zw.push(ch);
            }
            JoinAction::Break => {
                // Zero-width combining marks attach without widening.
                if single_scalar_width(ch) == 0 {
                    zw.push(ch);
                }
            }
        }
    }
    width
}

/// Single-scalar Unicode 11 display width (`0`, `1`, or `2`).
pub fn single_scalar_width(c: char) -> u8 {
    if is_vs16(c) || is_vs15(c) || is_zwj(c) {
        return 0;
    }
    let cp = c as u32;
    // Control characters and C0/C1/DEL.
    if cp == 0 || cp < 0x20 || (0x7F..0xA0).contains(&cp) {
        return 0;
    }
    // Common combining marks & zero-width formatters.
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xFEFF
            | 0xE0100..=0xE01EF
    ) {
        return 0;
    }
    // East Asian Wide / Fullwidth and Emoji_Presentation=Yes ranges.
    if is_wide_scalar(cp) {
        return 2;
    }
    1
}

fn is_wide_scalar(cp: u32) -> bool {
    matches!(
        cp,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0xA4CF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x16FE0..=0x16FFF
            | 0x17000..=0x187F7
            | 0x18800..=0x18CD5
            | 0x18D00..=0x18D08
            | 0x1AFF0..=0x1B2FF
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F200..=0x1F2FF
            | 0x1F300..=0x1F320
            | 0x1F32D..=0x1F335
            | 0x1F337..=0x1F37C
            | 0x1F37E..=0x1F393
            | 0x1F3A0..=0x1F3CA
            | 0x1F3CF..=0x1F3D3
            | 0x1F3E0..=0x1F3F0
            | 0x1F3F4
            | 0x1F3F8..=0x1F43E
            | 0x1F440
            | 0x1F442..=0x1F4FC
            | 0x1F4FF..=0x1F53D
            | 0x1F54B..=0x1F54E
            | 0x1F550..=0x1F567
            | 0x1F57A
            | 0x1F595..=0x1F596
            | 0x1F5A4
            | 0x1F5FB..=0x1F64F
            | 0x1F680..=0x1F6C5
            | 0x1F6CC
            | 0x1F6D0..=0x1F6D2
            | 0x1F6D5..=0x1F6D7
            | 0x1F6DC..=0x1F6DF
            | 0x1F6EB..=0x1F6EC
            | 0x1F6F4..=0x1F6FC
            | 0x1F7E0..=0x1F7EB
            | 0x1F7F0
            | 0x1F90C..=0x1F93A
            | 0x1F93C..=0x1F945
            | 0x1F947..=0x1F9FF
            | 0x1FA70..=0x1FAFF
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    )
}
