// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Typeset math in a rendered note, when the reader turned it on.
//!
//! MarkDev's renderer is built without its `mathml` feature, which has no
//! runtime switch, so it writes every formula as its LaTeX source. This pass
//! runs over the finished HTML and replaces those pieces, and nothing else.
//! Author text cannot forge one: the renderer escapes raw HTML, so an author's
//! `<` never reaches the page as a `<`.
//!
//! The limits, the spacing bound and the MathML allowlist reproduce
//! `vendored/markdev-html/src/lib.rs` (MarkDev, same MIT OR Apache-2.0
//! licence); `the_allowlist_is_the_vendored_one` holds the list to it. The
//! limits on formulas, commands, macros, output and summed negative space, and
//! what `style` and `class` may hold, are this module's own. A
//! repository's Markdown is untrusted, and the typesetter recurses once for a
//! command that takes the next one as its argument (`\sqrt\sqrt…`): measured
//! in a debug build, 125 of them end a 2 MiB stack. A stack overflow ends the
//! app, not the formula, so the count is capped and the pass has its own stack.

use pulldown_latex::config::DisplayMode;
use pulldown_latex::event::{Content, Dimension, DimensionUnit, EnvironmentFlow, Event, Visual};
use pulldown_latex::{push_mathml, Parser, RenderConfig, Storage};

/// Most formulas typeset in one document; later ones keep their source.
const MAX_FORMULAS: usize = 500;
/// Most MathML one document may gain; a formula past it keeps its source.
const MAX_MATHML_BYTES: usize = 4 * 1024 * 1024;
/// Most commands (and comments) in one formula. Each can cost the typesetter
/// one level of recursion, about 17 KiB of stack in a debug build.
const MAX_MATH_COMMANDS: usize = 1000;
/// The stack that holds [`MAX_MATH_COMMANDS`] levels, with as much again to spare.
const TYPESET_STACK_BYTES: usize = 40 * 1024 * 1024;
/// Commands that define others. A definition can turn a short formula into any
/// number of commands, which the count above would not see.
const DEFINING_COMMANDS: [&str; 6] = [
    "\\def",
    "\\let",
    "\\futurelet",
    "\\newcommand",
    "\\renewcommand",
    "\\providecommand",
];
/// What is followed by a whole number: `\char`, and the column counts of
/// `alignat`, `alignedat` and their starred forms.
const NUMBER_READERS: [&str; 3] = ["\\char", "at}", "at*}"];
/// Largest formula typeset; longer ones stay as source.
const MAX_MATH_BYTES: usize = 16 * 1024;
/// Deepest `{…}` nesting typeset, so a hostile formula cannot recurse deep.
const MAX_MATH_NESTING: usize = 48;
/// Most space one LaTeX spacing command may add or take away, in em.
///
/// pulldown-latex writes the author's `\hspace`, `\kern` and `\\[…]` amounts
/// straight into the page, so `\hspace{-1000em}` could lay a formula over text
/// the reader trusts. `\qquad` is 2em and `\hspace{2cm}` under 6em. It also bounds
/// a `\genfrac` bar, and the negative space of a whole formula: a chain of
/// commands, each inside the bound, would reach as far as one outside it.
const MAX_MATH_SPACE_EM: f32 = 8.0;

/// One way the renderer writes a formula it did not typeset.
struct Shape {
    open: &'static str,
    close: &'static str,
    display: bool,
    typeset_open: &'static str,
    typeset_close: &'static str,
}

const SHAPES: [Shape; 3] = [
    Shape {
        open: "<span class=\"math math-inline math-source\">",
        close: "</span>",
        display: false,
        typeset_open: "<span class=\"math math-inline\">",
        typeset_close: "</span>",
    },
    Shape {
        open: "<span class=\"math math-display math-source\">",
        close: "</span>",
        display: true,
        typeset_open: "<span class=\"math math-display\">",
        typeset_close: "</span>",
    },
    Shape {
        open: "<pre><code class=\"language-math\">",
        close: "</code></pre>",
        display: true,
        typeset_open: "<p class=\"math math-display\">",
        typeset_close: "</p>",
    },
];

/// `html`, a render of [`super::render`] or [`super::render_github`], with its
/// formulas as MathML. One that does not typeset stays exactly as it was.
pub(super) fn typeset(html: &str) -> String {
    if next_formula(html).is_none() {
        return html.to_owned();
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("markdown-math".into())
            .stack_size(TYPESET_STACK_BYTES)
            .spawn_scoped(scope, || typeset_formulas(html))
            .ok()
            .and_then(|pass| pass.join().ok())
    })
    // Without a thread to run on, the note keeps its formulas' source.
    .unwrap_or_else(|| html.to_owned())
}

fn typeset_formulas(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    let mut formulas = 0usize;
    let mut added = 0usize;
    while formulas < MAX_FORMULAS {
        let Some((at, shape)) = next_formula(rest) else {
            break;
        };
        let body = &rest[at + shape.open.len()..];
        // The source inside is escaped text, so the first closing tag is its own.
        let Some(end) = body.find(shape.close) else {
            break;
        };
        formulas += 1;
        let after = at + shape.open.len() + end + shape.close.len();
        out.push_str(&rest[..at]);
        match render_math(&unescape(&body[..end]), shape.display) {
            Some(mathml) if added + mathml.len() <= MAX_MATHML_BYTES => {
                added += mathml.len();
                out.push_str(shape.typeset_open);
                out.push_str(&mathml);
                out.push_str(shape.typeset_close);
            }
            _ => out.push_str(&rest[at..after]),
        }
        rest = &rest[after..];
    }
    out.push_str(rest);
    out
}

/// The first formula in `html`. Every shape starts with `<span class="math` or
/// `<pre>`, so one walk over the tags finds whichever comes first.
fn next_formula(html: &str) -> Option<(usize, &'static Shape)> {
    html.match_indices('<').find_map(|(at, _)| {
        SHAPES
            .iter()
            .find(|shape| html[at..].starts_with(shape.open))
            .map(|shape| (at, shape))
    })
}

/// The text behind the renderer's escapes, each read once: `&amp;lt;` is the
/// author's `&lt;`, not a `<`.
fn unescape(text: &str) -> String {
    const ENTITIES: [(&str, char); 5] = [
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
        ("&#39;", '\''),
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        match ENTITIES.iter().find(|(name, _)| tail.starts_with(name)) {
            Some((name, character)) => {
                out.push(*character);
                rest = &tail[name.len()..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A formula as browser-native MathML, or `None` when it is not something the
/// typesetter fully understands or is over a limit.
fn render_math(latex: &str, display: bool) -> Option<String> {
    if latex.trim().is_empty() || latex.len() > MAX_MATH_BYTES || too_involved(latex) {
        return None;
    }
    // A typesetting bug must cost one formula, not the note.
    let rendered = std::panic::catch_unwind(|| {
        let storage = Storage::new();
        let mut events = Vec::new();
        let mut pulled_back = 0.0;
        for event in Parser::new(latex, &storage) {
            let mut event = event.ok()?;
            if reads_past_its_argument(latex, &event) || holds_markup(&event) {
                return None;
            }
            bound_spacing(&mut event);
            pulled_back += negative_space(&event);
            if pulled_back > MAX_MATH_SPACE_EM {
                return None;
            }
            events.push(Ok::<_, std::fmt::Error>(event));
        }
        let config = RenderConfig {
            display_mode: if display {
                DisplayMode::Block
            } else {
                DisplayMode::Inline
            },
            // The library writes annotations unescaped; never ask for one.
            annotation: None,
            ..RenderConfig::default()
        };
        let mut out = String::new();
        push_mathml(&mut out, events.into_iter(), config).ok()?;
        // `\not` on more than one symbol is only a class for a stylesheet to
        // strike through. Without one the formula would say the opposite.
        (!out.contains("\"mop-negated\"")).then_some(out)
    })
    .ok()
    .flatten()?;
    sanitize_mathml(&rendered)
}

/// Whether `event` is a function name with markup in it. pulldown-latex 0.8
/// escapes `\text` but writes the name in `\operatorname{…}` as it stands, so
/// `\operatorname{<mi style="position:fixed">…}` would be an element of the
/// author's own, and one the allowlist knows.
fn holds_markup(event: &Event<'_>) -> bool {
    matches!(event, Event::Content(Content::Function(name)) if name.contains(['<', '>', '&']))
}

/// Whether `event` is text whose command was not given braces. TeX then takes
/// one character; pulldown-latex 0.8 takes the rest of the formula and reads it
/// again after, so `\text ab` would show `ab b`, and a chain of them grows with
/// the square of its length.
fn reads_past_its_argument(latex: &str, event: &Event<'_>) -> bool {
    let Event::Content(Content::Text(text) | Content::Function(text)) = event else {
        return false;
    };
    // Text the library supplies itself (`~`) is not part of `latex`.
    let Some(at) = (text.as_ptr() as usize).checked_sub(latex.as_ptr() as usize) else {
        return false;
    };
    if text.is_empty() || at >= latex.len() {
        return false;
    }
    let bytes = latex.as_bytes();
    match at.checked_sub(1).map(|before| bytes[before]) {
        // The command's own name, as for `\sin`.
        Some(b'\\') => false,
        Some(b'{') => bytes.get(at + text.len()) != Some(&b'}'),
        _ => true,
    }
}

/// Whether `latex` defines commands, or has more of them or deeper groups than
/// the typesetter's recursion is given room for, or is one it would panic on.
fn too_involved(latex: &str) -> bool {
    if DEFINING_COMMANDS.iter().any(|name| latex.contains(name)) {
        return true;
    }
    // pulldown-latex 0.8 slices at byte 1 where it reads a whole number, so a
    // character past ASCII there panics. The panic would be caught, but not
    // before the app's panic hook had recorded a crash that did not happen.
    if !latex.is_ascii() && NUMBER_READERS.iter().any(|name| latex.contains(name)) {
        return true;
    }
    let (mut depth, mut commands) = (0usize, 0usize);
    latex.bytes().any(|byte| {
        match byte {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b'\\' | b'%' => commands += 1,
            _ => {}
        }
        depth > MAX_MATH_NESTING || commands > MAX_MATH_COMMANDS
    })
}

/// Bounds the author-chosen dimensions in one LaTeX event to
/// [`MAX_MATH_SPACE_EM`]; every other event is left as written.
fn bound_spacing(event: &mut Event<'_>) {
    match event {
        Event::Space {
            width,
            height,
            depth,
        } => {
            for dimension in [width, height, depth] {
                bound_dimension(dimension);
            }
        }
        Event::EnvironmentFlow(EnvironmentFlow::NewLine { spacing, .. }) => {
            bound_dimension(spacing);
        }
        Event::Visual(Visual::Fraction(thickness)) => bound_dimension(thickness),
        _ => {}
    }
}

/// How far `event` pulls what follows it back over what is before it, in em.
fn negative_space(event: &Event<'_>) -> f32 {
    match event {
        Event::Space {
            width: Some(width), ..
        } => (-in_em(*width)).max(0.0),
        _ => 0.0,
    }
}

fn in_em(given: Dimension) -> f32 {
    // TeX's own ratios at a 10pt em (the TeXbook, p. 57): 1em = 10pt = 18mu.
    // `ex` depends on the font; 0.431 is Computer Modern's.
    let em_per_unit = match given.unit {
        DimensionUnit::Em => 1.0,
        DimensionUnit::Mu => 1.0 / 18.0,
        DimensionUnit::Ex => 0.431,
        DimensionUnit::Pt => 0.1,
        DimensionUnit::Pc => 1.2,
        DimensionUnit::In => 7.227,
        DimensionUnit::Bp => 0.100_375,
        DimensionUnit::Cm => 2.845_276,
        DimensionUnit::Mm => 0.284_528,
        DimensionUnit::Dd => 0.107,
        DimensionUnit::Cc => 1.284,
        DimensionUnit::Sp => 0.1 / 65_536.0,
    };
    given.value * em_per_unit
}

fn bound_dimension(dimension: &mut Option<Dimension>) {
    let Some(em) = dimension.map(in_em) else {
        return;
    };
    if em.is_finite() && em.abs() <= MAX_MATH_SPACE_EM {
        return;
    }
    let bounded = if em.is_finite() {
        em.clamp(-MAX_MATH_SPACE_EM, MAX_MATH_SPACE_EM)
    } else {
        0.0
    };
    *dimension = Some(Dimension::new(bounded, DimensionUnit::Em));
}

/// Elements a typeset formula may contain.
const MATHML_ELEMENTS: &[&str] = &[
    "math",
    "semantics",
    "mrow",
    "mi",
    "mn",
    "mo",
    "ms",
    "mtext",
    "mspace",
    "msup",
    "msub",
    "msubsup",
    "mfrac",
    "msqrt",
    "mroot",
    "munder",
    "mover",
    "munderover",
    "mtable",
    "mtr",
    "mtd",
    "mlabeledtr",
    "mstyle",
    "mpadded",
    "mphantom",
    "menclose",
    "mmultiscripts",
    "mprescripts",
    "none",
];

/// Re-validates typesetter output against the allowlist.
///
/// The generated markup is not trusted to be well-formed HTML: it writes
/// comparison operators as a bare `<mo><</mo>`. Tags must be allowlisted
/// MathML with plain attributes; every other `<`, `>` or `&` is escaped.
/// Anything that does not fit returns `None`, and the source stays.
fn sanitize_mathml(markup: &str) -> Option<String> {
    let bytes = markup.as_bytes();
    let mut out = String::with_capacity(markup.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' => {
                let closing = bytes.get(i + 1) == Some(&b'/');
                let name_start = i + 1 + usize::from(closing);
                let mut j = name_start;
                while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                    j += 1;
                }
                let name = &markup[name_start..j];
                if name.is_empty() || !MATHML_ELEMENTS.contains(&name) {
                    out.push_str("&lt;");
                    i += 1;
                    continue;
                }
                let end = i + markup[i..].find('>')?;
                let attributes = markup[j..end].trim_end_matches('/').trim();
                if closing && !attributes.is_empty() {
                    return None;
                }
                if !attributes_are_safe(attributes) {
                    return None;
                }
                out.push_str(&markup[i..=end]);
                i = end + 1;
            }
            b'>' => {
                out.push_str("&gt;");
                i += 1;
            }
            b'&' => {
                // Looked for within an entity's length only: a search to the
                // end from every `&` costs the square of the markup.
                let entity = markup.as_bytes()[i + 1..]
                    .iter()
                    .take(11)
                    .position(|&b| b == b';')
                    .filter(|&n| {
                        n > 0
                            && markup.as_bytes()[i + 1..i + 1 + n]
                                .iter()
                                .all(|b| b.is_ascii_alphanumeric() || *b == b'#')
                    });
                match entity {
                    Some(_) => out.push('&'),
                    None => out.push_str("&amp;"),
                }
                i += 1;
            }
            _ => {
                let next = markup[i..]
                    .find(['<', '>', '&'])
                    .map_or(markup.len(), |n| i + n);
                out.push_str(&markup[i..next]);
                i = next;
            }
        }
    }
    Some(out)
}

/// The style properties the typesetter writes. None can move a formula off its
/// line except `margin-left`, whose amounts [`bound_spacing`] holds.
const STYLE_PROPERTIES: [&str; 5] = [
    "color",
    "border",
    "background-color",
    "margin-left",
    "height",
];

/// The class names the typesetter writes start with one of these, or are one.
/// Any other could be one of the app's own.
const CLASS_PREFIXES: [&str; 3] = ["menv-", "cell-", "small"];

/// `name="value"` pairs with inert names and values: no event handlers, links,
/// `url()` styles, or styles and classes the typesetter does not write.
fn attributes_are_safe(attributes: &str) -> bool {
    let mut rest = attributes;
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else {
            return false;
        };
        let name = rest[..eq].trim().to_ascii_lowercase();
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
            || name.starts_with("on")
            || matches!(name.as_str(), "href" | "src" | "xlink" | "xmlns")
        {
            return false;
        }
        let after = rest[eq + 1..].trim_start();
        let Some(value_and_rest) = after.strip_prefix('"') else {
            return false;
        };
        let Some(close) = value_and_rest.find('"') else {
            return false;
        };
        let value = &value_and_rest[..close];
        let lower = value.to_ascii_lowercase();
        if value.contains(['<', '>', '\\', '@'])
            || lower.contains("url")
            || lower.contains("expression")
            || lower.contains("javascript")
        {
            return false;
        }
        let known = match name.as_str() {
            "style" => value.split(';').all(|declaration| {
                declaration
                    .split_once(':')
                    .is_some_and(|(property, _)| STYLE_PROPERTIES.contains(&property.trim()))
            }),
            "class" => value
                .split_whitespace()
                .all(|class| CLASS_PREFIXES.iter().any(|known| class.starts_with(known))),
            _ => true,
        };
        if !known {
            return false;
        }
        rest = value_and_rest[close + 1..].trim_start();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::render;
    use super::*;

    fn plain(source: &str) -> String {
        render(source, None).unwrap().html
    }

    fn typeset_of(source: &str) -> String {
        typeset(&plain(source))
    }

    #[test]
    fn dollar_math_and_math_fences_become_mathml() {
        let inline = typeset_of(r"a $\frac{1}{3}$ b");
        assert!(
            inline.contains("<span class=\"math math-inline\"><math"),
            "{inline}"
        );
        assert!(inline.contains("<mfrac"), "{inline}");
        assert!(!inline.contains("math-source"), "{inline}");
        let display = typeset_of("$$\nx^2\n$$");
        assert!(
            display.contains("<span class=\"math math-display\"><math"),
            "{display}"
        );
        let fence = typeset_of("```math\n\\sqrt{x}\n```");
        assert!(
            fence.contains("<p class=\"math math-display\"><math"),
            "{fence}"
        );
        assert!(!fence.contains("<pre>"), "{fence}");
        // The renderer's escapes are undone before the formula is read.
        let compared = typeset_of("$a < b$ and $a' & b$");
        assert!(compared.contains("<mo>&lt;</mo>"), "{compared}");
        for named in [r"$\sin x$", r"$\text{if } x$", r"$\operatorname{rank} A$"] {
            assert!(typeset_of(named).contains("<math"), "{named}");
        }
    }

    /// What does not typeset, or is over a limit, is left byte for byte.
    #[test]
    fn a_formula_that_does_not_typeset_keeps_its_source() {
        let nested = format!("${}x{}$", "{".repeat(60), "}".repeat(60));
        let long = format!("$${}$$", "x+".repeat(MAX_MATH_BYTES / 2 + 8));
        // One command over the count; and a macro, which the count cannot see through.
        let chained = format!("${} x$", r"\sqrt".repeat(MAX_MATH_COMMANDS + 1));
        let macros = r"$\def\a{\sqrt\sqrt\sqrt\sqrt}\a\a\a\a x$";
        let command = r"$\newcommand{\a}{x}\a$";
        // Reads a number at a character past ASCII; pulldown-latex panics there.
        let number = r"$\char é$";
        for source in [
            r"$\notacommand{x}$",
            r"$\frac{1}$",
            &nested,
            &long,
            &chained,
            macros,
            command,
            number,
            // No braces, which pulldown-latex reads as the rest of the formula.
            r"$\text ab$",
            r"${\operatorname ab}$",
            // `\not` the page could not draw, which would drop the negation.
            r"$a \not{=} b$",
            r"$\not 1$",
            // Each command is within the bound; the chain is not.
            r"$x\hspace{-5em}\hspace{-5em}y$",
        ] {
            let before = plain(source);
            assert!(before.contains("math-source"), "not math: {source:.60}");
            assert!(typeset(&before) == before, "changed: {source:.60}");
        }
    }

    /// The typesetter writes a function's name unescaped, so an element spelled
    /// there would reach the page with the author's own style.
    #[test]
    fn a_formula_cannot_write_an_element() {
        for source in [
            r#"$\operatorname{<mtext style="position:fixed;inset:0">hi</mtext>}$"#,
            r#"$\operatorname{<mtext class="fixed">hi</mtext>}$"#,
            r"$\operatorname{<math>}$",
            r"$\operatorname{a&lt;b}$",
        ] {
            let before = plain(source);
            assert!(before.contains("math-source"), "not math: {source}");
            assert_eq!(typeset(&before), before, "{source}");
        }
        let text = typeset_of(r#"$\text{<mi style="position:fixed">x</mi>}$"#);
        assert!(text.contains("<mtext>&lt;mi"), "{text}");
        // What it draws itself still passes.
        for source in [
            r"$\color{red} x \not\in y \! z$",
            r"$\fcolorbox{red}{blue}{x}$",
            "$$\\left[\\begin{array}{r|l}a&b\\\\[1em]\\hline c&d\\end{array}\\right]$$",
            "$$\\begin{align}a&=b\\\\c&=d\\end{align}$$",
        ] {
            let html = typeset_of(source);
            assert!(!html.contains("math-source"), "{source}: {html}");
        }
    }

    #[test]
    fn a_note_without_math_is_unchanged() {
        for source in [
            "# Title\n\ntext with $5 and $10",
            "```rust\nlet a = 1;\n```",
            "`<span class=\"math math-inline math-source\">x</span>`",
            "<span class=\"math math-inline math-source\">x</span>",
            "```html\n<pre><code class=\"language-math\">x</code></pre>\n```",
        ] {
            let before = plain(source);
            assert_eq!(typeset(&before), before, "{source}");
        }
    }

    #[test]
    fn author_spacing_is_bounded() {
        for source in [
            r"$\hspace{-1000em}x$",
            r"$\kern 9000pt x$",
            r"$\genfrac{}{}{1000em}{0}{a}{b}$",
            "$$\\begin{matrix}a\\\\[-500cm]b\\end{matrix}$$",
        ] {
            let html = typeset_of(source);
            for number in html
                .split(|c: char| !(c.is_ascii_digit() || c == '.'))
                .filter_map(|n| n.parse::<f32>().ok())
            {
                assert!(number <= 100.0, "{source}: {html}");
            }
        }
    }

    #[test]
    fn a_document_has_a_formula_limit() {
        let html = typeset_of(&"$x$ ".repeat(MAX_FORMULAS + 20));
        assert_eq!(html.matches("<math").count(), MAX_FORMULAS);
        assert_eq!(html.matches("math-source").count(), 20);
    }

    /// The most a formula may ask for, in each shape that recurses or grows.
    /// An overflow would abort this test process, as it would the app. The
    /// caller's own stack is small, as a blocking worker's is.
    #[test]
    fn a_formula_at_every_limit_finishes() {
        let commands = MAX_MATH_COMMANDS;
        let cases = [
            r"\sqrt".repeat(commands) + " x",
            r"\hat".repeat(commands) + " x",
            r"\mathop".repeat(commands) + " x",
            r"\frac".repeat(commands) + " x",
            r"\relax ".repeat(commands) + " x",
            "%\n".repeat(commands) + " x",
            r"\left(".repeat(commands),
            r"\begin{matrix}".repeat(commands),
            "x^".repeat(MAX_MATH_BYTES / 2),
            "{}".repeat(MAX_MATH_BYTES / 2),
            "x'".repeat(MAX_MATH_BYTES / 2),
        ];
        let html = cases
            .each_ref()
            .map(|latex| format!("<span class=\"math math-inline math-source\">{latex}</span>"));
        let html = html.concat();
        let out = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(move || typeset(&html))
            .unwrap()
            .join()
            .unwrap();
        // Within the limits, so typeset rather than refused; the others are
        // unfinished formulas, which keep their source.
        for chain in [
            r"\sqrt\sqrt",
            r"\hat\hat",
            r"\mathop\mathop",
            r"\relax \relax",
            "{}{}",
            "x'x'",
        ] {
            assert!(cases.iter().any(|latex| latex.starts_with(chain)));
            assert!(!out.contains(chain), "{chain} was not typeset");
        }
    }

    #[test]
    fn the_sanitizer_keeps_mathml_and_nothing_else() {
        assert_eq!(
            sanitize_mathml("<math><mo><</mo><mi>x</mi><mo>></mo></math>").as_deref(),
            Some("<math><mo>&lt;</mo><mi>x</mi><mo>&gt;</mo></math>")
        );
        assert_eq!(
            sanitize_mathml("<math><script>x</script></math>").as_deref(),
            Some("<math>&lt;script&gt;x&lt;/script&gt;</math>")
        );
        for refused in [
            "<math onload=\"x()\"></math>",
            "<math href=\"javascript:x\"></math>",
            "<mrow style=\"background:url(x)\"></mrow>",
            "<mrow style=\"color: red; position: fixed\"></mrow>",
            "<mrow class=\"fixed\"></mrow>",
        ] {
            assert_eq!(sanitize_mathml(refused), None, "{refused}");
        }
        assert_eq!(
            sanitize_mathml("<mi>a &amp; b & c</mi>").as_deref(),
            Some("<mi>a &amp; b &amp; c</mi>")
        );
    }

    /// The allowlist and limits here are a copy; a re-vendored MarkDev that
    /// changes its own must be read before this one is changed to match.
    #[test]
    fn the_allowlist_is_the_vendored_one() {
        let vendored = include_str!("../../vendored/markdev-html/src/lib.rs");
        let list = vendored
            .split_once("const MATHML_ELEMENTS: &[&str] = &[")
            .and_then(|(_, rest)| rest.split_once("];"))
            .map(|(list, _)| list)
            .expect("the vendored renderer has an allowlist");
        let names: Vec<&str> = list
            .split(',')
            .map(|name| name.trim().trim_matches('"'))
            .filter(|name| !name.is_empty())
            .collect();
        assert_eq!(names, MATHML_ELEMENTS);
        for limit in [
            "const MAX_MATH_BYTES: usize = 16 * 1024;",
            "const MAX_MATH_NESTING: usize = 48;",
            "const MAX_MATH_SPACE_EM: f32 = 8.0;",
        ] {
            assert!(vendored.contains(limit), "{limit}");
        }
    }
}
