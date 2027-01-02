// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How a failure is said. Port of `src/lib/ui/copy/describeFailure.ts`.

const DETAIL_MAX: usize = 240;
const OBJECT_MAX: usize = 80;

/// Text from a command on one line, without escape codes, cut at `max`.
pub fn one_line(text: &str, max: usize) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else if c.is_whitespace() || c.is_ascii_control() {
            if !plain.ends_with(' ') {
                plain.push(' ');
            }
        } else {
            plain.push(c);
        }
    }
    let plain = plain.trim();
    let max = max.max(1);
    if plain.chars().count() <= max {
        return plain.to_string();
    }
    let cut: String = plain.chars().take(max - 1).collect();
    format!("{}…", cut.trim_end())
}

fn bare(text: &str, max: usize, otherwise: &str) -> String {
    let line = one_line(text, max);
    let line = line.trim_end_matches(|c: char| c.is_whitespace() || ".!?:;,".contains(c));
    if line.is_empty() {
        otherwise.to_string()
    } else {
        line.to_string()
    }
}

/// `Couldn't merge topic.` and the reason, when there is one.
pub fn failure(verb: &str, object: &str, why: &str) -> String {
    let object = bare(object, OBJECT_MAX, "that");
    let stop = if object.ends_with('…') { "" } else { "." };
    let why = one_line(why, DETAIL_MAX);
    let head = format!("Couldn't {verb} {object}{stop}");
    if why.is_empty() {
        head
    } else {
        format!("{head} {why}")
    }
}

/// A headline and its reason as two sentences.
pub fn failure_line(headline: &str, why: &str) -> String {
    let head = bare(headline, OBJECT_MAX, "Couldn't finish");
    let why = one_line(why, DETAIL_MAX);
    let why = if why.is_empty() {
        "It did not complete.".to_string()
    } else {
        capital(&why)
    };
    let stop = if why.ends_with(['.', '!', '?', '…']) {
        ""
    } else {
        "."
    };
    format!("{head}. {why}{stop}")
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_is_one_line_without_escape_codes() {
        assert_eq!(
            one_line("\u{1b}[31merror:\u{1b}[0m a\n\tb  c ", 240),
            "error: a b c"
        );
        assert_eq!(one_line("abcdef", 4), "abc…");
        assert_eq!(one_line("ab cdef", 4), "ab…");
    }

    #[test]
    fn a_failure_names_what_failed() {
        assert_eq!(failure("merge", "topic.", ""), "Couldn't merge topic.");
        assert_eq!(failure("merge", "topic", "no"), "Couldn't merge topic. no");
        assert_eq!(
            failure_line("Couldn't pull", "the remote hung up"),
            "Couldn't pull. The remote hung up."
        );
        assert_eq!(
            failure_line("Couldn't pull.", " "),
            "Couldn't pull. It did not complete."
        );
    }
}
