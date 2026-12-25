// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Paths as git writes them in a patch.
//!
//! Git wraps a path that needs quoting in `"` with C escapes, and writes
//! non-ASCII bytes as `\NNN` octal. Those are bytes, so they are collected
//! and decoded as UTF-8 together.

const DEV_NULL: &str = "/dev/null";

/// Decodes the text between the quotes of a C-quoted git path.
///
/// This differs from `gitPaths.ts` in two rare cases where that file is
/// wrong, both pinned by tests below: a raw non-ASCII character (git leaves
/// those unescaped under `core.quotePath=false`) keeps its value instead of
/// being cut to one byte, and `\a`, `\b`, `\v` and `\f` are control characters.
pub fn decode_quoted_git_path(body: &str) -> String {
    let mut bytes: Vec<u8> = Vec::with_capacity(body.len());
    // What to show when the bytes are not UTF-8: one character per byte.
    let mut fallback = String::with_capacity(body.len());
    let push_char = |bytes: &mut Vec<u8>, ch: char| {
        bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
        ch
    };
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            fallback.push(push_char(&mut bytes, ch));
            continue;
        }
        let Some(esc) = chars.next() else { break };
        if let Some(first) = esc.to_digit(8) {
            let mut value = first;
            for _ in 0..2 {
                let Some(digit) = chars.peek().and_then(|c| c.to_digit(8)) else {
                    break;
                };
                chars.next();
                value = value * 8 + digit;
            }
            let byte = (value & 0xff) as u8;
            bytes.push(byte);
            fallback.push(char::from(byte));
            continue;
        }
        let decoded = match esc {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'a' => '\x07',
            'b' => '\x08',
            'v' => '\x0b',
            'f' => '\x0c',
            other => other,
        };
        fallback.push(push_char(&mut bytes, decoded));
    }
    String::from_utf8(bytes).unwrap_or(fallback)
}

/// The path from a raw `--- ` or `+++ ` line, side prefix still attached.
///
/// Drops the tab-separated timestamp and the `\r` a CRLF diff leaves behind.
pub fn parse_header_path(header_line: &str) -> String {
    let rest = header_line.get(4..).unwrap_or_default();
    let rest = rest.split('\t').next().unwrap_or_default();
    let rest = rest.strip_suffix('\r').unwrap_or(rest);
    match rest.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(quoted) => decode_quoted_git_path(quoted),
        None => rest.to_string(),
    }
}

/// Strips exactly one leading `a/` or `b/`; `/dev/null` passes through.
pub fn strip_side_prefix(path: &str) -> &str {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
}

/// Reads a quoted side at the start of `rest`, returning it and what follows.
fn read_quoted(rest: &str) -> Option<(String, &str)> {
    let inner = rest.strip_prefix('"')?;
    let mut escaped = false;
    for (at, byte) in inner.bytes().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'"' => return Some((decode_quoted_git_path(&inner[..at]), &inner[at + 1..])),
            _ => {}
        }
    }
    None
}

/// Splits `diff --git <old> <new>` into both sides, side prefixes removed.
///
/// The unquoted form is ambiguous for a path containing ` b/`, so it prefers
/// the split whose two sides name the same file. That settles everything but
/// a rename, which git repeats in the headers below.
pub fn git_header_sides(header: &str) -> Option<(String, String)> {
    let rest = header.strip_prefix(super::parse::FILE_HEADER)?;
    let sides = |old: &str, new: &str| {
        Some((
            strip_side_prefix(old).to_string(),
            strip_side_prefix(new).to_string(),
        ))
    };
    if let Some((old, tail)) = read_quoted(rest) {
        let tail = tail.strip_prefix(' ').unwrap_or(tail);
        return match read_quoted(tail) {
            Some((new, _)) => sides(&old, &new),
            None => sides(&old, tail),
        };
    }
    if let Some(cut) = rest.find(" \"b/").filter(|cut| *cut > 0) {
        if let Some((new, _)) = read_quoted(&rest[cut + 1..]) {
            return sides(&rest[..cut], &new);
        }
    }
    let mut fallback = None;
    for (cut, _) in rest.match_indices(" b/") {
        if cut == 0 {
            break;
        }
        let (old, new) = (&rest[..cut], &rest[cut + 1..]);
        if strip_side_prefix(old) == strip_side_prefix(new) {
            return sides(old, new);
        }
        fallback.get_or_insert((old, new));
    }
    fallback.and_then(|(old, new)| sides(old, new))
}

/// True for the side git writes when a file did not exist.
pub fn is_dev_null(path: &str) -> bool {
    path == DEV_NULL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_characters_above_latin1_survive_quoting() {
        // gitPaths.ts keeps only the low byte, which reads as `b/A"x`.
        assert_eq!(decode_quoted_git_path("b/Ł\\\"x"), "b/Ł\"x");
    }

    #[test]
    fn c_control_escapes_decode() {
        assert_eq!(decode_quoted_git_path("\\a\\b\\v\\f"), "\x07\x08\x0b\x0c");
    }
}
