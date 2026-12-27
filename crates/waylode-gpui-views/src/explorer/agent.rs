// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Handing selected code to an agent session.

/// Characters a paste must not carry into a terminal: they would act there
/// instead of being read.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

/// `path:first-last` and the code in a fence. The fence is longer than any run
/// of backticks inside, so the code cannot end it early.
pub fn compose_message(path: &str, first: usize, last: usize, code: &str) -> String {
    let code = printable(code);
    let longest_run = code
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat((longest_run + 1).max(3));
    let path = printable(path).replace('\n', " ");
    let place = if first == last {
        format!("{path}:{first}")
    } else {
        format!("{path}:{first}-{last}")
    };
    let end = if code.ends_with('\n') { "" } else { "\n" };
    format!("{place}\n{fence}\n{code}{end}{fence}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_names_the_lines_and_fences_the_code() {
        assert_eq!(
            compose_message("src/a.rs", 3, 4, "let a;\nlet b;"),
            "src/a.rs:3-4\n```\nlet a;\nlet b;\n```\n"
        );
        assert!(compose_message("a", 7, 7, "x\n").starts_with("a:7\n```\nx\n```"));
    }

    #[test]
    fn code_cannot_close_its_fence_or_drive_a_terminal() {
        let message = compose_message("a\nb", 1, 1, "````\n\u{1b}[2J\u{3}ok");
        assert_eq!(message, "a b:1\n`````\n````\n[2Jok\n`````\n");
    }
}
