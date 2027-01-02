// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unicode 15+ grapheme clustering rules for DEC Private Mode 2027.
//!
//! Zero external crate dependencies: delivers cross-engine parity with
//! `@xterm/addon-unicode-graphemes` (`"15-graphemes"`) and `waylode-vt` while
//! operating directly on `&str` cell mark buffers without heap allocation.

/// How an incoming scalar relates to the preceding terminal cell's grapheme cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JoinAction {
    /// Starts a new terminal cell.
    Break,
    /// Attaches to the preceding cell's mark buffer without changing its width.
    AttachKeepWidth,
    /// Attaches to the preceding cell's mark buffer and widens a 1-cell base to 2 cells.
    AttachAndWidenTo2,
}

#[inline]
pub(crate) const fn is_zwj(c: char) -> bool {
    c == '\u{200D}'
}

#[inline]
pub(crate) const fn is_vs16(c: char) -> bool {
    c == '\u{FE0F}'
}

#[inline]
pub(crate) const fn is_vs15(c: char) -> bool {
    c == '\u{FE0E}'
}

#[inline]
pub(crate) const fn is_regional_indicator(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

#[inline]
pub(crate) const fn is_fitzpatrick_skin_tone(c: char) -> bool {
    matches!(c, '\u{1F3FB}'..='\u{1F3FF}')
}

#[inline]
pub(crate) const fn is_keycap_base(c: char) -> bool {
    matches!(c, '#' | '*' | '0'..='9')
}

#[inline]
pub(crate) const fn is_combining_enclosing_keycap(c: char) -> bool {
    c == '\u{20E3}'
}

#[inline]
pub(crate) const fn is_tag_spec_char(c: char) -> bool {
    matches!(c, '\u{E0020}'..='\u{E007E}')
}

#[inline]
pub(crate) const fn is_cancel_tag(c: char) -> bool {
    c == '\u{E007F}'
}

/// Unicode 15.1+ `Extended_Pictographic` check covering emoji and pictographic
/// symbols used in ZWJ sequences (UAX #29 GB11).
#[inline]
pub(crate) const fn is_extended_pictographic(c: char) -> bool {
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

/// Unicode 15.1+ `Emoji_Modifier_Base` check for Fitzpatrick skin-tone modifiers.
#[inline]
pub(crate) const fn is_emoji_modifier_base(c: char) -> bool {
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
#[inline]
pub(crate) const fn is_vs16_widenable(c: char) -> bool {
    is_extended_pictographic(c)
}

/// Fast filter for scalars that can join a preceding cell even when that cell has no marks yet.
/// Only GB11 (ZWJ + Extended_Pictographic) can join when this returns `false`, and GB11 requires
/// the preceding cell to already carry a trailing ZWJ mark.
#[inline(always)]
pub(crate) const fn may_join_without_zwj(cp: u32) -> bool {
    matches!(
        cp,
        0x200D
            | 0x20E3
            | 0xFE0E..=0xFE0F
            | 0x1F1E6..=0x1F1FF
            | 0x1F3FB..=0x1F3FF
            | 0xE0020..=0xE007F
    )
}

/// Decides whether `next` joins the grapheme cluster stored in `(prev_base, prev_marks)`.
#[inline]
pub(crate) fn classify_join(prev_base: char, prev_marks: &str, next: char) -> JoinAction {
    // Plain ASCII scalars never join a preceding grapheme cluster.
    if (next as u32) < 0x80 {
        return JoinAction::Break;
    }

    // GB11: Extended_Pictographic Extend* ZWJ × Extended_Pictographic
    if prev_marks.chars().next_back().is_some_and(is_zwj)
        && is_extended_pictographic(prev_base)
        && is_extended_pictographic(next)
    {
        return JoinAction::AttachAndWidenTo2;
    }

    // ZWJ attaches without changing width so a following emoji joins.
    if is_zwj(next) {
        return JoinAction::AttachKeepWidth;
    }

    // VS16 widens text-presentation emoji bases (e.g. U+2764 + U+FE0F -> ❤️).
    if is_vs16(next) {
        let anchor = prev_marks
            .chars()
            .rev()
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
        let anchor = prev_marks
            .chars()
            .rev()
            .find(|&ch| !is_vs16(ch) && !is_vs15(ch))
            .unwrap_or(prev_base);
        if is_emoji_modifier_base(anchor) {
            return JoinAction::AttachAndWidenTo2;
        }
        return JoinAction::Break;
    }

    // GB12 / GB13: Pair Regional Indicator symbols into a 2-cell flag.
    if is_regional_indicator(next) && is_regional_indicator(prev_base) {
        let ri_count = 1 + prev_marks
            .chars()
            .filter(|&ch| is_regional_indicator(ch))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_always_breaks() {
        assert_eq!(classify_join('a', "", 'b'), JoinAction::Break);
        assert_eq!(classify_join('👨', "\u{200D}", 'x'), JoinAction::Break);
    }

    #[test]
    fn zwj_vs16_ri_skin_tone_keycap_and_tags() {
        assert_eq!(
            classify_join('👨', "", '\u{200D}'),
            JoinAction::AttachKeepWidth
        );
        assert_eq!(
            classify_join('👨', "\u{200D}", '👩'),
            JoinAction::AttachAndWidenTo2
        );
        assert_eq!(
            classify_join('\u{2764}', "", '\u{FE0F}'),
            JoinAction::AttachAndWidenTo2
        );
        assert_eq!(
            classify_join('\u{2764}', "", '\u{FE0E}'),
            JoinAction::AttachKeepWidth
        );
        assert_eq!(classify_join('🇺', "", '🇸'), JoinAction::AttachAndWidenTo2);
        assert_eq!(classify_join('🇺', "🇸", '🇯'), JoinAction::Break);
        assert_eq!(classify_join('👍', "", '🏽'), JoinAction::AttachAndWidenTo2);
        assert_eq!(classify_join('a', "", '🏽'), JoinAction::Break);
        assert_eq!(
            classify_join('1', "\u{FE0F}", '\u{20E3}'),
            JoinAction::AttachAndWidenTo2
        );
        assert_eq!(
            classify_join('🏴', "", '\u{E0067}'),
            JoinAction::AttachAndWidenTo2
        );
    }
}
