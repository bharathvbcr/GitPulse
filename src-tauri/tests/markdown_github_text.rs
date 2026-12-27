// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Text written on GitHub: hidden comments and fold tags are taken out, code
//! and everything else stay as written.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use waylode_lib::markdown::{render, render_github};

fn html(source: &str) -> String {
    render_github(source).expect("render").html
}

/// The page's text, one space between words.
fn words(source: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html(source).chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out.replace("&lt;", "<").replace("&gt;", ">");
    let out = out.replace("&quot;", "\"").replace("&amp;", "&");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn hidden_comments_are_not_shown() {
    for (source, shown) in [
        ("a <!-- fill\nthis in --> b", "a b"),
        ("<!-- Use `Closes #1` here -->\nhi", "hi"),
        ("<!--\n```\nx\n```\n-->\nhi", "hi"),
        ("> <!-- a\n> b -->\n> c", "c"),
        (
            "don`t\r\n\r\n<!-- hide me -->\r\n\r\nuse `x`",
            "don`t use x",
        ),
        // It hides nothing on its own.
        ("<!-- open\nrest", "<!-- open rest"),
    ] {
        assert_eq!(words(source), shown, "{source:?}: {}", html(source));
    }
}

#[test]
fn a_fold_is_opened_under_its_title() {
    let page = html("<details open>\n<summary><b>Release</b> <code>v2</code></summary>\n\n- one\n\n</details>\n\nafter");
    assert!(
        page.contains("<strong>Release <code>v2</code></strong>"),
        "{page}"
    );
    assert!(page.contains("<li>one"), "{page}");
    assert!(!page.contains("&lt;"), "{page}");
    // In a quote it stays in the quote.
    let quoted = html("> <details><summary>Log</summary>\n>\n> text\n> </details>\n\nafter");
    assert_eq!(quoted.matches("<blockquote").count(), 1, "{quoted}");
    assert!(quoted.contains("<strong>Log</strong>"), "{quoted}");
}

#[test]
fn blocks_stay_apart_and_breaks_break() {
    for source in [
        "<p>One.</p><p>Two.</p>",
        "<p>One.</p>\n<p>Two.</p>",
        "<div>\n    <p>One.</p>\n    <p>Two.</p>\n</div>",
    ] {
        let page = html(source);
        assert_eq!(words(source), "One. Two.", "{page}");
        assert_eq!(page.matches("<p").count(), 2, "{source:?}: {page}");
        assert!(!page.contains("<pre"), "{source:?}: {page}");
    }
    for source in ["a<br>b", "a<br>\nb", "a<br/>\r\nb", "> a<br>b", "- a<br>b"] {
        let page = html(source);
        assert_eq!(page.matches("<br").count(), 1, "{source:?}: {page}");
        assert_eq!(words(source), "a b", "{source:?}: {page}");
    }
    // Nothing is left behind where there is no next line.
    for source in ["one<br>", "- one<br>\n- two", "# one<br>"] {
        assert!(!html(source).contains('\\'), "{}", html(source));
    }
    let table = html("| h |\n| - |\n| a<br>b |\n| c |");
    assert_eq!(table.matches("<tr").count(), 3, "{table}");
    assert_eq!(words("H<sub>2</sub>O"), "H2O");
}

/// The tag's own block is the one it stands in, not the last one that opened.
#[test]
fn a_tag_after_a_nested_block_is_read_in_its_own() {
    for (source, shown) in [
        ("- <!-- c -->\n  text<br>more", "text more"),
        ("- ### Title\n  text<br>more", "Title# text more"),
        ("- ### Title\n  text <p>more</p> x", "Title# text more x"),
        ("- a\n  - b\n  # c\n  d<br>e", "a b c# d e"),
        ("<h1\nid=x> a", "<h1 id=x> a"),
        ("<div><b\nid=x> a", "<b id=x> a"),
        ("Term<br>\n: definition<br>more", "Term definition more"),
    ] {
        let seen = words(source).replace('\u{200B}', "");
        assert_eq!(seen.trim(), shown, "{source:?}: {}", html(source));
    }
}

#[test]
fn a_fold_that_starts_an_item_stays_in_it() {
    for source in [
        "- <details><summary>Log</summary>\n\n  body *x*\n\n  </details>\n- two",
        "1. <details>\n   <summary>Log</summary>\n\n   body *x*\n\n   </details>\n2. two",
        "10. <details><summary>Log</summary>\n\n    body *x*\n\n    ```sh\n    ls\n    ```\n\n    </details>\n11. two",
        "10. <!-- note -->\n\n    **Log** body *x*\n11. two",
    ] {
        let page = html(source);
        assert_eq!(page.matches("<li").count(), 2, "{source:?}: {page}");
        assert_eq!(page.matches("<ol").count() + page.matches("<ul").count(), 1, "{page}");
        let item = &page[..page.rfind("<li").unwrap()];
        assert!(item.contains("<strong>Log</strong>") && item.contains("<em>x</em>"), "{page}");
    }
}

/// With no blank line after the title, GitHub shows these as one run of text.
#[test]
fn code_and_nesting_inside_a_fold_keep_their_shape() {
    let page = html("<details>\n<summary>Config</summary>\n```yaml\na:\n  b:\n    c: \"<br>\" # <!-- k -->\n```\n</details>");
    let code: String = page
        .split('<')
        .map(|part| part.split_once('>').map_or(part, |p| p.1))
        .collect();
    assert!(code.contains("a:\n  b:\n    c: "), "{page}");
    assert!(
        code.contains("&lt;br&gt;") && code.contains("&lt;!-- k --&gt;"),
        "{page}"
    );
    let list = html("<details>\n<summary>L</summary>\n- a\n  - b\n- `List<div>`\n</details>");
    assert_eq!(list.matches("<ul").count(), 2, "{list}");
    assert!(list.contains("List&lt;div&gt;"), "{list}");
}

/// Wherever the code stands, and whatever is around it.
#[test]
fn code_is_left_as_written() {
    for (source, kept) in [
        (
            "```html\n<!-- keep -->\n<details>\n```",
            "<!-- keep --> <details>",
        ),
        (
            "> ```html\n> <div class=\"a\">x</div>\n> ```",
            "<div class=\"a\">x</div>",
        ),
        (
            "10. step\n\n    ```html\n    <div>hi</div>\n    ```",
            "<div>hi</div>",
        ),
        ("- ```\n  <br>\n  ```", "<br>"),
        (
            "text\n\n    <details>\n    <!-- kept -->\n",
            "<details> <!-- kept -->",
        ),
        ("`a\n<sub>` b", "a <sub> b"),
        ("it`s\r\n\r\nrun `a <sub> b` ok", "a <sub> b"),
        (
            "```python\nx = 1\n    ```\n    <div>x</div>\n    ```\n```",
            "<div>x</div>",
        ),
        (
            "```md\n> ```html\n> <div>\n> ```\n<sub>x</sub>\n```\n\n<!-- a -->",
            "<sub>x</sub>",
        ),
        ("~~~md\n> ~~~\n<div>\n~~~", "<div>"),
        (
            "Don`t run:\n```sh\necho `date` <div>\n```\n\n<!-- x -->\ny",
            "echo `date` <div>",
        ),
        (
            "```\n<!-- no closing fence -->\n<sub>",
            "<!-- no closing fence --> <sub>",
        ),
        ("\\<details>", "<details>"),
    ] {
        assert!(
            words(source).contains(kept),
            "{source:?}: {}",
            words(source)
        );
    }
}

#[test]
fn every_other_tag_is_still_escaped() {
    for source in [
        "<script>alert(1)</script>",
        "<img src=x onerror=alert(1)>",
        "<a href=\"javascript:x\">y</a>",
        "<scr<sub>ipt>alert(1)</sub></script>",
        "<div><img src=x onerror=alert(1)></div>",
        "<details><summary><img src=x onerror=alert(1)></summary></details>",
        "<!-- a --><script>alert(1)</script>",
    ] {
        let page = html(source).to_lowercase();
        for live in ["<script", "<img", "<a href=\"java"] {
            assert!(!page.contains(live), "{source:?}: {page}");
        }
    }
    // Elsewhere the same text shows its tags: it is not GitHub's.
    let plain = render("a <!-- b -->", None).expect("render").html;
    assert!(plain.contains("&lt;!--"), "{plain}");
}

#[test]
fn hostile_text_at_a_comments_limit_is_quick() {
    let started = std::time::Instant::now();
    for piece in [
        "<!--",
        "<",
        "<br>",
        "<p></p>",
        "<summary>",
        "<details><summary>x",
        "<x",
        "> <div>\n",
        "- <p>x</p><p>y</p>\n",
        "|a</p>b",
    ] {
        html(&piece.repeat(16 * 1024 / piece.len()));
    }
    // Each break in a deep quote repeats the quote's marks.
    let quoted = format!("{}{}", ">".repeat(16 * 1024), "a<br>".repeat(3 * 1024));
    render_github(&quoted).expect("render");
    // A debug build on a busy runner; quadratic work takes minutes here.
    assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
}
