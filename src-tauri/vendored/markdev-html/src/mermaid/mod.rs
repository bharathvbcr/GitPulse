//! Pure-Rust Mermaid-to-SVG rendering pipeline.
//!
//! Supports all six diagram types — flowchart, sequence, class, state, ER, and
//! Gantt — with zero client JavaScript. Every generated SVG passes through
//! [`sanitizer::sanitize_svg`] before being embedded inside
//! `<figure class="mermaid-diagram">` alongside a `<details class="mermaid-source">`
//! disclosure holding the escaped Mermaid source.
//!
//! Parse errors, unsupported directives (such as remote themes or `click`
//! JavaScript callbacks), budget overflows, or sanitizer rejections degrade
//! cleanly to a styled fallback notice above the original
//! `<pre><code class="language-mermaid">` block.

pub mod class_diagram;
pub mod er;
pub mod flowchart;
pub mod gantt;
pub mod sanitizer;
pub mod sequence;
pub mod state;
pub mod svg;

use std::fmt;

// Crate-private on purpose. cbindgen emits every `pub const` in this crate
// into markdev.h as `MD<NAME>`, and these names were already taken:
// `svg::MAX_SVG_BYTES` (the 1 MB vector limit Swift reads) and
// `vault::graph::MAX_NODES`. Exported, the diagram limits replaced them in
// the header and the app's SVG cap silently fell to 256 KB.

/// Maximum raw Mermaid source bytes accepted for a single diagram.
pub(crate) const MAX_INPUT_BYTES: usize = 64 * 1024;
/// Maximum nodes / participants / entities / classes / tasks in one diagram.
pub(crate) const MAX_NODES: usize = 128;
/// Maximum edges / messages / transitions / relationships in one diagram.
pub(crate) const MAX_EDGES: usize = 256;
/// Maximum bytes of sanitized SVG output per diagram.
pub(crate) const MAX_SVG_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagramKind {
    Flowchart,
    Sequence,
    Class,
    State,
    Er,
    Gantt,
}

impl DiagramKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flowchart => "flowchart",
            Self::Sequence => "sequence",
            Self::Class => "class",
            Self::State => "state",
            Self::Er => "er",
            Self::Gantt => "gantt",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MermaidError {
    InputTooLarge { actual: usize, maximum: usize },
    UnsupportedDirective(String),
    UnsupportedDiagram(String),
    Parse(String),
    BudgetExceeded(String),
    SanitizationRejected,
}

impl fmt::Display for MermaidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge { actual, maximum } => {
                write!(
                    f,
                    "diagram source is {actual} bytes (maximum {maximum} bytes)"
                )
            }
            Self::UnsupportedDirective(msg) => write!(f, "unsupported directive: {msg}"),
            Self::UnsupportedDiagram(msg) => write!(f, "unsupported diagram type: {msg}"),
            Self::Parse(msg) => write!(f, "syntax error: {msg}"),
            Self::BudgetExceeded(msg) => write!(f, "diagram exceeds size limit: {msg}"),
            Self::SanitizationRejected => {
                write!(f, "rendered SVG failed security allowlist check")
            }
        }
    }
}

/// Renders a Mermaid fenced code block to complete, sanitized HTML:
/// either `<figure class="mermaid-diagram">...` on success, or a styled
/// fallback notice above `<pre><code class="language-mermaid">...` on error.
///
/// A diagram type this renderer does not draw at all (`pie`, `mindmap`,
/// `gitGraph`, …) is not an error in the note: it stays the labelled code
/// block every Mermaid fence exported as before diagrams were drawn, rather
/// than gaining a warning banner the author can do nothing about.
pub fn render_mermaid_block(source: &str) -> String {
    let escaped_source = svg::escape_xml(source.trim_end_matches('\n'));
    match render_mermaid_svg(source) {
        Err(MermaidError::UnsupportedDiagram(_)) => {
            format!("<pre><code class=\"language-mermaid\">{escaped_source}</code></pre>\n")
        }
        Ok((kind, sanitized_svg)) => {
            format!(
                "<figure class=\"mermaid-diagram\" data-mermaid-kind=\"{}\">\n\
                 <div class=\"mermaid-canvas\">{sanitized_svg}</div>\n\
                 <details class=\"mermaid-source\">\n\
                 <summary>View Mermaid source</summary>\n\
                 <pre><code class=\"language-mermaid\">{escaped_source}</code></pre>\n\
                 </details>\n\
                 </figure>\n",
                kind.as_str()
            )
        }
        Err(err) => {
            let reason = svg::escape_xml(&err.to_string());
            format!(
                "<div class=\"mermaid-fallback\" role=\"note\">\n\
                 <p class=\"mermaid-error\"><strong>Mermaid diagram could not be rendered:</strong> {reason}</p>\n\
                 <pre><code class=\"language-mermaid\">{escaped_source}</code></pre>\n\
                 </div>\n"
            )
        }
    }
}

/// Parses, lays out, and allowlist-sanitizes a Mermaid diagram into inline SVG.
pub fn render_mermaid_svg(source: &str) -> Result<(DiagramKind, String), MermaidError> {
    if source.len() > MAX_INPUT_BYTES {
        return Err(MermaidError::InputTooLarge {
            actual: source.len(),
            maximum: MAX_INPUT_BYTES,
        });
    }

    reject_disallowed_directives(source)?;

    let first_line = source
        .lines()
        .map(|l| l.split("%%").next().unwrap_or(l).trim())
        .find(|l| !l.is_empty())
        .ok_or_else(|| MermaidError::Parse("empty Mermaid diagram".into()))?;

    let first_word = first_line
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches(';');

    let (kind, raw_svg) = if first_word.eq_ignore_ascii_case("flowchart")
        || first_word.eq_ignore_ascii_case("graph")
    {
        (DiagramKind::Flowchart, flowchart::render(source)?)
    } else if first_word.eq_ignore_ascii_case("sequenceDiagram") {
        (DiagramKind::Sequence, sequence::render(source)?)
    } else if first_word.eq_ignore_ascii_case("classDiagram")
        || first_word.eq_ignore_ascii_case("classDiagram-v2")
    {
        (DiagramKind::Class, class_diagram::render(source)?)
    } else if first_word.eq_ignore_ascii_case("stateDiagram")
        || first_word.eq_ignore_ascii_case("stateDiagram-v2")
    {
        (DiagramKind::State, state::render(source)?)
    } else if first_word.eq_ignore_ascii_case("erDiagram") {
        (DiagramKind::Er, er::render(source)?)
    } else if first_word.eq_ignore_ascii_case("gantt") {
        (DiagramKind::Gantt, gantt::render(source)?)
    } else {
        return Err(MermaidError::UnsupportedDiagram(format!(
            "`{first_word}` (supported: flowchart, sequenceDiagram, classDiagram, stateDiagram, erDiagram, gantt)"
        )));
    };

    let sanitized = sanitizer::sanitize_svg(&raw_svg, MAX_SVG_BYTES)
        .ok_or(MermaidError::SanitizationRejected)?;
    Ok((kind, sanitized))
}

/// Rejects out-of-scope Mermaid directives that load remote themes, external
/// icons, or bind JavaScript `click` callbacks.
fn reject_disallowed_directives(source: &str) -> Result<(), MermaidError> {
    for raw_line in source.lines() {
        let trimmed = raw_line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("%%{")
            && (lower.contains("http://")
                || lower.contains("https://")
                || lower.contains("url(")
                || lower.contains("themeurl")
                || lower.contains("javascript:")
                || lower.contains("icon"))
        {
            return Err(MermaidError::UnsupportedDirective(
                "remote themes, external icons, and active init directives are not permitted"
                    .into(),
            ));
        }
        let code = trimmed.split("%%").next().unwrap_or(trimmed).trim();
        let code_lower = code.to_ascii_lowercase();
        if code_lower.starts_with("click ") {
            return Err(MermaidError::UnsupportedDirective(
                "`click` callbacks and links are not permitted in static SVG export".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_all_six_diagram_types_to_sanitized_svg() {
        let cases: &[(&str, DiagramKind)] = &[
            (
                "flowchart TD\n  A[Start] --> B{Valid?}\n  B -->|Yes| C([Export])\n  B -->|No| D[Fallback]",
                DiagramKind::Flowchart,
            ),
            (
                "sequenceDiagram\n  participant Author\n  participant markdev-html\n  participant Sanitizer\n  Author->>markdev-html: Parse Mermaid\n  markdev-html->>Sanitizer: Validate SVG\n  Sanitizer-->>Author: Embed Static Output",
                DiagramKind::Sequence,
            ),
            (
                "classDiagram\n  class Renderer {\n    +render(src)\n    -sanitize(svg)\n  }\n  class MermaidEngine\n  Renderer <|-- MermaidEngine : implements",
                DiagramKind::Class,
            ),
            (
                "stateDiagram-v2\n  [*] --> Parsing\n  Parsing --> Sanitized : ok\n  Parsing --> Fallback : error\n  Sanitized --> [*]",
                DiagramKind::State,
            ),
            (
                "erDiagram\n  Document ||--o{ Diagram : contains\n  Document {\n    string id PK\n    string title\n  }\n  Diagram {\n    string id PK\n    string mermaid_src\n  }",
                DiagramKind::Er,
            ),
            (
                "gantt\n  title Release Plan\n  dateFormat YYYY-MM-DD\n  section Core\n  Parser :done, p1, 2026-01-01, 5d\n  Sanitizer :active, s1, after p1, 3d",
                DiagramKind::Gantt,
            ),
        ];

        for (src, expected_kind) in cases {
            let (kind, svg) =
                render_mermaid_svg(src).unwrap_or_else(|e| panic!("{expected_kind:?}: {e}"));
            assert_eq!(kind, *expected_kind);
            assert!(svg.starts_with("<svg "));
            assert!(svg.ends_with("</svg>"));
            assert!(!svg.to_ascii_lowercase().contains("<script"));
            assert!(!svg.to_ascii_lowercase().contains("foreignobject"));
            assert!(!svg.to_ascii_lowercase().contains("onload"));

            let html = render_mermaid_block(src);
            assert!(html.contains("<figure class=\"mermaid-diagram\""));
            assert!(html.contains("<details class=\"mermaid-source\">"));
            assert!(html.contains("<code class=\"language-mermaid\">"));
        }
    }

    #[test]
    fn adversarial_labels_are_escaped_and_inert() {
        let src = r#"flowchart LR
  A["<script>alert(1)</script>"] --> B["<img src=x onerror=alert(1)>"]"#;
        let (_kind, svg) = render_mermaid_svg(src).expect("labels should be escaped safely");
        assert!(!svg.contains("<script>"));
        assert!(!svg.contains("<img "));
        assert!(svg.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    }

    #[test]
    fn rejects_click_callbacks_and_remote_theme_directives() {
        let click_src = "flowchart TD\n  A --> B\n  click A \"javascript:alert(1)\"";
        assert!(matches!(
            render_mermaid_svg(click_src),
            Err(MermaidError::UnsupportedDirective(_))
        ));
        let html = render_mermaid_block(click_src);
        assert!(html.contains("class=\"mermaid-fallback\""));
        assert!(html.contains("<pre><code class=\"language-mermaid\">"));

        let remote_theme =
            "%%{init: {'themeURL': 'https://evil.example/theme.css'}}%%\nflowchart TD\n  A --> B";
        assert!(matches!(
            render_mermaid_svg(remote_theme),
            Err(MermaidError::UnsupportedDirective(_))
        ));
    }

    #[test]
    fn enforces_node_and_input_budgets() {
        let mut huge_graph = String::from("flowchart TD\n");
        for i in 0..=MAX_NODES + 5 {
            huge_graph.push_str(&format!("  N{i}[Node {i}]\n"));
        }
        assert!(matches!(
            render_mermaid_svg(&huge_graph),
            Err(MermaidError::BudgetExceeded(_))
        ));
        let html = render_mermaid_block(&huge_graph);
        assert!(html.contains("class=\"mermaid-fallback\""));
    }

    #[test]
    fn diagram_types_it_does_not_draw_stay_plain_code_blocks() {
        for src in [
            "pie\n  \"A\" : 50",
            "mindmap\n  root((Notes))",
            "gitGraph\n  commit",
        ] {
            assert!(matches!(
                render_mermaid_svg(src),
                Err(MermaidError::UnsupportedDiagram(_))
            ));
            let html = render_mermaid_block(src);
            assert!(!html.contains("mermaid-fallback"), "{src}: {html}");
            assert!(!html.contains("mermaid-error"), "{src}: {html}");
            assert!(
                html.starts_with("<pre><code class=\"language-mermaid\">"),
                "{src}: {html}"
            );
        }
        // Escaped like any other code block: the source is shown, never run.
        let html = render_mermaid_block("pie\n  \"<b>A</b>\" : 50");
        assert!(html.contains("&lt;b&gt;"), "{html}");
        assert!(!html.contains("<b>"), "{html}");
    }

    #[test]
    fn malformed_syntax_falls_back_gracefully() {
        for bad in [
            "sequenceDiagram\n  Alice -> Bob\n  loop Forever\n    Alice->>Bob: hi",
            "gantt\n  section Broken\n  TaskWithNoColon",
            "flowchart TD\n  A[Unclosed",
        ] {
            let html = render_mermaid_block(bad);
            assert!(html.contains("class=\"mermaid-fallback\""), "{bad}: {html}");
            assert!(html.contains("class=\"mermaid-error\""), "{bad}: {html}");
            assert!(
                html.contains("<pre><code class=\"language-mermaid\">"),
                "{bad}: {html}"
            );
        }
    }
}
