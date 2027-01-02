// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Small text rules shared by the models.

use std::cmp::Ordering;

/// Characters that show nothing, look like a plain space, or change the order
/// of the text around them: with one, a branch name can look like another. The
/// ranges are Unicode's Cc, Cf, Z and Default_Ignorable_Code_Point, and the
/// empty braille pattern; the plain space is not among them.
pub fn is_unseen(c: char) -> bool {
    if c == ' ' {
        return false;
    }
    c.is_control()
        || c.is_whitespace()
        || matches!(
            c as u32,
            0xAD | 0x34F
                | 0x600..=0x605
                | 0x61C
                | 0x6DD
                | 0x70F
                | 0x890..=0x891
                | 0x8E2
                | 0x115F..=0x1160
                | 0x17B4..=0x17B5
                | 0x180B..=0x180F
                | 0x200B..=0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x206F
                | 0x2800
                | 0x3164
                | 0xFE00..=0xFE0F
                | 0xFEFF
                | 0xFFA0
                | 0xFFF0..=0xFFFB
                | 0x110BD
                | 0x110CD
                | 0x13430..=0x1343F
                | 0x1BCA0..=0x1BCA3
                | 0x1D173..=0x1D17A
                | 0xE0000..=0xE0FFF
        )
}

/// `text` with every such character written out, except line breaks.
pub fn with_unseen_shown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c != '\n' && is_unseen(c) {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// By letters first, capitals aside, then by code point, so that the order never
/// depends on the order things arrived in.
pub fn by_name(a: &str, b: &str) -> Ordering {
    let folded = |text: &str| text.to_lowercase();
    folded(a).cmp(&folded(b)).then_with(|| a.cmp(b))
}

/// The first `count` characters.
pub fn head(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// The last part of a path, with either separator.
pub fn base_name(path: &str) -> &str {
    let path = path.trim_end_matches(['/', '\\']);
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The text without spaces and full stops at its end, for a sentence around it.
pub fn clause(text: &str) -> &str {
    text.trim()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
}

/// "Couldn't <verb> <object>. <Reason>." as `describeFailure` writes it.
pub fn failure(verb: &str, object: &str, cause: &str) -> String {
    let cause = clause(cause);
    if cause.is_empty() {
        format!("Couldn't {verb} {object}.")
    } else {
        format!("Couldn't {verb} {object}. {cause}.")
    }
}

/// `n thing` or `n things`.
pub fn count(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_nobody_sees_is_written_out() {
        assert_eq!(
            with_unseen_shown("x\u{202e}.t xt\n\u{a0}"),
            "x\\u{202e}.t xt\n\\u{a0}"
        );
        assert!(!is_unseen('ß') && !is_unseen(' ') && is_unseen('\u{2003}'));
    }

    #[test]
    fn names_sort_without_regard_to_capitals() {
        let mut names = vec!["b", "A", "a", "C"];
        names.sort_by(|a, b| by_name(a, b));
        assert_eq!(names, ["A", "a", "b", "C"]);
    }

    #[test]
    fn a_failure_ends_with_one_full_stop() {
        assert_eq!(
            failure("scan", "tags", "git failed. "),
            "Couldn't scan tags. git failed."
        );
        assert_eq!(failure("scan", "tags", ""), "Couldn't scan tags.");
        assert_eq!(base_name("/a/b/"), "b");
    }
}
