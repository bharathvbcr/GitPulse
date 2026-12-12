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

use crate::ipc_error::CommandError;
use std::path::Path;

use markdev_html::{
    render_fragment, DialectPolicy, ExportOptions, FileAccess, Fragment, HTMLExportError,
    SyntaxExtensions,
};
use serde::{Deserialize, Serialize};

use crate::engine::git_cli::{sandbox_join_canonical, sandbox_join_entry, validate_repo};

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

/// Maximum local audio or video file size served over IPC on click-to-load.
/// Bounded so a large video clip cannot exhaust webview memory.
pub const MAX_MARKDOWN_MEDIA_BYTES: u64 = 16 * 1024 * 1024;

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
    /// which is not part of `html`.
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

/// A sandboxed local audio or video file loaded on demand for Markdown playback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownMedia {
    /// Standard base64-encoded media bytes.
    pub base64: String,
    /// Validated MIME type derived from the allowlisted media extension.
    pub mime: String,
    /// Raw byte length of the media file.
    pub size_bytes: usize,
}

/// Maps an allowlisted audio or video extension (matching
/// `markdev_md::obsidian::is_audio_target` and `is_video_target`) to its MIME type.
pub fn media_mime_for_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "m4a" => Some("audio/mp4"),
        "ogg" => Some("audio/ogg"),
        "flac" => Some("audio/flac"),
        "3gp" => Some("audio/3gpp"),
        "webm" => Some("video/webm"),
        "mp4" => Some("video/mp4"),
        "mov" => Some("video/quicktime"),
        "mkv" => Some("video/x-matroska"),
        "ogv" => Some("video/ogg"),
        "m4v" => Some("video/x-m4v"),
        _ => None,
    }
}

/// Reads an audio or video file confined to a trusted repository or registered
/// browsed folder, enforcing the extension allowlist and [`MAX_MARKDOWN_MEDIA_BYTES`].
pub fn read_media(repo_path: &str, file_path: &str) -> Result<MarkdownMedia, CommandError> {
    read_media_with_cap(repo_path, file_path, MAX_MARKDOWN_MEDIA_BYTES)
}

fn read_media_with_cap(
    repo_path: &str,
    file_path: &str,
    max_bytes: u64,
) -> Result<MarkdownMedia, CommandError> {
    use base64::Engine as _;

    let root = resolve_note_root(repo_path)?;
    // Validate lexical and parent-chain confinement first.
    let _entry = sandbox_join_entry(&root, file_path)?;
    let requested_mime = media_mime_for_extension(Path::new(file_path))
        .ok_or_else(|| format!("Unsupported media format: '{file_path}'"))?;
    // Resolve symlinks and refuse any target outside the repository or registered folder.
    let dest = sandbox_join_canonical(&root, file_path)?;
    if !dest.exists() {
        return Err(format!("Media file not found: '{file_path}'").into());
    }
    // Re-check extension on the canonical path so an in-repo symlink cannot
    // disguise a non-media file behind an allowlisted extension.
    let canonical_mime = media_mime_for_extension(&dest)
        .ok_or_else(|| format!("Unsupported media format: '{file_path}'"))?;
    if canonical_mime != requested_mime {
        return Err(format!("Unsupported media format: '{file_path}'").into());
    }

    let bytes =
        crate::engine::git_reader::read_working_tree_file(&dest, max_bytes).map_err(|err| {
            let msg = err.message();
            if msg.contains("size limit") || msg.contains("exceeds") {
                let limit_mb = max_bytes / (1024 * 1024);
                let limit_label = if limit_mb > 0 {
                    format!("{limit_mb} MB")
                } else {
                    format!("{max_bytes} bytes")
                };
                CommandError::from(format!(
                    "Media file '{file_path}' exceeds the {limit_label} media size limit"
                ))
            } else {
                err
            }
        })?;

    let size_bytes = bytes.len();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(MarkdownMedia {
        base64: encoded,
        mime: canonical_mime.to_string(),
        size_bytes,
    })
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
        None => render_with(slice, None),
    }
    .map_err(describe_render_error)?;
    Ok(RenderedMarkdown {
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
    })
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
    fn math_renders_as_mathml_with_source_fallback_on_invalid_latex() {
        let inline = html("Euler: $e^{i\\pi} + 1 = 0$");
        assert!(inline.contains("<math"), "{inline}");
        assert!(inline.contains("</math>"), "{inline}");

        let display = html("$$\n\\frac{1}{3}\n$$");
        assert!(display.contains("<math"), "{display}");
        assert!(display.contains("<mfrac>"), "{display}");

        let fence = html("```math\nx^2 + y^2 = z^2\n```");
        assert!(fence.contains("<math"), "{fence}");

        let invalid = html("$\\definitelyNotARealMacro{x}$");
        assert!(invalid.contains("math-source"), "{invalid}");
        assert!(!invalid.contains("<math"), "{invalid}");
    }

    #[test]
    fn fenced_code_blocks_emit_syntax_highlight_spans() {
        let rust = html("```rust\nfn main() {\n    let x = \"hi\";\n}\n```");
        assert!(
            rust.contains("<pre><code class=\"language-rust\">"),
            "{rust}"
        );
        assert!(
            rust.contains("<span class=\"hl-keyword\">fn</span>"),
            "{rust}"
        );
        assert!(
            rust.contains("<span class=\"hl-string\">&quot;hi&quot;</span>"),
            "{rust}"
        );

        let ts = html("```ts\ninterface Item { id: number }\n```");
        assert!(ts.contains("<pre><code class=\"language-ts\">"), "{ts}");
        assert!(
            ts.contains("<span class=\"hl-keyword\">interface</span>"),
            "{ts}"
        );
        assert!(ts.contains("<span class=\"hl-type\">Item</span>"), "{ts}");
    }

    #[test]
    fn task_list_checkboxes_carry_programmatic_names() {
        let tight = html("- [ ] review `mod.rs`\n- [x] ship <script>alert(1)</script>");
        assert!(
            tight.contains(
                "aria-labelledby=\"task-item-1\"/>\n<span class=\"task-list-label\" id=\"task-item-1\">review <code>mod.rs</code></span>"
            ),
            "{tight}"
        );
        assert!(
            tight.contains(
                "checked=\"\" aria-labelledby=\"task-item-2\"/>\n<span class=\"task-list-label\" id=\"task-item-2\">ship &lt;script&gt;alert(1)&lt;/script&gt;</span>"
            ),
            "{tight}"
        );
        assert!(!tight.contains("<script>"), "{tight}");

        let loose = html("- [ ] first\n\n- [x] second");
        assert!(
            loose.contains(
                "<p><input disabled=\"\" type=\"checkbox\" aria-labelledby=\"task-item-1\"/>\n<span class=\"task-list-label\" id=\"task-item-1\">first</span></p>"
            ),
            "{loose}"
        );
        assert!(
            loose.contains(
                "<p><input disabled=\"\" type=\"checkbox\" checked=\"\" aria-labelledby=\"task-item-2\"/>\n<span class=\"task-list-label\" id=\"task-item-2\">second</span></p>"
            ),
            "{loose}"
        );

        let nested = html("- [ ] parent\n  - [x] child");
        assert!(
            nested
                .contains("<span class=\"task-list-label\" id=\"task-item-1\">parent</span>\n<ul>"),
            "{nested}"
        );
        assert!(
            nested.contains("<span class=\"task-list-label\" id=\"task-item-2\">child</span></li>"),
            "{nested}"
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
        let rendered = render("---\ntitle: \"Hello\"\ntags: [a, b]\n---\n# Body", None).unwrap();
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
        let toml = render("+++\ntitle = \"T\"\n+++\nx", None).unwrap();
        assert_eq!(
            toml.frontmatter,
            [FrontmatterField {
                key: "title".into(),
                value: "T".into()
            }]
        );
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
            // and no attribute may carry the active scheme.
            let rendered = html(source).to_ascii_lowercase();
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

    /// RUSTSEC-2026-0414: with wikilinks on (MarkDev's options turn them on),
    /// pulldown-cmark before 0.13.5 leaked each `[[a|]]`'s children into the
    /// content after it, doubling the events per link. Sixteen links (112
    /// bytes) made 327,676 events, so a few KiB of repository Markdown could
    /// exhaust memory well under `MAX_RENDER_BYTES`. The fixed parser renders
    /// each link once.
    #[test]
    fn empty_display_wikilinks_render_once_each() {
        let source = "[[a|]] ".repeat(16);
        let rendered = render(&source, None).unwrap();
        assert!(
            rendered.html.len() < 4096,
            "{} bytes of HTML from {} bytes of wikilinks",
            rendered.html.len(),
            source.len()
        );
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
        let _ = crate::engine::folder_browse::list_folder_files(folder_str).unwrap();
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

        let _ = crate::engine::folder_browse::list_folder_files(vault_str).unwrap();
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

    #[test]
    fn local_audio_and_video_render_inert_with_data_local_media_src() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        // `![[...]]` embeds are Obsidian syntax, read only in a detected vault.
        std::fs::create_dir_all(repo.join(".obsidian")).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("docs/demo.mp4"), b"fake-mp4").unwrap();
        std::fs::write(repo.join("docs/clip.mp3"), b"fake-mp3").unwrap();
        let repo_path = repo.to_str().unwrap();

        let rendered = render(
            "![[clip.mp3]] ![[demo.mp4|640]] ![remote](https://example.com/a.mp4)",
            Some((repo_path, "docs/README.md")),
        )
        .unwrap();
        assert!(
            rendered
                .html
                .contains("src=\"#\" data-local-media-src=\"clip.mp3\""),
            "{}",
            rendered.html
        );
        assert!(
            rendered
                .html
                .contains("src=\"#\" data-local-media-src=\"demo.mp4\""),
            "{}",
            rendered.html
        );
        assert!(
            rendered
                .html
                .contains("src=\"#\" data-withheld-src=\"https://example.com/a.mp4\""),
            "{}",
            rendered.html
        );
        assert!(!rendered.html.contains(" src=\"clip.mp3\""));
        assert!(!rendered.html.contains(" src=\"demo.mp4\""));
    }

    #[test]
    fn read_media_reads_valid_audio_and_video_from_repo_and_registered_folder() {
        use base64::Engine as _;

        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::trust_repo(&repo);
        std::fs::write(repo.join("docs/demo.mp4"), b"\x00\x00\x00\x18ftypmp42").unwrap();
        std::fs::write(repo.join("docs/voice.mp3"), b"ID3\x03\x00").unwrap();
        let repo_str = repo.to_str().unwrap();

        let video = read_media(repo_str, "docs/demo.mp4").unwrap();
        assert_eq!(video.mime, "video/mp4");
        assert_eq!(video.size_bytes, 12);
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&video.base64)
                .unwrap(),
            b"\x00\x00\x00\x18ftypmp42"
        );

        let audio = read_media(repo_str, "docs/voice.mp3").unwrap();
        assert_eq!(audio.mime, "audio/mpeg");
        assert_eq!(audio.size_bytes, 5);

        // Registered browsed folder is also supported.
        let folder = root.path().join("browsed");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("clip.webm"), b"webm-bytes").unwrap();
        let folder_str = folder.to_str().unwrap();
        assert!(read_media(folder_str, "clip.webm").is_err());
        let _ = crate::engine::folder_browse::list_folder_files(folder_str).unwrap();
        let folder_video = read_media(folder_str, "clip.webm").unwrap();
        assert_eq!(folder_video.mime, "video/webm");
        assert_eq!(folder_video.size_bytes, 10);
    }

    #[test]
    fn read_media_refuses_path_traversal_symlinks_unsupported_mime_and_oversized_files() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::trust_repo(&repo);
        std::fs::write(root.path().join("secret.mp4"), b"outside").unwrap();
        std::fs::write(repo.join("docs/notes.txt"), b"plain text").unwrap();
        std::fs::write(repo.join("docs/big.mp4"), vec![0u8; 64]).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                root.path().join("secret.mp4"),
                repo.join("docs/escape.mp4"),
            )
            .unwrap();
            std::os::unix::fs::symlink(
                repo.join("docs/notes.txt"),
                repo.join("docs/disguised.mp4"),
            )
            .unwrap();
        }

        let repo_str = repo.to_str().unwrap();

        // Path traversal & absolute paths fail closed.
        assert!(read_media(repo_str, "../secret.mp4").is_err());
        assert!(read_media(repo_str, "docs/../../secret.mp4").is_err());
        assert!(read_media(repo_str, "/etc/passwd").is_err());

        // Missing file returns clear error.
        let missing = read_media(repo_str, "docs/missing.mp4").unwrap_err();
        assert!(
            missing.message().contains("not found"),
            "{}",
            missing.message()
        );

        // Unsupported extensions fail closed.
        let bad_ext = read_media(repo_str, "docs/notes.txt").unwrap_err();
        assert!(
            bad_ext.message().contains("Unsupported media"),
            "{}",
            bad_ext.message()
        );

        // Symlink escaping the repository or pointing to a non-media file fails closed.
        #[cfg(unix)]
        {
            assert!(read_media(repo_str, "docs/escape.mp4").is_err());
            let disguised = read_media(repo_str, "docs/disguised.mp4").unwrap_err();
            assert!(
                disguised.message().contains("Unsupported media"),
                "{}",
                disguised.message()
            );
        }

        // Size cap enforcement.
        let oversized = read_media_with_cap(repo_str, "docs/big.mp4", 32).unwrap_err();
        assert!(
            oversized.message().contains("size limit"),
            "{}",
            oversized.message()
        );
    }

    #[test]
    fn media_mime_allowlist_matches_obsidian_audio_and_video_extensions() {
        for (file, expected) in [
            ("a.mp3", Some("audio/mpeg")),
            ("a.wav", Some("audio/wav")),
            ("a.m4a", Some("audio/mp4")),
            ("a.ogg", Some("audio/ogg")),
            ("a.flac", Some("audio/flac")),
            ("a.3gp", Some("audio/3gpp")),
            ("v.webm", Some("video/webm")),
            ("v.mp4", Some("video/mp4")),
            ("v.MP4", Some("video/mp4")),
            ("v.mov", Some("video/quicktime")),
            ("v.mkv", Some("video/x-matroska")),
            ("v.ogv", Some("video/ogg")),
            ("v.m4v", Some("video/x-m4v")),
            ("p.png", None),
            ("doc.html", None),
            ("script.js", None),
        ] {
            assert_eq!(
                media_mime_for_extension(Path::new(file)),
                expected,
                "{file}"
            );
        }
    }

    /// `harness/markdown.html` drives the viewer with this command's answer
    /// for a kitchen-sink note. A hand-written copy of that answer would drift
    /// from the renderer silently, and the harness would then pass against
    /// markup GitPulse no longer produces; so the copy is the renderer's own
    /// output, and this fails the moment the two differ.
    /// `GITPULSE_BLESS_FIXTURES=1` rewrites it.
    #[test]
    fn the_harness_fixture_is_what_render_returns() {
        let harness = Path::new(env!("CARGO_MANIFEST_DIR")).join("../harness");
        let source = std::fs::read_to_string(harness.join("markdown-kitchen-sink.md")).unwrap();
        let rendered = render(&source, None).unwrap();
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

    #[test]
    fn mermaid_diagrams_render_as_sanitized_inline_svg_with_fallback() {
        let md = r#"```mermaid
sequenceDiagram
  participant Author
  participant Waylode
  Author->>Waylode: Open README
  Waylode-->>Author: Inline SVG
```

```mermaid
erDiagram
  Document ||--o{ Diagram : contains
  Document {
    string id PK
  }
```

```mermaid
gantt
  section Broken
  MissingColonTask
```
"#;
        let rendered = render(md, None).unwrap();
        assert!(rendered
            .html
            .contains("<figure class=\"mermaid-diagram\" data-mermaid-kind=\"sequence\">"));
        assert!(rendered
            .html
            .contains("<figure class=\"mermaid-diagram\" data-mermaid-kind=\"er\">"));
        assert_eq!(
            rendered
                .html
                .matches("<svg xmlns=\"http://www.w3.org/2000/svg\"")
                .count(),
            2
        );
        assert_eq!(
            rendered
                .html
                .matches("<details class=\"mermaid-source\">")
                .count(),
            2
        );
        assert_eq!(
            rendered.html.matches("class=\"mermaid-fallback\"").count(),
            1
        );
        assert!(!rendered.html.to_ascii_lowercase().contains("<script"));
    }
}
