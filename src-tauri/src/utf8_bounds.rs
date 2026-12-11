//! Shared UTF-8 byte-bounded slicing and truncation helpers.
//!
//! Every helper clamps byte budgets onto UTF-8 character boundaries via
//! [`str::floor_char_boundary`] and [`str::ceil_char_boundary`] and is
//! panic-free on empty strings, zero budgets, oversized budgets, and arbitrary
//! multi-byte UTF-8 sequences (including calls from panic hooks).

/// Returns the longest valid UTF-8 prefix of `text` whose byte length is at
/// most `max_bytes`.
#[inline]
pub(crate) fn prefix_bytes(text: &str, max_bytes: usize) -> &str {
    &text[..text.floor_char_boundary(max_bytes)]
}

/// Returns the longest valid UTF-8 suffix of `text` whose byte length is at
/// most `max_bytes`.
#[inline]
pub(crate) fn suffix_bytes(text: &str, max_bytes: usize) -> &str {
    let start = text.ceil_char_boundary(text.len().saturating_sub(max_bytes));
    &text[start..]
}

/// Truncates `text` in place to at most `max_bytes` bytes on a UTF-8 character
/// boundary.
#[inline]
pub(crate) fn truncate_in_place(text: &mut String, max_bytes: usize) {
    if text.len() > max_bytes {
        let end = text.floor_char_boundary(max_bytes);
        text.truncate(end);
    }
}

/// Splits `text` into a valid UTF-8 prefix of at most `head_budget` bytes, a
/// non-overlapping valid UTF-8 suffix of at most `tail_budget` bytes, and the
/// number of elided bytes between them.
#[inline]
pub(crate) fn split_head_tail(
    text: &str,
    head_budget: usize,
    tail_budget: usize,
) -> (&str, &str, usize) {
    let head_end = text.floor_char_boundary(head_budget);
    let tail_start = text
        .ceil_char_boundary(text.len().saturating_sub(tail_budget))
        .max(head_end);
    (
        &text[..head_end],
        &text[tail_start..],
        tail_start - head_end,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Byte lengths: 'a' = 1, 'é' = 2, '€' = 3, '😀' = 4 (total = 10 bytes).
    const MIXED: &str = "aé€😀";

    #[test]
    fn prefix_bytes_handles_empty_zero_and_oversized_limits() {
        assert_eq!(prefix_bytes("", 0), "");
        assert_eq!(prefix_bytes("", 16), "");
        assert_eq!(prefix_bytes("", usize::MAX), "");
        assert_eq!(prefix_bytes(MIXED, 0), "");
        assert_eq!(prefix_bytes(MIXED, MIXED.len()), MIXED);
        assert_eq!(prefix_bytes(MIXED, MIXED.len() + 100), MIXED);
        assert_eq!(prefix_bytes(MIXED, usize::MAX), MIXED);
    }

    #[test]
    fn prefix_bytes_clamps_every_multibyte_boundary() {
        let expected = [
            "",      // 0
            "a",     // 1 (ASCII)
            "a",     // 2 (inside 2-byte 'é')
            "aé",    // 3 (after 'é')
            "aé",    // 4 (inside 3-byte '€')
            "aé",    // 5 (inside 3-byte '€')
            "aé€",   // 6 (after '€')
            "aé€",   // 7 (inside 4-byte '😀')
            "aé€",   // 8 (inside 4-byte '😀')
            "aé€",   // 9 (inside 4-byte '😀')
            "aé€😀", // 10 (full)
        ];
        for (budget, want) in expected.iter().enumerate() {
            let got = prefix_bytes(MIXED, budget);
            assert_eq!(got, *want, "budget={budget}");
            assert!(got.len() <= budget);
        }
    }

    #[test]
    fn suffix_bytes_handles_empty_zero_and_oversized_limits() {
        assert_eq!(suffix_bytes("", 0), "");
        assert_eq!(suffix_bytes("", 16), "");
        assert_eq!(suffix_bytes("", usize::MAX), "");
        assert_eq!(suffix_bytes(MIXED, 0), "");
        assert_eq!(suffix_bytes(MIXED, MIXED.len()), MIXED);
        assert_eq!(suffix_bytes(MIXED, MIXED.len() + 100), MIXED);
        assert_eq!(suffix_bytes(MIXED, usize::MAX), MIXED);
    }

    #[test]
    fn suffix_bytes_clamps_every_multibyte_boundary() {
        let expected = [
            "",      // 0
            "",      // 1 (inside 4-byte '😀')
            "",      // 2 (inside 4-byte '😀')
            "",      // 3 (inside 4-byte '😀')
            "😀",    // 4 (exact '😀')
            "😀",    // 5 (inside 3-byte '€')
            "😀",    // 6 (inside 3-byte '€')
            "€😀",   // 7 (exact '€😀')
            "€😀",   // 8 (inside 2-byte 'é')
            "é€😀",  // 9 (exact 'é€😀')
            "aé€😀", // 10 (full)
        ];
        for (budget, want) in expected.iter().enumerate() {
            let got = suffix_bytes(MIXED, budget);
            assert_eq!(got, *want, "budget={budget}");
            assert!(got.len() <= budget);
        }
    }

    #[test]
    fn truncate_in_place_matches_prefix_bytes() {
        for budget in 0..=MIXED.len() + 4 {
            let mut buf = MIXED.to_string();
            truncate_in_place(&mut buf, budget);
            assert_eq!(buf, prefix_bytes(MIXED, budget), "budget={budget}");
        }
        let mut empty = String::new();
        truncate_in_place(&mut empty, 0);
        assert_eq!(empty, "");
        truncate_in_place(&mut empty, usize::MAX);
        assert_eq!(empty, "");
    }

    #[test]
    fn split_head_tail_handles_empty_zero_multibyte_and_overlapping_budgets() {
        assert_eq!(split_head_tail("", 0, 0), ("", "", 0));
        assert_eq!(split_head_tail("", 10, 10), ("", "", 0));
        assert_eq!(split_head_tail(MIXED, 0, 0), ("", "", MIXED.len()));

        // ASCII + 2-byte + 3-byte + 4-byte at split edges.
        assert_eq!(split_head_tail(MIXED, 2, 5), ("a", "😀", 5));
        assert_eq!(split_head_tail(MIXED, 3, 4), ("aé", "😀", 3));
        assert_eq!(split_head_tail(MIXED, 6, 4), ("aé€", "😀", 0));

        // Overlapping / oversized budgets never overlap or underflow.
        for head_budget in 0..=MIXED.len() + 2 {
            for tail_budget in 0..=MIXED.len() + 2 {
                let (head, tail, elided) = split_head_tail(MIXED, head_budget, tail_budget);
                assert!(head.len() <= head_budget);
                assert!(tail.len() <= tail_budget);
                assert_eq!(head.len() + elided + tail.len(), MIXED.len());
            }
        }
        assert_eq!(
            split_head_tail(MIXED, usize::MAX, usize::MAX),
            (MIXED, "", 0)
        );
    }
}
