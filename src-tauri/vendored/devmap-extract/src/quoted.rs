//! The string literals inside a piece of source text the index keeps.
//!
//! A receiver, an initializer or a middleware expression is stored as the
//! source wrote it. What it says outside its string literals is structure the
//! resolver reads: the leading name, the brackets, the quotes themselves. What
//! it says inside them is a value. This module finds the insides, so that a
//! rule about values can be applied to them and to nothing else.
//!
//! The text is a fragment, flattened to one line and possibly cut, so it is
//! scanned and not parsed. The scan answers only for text it can be sure of:
//! one odd character outside the literals (a comment, a regex, a backslash) or
//! an embedded expression inside one, and it gives up. The caller then keeps
//! nothing from the first quote on.

use std::borrow::Cow;
use std::ops::Range;

use crate::secret::{WITHHELD_CUT_LITERAL, WITHHELD_LITERAL_VALUE};

/// What ends a text that was cut at a length.
const CUT: char = '\u{2026}';

/// What the scan makes of a text.
enum Scan {
    /// No string literal can start in it.
    NoLiteral,
    /// The inside of every literal, in order and not overlapping. Only the last
    /// one of a text that was cut can lack its closing delimiter.
    Literals {
        insides: Vec<Range<usize>>,
        open: bool,
    },
    /// A literal starts before this byte, and where it or a later one ends is
    /// not certain. `open` if one was not closed in the text.
    Unsure { inside: usize, open: bool },
}

/// `text` with the inside of every string literal replaced by
/// [`WITHHELD_LITERAL_VALUE`]. Delimiters and everything outside them stay, and
/// an empty literal stays empty. Where the literals cannot be told apart with
/// certainty, all text from the inside of the first one on is replaced.
/// A second application changes nothing.
///
/// `language` is an [`crate::Extraction`]'s; pass `""` when it is not known.
pub fn withhold_string_contents<'a>(language: &str, text: &'a str) -> Cow<'a, str> {
    settled(language, text, withhold_once, LITERAL_SIGN)
}

fn withhold_once<'a>(language: &str, text: &'a str) -> Cow<'a, str> {
    if !language.is_empty() && !KNOWN.contains(&language) && holds_bare_words(text) {
        return withhold_from(text, 0, LITERAL_SIGN);
    }
    match scan(language, text) {
        Scan::NoLiteral => Cow::Borrowed(text),
        Scan::Unsure { inside, .. } => withhold_from(text, inside, LITERAL_SIGN),
        Scan::Literals { insides, .. } => replace(text, &insides, |inside, _| {
            // The module's own export list is a name, not a value.
            (!inside.is_empty() && inside != "__all__").then(|| LITERAL_SIGN.to_string())
        }),
    }
}

/// Whether `text` says something before its first quote that could be a value
/// written without quotes, or quotes in a way of its own (`''..''`).
fn holds_bare_words(text: &str) -> bool {
    let quote = text.find(['"', '\'', '`']).unwrap_or(text.len());
    text[..quote].contains(|c: char| c.is_whitespace() || c == '=')
        || text[quote..].starts_with("''")
}

/// `text` with every credential shape in its literals redacted. A literal that
/// was cut is withheld, and so is the rest of a text that has one where the
/// literals are not certain: a cut credential has lost its shape. Where they are
/// not certain and nothing was cut, the text is returned as it is, for the caller
/// to search as a whole.
pub(crate) fn redact_string_contents<'a>(language: &str, text: &'a str) -> Cow<'a, str> {
    settled(language, text, redact_once, CUT_SIGN)
}

fn redact_once<'a>(language: &str, text: &'a str) -> Cow<'a, str> {
    match scan(language, text) {
        Scan::NoLiteral => Cow::Borrowed(text),
        Scan::Unsure { inside, open } if open || text.contains(CUT) => {
            withhold_from(text, inside, CUT_SIGN)
        }
        Scan::Unsure { .. } => Cow::Borrowed(text),
        Scan::Literals { insides, open } => replace(text, &insides, |inside, last| {
            if !inside.is_empty() && (inside.contains(CUT) || (open && last)) {
                return Some(CUT_SIGN.to_string());
            }
            let inside = written(inside);
            dc_redact::contains_secret(&inside)
                .then(|| signed(&dc_redact::redact_secrets(&inside)).into_owned())
        }),
    }
}

/// While a text is judged, each mark the index left in it is one character that
/// means nothing in any language. Written out, a mark has spaces, brackets and
/// the ellipsis of a cut text, and the next reader takes them for the file's.
/// These are the last private-use characters. A text's own are replaced.
const LITERAL_SIGN: &str = "\u{10FF00}";
const CUT_SIGN: &str = "\u{10FF01}";
/// Starts the `… (20 chars)` of a redacted token. Its digits follow as signs.
const LENGTH_SIGN: char = '\u{10FF02}';
const DIGIT_SIGNS: [char; 10] = [
    '\u{10FF10}',
    '\u{10FF11}',
    '\u{10FF12}',
    '\u{10FF13}',
    '\u{10FF14}',
    '\u{10FF15}',
    '\u{10FF16}',
    '\u{10FF17}',
    '\u{10FF18}',
    '\u{10FF19}',
];
const LENGTH_START: &str = "\u{2026} (";
const LENGTH_END: &str = " chars)";

fn is_sign(c: char) -> bool {
    ('\u{10FF00}'..='\u{10FF1F}').contains(&c)
}

/// `text` with its marks as signs. [`written`] is the way back.
fn signed(text: &str) -> Cow<'_, str> {
    if !text.contains("<withheld: ") && !text.contains(LENGTH_START) && !text.contains(is_sign) {
        return Cow::Borrowed(text);
    }
    let text = text
        .replace(is_sign, "\u{FFFD}")
        .replace(WITHHELD_LITERAL_VALUE, LITERAL_SIGN)
        .replace(WITHHELD_CUT_LITERAL, CUT_SIGN);
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find(LENGTH_START) {
        out.push_str(&rest[..at]);
        rest = &rest[at + LENGTH_START.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        match rest[digits..].strip_prefix(LENGTH_END) {
            Some(after) if digits > 0 => {
                out.push(LENGTH_SIGN);
                out.extend(
                    rest.bytes()
                        .take(digits)
                        .map(|digit| DIGIT_SIGNS[usize::from(digit - b'0')]),
                );
                rest = after;
            }
            _ => out.push_str(LENGTH_START),
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// `text` with its signs as the marks they stand for.
fn written(text: &str) -> Cow<'_, str> {
    if !text.contains(is_sign) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 32);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == LENGTH_SIGN {
            out.push_str(LENGTH_START);
            while let Some(digit) = chars
                .peek()
                .and_then(|c| DIGIT_SIGNS.iter().position(|sign| sign == c))
            {
                out.push_str(&digit.to_string());
                chars.next();
            }
            out.push_str(LENGTH_END);
        } else if LITERAL_SIGN.starts_with(c) {
            out.push_str(WITHHELD_LITERAL_VALUE);
        } else if CUT_SIGN.starts_with(c) {
            out.push_str(WITHHELD_CUT_LITERAL);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// How often a text is judged before all of it is withheld.
pub(crate) const PASSES: usize = 8;

/// `text` after `judge` until that changes nothing more. What is stored is the
/// same however often it is judged again, by a scrub or by a rebuild. With the
/// marks as signs one judgement is enough for every text the tests know; the
/// loop is there for one they don't.
fn settled<'a>(
    language: &str,
    text: &'a str,
    judge: for<'b> fn(&str, &'b str) -> Cow<'b, str>,
    all: &str,
) -> Cow<'a, str> {
    let mut now = signed(text).into_owned();
    let mut changed = false;
    for _ in 0..PASSES {
        let next = match judge(language, &now) {
            Cow::Owned(next) if next != now => next,
            _ if changed => return Cow::Owned(written(&now).into_owned()),
            _ => return Cow::Borrowed(text),
        };
        changed = true;
        now = next;
    }
    Cow::Owned(written(all).into_owned())
}

/// `text` up to `inside`, then the marker. The literal stays open, so no
/// reader takes what is left for a finished call or a finished string.
fn withhold_from<'a>(text: &'a str, inside: usize, marker: &str) -> Cow<'a, str> {
    if &text[inside..] == marker {
        return Cow::Borrowed(text);
    }
    Cow::Owned(format!("{}{marker}", &text[..inside]))
}

fn replace<'a>(
    text: &'a str,
    insides: &[Range<usize>],
    mut replacement: impl FnMut(&str, bool) -> Option<String>,
) -> Cow<'a, str> {
    let mut out = String::new();
    let mut copied = 0;
    for (index, range) in insides.iter().enumerate() {
        let inside = &text[range.clone()];
        if let Some(new) = replacement(inside, index + 1 == insides.len()).filter(|n| n != inside) {
            out.push_str(&text[copied..range.start]);
            out.push_str(&new);
            copied = range.end;
        }
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// The languages whose quotes this module knows. In any other a quote can be a
/// type variable, a symbol or part of a name.
const KNOWN: &[&str] = &[
    "c",
    "cpp",
    "csharp",
    "dart",
    "go",
    "java",
    "javascript",
    "kotlin",
    "lua",
    "luau",
    "objc",
    "php",
    "python",
    "ruby",
    "rust",
    "svelte",
    "swift",
    "tsx",
    "typescript",
    "vue",
];

fn scan(language: &str, text: &str) -> Scan {
    let bytes = text.as_bytes();
    let known = KNOWN.contains(&language);
    let language = if known { language } else { "" };
    let cut = text.ends_with(CUT);
    let end = text.strip_suffix(CUT).map_or(text.len(), str::len);
    let mut insides: Vec<Range<usize>> = Vec::new();
    // Something outside the literals that could hide or shift one.
    let mut odd = !known && { b"\"'`".iter().filter(|kind| bytes.contains(kind)).count() > 1 };
    let mut at = 0;
    while at < end {
        // An identifier between backticks can hold any other quote.
        if bytes[at] == b'`' && matches!(language, "kotlin" | "swift") {
            match text[at + 1..end].find('`') {
                Some(length) => at += length + 2,
                None => {
                    odd = true;
                    at += 1;
                }
            }
            continue;
        }
        let found = match bytes[at] {
            b'"' | b'\'' | b'`' if !is_plain_quote(language, &bytes[..end], at) => {
                quoted(language, text, end, at)
            }
            b'[' if matches!(language, "lua" | "luau" | "") => long_bracket(text, end, at),
            b'%' if matches!(language, "ruby" | "") => percent_literal(text, end, at),
            b'<' if matches!(language, "php" | "ruby" | "") => here_document(&bytes[..end], at),
            _ => comment(language, &bytes[..end], at),
        };
        let Some(literal) = found else {
            odd |= is_odd(language, &bytes[..end], at);
            at += 1;
            continue;
        };
        let first = insides.first().map_or(literal.inside.start, |r| r.start);
        let Some(next) = literal.next else {
            // Never closed. Certain only if the text was cut inside it.
            if odd || !literal.sure || !cut {
                return Scan::Unsure {
                    inside: first,
                    open: true,
                };
            }
            insides.push(literal.inside);
            return Scan::Literals {
                insides,
                open: true,
            };
        };
        if odd || !literal.sure {
            return Scan::Unsure {
                inside: first,
                open: false,
            };
        }
        insides.push(literal.inside);
        at = next;
    }
    match insides.first() {
        None => Scan::NoLiteral,
        Some(first) if odd => Scan::Unsure {
            inside: first.start,
            open: false,
        },
        Some(_) => Scan::Literals {
            insides,
            open: false,
        },
    }
}

/// Whether the byte at `at`, outside every literal, could start a comment, a
/// regex, an escape or a here-document, or make a quote after it something else.
fn is_odd(language: &str, bytes: &[u8], at: usize) -> bool {
    let next = bytes.get(at + 1).copied();
    match bytes[at] {
        b'/' | b'\\' => true,
        // The hashes of a raw string stand against its quote.
        b'#' => {
            let hashes = |b: &&u8| **b == b'#';
            let after = bytes[at..].iter().find(|b| !hashes(b));
            let before = bytes[..at].iter().rev().find(|b| !hashes(b));
            !matches!(language, "rust" | "swift")
                || !(after == Some(&b'"') || before == Some(&b'"'))
        }
        b'-' => next == Some(b'-'),
        b'<' => next == Some(b'<'),
        // Ruby's character literal: `?"`.
        b'?' => matches!(next, Some(b'"' | b'\'' | b'`')),
        _ => false,
    }
}

/// Whether the quote at `at` is not a string's: a lifetime, a digit separator
/// or the mark around an identifier.
fn is_plain_quote(language: &str, bytes: &[u8], at: usize) -> bool {
    match bytes[at] {
        // A lifetime or a loop label, unless a quote closes one character on.
        b'\'' if language == "rust" => {
            let rest = &bytes[at + 1..];
            let width = match rest.first() {
                Some(b'\\') | None => return false,
                Some(lead) if *lead >= 0xf0 => 4,
                Some(lead) if *lead >= 0xe0 => 3,
                Some(lead) if *lead >= 0xc0 => 2,
                Some(_) => 1,
            };
            rest.get(width) != Some(&b'\'')
                && ![LITERAL_SIGN, CUT_SIGN]
                    .iter()
                    .any(|sign| rest.starts_with(sign.as_bytes()))
        }
        // `1'000`.
        b'\'' if matches!(language, "c" | "cpp" | "objc") => {
            let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'\'';
            let start = bytes[..at]
                .iter()
                .rposition(|b| !word(b))
                .map_or(0, |i| i + 1);
            start < at
                && bytes[start].is_ascii_digit()
                && bytes.get(at + 1).is_some_and(u8::is_ascii_hexdigit)
        }
        // Only these write a string between backticks. In the others one stands
        // around an identifier, or around code the index quotes in a sentence.
        b'`' => !matches!(
            language,
            "" | "go" | "javascript" | "php" | "ruby" | "svelte" | "tsx" | "typescript" | "vue"
        ),
        _ => false,
    }
}

/// One string literal.
struct Literal {
    inside: Range<usize>,
    /// Where the text goes on after it, or `None` if it is never closed. The end
    /// of the text for one whose own end can't be told.
    next: Option<usize>,
    /// Whether its end is certain.
    sure: bool,
}

/// The literal opened by the quote at `at`.
fn quoted(language: &str, text: &str, end: usize, at: usize) -> Option<Literal> {
    let bytes = &text.as_bytes()[..end];
    let quote = bytes[at];
    let mark = char::from(quote);
    // Rust's r#".."# and Swift's #".."#, which may hold bare quotes.
    let hashes = bytes[..at].iter().rev().take_while(|b| **b == b'#').count();
    if hashes > 0 && quote == b'"' && matches!(language, "rust" | "swift") {
        let close = format!("{mark}{}", "#".repeat(hashes));
        let mut literal = until(text, end, at + 1, &close);
        literal.sure &= language == "rust" || !text[literal.inside.clone()].contains('\\');
        return Some(literal);
    }
    // C++'s R"delimiter(..)delimiter".
    if quote == b'"' && language == "cpp" && at > 0 && bytes[at - 1] == b'R' {
        let Some(paren) = text[at..end].find('(') else {
            return Some(Literal {
                inside: at + 1..end,
                next: None,
                sure: false,
            });
        };
        let close = format!("){}\"", &text[at + 1..at + paren]);
        return Some(until(text, end, at + paren + 1, &close));
    }
    if bytes[at..].iter().take_while(|b| **b == quote).count() >= 3 {
        let mut literal = until(text, end, at + 3, &mark.to_string().repeat(3));
        literal.sure &= is_simple(&text[literal.inside.clone()])
            && literal
                .next
                .is_none_or(|next| bytes.get(next) != Some(&quote));
        return Some(literal);
    }
    let mut literal = until(text, end, at + 1, &mark.to_string());
    literal.sure &= is_simple(&text[literal.inside.clone()])
        // Possibly C++'s raw string, whose end is not the next quote.
        && !(language.is_empty() && at > 0 && bytes[at - 1] == b'R');
    Some(literal)
}

/// Whether a literal's inside has neither an escape that could be read two ways
/// nor an embedded expression, which can hold quotes of its own.
fn is_simple(inside: &str) -> bool {
    let mut chars = inside.chars();
    while let Some(c) = chars.next() {
        match c {
            '{' => return false,
            '$' if chars.clone().next() == Some('(') => return false,
            // An escaped backslash or letter is the same in every language. A
            // backslash last of all stands before the quote that ended this.
            '\\' if !chars
                .next()
                .is_some_and(|c| c == '\\' || c.is_ascii_alphanumeric()) =>
            {
                return false;
            }
            _ => {}
        }
    }
    true
}

fn until(text: &str, end: usize, start: usize, close: &str) -> Literal {
    let start = start.min(end);
    match text[start..end].find(close) {
        Some(length) => Literal {
            inside: start..start + length,
            next: Some(start + length + close.len()),
            sure: true,
        },
        None => Literal {
            inside: start..end,
            next: None,
            sure: true,
        },
    }
}

/// A here-document, whose body follows in the same text and needs no quotes. Its
/// end is never certain. A shift by a name reads the same and is taken for one.
fn here_document(bytes: &[u8], at: usize) -> Option<Literal> {
    let starts = |b: &u8| b.is_ascii_alphabetic() || b"<~-_\"'`".contains(b);
    (bytes[at..].starts_with(b"<<") && bytes.get(at + 2).is_some_and(starts)).then(|| Literal {
        inside: at + 2..bytes.len(),
        next: Some(bytes.len()),
        sure: false,
    })
}

/// A comment, which says what its writer liked. It is taken to go on to the end:
/// the text is flattened, and has lost the line end that closes most of them.
fn comment(language: &str, bytes: &[u8], at: usize) -> Option<Literal> {
    let sign = match language {
        "python" | "ruby" => &["#"][..],
        "lua" | "luau" => &["--"],
        "php" => &["//", "/*", "#"],
        "" => &["//", "/*", "--", "#"],
        _ => &["//", "/*"],
    };
    let sign = sign
        .iter()
        .find(|s| bytes[at..].starts_with(s.as_bytes()))?;
    let inside = at + sign.len()..bytes.len();
    // A block comment that is not closed was cut.
    let closed = *sign != "/*" || bytes[inside.clone()].windows(2).any(|two| two == b"*/");
    Some(Literal {
        next: closed.then_some(inside.end),
        inside,
        sure: false,
    })
}

/// Lua's `[[..]]` and `[=[..]=]`.
fn long_bracket(text: &str, end: usize, at: usize) -> Option<Literal> {
    let rest = &text.as_bytes()[at + 1..end];
    let level = rest.iter().take_while(|b| **b == b'=').count();
    (rest.get(level) == Some(&b'[')).then(|| {
        until(
            text,
            end,
            at + level + 2,
            &format!("]{}]", "=".repeat(level)),
        )
    })
}

/// Ruby's `%q(..)`, `%w[..]` and `%(..)`. The delimiter may nest and may be any
/// sign, so its end is never taken for certain.
fn percent_literal(text: &str, end: usize, at: usize) -> Option<Literal> {
    let bytes = &text.as_bytes()[..end];
    let letter = usize::from(matches!(
        bytes.get(at + 1),
        Some(b'q' | b'Q' | b'w' | b'W' | b'i' | b'I' | b'x' | b'r' | b's')
    ));
    let open = *bytes.get(at + 1 + letter)?;
    (open.is_ascii_punctuation() && open != b'_').then(|| Literal {
        inside: at + 2 + letter..end,
        next: Some(end),
        sure: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: &str = "zebra-moon-417";

    #[test]
    fn only_the_inside_of_a_literal_is_withheld() {
        let w = WITHHELD_LITERAL_VALUE;
        for (language, text, kept) in [
            ("java", "connect(\"@\")", "connect(\"#\")"),
            ("php", "connect('@')", "connect('#')"),
            ("python", "d['@'].pool", "d['#'].pool"),
            ("java", "a(\"@\", x, \"@\").b", "a(\"#\", x, \"#\").b"),
            ("java", "a(\"x\\n@\").b", "a(\"#\").b"),
            ("java", "a(\"\").b", "a(\"\").b"),
            ("python", "f(\"\"\"a\"@\"b\"\"\").x", "f(\"\"\"#\"\"\").x"),
            ("rust", "f(r#\"a\"@\"b\"#).x", "f(r#\"#\"#).x"),
            ("swift", "f(#\"a\"@\"b\"#).x", "f(#\"#\"#).x"),
            ("cpp", "f(R\"z(a\"@)\"b)z\").x", "f(R\"z(#)z\").x"),
            ("lua", "f([[@]]):x", "f([[#]]):x"),
            ("lua", "f([==[a]]@]==]):x", "f([==[#]==]):x"),
            ("typescript", "f(`@`).x", "f(`#`).x"),
            ("kotlin", "`my fun`.call(\"@\")", "`my fun`.call(\"#\")"),
            ("rust", "f::<'a>(\"@\").x", "f::<'a>(\"#\").x"),
            ("rust", "f('\"', \"@\").x", "f('#', \"#\").x"),
            ("cpp", "f(1'000, \"@\").x", "f(1'000, \"#\").x"),
            ("java", "connect(\"@\u{2026}", "connect(\"#\u{2026}"),
            ("python", "globals()[\"__all__\"]", "globals()[\"__all__\"]"),
            // Not certain: nothing is kept from the first literal on.
            ("java", "a(\"x\\\"@\").b", "a(\"#"),
            ("java", "connect(\"@", "connect(\"#"),
            ("csharp", "f(@\"C:\\\", \"@\").x", "f(@\"#"),
            ("rust", "f(r\"C:\\\", \"@\").x", "f(r\"#"),
            ("javascript", "f(/\"/, \"@\").x", "f(/\"#"),
            ("ruby", "f(/\"/, \"@\").x", "f(/\"#"),
            ("java", "f(/* don't */ \"it's @\").x", "f(/*#"),
            ("ruby", "f(%q(@)).x", "f(%q(#"),
            ("ruby", "f(?\", \"@\").x", "f(?\"#"),
            ("kotlin", "f(\"${g(\"@\")}\").x", "f(\"#"),
            ("swift", "f(\"\\(g(\"@\"))\").x", "f(\"#"),
            ("typescript", "f(`a${g(`@`)}`).x", "f(`#"),
            ("python", "f('a' # don't\n, '@').x", "f('#"),
            ("lua", "f('a', -- it's\n '@').x", "f('#"),
            ("php", "open(<<<EOT\n@\nEOT)->run()", "open(<<#"),
            ("ruby", "open(<<~EOS\n  @\nEOS\n).run", "open(<<#"),
            ("ruby", "open(<<EOS\n@\nEOS\n).run", "open(<<#"),
            ("rust", "f(x // @\n, y).z", "f(x //#"),
            ("python", "f(x, # @\n y).z", "f(x, ##"),
            (
                "kotlin",
                "`don't`.call(\"it's @\", 'x')",
                "`don't`.call(\"#\", '#')",
            ),
            ("haskell", "f' x \"@\"", "f'#"),
            ("scala", "f('s, \"it's @\").x", "f('#"),
        ] {
            // A verbatim string's `@` stands against its quote; the value never does.
            let text = text.replace("@\"C", "\u{1}\"C").replace('@', V);
            let text = text.replace('\u{1}', "@");
            // `#` is also raw-string syntax, so the marker is put in by position.
            let got = withhold_string_contents(language, &text).into_owned();
            assert!(!got.contains(V), "{language}: {got}");
            assert_eq!(withhold_string_contents(language, &got), got, "{language}");
            let unknown = withhold_string_contents("", &text).into_owned();
            assert!(!unknown.contains(V), "unknown language: {unknown}");
            assert_eq!(withhold_string_contents("", &unknown), unknown);
            let shape = |s: &str| s.replace(w, "#");
            assert_eq!(shape(&got), kept, "{language}: {text}");
        }
    }

    /// A language whose strings this module doesn't know may write a value
    /// without quotes.
    #[test]
    fn an_unknown_syntax_keeps_a_single_word_at_most() {
        for (language, text) in [
            ("shell", "K=@"),
            ("shell", "cat <<-EOF @ EOF"),
            ("nix", "(f ''@'').y"),
            ("make", "deploy: TOKEN = @"),
            ("haskell", "f x \"@\""),
        ] {
            let text = text.replace('@', V);
            let kept = withhold_string_contents(language, &text).into_owned();
            assert_eq!(kept, WITHHELD_LITERAL_VALUE, "{language}: {text}");
            assert_eq!(withhold_string_contents(language, &kept), kept);
        }
        assert_eq!(withhold_string_contents("nix", "pkgs.lib"), "pkgs.lib");
    }

    #[test]
    fn text_without_a_literal_is_returned_as_it_is() {
        for (language, text) in [
            ("rust", "self.pool.first"),
            ("rust", "Foo::<'a>::new(x)"),
            ("typescript", "this.items[i]"),
            ("go", "m[k]"),
            ("ruby", "a % b"),
            ("lua", "t[i]"),
            ("ruby", "list << 1"),
            ("cpp", "out << name"),
            ("swift", "`don't`.call(x)"),
            ("rust", "its restricted `pub(..)` visibility"),
        ] {
            assert!(matches!(
                withhold_string_contents(language, text),
                Cow::Borrowed(same) if same == text
            ));
            assert_eq!(redact_string_contents(language, text), text);
        }
    }

    #[test]
    fn an_ordinary_text_loses_shapes_and_cut_literals_only() {
        let key = ["AKIA", "IOSFODNN7", "EXAMPLQ"].concat();
        let shaped = redact_string_contents("java", &format!("connect(\"{key}\").x")).into_owned();
        assert!(!shaped.contains(&key), "{shaped}");
        assert!(shaped.starts_with("connect(\"") && shaped.ends_with("\").x"));
        // Not certain, but whole: kept, for its shape to be found outside.
        for text in ["\"=,;{\".contains(x)", "f(\"a\\\"b\").x"] {
            assert_eq!(redact_string_contents("rust", text), text);
        }
        // A comment, a here-document and a shift hide the end of nothing.
        for (language, text) in [
            ("rust", "use a::{ // why\n b}"),
            ("java", "foo(/* x */ y).z"),
            ("typescript", "import(/* x */ \"./a\")"),
            ("python", "f(a, # why\n b).c"),
            ("ruby", "(list <<item).size"),
            ("ruby", "f(%w[a b]).size"),
            ("php", "open(<<<EOT\na\nEOT)->run()"),
        ] {
            assert_eq!(redact_string_contents(language, text), text);
            let cut = format!("{text}\u{2026}");
            let kept = redact_string_contents(language, &cut);
            assert!(kept.ends_with(WITHHELD_CUT_LITERAL), "{language}: {kept}");
        }
        assert_eq!(
            redact_string_contents("java", "foo(/* x"),
            format!("foo(/*{WITHHELD_CUT_LITERAL}")
        );
        // Not certain, and cut before a method was put after it.
        let cut = format!("f(\"{{\", \"{}\u{2026}.run", &key[..12]);
        assert!(!redact_string_contents("java", &cut).contains(&key[..12]));
        assert_eq!(
            redact_string_contents("java", "connect(\"plain\").x"),
            "connect(\"plain\").x"
        );
        let cut = format!("connect(\"{}\u{2026}", &key[..12]);
        assert_eq!(
            redact_string_contents("java", &cut),
            format!("connect(\"{WITHHELD_CUT_LITERAL}\u{2026}")
        );
    }

    /// What a mark says is not the file's text, and a mark vouches for nothing.
    #[test]
    fn a_mark_is_one_character_and_hides_nothing_beside_it() {
        let w = WITHHELD_LITERAL_VALUE;
        for (language, text, kept) in [
            ("scala", "a//b", format!("a//{w}")),
            ("r", "df[[1]]", format!("df[[{w}]]")),
            (
                "java",
                &format!("f(\"{w}\", \"{V}\")"),
                format!("f(\"{w}\", \"{w}\")"),
            ),
            ("java", &format!("f(\"{w} {V}\")"), format!("f(\"{w}\")")),
        ] {
            let once = withhold_string_contents(language, text).into_owned();
            assert_eq!(once, kept, "{language}: {text}");
            assert_eq!(withhold_string_contents(language, &once), once);
        }
        let key = ["AKIA", "IOSFODNN7", "EXAMPLQ"].concat();
        let once = redact_string_contents("java", &format!("connect(\"{key}\").x")).into_owned();
        assert!(once.contains(" chars)\").x"), "{once}");
        assert_eq!(redact_string_contents("java", &once), once);
        // The file's own private-use characters are not taken for marks.
        let own = format!("f(\"{LITERAL_SIGN}{LENGTH_SIGN}{key}\")");
        assert!(!redact_string_contents("java", &own).contains("withheld"));
    }

    /// No text makes the scan panic, loop or cut a character in half, and what
    /// it leaves of one stays as it is when the rule is applied again.
    #[test]
    fn any_text_is_handled() {
        let token = ["AKIA", "IOSFODNN7", "EXAMPLQ"].concat();
        let parts = [
            "\"",
            "'",
            "`",
            "\\",
            "#",
            "[",
            "]",
            "=",
            "%q(",
            "<<~",
            "R\"",
            "(",
            ")",
            "{",
            "${",
            "é",
            "\u{2026}",
            "a",
            "1",
            "//",
            "/*",
            "*/",
            " ",
            ", ",
            "\\n",
            "\u{10FF00}",
            WITHHELD_LITERAL_VALUE,
            WITHHELD_CUT_LITERAL,
            "AKIA\u{2026} (20 chars)",
            &token,
        ];
        let mut seed = 7_u32;
        for _ in 0..4_000 {
            let mut text = String::new();
            for _ in 0..8 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                text.push_str(parts[(seed >> 16) as usize % parts.len()]);
            }
            for language in KNOWN.iter().copied().chain(["", "scala", "r"]) {
                let once = withhold_string_contents(language, &text).into_owned();
                assert_eq!(
                    withhold_string_contents(language, &once),
                    once,
                    "{language}: {text}"
                );
                let once = redact_string_contents(language, &text).into_owned();
                assert_eq!(
                    redact_string_contents(language, &once),
                    once,
                    "{language}: {text}"
                );
            }
        }
    }
}
