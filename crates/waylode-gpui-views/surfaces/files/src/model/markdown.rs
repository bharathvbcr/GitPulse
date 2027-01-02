// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a link in a note goes, the note's outline and its counts. Ported
//! from `markdownLinks.ts` and `markdevRender.ts` in `src/lib/files`.

use std::collections::HashMap;
use std::sync::LazyLock;

use fancy_regex::Regex;
use waylode_gpui_views::kit::markdown::Block;

const MAX_URL: usize = 4096;
const MAX_LINK_LINE: usize = 10_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// A section of the same note.
    Fragment(String),
    External(String),
    File {
        path: String,
        fragment: Option<String>,
        line: Option<usize>,
        column: Option<usize>,
    },
    Refused(String),
}

/// `note` is the path of the file the link is in, from its repository.
pub fn resolve_link(href: &str, note: Option<&str>) -> LinkAction {
    let refused = |why: &str| LinkAction::Refused(why.to_string());
    let raw = href.trim();
    if raw.is_empty() || raw == "#" {
        return refused("This link has no destination Waylode can open.");
    }
    if raw.len() > MAX_URL {
        return refused("This link is too long to open.");
    }
    if let Some(id) = raw.strip_prefix('#') {
        return match decode(id).filter(|it| !it.is_empty()) {
            Some(id) => LinkAction::Fragment(id),
            None => refused("This link names no section."),
        };
    }
    let lower = raw.to_lowercase();
    let hosted = ["http://", "https://"].iter().any(|it| {
        lower
            .strip_prefix(it)
            .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', '?', '#']))
    });
    let odd = raw.chars().any(|it| it.is_control() || it.is_whitespace());
    if (hosted || lower.starts_with("mailto:")) && !odd {
        return LinkAction::External(raw.into());
    }
    if has_scheme(raw) || raw.starts_with("//") || raw.starts_with('\\') {
        return refused(
            "Waylode opens http, https and mailto links, and files inside this repository.",
        );
    }
    let Some(note) = note else {
        return refused("A relative link has nothing to resolve against here.");
    };
    let (before, fragment) = match raw.split_once('#') {
        Some((before, after)) => (before, decode(after).filter(|it| !it.is_empty())),
        None => (raw, None),
    };
    let Some(path) = decode(before.split('?').next().unwrap_or_default()) else {
        return refused("This link is not a valid path.");
    };
    if path.is_empty() {
        return match fragment {
            Some(id) => LinkAction::Fragment(id),
            None => refused("This link names no file."),
        };
    }
    if path.ends_with('/') {
        return LinkAction::Refused(format!("{path} is a folder; Waylode opens files."));
    }
    let folder = note.rsplit_once('/').map_or("", |(folder, _)| folder);
    let target = match path.strip_prefix('/') {
        Some(rest) => rest.to_string(),
        None if folder.is_empty() => path.clone(),
        None => format!("{folder}/{path}"),
    };
    let Some(target) = inside(&target) else {
        return LinkAction::Refused(format!(
            "{path} is outside this repository — Waylode only opens files inside it."
        ));
    };
    match fragment.as_deref().and_then(line_fragment) {
        Some((line, column)) => LinkAction::File {
            path: target,
            fragment: None,
            line: Some(line),
            column,
        },
        None => LinkAction::File {
            path: target,
            fragment,
            line: None,
            column: None,
        },
    }
}

fn has_scheme(text: &str) -> bool {
    let word = |it: char| it.is_ascii_alphanumeric() || matches!(it, '+' | '.' | '-');
    text.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|it: char| it.is_ascii_alphabetic()) && scheme.chars().all(word)
    })
}

fn inside(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// `%20` and the like; `None` when it does not decode.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = (bytes.next()? as char).to_digit(16)?;
            let low = (bytes.next()? as char).to_digit(16)?;
            out.push((high * 16 + low) as u8);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok().filter(|it| !it.contains('\0'))
}

/// The line and column GitHub's `#L10C3-L12` names.
pub fn line_fragment(fragment: &str) -> Option<(usize, Option<usize>)> {
    static LINES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^L(\d{1,8})(?:C(\d{1,8}))?(?:-L?\d{1,8}(?:C\d{1,8})?)?$")
            .expect("the pattern is fixed")
    });
    let found = LINES.captures(fragment).ok()??;
    let line: usize = found.get(1)?.as_str().parse().ok()?;
    let column = found.get(2).and_then(|it| it.as_str().parse().ok());
    (1..=MAX_LINK_LINE)
        .contains(&line)
        .then_some((line, column.filter(|&it| it > 0)))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocumentStats {
    pub words: usize,
    pub characters: usize,
    pub lines: usize,
    pub reading_minutes: usize,
    pub headings: usize,
    pub links: usize,
}

pub fn document_stats(text: &str) -> DocumentStats {
    static FENCES: LazyLock<Regex> = LazyLock::new(|| fixed(r"(?s)```.*?```"));
    static HEADINGS: LazyLock<Regex> = LazyLock::new(|| fixed(r"(?m)^#{1,6}\s+\S+"));
    static LINKS: LazyLock<Regex> = LazyLock::new(|| fixed(r"\[[^\]\n]{0,200}\]\([^)\n]{0,500}\)"));
    static WIKI: LazyLock<Regex> = LazyLock::new(|| fixed(r"\[\[[^\]\n]{0,200}\]\]"));
    if text.is_empty() {
        return DocumentStats::default();
    }
    let prose = FENCES.replace_all(text, " ");
    let marks = ['#', '>', '*', '_', '-', '[', ']', '(', ')', '`'];
    let words = prose
        .split(|it: char| it.is_whitespace() || marks.contains(&it))
        .filter(|it| !it.is_empty())
        .count();
    DocumentStats {
        words,
        characters: text.chars().count(),
        lines: text.split('\n').count(),
        reading_minutes: words.div_ceil(200).max(1),
        headings: HEADINGS.find_iter(&prose).count(),
        links: LINKS.find_iter(&prose).count() + WIKI.find_iter(&prose).count(),
    }
}

fn fixed(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is fixed")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineEntry {
    pub level: usize,
    pub title: String,
    /// What a `#link` names it by.
    pub id: String,
    /// Which top-level block it is.
    pub block: usize,
}

/// The headings of a note, named as GitHub names them.
pub fn outline(blocks: &[Block]) -> Vec<OutlineEntry> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for (block, it) in blocks.iter().enumerate() {
        let Block::Heading(level, inline) = it else {
            continue;
        };
        let title = inline.text.trim().to_string();
        let slug = slug(&title);
        let count = seen.entry(slug.clone()).or_default();
        let id = if *count == 0 {
            slug
        } else {
            format!("{slug}-{count}")
        };
        *count += 1;
        out.push(OutlineEntry {
            level: *level,
            title,
            id,
            block,
        });
    }
    out
}

pub fn slug(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .filter_map(|it| match it {
            ' ' => Some('-'),
            '-' | '_' => Some(it),
            _ => it.is_alphanumeric().then_some(it),
        })
        .collect()
}

/// The `key: value` lines before a note, and the note without them.
pub fn split_frontmatter(text: &str) -> (Vec<(String, String)>, &str) {
    let fence = if text.starts_with("---") {
        "---"
    } else {
        "+++"
    };
    let Some(rest) = text
        .strip_prefix(fence)
        .and_then(|it| it.strip_prefix("\r\n").or_else(|| it.strip_prefix('\n')))
    else {
        return (Vec::new(), text);
    };
    let mut at = 0;
    let mut fields = Vec::new();
    let mark = if fence == "---" { ':' } else { '=' };
    for line in rest.split_inclusive('\n') {
        at += line.len();
        let line = line.trim_end();
        if line == fence {
            return (fields, &rest[at..]);
        }
        if line.starts_with(char::is_whitespace) || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once(mark) {
            let value = value.trim().trim_matches(['"', '\'']);
            fields.push((key.trim().to_string(), value.to_string()));
        }
    }
    (Vec::new(), text)
}

/// The blocks that hold `query`, ignoring case.
pub fn blocks_with(blocks: &[Block], query: &str) -> Vec<usize> {
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let holds = |block: &Block| block_text(block).to_lowercase().contains(&needle);
    (0..blocks.len()).filter(|&i| holds(&blocks[i])).collect()
}

fn block_text(block: &Block) -> String {
    let all = |blocks: &[Block]| blocks.iter().map(block_text).collect::<Vec<_>>().join("\n");
    match block {
        Block::Heading(_, inline) | Block::Paragraph(inline) => inline.text.clone(),
        Block::Code { text, .. } => text.clone(),
        Block::Quote(blocks) => all(blocks),
        Block::List { items, .. } => {
            let items: Vec<String> = items.iter().map(|it| all(&it.blocks)).collect();
            items.join("\n")
        }
        Block::Table { rows, .. } => {
            let cells = rows.iter().flatten().map(|it| it.text.as_str());
            cells.collect::<Vec<_>>().join("\n")
        }
        Block::Rule => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_gpui_views::kit::markdown::parse;

    const NOTE: Option<&str> = Some("docs/guide/README.md");

    fn file(path: &str) -> LinkAction {
        LinkAction::File {
            path: path.into(),
            fragment: None,
            line: None,
            column: None,
        }
    }

    fn is_refused(href: &str, note: Option<&str>) -> bool {
        matches!(resolve_link(href, note), LinkAction::Refused(why) if why.len() > 10)
    }

    #[test]
    fn fragments_are_sections_of_the_note() {
        let section = |id: &str| LinkAction::Fragment(id.into());
        assert_eq!(resolve_link("#tables", NOTE), section("tables"));
        assert_eq!(resolve_link("#caf%C3%A9", NOTE), section("café"));
        assert_eq!(resolve_link("#1", None), section("1"));
        assert_eq!(resolve_link("?x#install", NOTE), section("install"));
        assert!(["#", "", "   "].iter().all(|it| is_refused(it, NOTE)));
    }

    #[test]
    fn only_web_and_mail_addresses_leave_the_app() {
        for url in [
            "https://example.com/a?b=1#c",
            "http://example.com",
            "mailto:a@example.com",
        ] {
            assert_eq!(resolve_link(url, None), LinkAction::External(url.into()));
        }
        for href in [
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "data:text/html,<b>",
            "file:///etc/passwd",
            "vbscript:x",
            "tauri://localhost/index.html",
            "ftp://example.com",
            "//evil.example/x",
            "\\\\server\\share",
            "C:/Windows/system.ini",
            "https://",
            "https:///x",
            "http://a\nb",
        ] {
            assert!(is_refused(href, NOTE), "{href}");
        }
    }

    #[test]
    fn paths_resolve_against_the_note_and_stay_inside() {
        assert_eq!(resolve_link("setup.md", NOTE), file("docs/guide/setup.md"));
        assert_eq!(resolve_link("../api.md", NOTE), file("docs/api.md"));
        assert_eq!(resolve_link("/README.md", NOTE), file("README.md"));
        assert_eq!(
            resolve_link("Wiki%20Link.md", NOTE),
            file("docs/guide/Wiki Link.md")
        );
        assert_eq!(
            resolve_link("docs/a.md", Some("README.md")),
            file("docs/a.md")
        );
        let section = LinkAction::File {
            path: "docs/guide/setup.md".into(),
            fragment: Some("install".into()),
            line: None,
            column: None,
        };
        assert_eq!(resolve_link("./setup.md#install", NOTE), section);
        let line = LinkAction::File {
            path: "docs/guide/a.md".into(),
            fragment: None,
            line: Some(3),
            column: None,
        };
        assert_eq!(resolve_link("a.md?plain=1#L3", NOTE), line);
        for href in [
            "../../../outside.md",
            "/../outside.md",
            "%2E%2E/%2E%2E/%2E%2E/outside.md",
            "..%2F..%2F..%2Foutside.md",
            "docs/",
            "%E0%A4%A.md",
            "a%00.md",
        ] {
            assert!(is_refused(href, NOTE), "{href}");
        }
        assert!(is_refused(
            &format!("https://example.com/{}", "a".repeat(5000)),
            NOTE
        ));
        assert!(is_refused("setup.md", None));
    }

    #[test]
    fn reads_only_githubs_line_fragments_as_a_line() {
        assert_eq!(line_fragment("L10"), Some((10, None)));
        assert_eq!(line_fragment("L10C3"), Some((10, Some(3))));
        assert_eq!(line_fragment("L10-L20"), Some((10, None)));
        assert_eq!(line_fragment("L10C3-L12C5"), Some((10, Some(3))));
        for section in [
            "l10",
            "L",
            "L0",
            "L10x",
            "Line10",
            "L-3",
            "L10-",
            "L99999999999",
            "",
        ] {
            assert_eq!(line_fragment(section), None, "{section}");
        }
    }

    #[test]
    fn counts_prose_and_not_code() {
        assert_eq!(document_stats(""), DocumentStats::default());
        let text = "# Title\n\nTwo words [a link](b.md) and [[Wiki]].\n\n```\n# not [x](y)\n```\n";
        let stats = document_stats(text);
        assert_eq!(
            (stats.headings, stats.links, stats.reading_minutes),
            (1, 2, 1)
        );
        assert_eq!(stats.lines, 8);
        assert_eq!(document_stats(&"word ".repeat(401)).reading_minutes, 3);
    }

    #[test]
    fn names_headings_as_github_does() {
        let (blocks, _) = parse("# Set up!\n\ntext\n\n## Set up!\n\n### `a_b` c-d");
        let ids: Vec<_> = outline(&blocks)
            .into_iter()
            .map(|it| (it.level, it.id, it.block))
            .collect();
        assert_eq!(
            ids,
            [
                (1, "set-up".into(), 0),
                (2, "set-up-1".into(), 2),
                (3, "a_b-c-d".into(), 3)
            ]
        );
        assert_eq!(blocks_with(&blocks, "TEXT"), [1]);
        assert!(blocks_with(&blocks, "").is_empty());
    }

    #[test]
    fn frontmatter_is_taken_off_only_when_it_closes() {
        let (fields, body) =
            split_frontmatter("---\ntitle: \"A: b\"\n# note\n  deep: 1\n---\n# Body");
        assert_eq!(fields, [("title".into(), "A: b".into())]);
        assert_eq!(body, "# Body");
        assert_eq!(
            split_frontmatter("+++\na = 1\n+++\nx").0,
            [("a".into(), "1".into())]
        );
        for whole in ["---\ntitle: x\n", "--- \nx", "a\n---\n"] {
            assert_eq!(split_frontmatter(whole), (vec![], whole), "{whole}");
        }
    }
}
