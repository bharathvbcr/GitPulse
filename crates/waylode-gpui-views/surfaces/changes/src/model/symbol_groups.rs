// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which symbol a hunk is in. Ported from `src/lib/diff/symbolGroups.ts`.

use super::patch_builder::HunkNumbers;
use crate::wire::CodeintelFileSymbol;

/// The smallest symbol the hunk touches on either side.
pub fn symbol_for_hunk(
    hunk: HunkNumbers,
    symbols: &[CodeintelFileSymbol],
) -> Option<&CodeintelFileSymbol> {
    let range =
        |start: u32, count: u32| (start > 0 && count > 0).then(|| (start, start + count - 1));
    let sides = [
        range(hunk.old_start, hunk.old_lines),
        range(hunk.new_start, hunk.new_lines),
    ];
    symbols
        .iter()
        .filter(|symbol| {
            let (first, last) = (symbol.span_start_line, symbol.span_end_line);
            let touches = |(start, end): &(u32, u32)| *start <= last && first <= *end;
            first > 0 && last > 0 && sides.iter().flatten().any(touches)
        })
        .min_by_key(|symbol| i64::from(symbol.span_end_line) - i64::from(symbol.span_start_line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tightest_symbol_on_either_side_is_named() {
        let symbol = |name: &str, start, end| CodeintelFileSymbol {
            symbol_name: name.into(),
            span_start_line: start,
            span_end_line: end,
            ..CodeintelFileSymbol::default()
        };
        let symbols = [
            symbol("outer", 1, 40),
            symbol("inner", 10, 20),
            symbol("other", 50, 60),
        ];
        let at = |old: (u32, u32), new: (u32, u32)| {
            let hunk = HunkNumbers {
                old_start: old.0,
                old_lines: old.1,
                new_start: new.0,
                new_lines: new.1,
            };
            symbol_for_hunk(hunk, &symbols).map_or("", |s| s.symbol_name.as_str())
        };
        assert_eq!(at((12, 2), (12, 2)), "inner");
        assert_eq!(at((3, 2), (3, 2)), "outer");
        assert_eq!(at((100, 2), (100, 2)), "");
        assert_eq!(at((0, 0), (100, 2)), "");
        assert_eq!(at((0, 0), (12, 1)), "inner");
    }
}
