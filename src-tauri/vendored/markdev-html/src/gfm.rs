//! GitHub Flavored Markdown (GFM 0.29-gfm) rendering pipeline backed by
//! [`comrak`] and sanitized by [`ammonia`] (`html5ever`).
//!
//! # Dual-engine boundary
//!
//! `markdev-html` uses two Markdown engines depending on the resolved
//! [`SyntaxExtensions`](crate::SyntaxExtensions):
//!
//! - **`strict_gfm()`** (`DialectPolicy::Explicit(SyntaxExtensions::strict_gfm())`
//!   or `DialectPolicy::AutoDetectVault` without a `.obsidian` directory) routes
//!   through this module (`comrak` + `ammonia`) for verbatim GFM 0.29-gfm
//!   conformance (tables, task lists, strikethrough, extended autolinks,
//!   tagfilter) and safe GitHub README HTML rendering.
//! - **`obsidian_vault()` and custom `SyntaxExtensions`** continue to use the
//!   `pulldown-cmark` pipeline in [`crate`].
//! - **`markdev-md`** (used by the native macOS live-preview editor) continues
//!   to use `pulldown-cmark` for streaming `OffsetIter` byte/UTF-16 marker
//!   derivation.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use ammonia::{Builder as AmmoniaBuilder, UrlRelative, UrlRelativeEvaluate};
use comrak::nodes::{AlertType, AstNode, NodeList, NodeValue};
use comrak::{format_html, parse_document, Arena, Options};
use markdev_md::model::CalloutKind;
use markdev_md::obsidian;

use crate::url_policy::{self, UrlPolicyClass};
use crate::{
    callout_icon, callout_name, escape_html, is_remote, local_image_path, math_html,
    percent_decode, render_highlighted_code, render_math, slugify, Body, BoundedHTMLWriter,
    ExportContext, ExportOptions, FileAccess, FragmentHeading, HTMLExportError, MAX_OUTPUT_BYTES,
};

/// Private-use sentinels protecting already-sanitized MarkDev fragments
/// (Mermaid SVGs, MathML, callout icons, highlighted code, and tasklist
/// checkboxes) across `ammonia`'s HTML5 tree sanitization. Any occurrences in
/// untrusted input are replaced with U+FFFD before parsing so authors can
/// never forge a sentinel.
const TRUSTED_OPEN: char = '\u{E010}';
const TRUSTED_CLOSE: char = '\u{E011}';
const TRUSTED_SENTINELS: [char; 2] = [TRUSTED_OPEN, TRUSTED_CLOSE];

/// Builds `comrak::Options` configured for verbatim GFM 0.29-gfm spec
/// conformance (tables, strikethrough, tasklist, autolink, gfm_quirks).
fn gfm_spec_options() -> Options<'static> {
    let mut options = Options::default();
    options.extension.strikethrough = true;
    options.extension.table = true;
    options.extension.autolink = true;
    options.extension.tasklist = true;
    options.render.r#unsafe = true;
    options.render.gfm_quirks = true;
    options
}

/// Applies GFM §6.11 tagfilter to raw HTML blocks and inlines in `root`,
/// escaping `<` to `&lt;` before any of the 9 disallowed tags (`title`,
/// `textarea`, `style`, `xmp`, `iframe`, `noembed`, `noframes`, `script`,
/// `plaintext`) when followed by whitespace, `>`, or `/>`.
fn apply_gfm_tagfilter<'a>(root: &'a AstNode<'a>) {
    for node in root.descendants() {
        let mut data = node.data.borrow_mut();
        match &mut data.value {
            NodeValue::HtmlBlock(block) => {
                block.literal = tagfilter_html(&block.literal);
            }
            NodeValue::HtmlInline(inline) => {
                *inline = tagfilter_html(inline);
            }
            _ => {}
        }
    }
}

const GFM_TAGFILTER_TAGS: &[&str] = &[
    "title",
    "textarea",
    "style",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "script",
    "plaintext",
];

fn tagfilter_html(input: &str) -> String {
    if !input.contains('<') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let mut j = i + 1;
            if bytes.get(j) == Some(&b'/') {
                j += 1;
            }
            let name_start = j;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            let name = &input[name_start..j];
            let followed_by_boundary = match bytes.get(j) {
                Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0C') => true,
                Some(b'/') => bytes.get(j + 1) == Some(&b'>'),
                _ => false,
            };
            if followed_by_boundary
                && GFM_TAGFILTER_TAGS
                    .iter()
                    .any(|tag| name.eq_ignore_ascii_case(tag))
            {
                out.push_str("&lt;");
                i += 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Renders Markdown using the raw `comrak` GFM 0.29-gfm engine (plus GFM §6.11
/// tagfilter) without MarkDev chrome or `ammonia` post-sanitization.
///
/// Intended for GFM 0.29-gfm conformance testing (`core/tests/gfm_spec_corpus.rs`).
pub fn render_gfm_spec_raw(source: &str) -> String {
    render_gfm_spec_with_extensions(
        source,
        &[
            "table",
            "strikethrough",
            "autolink",
            "tagfilter",
            "tasklist",
        ],
    )
}

/// Renders a GFM 0.29-gfm spec example with the exact extension set declared
/// by the spec header (matching `cmark-gfm`'s official `spec_tests.py` runner,
/// where core CommonMark examples run without `autolink` or `tagfilter`).
pub fn render_gfm_spec_with_extensions(source: &str, extensions: &[&str]) -> String {
    let mut options = Options::default();
    options.render.r#unsafe = true;
    options.render.gfm_quirks = true;

    let mut enable_tagfilter = false;
    for ext in extensions {
        match *ext {
            "table" => options.extension.table = true,
            "strikethrough" => options.extension.strikethrough = true,
            "autolink" => options.extension.autolink = true,
            "tagfilter" => enable_tagfilter = true,
            "tasklist" | "disabled" => options.extension.tasklist = true,
            _ => {}
        }
    }

    let arena = Arena::new();
    let root = parse_document(&arena, source, &options);
    if enable_tagfilter {
        apply_gfm_tagfilter(root);
    }
    let mut out = String::new();
    let _ = format_html(root, &options, &mut out);
    // Align `comrak`'s tasklist `<input>` attribute order with cmark-gfm 0.29-gfm.
    out.replace(
        "<input type=\"checkbox\" disabled=\"\" />",
        "<input disabled=\"\" type=\"checkbox\">",
    )
    .replace(
        "<input type=\"checkbox\" checked=\"\" disabled=\"\" />",
        "<input checked=\"\" disabled=\"\" type=\"checkbox\">",
    )
}

/// Renders a `strict_gfm` body into `output` using `comrak` + `ammonia`,
/// preserving `Fragment::headings`, `Fragment::frontmatter`, syntax
/// highlighting, MathML, Mermaid, `FileAccess::Vault` image embedding, and
/// `remote_media: false` withholding.
pub(crate) fn render_gfm_body(
    output: &mut BoundedHTMLWriter,
    source: &str,
    export: &ExportOptions<'_>,
    context: &mut ExportContext,
) -> Result<Body, HTMLExportError> {
    let clean_source: Cow<'_, str> = if source.contains(TRUSTED_SENTINELS) {
        Cow::Owned(source.replace(TRUSTED_SENTINELS, "\u{FFFD}"))
    } else {
        Cow::Borrowed(source)
    };

    let (frontmatter, body_source) = split_frontmatter(clean_source.as_ref());

    let mut options = gfm_spec_options();
    options.extension.alerts = true;
    options.extension.footnotes = true;
    options.extension.math_dollars = true;

    let arena = Arena::new();
    let root = parse_document(&arena, body_source, &options);

    let mut state = AstTransformState {
        slugs: HashMap::new(),
        outline: Vec::new(),
        trusted: Vec::new(),
    };
    transform_children(&arena, root, &options, &mut state);

    let mut raw_html = String::with_capacity(body_source.len().saturating_add(1024));
    format_html(root, &options, &mut raw_html).map_err(|_| HTMLExportError::OutputTooLarge {
        actual: MAX_OUTPUT_BYTES.saturating_add(1),
        maximum: MAX_OUTPUT_BYTES,
    })?;
    if raw_html.len() > MAX_OUTPUT_BYTES {
        return Err(HTMLExportError::OutputTooLarge {
            actual: raw_html.len(),
            maximum: MAX_OUTPUT_BYTES,
        });
    }

    let sanitized = build_sanitizer().clean(&raw_html).to_string();
    let media_processed = postprocess_images(&sanitized, export.asset_base, context);
    let final_html = restore_trusted(&media_processed, &state.trusted)?;

    output
        .write_all(final_html.as_bytes())
        .map_err(|_| output.error())?;

    Ok(Body {
        headings: state.outline,
        frontmatter,
    })
}

/// Extracts a leading YAML (`---`) or TOML (`+++`) frontmatter block if
/// present at byte 0, returning `(frontmatter_text, remaining_body)`.
fn split_frontmatter(source: &str) -> (Option<String>, &str) {
    let bytes = source.as_bytes();
    let (fence, allow_dots_close) = if source.starts_with("---") {
        ("---", true)
    } else if source.starts_with("+++") {
        ("+++", false)
    } else {
        return (None, source);
    };

    let Some(first_nl) = source.find('\n') else {
        return (None, source);
    };
    let first_line = source[..first_nl].trim_end_matches('\r');
    if first_line.trim_end_matches([' ', '\t']) != fence {
        return (None, source);
    }

    let content_start = first_nl + 1;
    let mut pos = content_start;
    while pos < bytes.len() {
        let line_end = source[pos..]
            .find('\n')
            .map_or(bytes.len(), |offset| pos + offset);
        let line = source[pos..line_end].trim_end_matches('\r');
        let trimmed = line.trim_end_matches([' ', '\t']);
        if trimmed == fence || (allow_dots_close && trimmed == "...") {
            let content = source[content_start..pos].to_owned();
            let rest_start = if line_end < bytes.len() {
                line_end + 1
            } else {
                bytes.len()
            };
            return (Some(content), &source[rest_start..]);
        }
        if line_end >= bytes.len() {
            break;
        }
        pos = line_end + 1;
    }

    (None, source)
}

struct AstTransformState {
    slugs: HashMap<String, usize>,
    outline: Vec<FragmentHeading>,
    trusted: Vec<String>,
}

impl AstTransformState {
    fn unique_slug(&mut self, text: &str) -> String {
        let base = slugify(text);
        let base = if base.is_empty() {
            "section".to_owned()
        } else {
            base
        };
        let count = self.slugs.entry(base.clone()).or_insert(0);
        let slug = if *count == 0 {
            base.clone()
        } else {
            format!("{base}-{count}")
        };
        *count += 1;
        if slug != base {
            self.slugs.entry(slug.clone()).or_insert(1);
        }
        slug
    }

    fn stash_trusted(&mut self, html: String) -> String {
        let idx = self.trusted.len();
        self.trusted.push(html);
        format!("{TRUSTED_OPEN}{idx}{TRUSTED_CLOSE}")
    }
}

fn transform_children<'a>(
    arena: &'a Arena<'a>,
    parent: &'a AstNode<'a>,
    options: &Options<'_>,
    state: &mut AstTransformState,
) {
    let children: Vec<&'a AstNode<'a>> = parent.children().collect();
    for child in children {
        transform_node(arena, child, options, state);
    }
}

fn transform_node<'a>(
    arena: &'a Arena<'a>,
    node: &'a AstNode<'a>,
    options: &Options<'_>,
    state: &mut AstTransformState,
) {
    // Snapshot the node kind we need to act on so we don't hold a RefCell borrow
    // across recursive child mutations.
    enum Action {
        Recurse,
        Heading {
            level: u8,
        },
        Alert {
            alert_type: AlertType,
            title: Option<String>,
        },
        TaskItem {
            checked: bool,
        },
        CodeBlock {
            fenced: bool,
            info: String,
            literal: String,
        },
        Math {
            literal: String,
            display: bool,
        },
        MathBlock {
            literal: String,
        },
    }

    let action = {
        let data = node.data.borrow();
        match &data.value {
            NodeValue::Heading(h) => Action::Heading { level: h.level },
            NodeValue::Alert(a) => Action::Alert {
                alert_type: a.alert_type,
                title: a.title.clone(),
            },
            NodeValue::TaskItem(t) => Action::TaskItem {
                checked: t.symbol.is_some(),
            },
            NodeValue::CodeBlock(cb) => Action::CodeBlock {
                fenced: cb.fenced,
                info: cb.info.clone(),
                literal: cb.literal.clone(),
            },
            NodeValue::Math(m) => Action::Math {
                literal: m.literal.clone(),
                display: m.display_math,
            },
            NodeValue::MathBlock(mb) => Action::MathBlock {
                literal: mb.literal.clone(),
            },
            _ => Action::Recurse,
        }
    };

    match action {
        Action::Recurse => {
            transform_children(arena, node, options, state);
        }
        Action::Heading { level } => {
            let mut plain = String::new();
            collect_plain_text(node, &mut plain);
            let name = plain.trim().to_owned();
            let slug = state.unique_slug(&name);
            state.outline.push(FragmentHeading {
                level,
                text: name,
                id: slug.clone(),
            });

            // Transform children (e.g. inline math inside headings) first.
            transform_children(arena, node, options, state);

            // Format this heading node in isolation so its inline children stay
            // inside a valid block parent, then inject `id` and the anchor link.
            let mut rendered = String::new();
            let _ = format_html(node, options, &mut rendered);
            let open_tag = format!("<h{level}>");
            let close_tag = format!("</h{level}>");
            let inner = rendered
                .trim()
                .strip_prefix(&open_tag)
                .and_then(|s| s.strip_suffix(&close_tag))
                .unwrap_or(&rendered);

            let replacement = format!(
                "<h{level} id=\"{slug}\">{inner}<a class=\"anchor\" href=\"#{slug}\" aria-label=\"Link to this section\">#</a></h{level}>\n"
            );
            while let Some(child) = node.first_child() {
                child.detach();
            }
            node.data.borrow_mut().value = NodeValue::Raw(replacement);
        }
        Action::Alert { alert_type, title } => {
            transform_children(arena, node, options, state);

            let callout_kind = match alert_type {
                AlertType::Note => CalloutKind::Note,
                AlertType::Tip => CalloutKind::Tip,
                AlertType::Important => CalloutKind::Important,
                AlertType::Warning => CalloutKind::Warning,
                AlertType::Caution => CalloutKind::Caution,
                _ => CalloutKind::Note,
            };
            let kind_name = callout_name(callout_kind);
            let display_title = match title {
                Some(ref custom) if !custom.trim().is_empty() => escape_html(custom.trim()),
                _ => escape_html(&obsidian::default_callout_title(kind_name)),
            };
            let icon_token = state.stash_trusted(callout_icon(callout_kind));
            let open = arena.alloc(
                comrak::nodes::Ast::new(
                    NodeValue::Raw(format!(
                        "<div class=\"callout\" data-callout=\"{kind_name}\" data-callout-type=\"{kind_name}\">\n<div class=\"callout-title\">{icon_token}<span class=\"callout-title-inner\">{display_title}</span></div>\n<div class=\"callout-content\">\n"
                    )),
                    comrak::nodes::LineColumn::from((0, 0)),
                )
                .into(),
            );
            let close = arena.alloc(
                comrak::nodes::Ast::new(
                    NodeValue::Raw("</div>\n</div>\n".to_owned()),
                    comrak::nodes::LineColumn::from((0, 0)),
                )
                .into(),
            );

            node.insert_before(open);
            let kids: Vec<&'a AstNode<'a>> = node.children().collect();
            for kid in kids {
                kid.detach();
                node.insert_before(kid);
            }
            node.insert_before(close);
            node.detach();
        }
        Action::TaskItem { checked } => {
            transform_children(arena, node, options, state);

            let checkbox = if checked {
                "<input type=\"checkbox\" checked=\"\" disabled=\"\" /> ".to_owned()
            } else {
                "<input type=\"checkbox\" disabled=\"\" /> ".to_owned()
            };
            let token = state.stash_trusted(checkbox);
            let checkbox_node = arena.alloc(
                comrak::nodes::Ast::new(
                    NodeValue::Raw(token),
                    comrak::nodes::LineColumn::from((0, 0)),
                )
                .into(),
            );

            // Convert TaskItem into a plain list Item so comrak does not emit
            // a raw `<input>` that ammonia would strip; our trusted checkbox
            // placeholder is restored right after ammonia sanitization.
            node.data.borrow_mut().value = NodeValue::Item(NodeList::default());

            if let Some(first_child) = node.first_child() {
                let is_para = matches!(first_child.data.borrow().value, NodeValue::Paragraph);
                if is_para {
                    first_child.prepend(checkbox_node);
                } else {
                    node.prepend(checkbox_node);
                }
            } else {
                node.append(checkbox_node);
            }
        }
        Action::CodeBlock {
            fenced,
            info,
            literal,
        } => {
            if !fenced {
                return;
            }
            let lang = info.trim().split([' ', '\t', ',']).next().unwrap_or("");
            #[cfg(feature = "mermaid")]
            if lang.eq_ignore_ascii_case("mermaid") {
                let rendered = crate::mermaid::render_mermaid_block(&literal);
                let token = state.stash_trusted(rendered);
                node.data.borrow_mut().value = NodeValue::Raw(token);
                return;
            }
            if lang.eq_ignore_ascii_case("math") {
                if let Some(mathml) = render_math(&literal, true) {
                    let token = state
                        .stash_trusted(format!("<p class=\"math math-display\">{mathml}</p>\n"));
                    node.data.borrow_mut().value = NodeValue::Raw(token);
                    return;
                }
            }
            if let Some(highlighted) = render_highlighted_code(lang, &literal) {
                let token = state.stash_trusted(highlighted);
                node.data.borrow_mut().value = NodeValue::Raw(token);
            }
        }
        Action::Math { literal, display } => {
            let rendered = math_html(&literal, display);
            let token = state.stash_trusted(rendered);
            node.data.borrow_mut().value = NodeValue::Raw(token);
        }
        Action::MathBlock { literal } => {
            let rendered = format!("<p>{}</p>\n", math_html(&literal, true));
            let token = state.stash_trusted(rendered);
            node.data.borrow_mut().value = NodeValue::Raw(token);
        }
    }
}

fn collect_plain_text<'a>(node: &'a AstNode<'a>, out: &mut String) {
    match &node.data.borrow().value {
        NodeValue::Text(t) => out.push_str(t),
        NodeValue::Code(c) => out.push_str(&c.literal),
        NodeValue::Math(m) => out.push_str(&m.literal),
        NodeValue::SoftBreak | NodeValue::LineBreak => out.push(' '),
        _ => {}
    }
    for child in node.children() {
        collect_plain_text(child, out);
    }
}

/// Custom relative-URL callback wired directly into [`url_policy::classify_url`].
struct MarkDevUrlPolicy;

impl UrlRelativeEvaluate<'static> for MarkDevUrlPolicy {
    fn evaluate<'url>(&self, url: &'url str) -> Option<Cow<'url, str>> {
        match url_policy::classify_url(url) {
            UrlPolicyClass::Disallowed
            | UrlPolicyClass::InternalWiki
            | UrlPolicyClass::InternalFootnote => None,
            _ => Some(Cow::Borrowed(url)),
        }
    }
}

/// Builds the `ammonia` HTML5 allowlist sanitizer for GitHub READMEs and
/// `strict_gfm` output.
///
/// Blocks all 9 GFM §6.11 disallowed tags (`title`, `textarea`, `style`,
/// `xmp`, `iframe`, `noembed`, `noframes`, `script`, `plaintext`), all `on*`
/// event handlers, all inline `style` attributes, and any URL rejected by
/// [`url_policy::classify_url`].
fn build_sanitizer() -> AmmoniaBuilder<'static> {
    let tags: HashSet<&'static str> = [
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "p",
        "div",
        "span",
        "br",
        "hr",
        "blockquote",
        "pre",
        "code",
        "kbd",
        "samp",
        "var",
        "sub",
        "sup",
        "small",
        "mark",
        "abbr",
        "cite",
        "dfn",
        "q",
        "time",
        "wbr",
        "bdo",
        "bdi",
        "ruby",
        "rt",
        "rp",
        "ins",
        "del",
        "s",
        "strike",
        "strong",
        "b",
        "em",
        "i",
        "u",
        "tt",
        "center",
        "picture",
        "ul",
        "ol",
        "li",
        "dl",
        "dt",
        "dd",
        "table",
        "thead",
        "tbody",
        "tfoot",
        "tr",
        "th",
        "td",
        "caption",
        "colgroup",
        "col",
        "a",
        "img",
        "figure",
        "figcaption",
        "details",
        "summary",
        "section",
    ]
    .into_iter()
    .collect();

    let clean_content: HashSet<&'static str> = [
        "title",
        "textarea",
        "style",
        "xmp",
        "iframe",
        "noembed",
        "noframes",
        "script",
        "plaintext",
        "svg",
        "math",
    ]
    .into_iter()
    .collect();

    let generic_attrs: HashSet<&'static str> =
        ["title", "dir", "lang", "align"].into_iter().collect();

    let mut tag_attrs: HashMap<&'static str, HashSet<&'static str>> = HashMap::new();
    for heading in ["h1", "h2", "h3", "h4", "h5", "h6"] {
        tag_attrs.insert(heading, ["id"].into_iter().collect());
    }
    tag_attrs.insert(
        "a",
        ["href", "id", "class", "aria-label"].into_iter().collect(),
    );
    tag_attrs.insert(
        "img",
        ["src", "alt", "width", "height", "loading", "referrerpolicy"]
            .into_iter()
            .collect(),
    );
    tag_attrs.insert("ol", ["start", "type", "reversed"].into_iter().collect());
    tag_attrs.insert("li", ["value", "id"].into_iter().collect());
    tag_attrs.insert(
        "th",
        ["colspan", "rowspan", "headers", "scope"]
            .into_iter()
            .collect(),
    );
    tag_attrs.insert(
        "td",
        ["colspan", "rowspan", "headers"].into_iter().collect(),
    );
    tag_attrs.insert("col", ["span"].into_iter().collect());
    tag_attrs.insert("colgroup", ["span"].into_iter().collect());
    tag_attrs.insert("details", ["open"].into_iter().collect());
    tag_attrs.insert("code", ["class"].into_iter().collect());
    tag_attrs.insert("pre", ["class"].into_iter().collect());
    tag_attrs.insert("span", ["class"].into_iter().collect());
    tag_attrs.insert(
        "div",
        ["class", "data-callout", "data-callout-type"]
            .into_iter()
            .collect(),
    );
    tag_attrs.insert("sup", ["class"].into_iter().collect());
    tag_attrs.insert("section", ["class"].into_iter().collect());

    let url_schemes: HashSet<&'static str> = ["http", "https", "mailto", "tel", "file"]
        .into_iter()
        .collect();

    let mut builder = AmmoniaBuilder::empty();
    builder
        .tags(tags)
        .clean_content_tags(clean_content)
        .generic_attributes(generic_attrs)
        .tag_attributes(tag_attrs)
        .url_schemes(url_schemes)
        .url_relative(UrlRelative::Custom(Box::new(MarkDevUrlPolicy)))
        .link_rel(None)
        .attribute_filter(|element, attribute, value| {
            // Enforce canonical MarkDev URL scheme policy on every URL attribute
            // (including absolute `file://` URLs with remote SMB/UNC authorities
            // and oversized URLs that `url_schemes` alone would admit).
            if matches!(attribute, "href" | "src") {
                return match url_policy::classify_url(value) {
                    UrlPolicyClass::Disallowed
                    | UrlPolicyClass::InternalWiki
                    | UrlPolicyClass::InternalFootnote => None,
                    _ => Some(Cow::Borrowed(value)),
                };
            }

            // Constrain `class` values to safe MarkDev / GFM classes.
            if attribute == "class" {
                let allowed = match element {
                    "a" => matches!(value, "anchor" | "footnote-ref" | "footnote-backref"),
                    "code" | "pre" => value.starts_with("language-"),
                    "span" => value.starts_with("hl-") || value == "callout-title-inner",
                    "div" => matches!(value, "callout" | "callout-title" | "callout-content"),
                    "sup" => value == "footnote-ref",
                    "section" => value == "footnotes",
                    _ => false,
                };
                return allowed.then_some(Cow::Borrowed(value));
            }

            // Constrain `align` to standard HTML alignment keywords.
            if attribute == "align" {
                let lower = value.to_ascii_lowercase();
                return matches!(lower.as_str(), "left" | "center" | "right" | "justify")
                    .then(|| Cow::Owned(lower));
            }

            Some(Cow::Borrowed(value))
        });

    builder
}

/// Post-processes canonical `html5ever`-serialized `<img>` elements to enforce:
/// - `remote_media: false` withholding (`src="#" data-withheld-src="..."`)
/// - `referrerpolicy="no-referrer"` on allowed remote images
/// - `FileAccess::Vault`-confined local image embedding (`data:image/...;base64,...`)
fn postprocess_images(
    html: &str,
    asset_base: Option<&Path>,
    context: &mut ExportContext,
) -> String {
    if !html.contains("<img") {
        return html.to_owned();
    }

    let mut out = String::with_capacity(html.len() + 64);
    let mut rest = html;
    while let Some(idx) = rest.find("<img") {
        // Ensure `<img` is actually the `<img>` tag (followed by whitespace, `/`, or `>`).
        let after_name = rest.as_bytes().get(idx + 4).copied();
        if !matches!(after_name, Some(b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'>')) {
            out.push_str(&rest[..idx + 4]);
            rest = &rest[idx + 4..];
            continue;
        }
        out.push_str(&rest[..idx]);
        let tag_rest = &rest[idx..];
        let Some(end) = find_tag_end(tag_rest) else {
            out.push_str(tag_rest);
            return out;
        };
        let tag = &tag_rest[..=end];
        out.push_str(&rewrite_img_tag(tag, asset_base, context));
        rest = &tag_rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Finds the closing `>` of a canonical `html5ever` start tag, respecting
/// double-quoted attribute values.
fn find_tag_end(tag: &str) -> Option<usize> {
    let mut in_quotes = false;
    for (i, b) in tag.bytes().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b'>' if !in_quotes => return Some(i),
            _ => {}
        }
    }
    None
}

fn rewrite_img_tag(tag: &str, asset_base: Option<&Path>, context: &mut ExportContext) -> String {
    // Parse attributes from canonical html5ever `<img attr="val" ...>`
    let inner = tag
        .strip_prefix("<img")
        .unwrap_or("")
        .trim_end_matches('>')
        .trim_end_matches('/')
        .trim();

    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut cursor = inner;
    while !cursor.is_empty() {
        let name_end = cursor
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(cursor.len());
        let name = cursor[..name_end].to_ascii_lowercase();
        cursor = &cursor[name_end..];
        let value = if let Some(after_eq) = cursor.strip_prefix('=') {
            if let Some(after_q) = after_eq.strip_prefix('"') {
                if let Some(close_q) = after_q.find('"') {
                    let val = unescape_attr(&after_q[..close_q]);
                    cursor = &after_q[close_q + 1..];
                    val
                } else {
                    break;
                }
            } else {
                let end = cursor
                    .find(|c: char| c.is_whitespace())
                    .unwrap_or(cursor.len());
                let val = unescape_attr(&after_eq[..end.saturating_sub(1)]);
                cursor = &cursor[end..];
                val
            }
        } else {
            String::new()
        };
        if !name.is_empty() {
            attrs.push((name, value));
        }
        cursor = cursor.trim_start();
    }

    let mut withheld_src: Option<String> = None;
    let mut add_no_referrer = false;

    for (name, val) in &mut attrs {
        if name != "src" {
            continue;
        }
        let original = val.clone();
        match url_policy::classify_url(&original) {
            UrlPolicyClass::ExternalHttp | UrlPolicyClass::ProtocolRelative => {
                if context.remote_media {
                    add_no_referrer = true;
                } else {
                    *val = "#".to_owned();
                    withheld_src = Some(original);
                }
            }
            UrlPolicyClass::DocumentPath | UrlPolicyClass::FileUrl => {
                if let Some(base) = asset_base {
                    if context.access != FileAccess::None {
                        let found = local_image_path(&original, base)
                            .filter(|path| path.is_file())
                            .and_then(|path| context.admit(&path))
                            .or_else(|| {
                                let decoded = percent_decode(&original)?;
                                let lower = decoded.to_ascii_lowercase();
                                (!lower.starts_with("file:") && !decoded.starts_with('/'))
                                    .then(|| context.resolve(base, &decoded))
                                    .flatten()
                            });
                        if let Some(path) = found {
                            if let Some(data_uri) = context.images.embed(&path) {
                                *val = data_uri;
                            }
                        }
                    }
                }
            }
            UrlPolicyClass::Fragment => {}
            UrlPolicyClass::ExternalAction
            | UrlPolicyClass::InternalWiki
            | UrlPolicyClass::InternalFootnote
            | UrlPolicyClass::Disallowed => {
                if is_remote(&original) && !context.remote_media {
                    withheld_src = Some(original);
                }
                *val = "#".to_owned();
            }
        }
    }

    let has_loading = attrs.iter().any(|(k, _)| k == "loading");
    let has_referrer = attrs.iter().any(|(k, _)| k == "referrerpolicy");

    let mut rebuilt = String::with_capacity(tag.len() + 64);
    rebuilt.push_str("<img");
    for (name, val) in &attrs {
        rebuilt.push(' ');
        rebuilt.push_str(name);
        rebuilt.push_str("=\"");
        rebuilt.push_str(&escape_html(val));
        rebuilt.push('"');
        if name == "src" {
            if let Some(ref orig) = withheld_src {
                rebuilt.push_str(" data-withheld-src=\"");
                rebuilt.push_str(&escape_html(orig));
                rebuilt.push('"');
            }
        }
    }
    if !has_loading {
        rebuilt.push_str(" loading=\"lazy\"");
    }
    if add_no_referrer && !has_referrer {
        rebuilt.push_str(" referrerpolicy=\"no-referrer\"");
    }
    rebuilt.push_str(" />");
    rebuilt
}

fn unescape_attr(value: &str) -> String {
    if !value.contains('&') {
        return value.to_owned();
    }
    value
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn restore_trusted(html: &str, trusted: &[String]) -> Result<String, HTMLExportError> {
    if trusted.is_empty() || !html.contains(TRUSTED_OPEN) {
        return Ok(html.to_owned());
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find(TRUSTED_OPEN) {
        out.push_str(&rest[..open]);
        let after = &rest[open + TRUSTED_OPEN.len_utf8()..];
        let Some(close) = after.find(TRUSTED_CLOSE) else {
            out.push_str(after);
            rest = "";
            break;
        };
        if let Ok(idx) = after[..close].parse::<usize>() {
            if let Some(snippet) = trusted.get(idx) {
                if out.len().saturating_add(snippet.len()) > MAX_OUTPUT_BYTES {
                    return Err(HTMLExportError::OutputTooLarge {
                        actual: out.len().saturating_add(snippet.len()),
                        maximum: MAX_OUTPUT_BYTES,
                    });
                }
                out.push_str(snippet);
            }
        }
        rest = &after[close + TRUSTED_CLOSE.len_utf8()..];
    }
    if out.len().saturating_add(rest.len()) > MAX_OUTPUT_BYTES {
        return Err(HTMLExportError::OutputTooLarge {
            actual: out.len().saturating_add(rest.len()),
            maximum: MAX_OUTPUT_BYTES,
        });
    }
    out.push_str(rest);
    Ok(out)
}
