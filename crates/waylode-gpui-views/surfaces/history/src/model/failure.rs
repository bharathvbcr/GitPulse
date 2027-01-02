// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Words for something that failed. Ported from `src/lib/ui/copy/describeFailure.ts`.

pub const DETAIL_MAX: usize = 240;

/// Terminal output as one line of at most `most` characters.
pub fn one_line(text: &str, most: usize) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut letters = text.chars().peekable();
    while let Some(letter) = letters.next() {
        if letter == '\u{1b}' && letters.peek() == Some(&'[') {
            letters.next();
            for code in letters.by_ref() {
                if ('@'..='~').contains(&code) {
                    break;
                }
            }
        } else if letter.is_control() {
            plain.push(' ');
        } else {
            plain.push(letter);
        }
    }
    let joined = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= most.max(1) {
        return joined;
    }
    let kept: String = joined.chars().take(most.max(1) - 1).collect();
    format!("{}…", kept.trim_end())
}

/// "Couldn't create the branch. A branch named x already exists."
pub fn failure_line(what: &str, reason: &str) -> String {
    let what = what.trim_end_matches(|c: char| c.is_whitespace() || ".!?:;,".contains(c));
    let detail = match one_line(reason, DETAIL_MAX) {
        detail if detail.is_empty() => "It did not complete.".into(),
        detail => capitalized(&detail),
    };
    let stop = if detail.ends_with(['.', '!', '?', '…']) {
        ""
    } else {
        "."
    };
    format!("{what}. {detail}{stop}")
}

pub fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattens_lines_and_colours() {
        assert_eq!(
            one_line("fatal: unable\n\tremote: denied\r\n  hint\n\n", 240),
            "fatal: unable remote: denied hint"
        );
        assert_eq!(
            one_line("\u{1b}[31merror\u{1b}[0m: bad\0ref\u{7}", 240),
            "error: bad ref"
        );
        assert_eq!(one_line(" \n\t ", 240), "");
    }

    #[test]
    fn cuts_on_a_letter_and_says_so() {
        assert_eq!(one_line("abcdefghij", 5), "abcd…");
        assert_eq!(one_line("ab cd ef", 6), "ab cd…");
        assert_eq!(
            one_line(&"🚀".repeat(500), 7),
            format!("{}…", "🚀".repeat(6))
        );
        assert_eq!(one_line("abc", 1), "…");
        let exact = "z".repeat(DETAIL_MAX);
        assert_eq!(one_line(&exact, DETAIL_MAX), exact);
        let once = one_line(&"d ".repeat(1_000), DETAIL_MAX);
        assert_eq!(one_line(&once, DETAIL_MAX), once);
    }

    #[test]
    fn says_what_failed_and_why() {
        let line = failure_line;
        assert_eq!(
            line("Couldn't create the branch", "exists"),
            "Couldn't create the branch. Exists."
        );
        assert_eq!(
            line("Couldn't create the branch.", "A x."),
            "Couldn't create the branch. A x."
        );
        assert_eq!(
            line("Couldn't push", "rejected:\n  non-fast-forward?"),
            "Couldn't push. Rejected: non-fast-forward?"
        );
        assert_eq!(
            line("Couldn't delete the tag", " \n "),
            "Couldn't delete the tag. It did not complete."
        );
    }
}
