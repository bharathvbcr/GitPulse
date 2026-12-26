// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Markdown that is not a file: a commit message, a pull request, a comment.
//! `---` and `+++` are separators there, never frontmatter.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use waylode_lib::markdown::{render, RenderedMarkdown};

fn page(source: &str) -> RenderedMarkdown {
    render(source, None).expect("render")
}

/// Everything between two such lines used to vanish, at the top of the text or
/// anywhere a block could start.
#[test]
fn text_between_two_rules_is_shown() {
    for source in [
        "---\nkept\n---",
        "---\nkept: yes\n---\nafter",
        "+++\nkept\n+++\nafter",
        "before\n\n---\nkept\n\nmore\n\n---\nafter",
        "before\n\n+++\nkept\n+++\n",
        "---  \r\nkept\r\n---\r\n",
        "> ---\nkept\n---",
        "- item\n\n---\nkept\n...\n",
        // The closing line of one pair must not open the next.
        "---\na\n\n---\nkept\n\n---\nb\n\n---",
    ] {
        let rendered = page(source);
        assert!(
            rendered.html.contains("kept"),
            "{source:?}: {}",
            rendered.html
        );
        assert_eq!(rendered.frontmatter, [], "{source:?}");
        assert_eq!(rendered.omitted_bytes, 0, "{source:?}");
    }
}

#[test]
fn a_separator_still_looks_like_what_was_written() {
    let ruled = page("one\n\n---\ntwo\n\n---\nthree").html;
    assert_eq!(ruled.matches("<hr").count(), 2, "{ruled}");
    assert!(!ruled.contains("***"), "{ruled}");
    let pluses = page("+++\nkept\n+++").html;
    assert_eq!(pluses.matches("+++").count(), 2, "{pluses}");
    assert!(!pluses.contains('\\'), "{pluses}");
    // Escaped by its author already: no second backslash to show.
    assert_eq!(page("a \\+++").html.trim(), "<p>a +++</p>");
    // An underline makes a heading, as it always did.
    assert!(
        page("Title\n---\nbody").html.contains("<h2"),
        "setext heading"
    );
}

#[test]
fn code_is_left_exactly_as_written() {
    for (source, lines) in [
        ("```yaml\n---\na: 1\n---\n```", "---\na: 1\n---"),
        ("~~~\n+++\nb = 2\n+++\n~~~", "+++\nb = 2\n+++"),
        ("text\n\n    ---\n    c\n    ---\n", "---\nc\n---"),
        ("- item\n\n  ```\n  ---\n  d\n  ---\n  ```\n", "---\nd\n---"),
        // No closing fence: a body cut at its size limit ends like this.
        ("```\n---\ne\n---", "---\ne\n---"),
    ] {
        let rendered = page(source).html;
        let plain = strip_tags(&rendered);
        assert!(plain.contains(lines), "{source:?}: {rendered}");
    }
    assert!(page("`---` and `+++`").html.contains("<code>---</code>"));
}

/// The text of the page, without the highlighter's spans.
fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}
