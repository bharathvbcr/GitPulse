// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! JSON with comments and trailing commas, as VS Code writes it.

use serde_json::Value;

/// Parses JSONC. serde_json refuses nesting past 128 levels, which bounds the
/// recursion on hostile input.
///
/// `left` is how many values the caller will still hold. A parsed value can
/// cost a hundred times its text, so a limit on the text alone bounds nothing.
pub(super) fn parse(bytes: &[u8], left: &mut usize) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "is not UTF-8 text".to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (text, values) = strip(text);
    *left = left
        .checked_sub(values)
        .ok_or("holds too many values to read")?;
    serde_json::from_str(&text).map_err(|e| format!("is not valid JSON ({e})"))
}

/// Removes comments and trailing commas outside string literals. Newlines stay
/// so an error still names the right line. Also counts the values the text can
/// hold: each one past the first follows a comma or an opening bracket.
fn strip(text: &str) -> (String, usize) {
    let mut values = 0;
    let mut out = String::with_capacity(text.len());
    // Where in `out` a comma sits that only blank space has followed so far.
    let mut comma: Option<usize> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                comma = None;
                out.push(c);
                while let Some(c) = chars.next() {
                    out.push(c);
                    if c == '\\' {
                        out.extend(chars.next());
                    } else if c == '"' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => while chars.next_if(|&c| c != '\n').is_some() {},
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut star = false;
                for c in chars.by_ref() {
                    if star && c == '/' {
                        break;
                    }
                    star = c == '*';
                    if c == '\n' {
                        out.push(c);
                    }
                }
                // Keeps `1/**/2` two tokens.
                out.push(' ');
            }
            ',' => {
                values += 1;
                comma = Some(out.len());
                out.push(c);
            }
            '}' | ']' => {
                if let Some(at) = comma.take() {
                    out.replace_range(at..=at, " ");
                }
                out.push(c);
            }
            _ => {
                values += usize::from(matches!(c, '{' | '['));
                if !c.is_whitespace() {
                    comma = None;
                }
                out.push(c);
            }
        }
    }
    (out, values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(bytes: &[u8]) -> Result<Value, String> {
        super::parse(bytes, &mut 100)
    }

    #[test]
    fn values_are_counted_against_what_is_left() {
        let mut left = 5;
        assert!(super::parse(br#"{"a,[": [1, 2, 3]}"#, &mut left).is_ok());
        assert_eq!(left, 1);
        let refused = super::parse(b"[1, 2]", &mut left).unwrap_err();
        assert!(refused.contains("too many"), "{refused}");
    }

    #[test]
    fn comments_and_trailing_commas_go_and_strings_stay() {
        let text = "\u{feff}{ // note\n \"url\": \"http://x/*y*/,]\", /* a\n * b */\n \"q\": \"\\\"//\", \"l\": [1, 2, /**/ ], }";
        assert_eq!(
            parse(text.as_bytes()).unwrap(),
            json!({"url": "http://x/*y*/,]", "q": "\"//", "l": [1, 2]})
        );
    }

    #[test]
    fn broken_text_is_an_error_and_never_a_panic() {
        for bad in ["", "{", "\"\\", "/*", "/* *", "/", "[1,,]", "1/**/2"] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(parse(&[0xff, 0xfe]).is_err());
        assert!(parse("[".repeat(1_000_000).as_bytes()).is_err());
        assert!(parse(b"{\n\n!}").unwrap_err().contains("line 3"));
    }
}
