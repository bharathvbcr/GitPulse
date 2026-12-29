// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Markdown for GitPulse surfaces, through MarkDev's renderer.
//!
//! Rendering is MarkDev's own (`markdev-html`) — the pipeline its export
//! uses — so a README reads here the way it does in MarkDev, nested lists,
//! tables, callouts, footnotes and all. GitPulse used to rebuild HTML from
//! the editor's live-preview model, slicing raw source ranges; every `**`,
//! `# `, `> ` and `](url)` leaked into the page and nested structure was
//! flattened. What this module adds is GitPulse's boundary: how much one
//! render takes, and which files a render may read.
//!
//! Repository Markdown is untrusted. The renderer escapes raw HTML as text
//! and refuses active URL schemes; reads are confined to the repository by
//! [`FileAccess::Vault`], through the same validation as `cmd_get_file_blob`.

mod github_html;
mod math;

pub(crate) use github_html::without_cut_comment;

use crate::ipc_error::CommandError;
use std::borrow::Cow;
use std::path::Path;

use markdev_html::{
    render_fragment, DialectPolicy, ExportOptions, FileAccess, Fragment, HTMLExportError,
    SyntaxExtensions,
};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};

use crate::engine::git_cli::{sandbox_join_entry, validate_repo};

/// Ceiling shared with the TypeScript client. Enforced before IPC so a
/// megabyte CHANGELOG cannot freeze the UI or the backend.
///
/// Rendering is linear in MarkDev's own code, but pulldown-cmark itself is
/// super-linear on some adversarial inputs: alternating `*a_` triples take
/// about four times as long each time the input doubles. Re-measured
/// 2026-10-10 (release build, Apple silicon): 25 ms at 32 KiB, 96 ms at
/// 64 KiB, 360 ms at this cap, off-thread. A debug build is about thirty times
/// slower. The cap stays: lowering it would truncate real notes to defend
/// against one input shape, and no cheap pre-scan separates that shape from
/// snake_case-heavy prose without refusing legitimate files. Nesting is not a
/// cost: quotes, lists, brackets, tables and raw HTML at the cap all render in
/// under 15 ms without deep recursion
/// (`hostile_input_at_the_cap_renders_without_exhausting_the_stack`).
pub const MAX_RENDER_BYTES: usize = 128 * 1024;

/// Most picture bytes one render embeds. The viewer re-renders as a note is
/// edited, and every embedded byte is read, base64-encoded and sent over IPC
/// each time; MarkDev's own ceiling (32 MiB) is sized for a one-off export.
pub const MAX_EMBEDDED_IMAGE_BYTES: usize = 8 * 1024 * 1024;

/// Most frontmatter fields returned, so a pathological block cannot grow the
/// header without bound.
const MAX_FRONTMATTER_FIELDS: usize = 64;

/// A rendered note, as the frontend embeds it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RenderedMarkdown {
    /// Sanitized body HTML. Styling belongs to the page (`.gp-markdown`).
    pub html: String,
    /// The note's headings in order, each with the `id` its element carries —
    /// the outline. Derived by the same pass that wrote the ids, so an outline
    /// entry can never name an id the page lacks.
    pub headings: Vec<MarkdownHeading>,
    /// `key: value` (or TOML `key = value`) lines of the frontmatter block,
    /// which is not part of `html`. Always empty for text that is not a file:
    /// frontmatter belongs to a note, and there the same lines are content.
    pub frontmatter: Vec<FrontmatterField>,
    /// UTF-8 bytes of the source past [`MAX_RENDER_BYTES`] that were not
    /// rendered; 0 when the whole note was.
    pub omitted_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownHeading {
    pub level: u8,
    pub title: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FrontmatterField {
    pub key: String,
    pub value: String,
}

/// Renders `text` for embedding.
///
/// `note` is where it lives — a repository (or a read-only browsed folder registered
/// in [`crate::engine::folder_browse`]) and a root-relative path — when it is a file:
/// relative pictures are then read from that root and embedded, never from outside it.
/// Without one (a commit message, a PR body) nothing is read from disk.
pub fn render(text: &str, note: Option<(&str, &str)>) -> Result<RenderedMarkdown, CommandError> {
    let slice = cap(text);
    let omitted_bytes = text.len() - slice.len();
    let fragment = match note {
        Some((repo_path, file_path)) => {
            let root = resolve_note_root(repo_path)?;
            let entry = sandbox_join_entry(&root, file_path)?;
            let folder = entry.parent().unwrap_or(&root).to_path_buf();
            render_with(slice, Some((&root, &folder)))
        }
        None => render_with(&without_metadata_blocks(slice), None),
    }
    .map_err(describe_render_error)?;
    Ok(rendered(fragment, omitted_bytes))
}

/// Renders text written for GitHub's own renderer: a pull request's
/// description, a comment, a review. Like [`render`] without a note, with the
/// HTML people write there made readable (see [`github_html`]).
pub fn render_github(text: &str) -> Result<RenderedMarkdown, CommandError> {
    let slice = cap(text);
    let readable = github_html::readable(slice);
    let fragment =
        render_with(&without_metadata_blocks(&readable), None).map_err(describe_render_error)?;
    Ok(rendered(fragment, text.len() - slice.len()))
}

/// `rendered` with its formulas typeset as MathML (see [`math`]): what
/// `cmd_markdown_render` returns when the reader turned that on. Without this
/// call every formula is its LaTeX source, as the renderer writes it.
pub fn with_typeset_math(mut rendered: RenderedMarkdown) -> RenderedMarkdown {
    rendered.html = math::typeset(&rendered.html);
    rendered
}

fn rendered(fragment: Fragment, omitted_bytes: usize) -> RenderedMarkdown {
    RenderedMarkdown {
        html: fragment.html,
        headings: fragment
            .headings
            .into_iter()
            .map(|h| MarkdownHeading {
                level: h.level,
                title: h.text,
                id: h.id,
            })
            .collect(),
        frontmatter: fragment
            .frontmatter
            .as_deref()
            .map(frontmatter_fields)
            .unwrap_or_default(),
        omitted_bytes,
    }
}

/// What `markdev_md::parse::options_for(strict_gfm)` turns on, less the two
/// metadata options.
const PARSER_OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_MATH)
    .union(Options::ENABLE_GFM)
    .union(Options::ENABLE_DEFINITION_LIST);

/// `text` with every rule respelled so none can open a metadata block.
///
/// MarkDev's parser reads `---` or `+++` on a line of its own as the start of
/// frontmatter wherever a block may start, not only at the top, and the
/// renderer prints nothing for frontmatter. In a commit message or a comment,
/// where people and bots use those lines as separators, everything between two
/// of them disappeared.
///
/// The parser itself, with metadata blocks off, says which lines those are, so
/// code (fenced, indented or inline) and `---` heading underlines are untouched.
/// A `---` rule becomes `***`, the same rule; `+++` is plain text and only needs
/// its first sign escaped.
fn without_metadata_blocks(text: &str) -> Cow<'_, str> {
    if !text.contains("---") && !text.contains("+++") {
        return Cow::Borrowed(text);
    }
    let mut edits: Vec<(usize, &str, &str)> = Vec::new();
    let mut in_code = false;
    for (event, range) in Parser::new_ext(text, PARSER_OPTIONS).into_offset_iter() {
        let line = text[range.start..].lines().next().unwrap_or("").trim_end();
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code = true,
            Event::End(TagEnd::CodeBlock) => in_code = false,
            Event::Rule if line == "---" => edits.push((range.start, "---", "***")),
            // One that is escaped already opens nothing.
            Event::Text(_) if !in_code && line == "+++" && !text[..range.start].ends_with('\\') => {
                edits.push((range.start, "+++", "\\+++"));
            }
            _ => {}
        }
    }
    if edits.is_empty() {
        return Cow::Borrowed(text);
    }
    // Footnote definitions can be walked out of source order.
    edits.sort_unstable();
    edits.dedup();
    let mut out = String::with_capacity(text.len() + edits.len());
    let mut copied = 0;
    for (at, from, to) in edits {
        out.push_str(&text[copied..at]);
        out.push_str(to);
        copied = at + from.len();
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

fn resolve_note_root(repo_path: &str) -> Result<std::path::PathBuf, CommandError> {
    match validate_repo(repo_path) {
        Ok(repo) => Ok(repo),
        Err(repo_err) => {
            if let Ok(folder) = crate::engine::folder_browse::require_registered_folder(repo_path) {
                Ok(folder)
            } else {
                Err(repo_err)
            }
        }
    }
}

/// `files` is the repository root and the note's folder inside it.
fn render_with(text: &str, files: Option<(&Path, &Path)>) -> Result<Fragment, HTMLExportError> {
    let (vault_root, asset_base, file_access, dialect_policy) = match files {
        Some((repo, folder)) => (
            Some(repo),
            Some(folder),
            FileAccess::Vault,
            DialectPolicy::AutoDetectVault,
        ),
        None => (
            None,
            None,
            FileAccess::None,
            DialectPolicy::Explicit(SyntaxExtensions::strict_gfm()),
        ),
    };
    render_fragment(
        text,
        &ExportOptions {
            asset_base,
            vault_root,
            file_access,
            dialect_policy,
            // Repository Markdown is untrusted and the app's CSP admits https
            // images, so a loaded remote picture is a beacon the reader never
            // asked for. They render as `src="#"` with the address in
            // `data-withheld-src`; the viewer loads one on click
            // (`markdownLinks.ts`).
            remote_media: false,
            max_embedded_bytes: Some(MAX_EMBEDDED_IMAGE_BYTES),
            ..Default::default()
        },
    )
}

/// The first [`MAX_RENDER_BYTES`] of `text`, cut after a line when one ends
/// in range so the last rendered line is whole.
fn cap(text: &str) -> &str {
    if text.len() <= MAX_RENDER_BYTES {
        return text;
    }
    let mut end = MAX_RENDER_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let end = text[..end].rfind('\n').map_or(end, |newline| newline + 1);
    &text[..end]
}

/// `key: value` and TOML `key = value` lines; nested YAML is not unfolded.
fn frontmatter_fields(block: &str) -> Vec<FrontmatterField> {
    block
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let cut = line.find([':', '='])?;
            let key = line[..cut].trim();
            if key.is_empty() {
                return None;
            }
            let value = line[cut + 1..].trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value);
            Some(FrontmatterField {
                key: key.to_owned(),
                value: value.to_owned(),
            })
        })
        .take(MAX_FRONTMATTER_FIELDS)
        .collect()
}

fn describe_render_error(err: HTMLExportError) -> String {
    match err {
        HTMLExportError::SourceTooLarge { actual, maximum } => {
            format!("markdown is {actual} bytes, over the {maximum} byte render limit")
        }
        HTMLExportError::TitleTooLarge { .. } => "markdown title is too large".into(),
        HTMLExportError::OutputTooLarge { maximum, .. } => {
            format!("rendered markdown exceeds the {maximum} byte output limit")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(source: &str) -> String {
        render(source, None).unwrap().html
    }

    // The defects the old renderer had, one per construct. Each assertion
    // failed against it: it sliced raw source ranges out of the editor model.

    #[test]
    fn syntax_is_consumed_not_shown() {
        for (source, leaked) in [
            ("# Hello", "# Hello"),
            ("Some **bold** text", "**"),
            ("`code`", "`code`"),
            ("> quoted", "&gt; quoted"),
            ("- item", "- item"),
            ("[a](https://x.y)", "](https"),
            ("~~gone~~", "~~"),
            ("> [!NOTE]\n> body", "[!NOTE]"),
            ("$$\nx^2\n$$", "$$"),
        ] {
            let rendered = html(source);
            assert!(
                !rendered.contains(leaked),
                "{source:?} leaked {leaked:?}: {rendered}"
            );
        }
    }

    #[test]
    fn nested_structure_survives() {
        assert!(html("**a *b* c**").contains("<strong>a <em>b</em> c</strong>"));
        assert!(html("[a **b**](https://x.y)")
            .contains("<a href=\"https://x.y\">a <strong>b</strong></a>"));
        let list = html("- one\n  - nested\n- two");
        assert!(
            list.contains("<li>one\n<ul>\n<li>nested</li>\n</ul>\n</li>"),
            "{list}"
        );
        assert!(html("3. three\n4. four").contains("<ol start=\"3\">"));
        let table = html("| a | b |\n|-|-:|\n| 1 | 2 |");
        assert!(
            table.contains(
                "<thead><tr><th>a</th><th style=\"text-align: right\">b</th></tr></thead>"
            ),
            "{table}"
        );
        assert!(html("a  \nb").contains("a<br />"));
        assert!(
            html("a &amp; b").contains("a &amp; b") && !html("a &amp; b").contains("&amp;amp;")
        );
    }

    #[test]
    fn the_outline_names_the_ids_the_page_carries() {
        let rendered = render(
            "# Intro\n\n## Intro\n\nSetext\n===\n\n```\n# not a heading\n```",
            None,
        )
        .unwrap();
        let outline: Vec<(u8, &str, &str)> = rendered
            .headings
            .iter()
            .map(|h| (h.level, h.title.as_str(), h.id.as_str()))
            .collect();
        assert_eq!(
            outline,
            [
                (1, "Intro", "intro"),
                (2, "Intro", "intro-1"),
                (1, "Setext", "setext")
            ]
        );
        for heading in &rendered.headings {
            assert!(
                rendered.html.contains(&format!("id=\"{}\"", heading.id)),
                "{}",
                heading.id
            );
        }
    }

    #[test]
    fn frontmatter_is_returned_as_fields_not_rendered() {
        let rendered = in_vault("---\ntitle: \"Hello\"\ntags: [a, b]\n---\n# Body");
        assert_eq!(
            rendered.frontmatter,
            [
                FrontmatterField {
                    key: "title".into(),
                    value: "Hello".into()
                },
                FrontmatterField {
                    key: "tags".into(),
                    value: "[a, b]".into()
                },
            ]
        );
        assert!(!rendered.html.contains("title"), "{}", rendered.html);
        let toml = in_vault("+++\ntitle = \"T\"\n+++\nx");
        assert_eq!(
            toml.frontmatter,
            [FrontmatterField {
                key: "title".into(),
                value: "T".into()
            }]
        );
    }

    /// Renders `source` as `Note.md` in a detected Obsidian vault: a
    /// registered folder that directly contains `.obsidian`. This is the only
    /// place the Obsidian dialect (wikilinks included) is parsed.
    fn in_vault(source: &str) -> RenderedMarkdown {
        let root = tempfile::tempdir().unwrap();
        let vault = root.path().join("vault");
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        std::fs::write(vault.join("Note.md"), source).unwrap();
        let vault_str = vault.to_str().unwrap();
        let _ = crate::engine::folder_browse::list_folder_files(vault_str, &|_, _| true).unwrap();
        render(source, Some((vault_str, "Note.md"))).unwrap()
    }

    #[test]
    fn hostile_markup_stays_inert() {
        for source in [
            "<script>alert(1)</script>",
            "<img src=x onerror=alert(1)>",
            "[c](javascript:alert(1))",
            "[c](JaVaScRiPt:alert(1))",
            "![i](javascript:alert(1))",
            "[[javascript:alert(1)]]",
        ] {
            // Author HTML may appear as escaped text; it must never be a tag,
            // and no attribute may carry the active scheme. Strict GFM and the
            // Obsidian dialect of a detected vault parse differently (only the
            // vault turns `[[...]]` into a link), so both are held to it.
            for rendered in [html(source), in_vault(source).html] {
                let rendered = rendered.to_ascii_lowercase();
                assert!(!rendered.contains("<script"), "{source}: {rendered}");
                assert!(!rendered.contains("<svg"), "{source}: {rendered}");
                for tag in rendered
                    .split('<')
                    .skip(1)
                    .filter_map(|rest| rest.split_once('>'))
                {
                    assert!(!tag.0.contains("onerror"), "{source}: {rendered}");
                    assert!(!tag.0.contains("javascript:"), "{source}: {rendered}");
                    assert!(!tag.0.contains("src=\"x\""), "{source}: {rendered}");
                }
            }
        }
        // The vault render is the one that reaches the wikilink parser.
        let wikilink = in_vault("[[javascript:alert(1)]]").html;
        assert!(!wikilink.contains("[[javascript:"), "{wikilink}");
    }

    #[test]
    fn remote_pictures_are_withheld_until_the_reader_clicks() {
        let rendered = html("![shot](https://example.com/s.png)\n\n![p](//cdn.example/p.png)");
        assert!(
            !rendered.contains(" src=\"https://example.com"),
            "{rendered}"
        );
        assert!(!rendered.contains(" src=\"//cdn.example"), "{rendered}");
        assert!(rendered.contains("src=\"#\""), "{rendered}");
        assert!(
            rendered.contains("data-withheld-src=\"https://example.com/s.png\""),
            "{rendered}"
        );
        assert!(
            rendered.contains("data-withheld-src=\"//cdn.example/p.png\""),
            "{rendered}"
        );
    }

    /// Hostile shapes at the byte cap each render, on a small stack, and
    /// the super-linear one (`*a_`) stays bounded at a quarter of the cap, so
    /// a change that makes it worse than the documented growth shows up here.
    #[test]
    fn hostile_input_at_the_cap_renders_without_exhausting_the_stack() {
        let cases: Vec<(&str, String)> = vec![
            ("deep quotes", "> ".repeat(MAX_RENDER_BYTES / 2)),
            ("bare quote markers", ">".repeat(MAX_RENDER_BYTES)),
            (
                "deep lists",
                (0..2000)
                    .map(|i| format!("{}- a\n", "  ".repeat(i % 60)))
                    .collect(),
            ),
            ("open brackets", "[".repeat(MAX_RENDER_BYTES)),
            ("unclosed links", "[a](".repeat(MAX_RENDER_BYTES / 4)),
            ("nested html", "<div>".repeat(MAX_RENDER_BYTES / 5)),
            (
                "many footnote refs",
                (0..8000).map(|i| format!("[^{i}] ")).collect(),
            ),
        ];
        for (name, source) in cases {
            let (rendered, _) = std::thread::Builder::new()
                .stack_size(2 * 1024 * 1024)
                .spawn(move || (render(&source, None), ()))
                .unwrap()
                .join()
                .unwrap_or_else(|_| panic!("{name} overflowed or panicked"));
            assert!(rendered.is_ok(), "{name}: {:?}", rendered.err());
        }
        let emphasis = "*a_".repeat(MAX_RENDER_BYTES / 3 / 4);
        let started = std::time::Instant::now();
        render(&emphasis, None).unwrap();
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(10)),
            "{:?} for a quarter-cap emphasis storm",
            started.elapsed()
        );
    }

    /// RUSTSEC-2026-0414: with wikilinks on (MarkDev's options turn them on
    /// only for a note in a detected Obsidian vault; everything else is strict
    /// GFM and never reaches the wikilink parser), pulldown-cmark before
    /// 0.13.5 leaked each `[[a|]]`'s children into the content after it,
    /// doubling the events per link. Sixteen links (112 bytes) made 327,676
    /// events, so a few KiB of vault Markdown could exhaust memory well under
    /// `MAX_RENDER_BYTES`. The fixed parser renders each link once.
    #[test]
    fn empty_display_wikilinks_render_once_each() {
        let source = "[[a|]] ".repeat(16);
        let rendered = in_vault(&source);
        // Parsed as wikilinks, not passed through as literal text.
        assert!(!rendered.html.contains("[[a|]]"), "{}", rendered.html);
        assert!(
            rendered.html.len() < 4096,
            "{} bytes of HTML from {} bytes of wikilinks",
            rendered.html.len(),
            source.len()
        );
        // Outside a vault the same text is literal and stays as small.
        let strict = render(&source, None).unwrap();
        assert!(strict.html.contains("[[a|]]"), "{}", strict.html);
        assert!(strict.html.len() < 4096, "{}", strict.html.len());
    }

    #[test]
    fn oversized_input_is_cut_at_a_line_and_the_rest_is_counted() {
        let line = "word ".repeat(19) + "\n";
        let big = line.repeat(MAX_RENDER_BYTES / line.len() + 50);
        let rendered = render(&big, None).unwrap();
        assert!(rendered.omitted_bytes > 0);
        let kept = big.len() - rendered.omitted_bytes;
        assert!(kept <= MAX_RENDER_BYTES);
        assert_eq!(&big[kept - 1..kept], "\n", "cut mid-line");
        assert_eq!(render("small", None).unwrap().omitted_bytes, 0);
        // A single line longer than the cap is cut at a character boundary.
        let wide = "é".repeat(MAX_RENDER_BYTES);
        let rendered = render(&wide, None).unwrap();
        assert_eq!((wide.len() - rendered.omitted_bytes) % 2, 0);
    }

    #[test]
    fn a_note_reads_pictures_from_its_repository_and_nowhere_else() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        let png: &[u8] =
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";
        std::fs::write(repo.join("docs/inside.png"), png).unwrap();
        std::fs::write(root.path().join("secret.png"), png).unwrap();
        let repo_path = repo.to_str().unwrap();
        let rendered = render(
            "![in](inside.png) ![out](../../secret.png) ![abs](/etc/hosts)",
            Some((repo_path, "docs/README.md")),
        )
        .unwrap();
        assert_eq!(
            rendered.html.matches("src=\"data:image/png").count(),
            1,
            "{}",
            rendered.html
        );
        // No location: nothing is read at all.
        let unplaced = render("![in](inside.png)", None).unwrap();
        assert!(!unplaced.html.contains("data:image"), "{}", unplaced.html);
        // A location outside the repository is refused, not rendered unconfined.
        assert!(render("x", Some((repo_path, "../outside.md"))).is_err());
    }

    #[test]
    fn a_note_in_a_registered_browsed_folder_renders_confined_to_that_folder() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("111-how-i-build");
        std::fs::create_dir_all(&folder).unwrap();
        let png: &[u8] =
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";
        std::fs::write(folder.join("thumb.png"), png).unwrap();
        std::fs::write(root.path().join("secret.png"), png).unwrap();
        std::fs::write(folder.join("SHORTS.md"), "# Shorts\n").unwrap();
        let folder_str = folder.to_str().unwrap();

        // Unregistered plain folder fails closed (not a git repo and not open for browsing).
        assert!(render("![in](thumb.png)", Some((folder_str, "SHORTS.md"))).is_err());

        // Opening the folder registers it; relative images inside it embed while escapes are withheld.
        let _ = crate::engine::folder_browse::list_folder_files(folder_str, &|_, _| true).unwrap();
        let rendered = render(
            "![in](thumb.png) ![out](../secret.png) ![abs](/etc/hosts)",
            Some((folder_str, "SHORTS.md")),
        )
        .unwrap();
        assert_eq!(
            rendered.html.matches("src=\"data:image/png").count(),
            1,
            "{}",
            rendered.html
        );
        // Traversal out of the registered folder is still refused.
        assert!(render("x", Some((folder_str, "../outside.md"))).is_err());
    }

    #[test]
    fn commit_messages_and_plain_repos_render_as_strict_gfm() {
        let source = "\
Keep %%text%% and ^block-id and ^[inline] and #tag and ==hi== and [[Wiki]].

- [x] done
- [/] custom

![caption|300](img.png)

> [!NOTE]
> GFM alert.

> [!FAQ]- Question
> Not an Obsidian vault.
";
        // Non-file render (e.g. commit message / PR description) uses strict GFM.
        let commit_html = html(source);
        assert!(commit_html.contains("%%text%%"), "{commit_html}");
        assert!(commit_html.contains("^block-id"), "{commit_html}");
        assert!(commit_html.contains("^[inline]"), "{commit_html}");
        assert!(commit_html.contains("#tag"), "{commit_html}");
        assert!(!commit_html.contains("class=\"tag\""), "{commit_html}");
        assert!(commit_html.contains("==hi=="), "{commit_html}");
        assert!(!commit_html.contains("<mark>"), "{commit_html}");
        assert!(commit_html.contains("[[Wiki]]"), "{commit_html}");
        assert!(commit_html.contains("[/] custom"), "{commit_html}");
        assert!(!commit_html.contains("data-task=\"/\""), "{commit_html}");
        assert!(commit_html.contains("alt=\"caption|300\""), "{commit_html}");
        assert!(!commit_html.contains("width=\"300\""), "{commit_html}");
        assert!(
            commit_html.contains("data-callout=\"note\""),
            "{commit_html}"
        );
        assert!(!commit_html.contains("<details"), "{commit_html}");

        // Plain Git repository (even when nested inside a parent containing `.obsidian`)
        // does not climb above its root and stays strict GFM.
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".obsidian")).unwrap();
        let repo = root.path().join("plain-repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("README.md"), source).unwrap();

        let repo_html = render(source, Some((repo.to_str().unwrap(), "README.md")))
            .unwrap()
            .html;
        assert!(repo_html.contains("%%text%%"), "{repo_html}");
        assert!(repo_html.contains("^block-id"), "{repo_html}");
        assert!(repo_html.contains("^[inline]"), "{repo_html}");
        assert!(!repo_html.contains("<mark>"), "{repo_html}");
        assert!(!repo_html.contains("class=\"tag\""), "{repo_html}");
        assert!(repo_html.contains("[[Wiki]]"), "{repo_html}");
        assert!(!repo_html.contains("<details"), "{repo_html}");
    }

    #[test]
    fn registered_folder_with_obsidian_dir_enables_obsidian_extensions() {
        let root = tempfile::tempdir().unwrap();
        let vault = root.path().join("my-vault");
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        std::fs::write(vault.join("Note.md"), "# Note\n").unwrap();
        let vault_str = vault.to_str().unwrap();

        let _ = crate::engine::folder_browse::list_folder_files(vault_str, &|_, _| true).unwrap();
        let source = "\
Visible %%hidden%% ==hi== #topic [[Other]] ^blk

- [/] wip

> [!FAQ]- Why?
> Because `.obsidian` is present.
";
        let rendered = render(source, Some((vault_str, "Note.md"))).unwrap().html;
        assert!(!rendered.contains("%%hidden%%"), "{rendered}");
        assert!(rendered.contains("<mark>hi</mark>"), "{rendered}");
        assert!(
            rendered.contains("<span class=\"tag\">#topic</span>"),
            "{rendered}"
        );
        assert!(rendered.contains("href=\"Other.md\""), "{rendered}");
        assert!(rendered.contains("id=\"^blk\""), "{rendered}");
        assert!(rendered.contains("data-task=\"/\""), "{rendered}");
        assert!(
            rendered.contains("<details class=\"callout\" data-callout=\"question\""),
            "{rendered}"
        );
    }

    /// `harness/markdown.html` drives the viewer with this command's answer
    /// for a kitchen-sink note. A hand-written copy of that answer would drift
    /// from the renderer silently, and the harness would then pass against
    /// markup GitPulse no longer produces; so the copy is the renderer's own
    /// output, and this fails the moment the two differ.
    /// `GITPULSE_BLESS_FIXTURES=1` rewrites it.
    ///
    /// The note exercises the Obsidian dialect (highlights, tags, wikilinks,
    /// titled callouts), which only a detected vault renders, so it is
    /// rendered as a note in one.
    #[test]
    fn the_harness_fixture_is_what_render_returns() {
        let harness = Path::new(env!("CARGO_MANIFEST_DIR")).join("../harness");
        let source = std::fs::read_to_string(harness.join("markdown-kitchen-sink.md")).unwrap();
        let root = tempfile::tempdir().unwrap();
        let vault = root.path().join("vault");
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        std::fs::write(vault.join("markdown-kitchen-sink.md"), &source).unwrap();
        let vault_str = vault.to_str().unwrap();
        let _ = crate::engine::folder_browse::list_folder_files(vault_str, &|_, _| true).unwrap();
        let rendered = render(&source, Some((vault_str, "markdown-kitchen-sink.md"))).unwrap();
        let actual = format!("{}\n", serde_json::to_string_pretty(&rendered).unwrap());
        let fixture = harness.join("markdownRender.fixture.json");
        if std::env::var_os("GITPULSE_BLESS_FIXTURES").is_some() {
            std::fs::write(&fixture, &actual).unwrap();
        }
        let expected = std::fs::read_to_string(&fixture).unwrap_or_default();
        assert!(
            expected == actual,
            "harness/markdownRender.fixture.json is not what render() returns for \
             harness/markdown-kitchen-sink.md; rerun this test with GITPULSE_BLESS_FIXTURES=1"
        );
    }
}
