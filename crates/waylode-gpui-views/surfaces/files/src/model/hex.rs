// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bytes as a hex dump, with a search and the numbers under a byte. Ported
//! from `src/lib/files/hexDump.ts`.

pub const ROW_BYTES: usize = 16;
pub const MAX_MATCHES: usize = 10_000;

pub fn offset_label(offset: usize) -> String {
    format!("{offset:08X}")
}

pub fn ascii(byte: u8) -> char {
    if (32..=126).contains(&byte) {
        byte as char
    } else {
        '.'
    }
}

/// An offset in the file: hexadecimal, or decimal after `#`.
pub fn parse_offset(text: &str, length: usize) -> Option<usize> {
    let text = text.trim();
    let offset = match text.strip_prefix('#') {
        Some(decimal) if decimal.bytes().all(|it| it.is_ascii_digit()) => decimal.parse().ok(),
        Some(_) => None,
        None => {
            let hex = text
                .strip_prefix("0x")
                .or(text.strip_prefix("0X"))
                .unwrap_or(text);
            let valid = hex.bytes().all(|it| it.is_ascii_hexdigit());
            valid.then(|| usize::from_str_radix(hex, 16).ok()).flatten()
        }
    };
    offset.filter(|&it| it < length)
}

/// Bytes written as `DE AD`, `dead` or `0xDE,0xAD`.
pub fn parse_bytes(text: &str) -> Option<Vec<u8>> {
    let digits: String = text
        .replace("0x", "")
        .replace("0X", "")
        .chars()
        .filter(|it| !it.is_whitespace() && *it != ',')
        .collect();
    if digits.is_empty() || !digits.len().is_multiple_of(2) || !digits.is_ascii() {
        return None;
    }
    (0..digits.len())
        .step_by(2)
        .map(|at| {
            let pair = &digits[at..at + 2];
            let valid = pair.bytes().all(|it| it.is_ascii_hexdigit());
            valid.then(|| u8::from_str_radix(pair, 16).ok()).flatten()
        })
        .collect()
}

/// Where the needle is, overlaps too, and whether there are more.
pub fn find(bytes: &[u8], needle: &[u8], limit: usize) -> (Vec<usize>, bool) {
    if needle.is_empty() {
        return (Vec::new(), false);
    }
    let mut hits = bytes
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .map(|(at, _)| at);
    let found = hits.by_ref().take(limit).collect();
    (found, hits.next().is_some())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub label: &'static str,
    /// `None` when the file ends before the number does.
    pub little: Option<String>,
    pub big: Option<String>,
}

pub fn inspect(bytes: &[u8], offset: usize) -> Vec<Reading> {
    macro_rules! read {
        ($($kind:ident $label:literal),*) => {
            vec![$({
                const SIZE: usize = std::mem::size_of::<$kind>();
                let at = bytes.get(offset..).and_then(|it| it.first_chunk::<SIZE>());
                Reading {
                    label: $label,
                    little: at.map(|it| $kind::from_le_bytes(*it).to_string()),
                    big: at.map(|it| $kind::from_be_bytes(*it).to_string()),
                }
            }),*]
        };
    }
    read!(
        i8 "int8", u8 "uint8", i16 "int16", u16 "uint16", i32 "int32", u32 "uint32",
        i64 "int64", u64 "uint64", f32 "float32", f64 "float64"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_offsets_and_printable_characters() {
        assert_eq!(offset_label(0x1f0), "000001F0");
        let text: String = [0x00, 0x41, 0x7f, 0x20, 0xff].map(ascii).iter().collect();
        assert_eq!(text, ".A. .");
    }

    #[test]
    fn reads_an_offset_inside_the_file_only() {
        assert_eq!(parse_offset("10", 100), Some(16));
        assert_eq!(parse_offset(" 0x1F ", 100), Some(31));
        assert_eq!(parse_offset("#10", 100), Some(10));
        assert_eq!(parse_offset("63", 100), Some(99));
        for bad in ["64", "-1", "xyz", "", "#", "1.5", "#+1", "+1"] {
            assert_eq!(parse_offset(bad, 100), None, "{bad}");
        }
    }

    #[test]
    fn reads_bytes_and_refuses_half_of_one() {
        for text in ["DE AD be ef", "deadbeef", "0xDE,0xAD,0xBE,0xEF"] {
            assert_eq!(
                parse_bytes(text).unwrap(),
                [0xde, 0xad, 0xbe, 0xef],
                "{text}"
            );
        }
        for bad in ["", "abc", "zz", "0x", "éé", "+1"] {
            assert_eq!(parse_bytes(bad), None, "{bad}");
        }
    }

    #[test]
    fn finds_overlaps_and_says_when_it_stopped() {
        assert_eq!(find(b"aaa", b"aa", 9), (vec![0, 1], false));
        assert_eq!(find(b"xxab", b"ab", 9), (vec![2], false));
        assert_eq!(find(b"xa", b"ab", 9), (vec![], false));
        assert_eq!(find(b"x", b"", 9), (vec![], false));
        assert_eq!(find(b"aaaa", b"a", 3), (vec![0, 1, 2], true));
        assert_eq!(find(b"aaa", b"a", 3), (vec![0, 1, 2], false));
    }

    #[test]
    fn reads_both_byte_orders_exactly_and_nothing_past_the_end() {
        let read = |bytes: &[u8], label: &str, at: usize| {
            inspect(bytes, at)
                .into_iter()
                .find(|it| it.label == label)
                .unwrap()
        };
        let both = |it: Reading| (it.little.unwrap(), it.big.unwrap());
        assert_eq!(
            both(read(&[1, 2], "uint16", 0)),
            ("513".into(), "258".into())
        );
        assert_eq!(
            both(read(&[255, 255], "int16", 0)),
            ("-1".into(), "-1".into())
        );
        assert_eq!(read(&[0, 0, 0x80, 0x3f], "float32", 0).little.unwrap(), "1");
        assert_eq!(read(&[0x80, 0, 0, 0], "float32", 0).big.unwrap(), "-0");
        assert_eq!(
            read(&[0xff; 8], "uint64", 0).little.unwrap(),
            "18446744073709551615"
        );
        assert_eq!(read(&[1, 2, 3], "uint32", 0).little, None);
        assert_eq!(read(&[1, 2, 3], "uint16", 2).little, None);
        assert_eq!(read(&[1, 2, 3], "uint8", 2).little.unwrap(), "3");
        assert!(inspect(&[], 9).iter().all(|it| it.big.is_none()));
    }
}
