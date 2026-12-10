pub const MAX_MOD_CSS_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssSanitizeResult {
    pub css: String,
    pub warnings: Vec<String>,
}

/// Index just past the string literal that opens at `bytes[start]` (a quote).
/// Backslash escapes are honoured, so `"\""` is one string. A string that is
/// never closed, or that holds a raw newline, is refused: browsers recover
/// from those in ways a sanitizer must not guess at.
fn skip_string(bytes: &[u8], start: usize) -> Result<usize, String> {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'\n' | b'\r' | 0x0c => return Err("Unterminated string in mod CSS".into()),
            b if b == quote => return Ok(i + 1),
            _ => i += 1,
        }
    }
    Err("Unterminated string in mod CSS".into())
}

/// Removes `/* … */` comments. String-aware, so a `/*` inside a quoted string
/// is text, and a comment never hides a brace from the block scanner. A
/// comment becomes one space so it cannot glue two tokens together.
fn strip_css_comments(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let end = skip_string(bytes, i)?;
                out.push_str(&input[i..end]);
                i = end;
            }
            b'\\' if i + 1 < bytes.len() => {
                let ch = input[i + 1..].chars().next().unwrap();
                out.push('\\');
                out.push(ch);
                i += 1 + ch.len_utf8();
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                if i + 1 >= bytes.len() {
                    return Err("Unterminated comment in mod CSS".into());
                }
                i += 2;
                out.push(' ');
            }
            _ => {
                let ch = input[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Ok(out)
}

/// Normalizes CSS escape sequences & ASCII whitespace inside a copy used ONLY
/// for security inspection so obfuscations like `u\72l(` or `java\nscript:` are caught.
fn normalized_for_inspection(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let mut hex = String::new();
            let mut j = i + 1;
            while j < chars.len() && hex.len() < 6 && chars[j].is_ascii_hexdigit() {
                hex.push(chars[j]);
                j += 1;
            }
            if !hex.is_empty() {
                if let Ok(code) = u32::from_str_radix(&hex, 16) {
                    if let Some(decoded) = char::from_u32(code) {
                        out.push(decoded.to_ascii_lowercase());
                        if j < chars.len() && chars[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        i = j;
                        continue;
                    }
                }
            } else {
                out.push(chars[i + 1].to_ascii_lowercase());
                i += 2;
                continue;
            }
        }
        if !chars[i].is_ascii_control() {
            out.push(chars[i].to_ascii_lowercase());
        }
        i += 1;
    }
    out
}

fn contains_forbidden_token(raw: &str) -> Option<&'static str> {
    let norm = normalized_for_inspection(raw);
    let compact: String = norm.chars().filter(|c| !c.is_whitespace()).collect();
    const FORBIDDEN: &[(&str, &str)] = &[
        ("url(", "url(...) is disallowed in mod CSS"),
        ("image-set(", "image-set(...) is disallowed in mod CSS"),
        ("expression(", "CSS expression() is disallowed"),
        ("javascript:", "javascript: URI is disallowed"),
        ("vbscript:", "vbscript: URI is disallowed"),
        ("-moz-binding", "-moz-binding is disallowed"),
        ("behavior:", "behavior: is disallowed"),
        ("@import", "@import is disallowed in mod CSS"),
        ("@charset", "@charset is disallowed in mod CSS"),
        ("@namespace", "@namespace is disallowed in mod CSS"),
        ("@font-face", "@font-face is disallowed in mod CSS"),
        ("data:", "data: URI is disallowed in mod CSS"),
    ];
    for (needle, msg) in FORBIDDEN {
        if compact.contains(needle) {
            return Some(msg);
        }
    }
    None
}

const PROTECTED_SELECTOR_TOKENS: &[&str] = &[
    "data-waylode-protected",
    "promptmodal",
    "gp-scrim",
    "dialog",
    "modal",
    "scrim",
    "palette",
    "alert",
    "settings",
    "shortcuts",
    "role",
];

/// Pseudo-classes that can reach outside the scope or make a selector's
/// subject something other than its last compound.
const FORBIDDEN_PSEUDOS: &[&str] = &[
    ":not", ":has", ":is", ":where", ":root", ":host", ":scope", ":global", ":matches",
];

const NTH_FUNCTIONS: &[&str] = &[
    "nth-child",
    "nth-last-child",
    "nth-of-type",
    "nth-last-of-type",
];

/// Why a selector may not be written by a mod, or None. Every selector that
/// passes is then prefixed with the moddable root unconditionally, so what is
/// refused here is whatever could still escape the prefix or reach a recovery
/// door (Settings, the command palette, the alert strip, a dialog).
fn selector_refusal(sel: &str) -> Option<String> {
    if sel.contains('"') || sel.contains('\'') || sel.contains('\\') || sel.contains('/') {
        return Some("quotes, escapes and comments are not allowed in a selector".into());
    }
    if sel.contains('{') || sel.contains('}') || sel.contains(';') || sel.contains('@') {
        return Some("a selector may not contain { } ; or @".into());
    }
    let lower = normalized_for_inspection(sel);
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.starts_with(['>', '+', '~', '|']) {
        return Some("a selector may not start with a combinator".into());
    }
    if compact.starts_with('*') {
        return Some("a selector may not start with *".into());
    }
    for token in compact.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        if matches!(token, "html" | "body" | "head") {
            return Some(format!("a selector may not name <{token}>"));
        }
    }
    // Substring and prefix attribute matches could aim at a protected surface
    // without naming it (`[class*=sett]`); only exact `=` matches remain.
    for operator in ["*=", "^=", "$=", "~=", "|="] {
        if compact.contains(operator) {
            return Some(format!("the attribute operator {operator} is not allowed"));
        }
    }
    // Pseudo-elements: only ::before, ::after, ::placeholder and ::selection.
    // Vendor ones (::-webkit-*, ::-moz-*) reach into native widgets, and the
    // single-colon legacy spellings are refused so the guard below has one
    // shape to place.
    if compact.contains(":-") {
        return Some("vendor-prefixed pseudo-classes and elements are not allowed".into());
    }
    for legacy in [":before", ":after", ":first-line", ":first-letter"] {
        for (at, _) in compact.match_indices(legacy) {
            if !compact[..at].ends_with(':') {
                return Some(format!("{legacy} is not allowed; write the :: form"));
            }
        }
    }
    for (at, _) in compact.match_indices("::") {
        let name: String = compact[at + 2..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        if !matches!(
            name.as_str(),
            "before" | "after" | "placeholder" | "selection"
        ) {
            return Some(format!("the pseudo-element ::{name} is not allowed"));
        }
    }
    for pseudo in FORBIDDEN_PSEUDOS {
        if compact.contains(pseudo) {
            return Some(format!("{pseudo}(…) is not allowed in a selector"));
        }
    }
    for token in PROTECTED_SELECTOR_TOKENS {
        if compact.contains(token) {
            return Some(
                "targets a protected root, dialog, palette, settings or alert surface".into(),
            );
        }
    }
    // Parentheses are allowed only for the structural :nth-*(an+b) functions.
    let chars: Vec<char> = compact.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '(' => {
                let before: String = chars[..i].iter().collect();
                let name = before
                    .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                    .next()
                    .unwrap_or("");
                let Some(close) = chars[i..].iter().position(|c| *c == ')') else {
                    return Some("unbalanced parenthesis in selector".into());
                };
                let inner: String = chars[i + 1..i + close].iter().collect();
                let ok = NTH_FUNCTIONS.contains(&name)
                    && !inner.is_empty()
                    && inner
                        .chars()
                        .all(|c| c.is_ascii_digit() || "n+-".contains(c))
                    || NTH_FUNCTIONS.contains(&name) && matches!(inner.as_str(), "odd" | "even");
                if !ok {
                    return Some("only :nth-*(an+b) may take arguments in a selector".into());
                }
                i += close;
            }
            ')' => return Some("unbalanced parenthesis in selector".into()),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Appends a guard so the selector's subject is never a recovery door
/// (`data-waylode-protected`) or anything inside one. It goes before a
/// pseudo-element, where a pseudo-class is still valid.
fn guard_protected(selector: &str) -> String {
    const GUARD: &str = ":not([data-waylode-protected], [data-waylode-protected] *)";
    match selector.find("::") {
        Some(at) => format!("{}{GUARD}{}", &selector[..at], &selector[at..]),
        None => format!("{selector}{GUARD}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThemeMode {
    Dark,
    Light,
}

struct ScopedSelectors {
    regular: String,
    palette: String,
    theme_mode: Option<ThemeMode>,
}

/// Extracts an optional leading `.dark` or `.light` theme-mode class from a
/// selector so mod authors can scope palette overrides to dark or light mode
/// (since `.dark` and `.light` live on `<html>`, above `[data-waylode-moddable]`).
fn split_theme_prefix(sel: &str) -> (Option<ThemeMode>, &str) {
    for (prefix, mode) in [(".dark", ThemeMode::Dark), (".light", ThemeMode::Light)] {
        if sel == prefix {
            return (Some(mode), "");
        }
        if let Some(rest) = sel.strip_prefix(prefix) {
            if rest.starts_with(char::is_whitespace) {
                return (Some(mode), rest.trim_start());
            }
        }
    }
    (None, sel)
}

fn scope_selector_list(selectors: &str) -> Result<ScopedSelectors, String> {
    let mut regular = Vec::new();
    let mut palette = Vec::new();
    let mut modes = Vec::new();

    for part in selectors.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (mode, rest) = split_theme_prefix(trimmed);
        if !rest.is_empty() {
            if let Some(reason) = selector_refusal(rest) {
                return Err(format!("Selector '{trimmed}' refused: {reason}"));
            }
        }
        modes.push(mode);
        let root_with_target = if rest.is_empty() {
            guard_protected("[data-waylode-moddable=\"true\"]")
        } else {
            format!("[data-waylode-moddable=\"true\"] {}", guard_protected(rest))
        };
        match mode {
            Some(ThemeMode::Dark) => {
                regular.push(format!("html.dark {root_with_target}"));
                palette.push(format!(
                    "html.dark:not([data-custom-theme=\"true\"]) {root_with_target}"
                ));
            }
            Some(ThemeMode::Light) => {
                regular.push(format!("html.light {root_with_target}"));
                palette.push(format!(
                    "html.light:not([data-custom-theme=\"true\"]) {root_with_target}"
                ));
            }
            None => {
                regular.push(root_with_target.clone());
                palette.push(format!(
                    "html:not([data-custom-theme=\"true\"]) {root_with_target}"
                ));
            }
        }
    }
    if regular.is_empty() {
        return Err("Empty selector list".into());
    }
    let theme_mode = match modes.first().copied().flatten() {
        Some(first) if modes.iter().all(|m| *m == Some(first)) => Some(first),
        _ => None,
    };
    Ok(ScopedSelectors {
        regular: regular.join(", "),
        palette: palette.join(", "),
        theme_mode,
    })
}

/// Splits declarations on \`;\` outside strings. A string holding \`;\`, and a
/// brace anywhere once escapes are decoded, are refused: a declaration value
/// is never allowed to look like the end of its block.
fn split_declarations(body: &str) -> Result<Vec<&str>, String> {
    let bytes = body.as_bytes();
    let mut parts = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let end = skip_string(bytes, i)?;
                if body[i..end].contains(';') {
                    return Err("A quoted ';' is not allowed in mod CSS".into());
                }
                i = end;
            }
            b'\\' => i += 2,
            b';' => {
                parts.push(&body[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    if start <= bytes.len() {
        parts.push(&body[start.min(bytes.len())..]);
    }
    Ok(parts)
}

/// The 14 `--c-*` RGB triplet palette tokens a mod may read via `rgb(var(--c-*))`
/// or override with a strict `R G B` integer triplet. All other `--*` custom
/// properties remain stripped so variable-smuggling attacks stay blocked.
pub const ALLOWED_COLOR_TOKENS: &[&str] = &[
    "--c-bg",
    "--c-surface",
    "--c-surface-hover",
    "--c-border",
    "--c-accent",
    "--c-on-accent",
    "--c-text",
    "--c-text-muted",
    "--c-text-faint",
    "--c-danger",
    "--c-ok",
    "--c-warn",
    "--c-info",
    "--c-unknown",
];

/// The `--gp-r-*` radius tokens a mod may read with `var()` in length properties.
pub const ALLOWED_RADIUS_TOKENS: &[&str] = &[
    "--gp-r-xs",
    "--gp-r-sm",
    "--gp-r-md",
    "--gp-r-lg",
    "--gp-r-xl",
    "--gp-r-full",
];

/// Shipped dark palette defaults (matching `src/app.css`) used for contrast
/// checks when a `.dark` mod rule overrides only one half of a text/background pair.
const SHIPPED_DARK_DEFAULTS: &[(&str, [u8; 3])] = &[
    ("--c-bg", [11, 14, 23]),
    ("--c-surface", [20, 26, 41]),
    ("--c-surface-hover", [31, 39, 58]),
    ("--c-accent", [128, 158, 255]),
    ("--c-on-accent", [3, 3, 6]),
    ("--c-text", [233, 237, 248]),
    ("--c-text-muted", [148, 161, 190]),
];

/// Shipped light palette defaults (matching `src/app.css`) used for contrast
/// checks when a `.light` mod rule overrides only one half of a text/background pair.
const SHIPPED_LIGHT_DEFAULTS: &[(&str, [u8; 3])] = &[
    ("--c-bg", [243, 244, 250]),
    ("--c-surface", [255, 255, 255]),
    ("--c-surface-hover", [236, 238, 248]),
    ("--c-accent", [48, 64, 175]),
    ("--c-on-accent", [255, 255, 255]),
    ("--c-text", [34, 40, 62]),
    ("--c-text-muted", [99, 108, 134]),
];

const WCAG_AA_TEXT_MIN: f64 = 4.5;

const MAX_AT_RULE_DEPTH: usize = 3;
const MAX_BRACE_DEPTH: usize = 16;
const MAX_VALUE_DEPTH: usize = 3;
const MAX_VALUE_BYTES: usize = 512;

const NAMED_COLORS: &[&str] = &[
    "aliceblue",
    "antiquewhite",
    "aqua",
    "aquamarine",
    "azure",
    "beige",
    "bisque",
    "black",
    "blanchedalmond",
    "blue",
    "blueviolet",
    "brown",
    "burlywood",
    "cadetblue",
    "chartreuse",
    "chocolate",
    "coral",
    "cornflowerblue",
    "cornsilk",
    "crimson",
    "cyan",
    "darkblue",
    "darkcyan",
    "darkgoldenrod",
    "darkgray",
    "darkgreen",
    "darkgrey",
    "darkkhaki",
    "darkmagenta",
    "darkolivegreen",
    "darkorange",
    "darkorchid",
    "darkred",
    "darksalmon",
    "darkseagreen",
    "darkslateblue",
    "darkslategray",
    "darkslategrey",
    "darkturquoise",
    "darkviolet",
    "deeppink",
    "deepskyblue",
    "dimgray",
    "dimgrey",
    "dodgerblue",
    "firebrick",
    "floralwhite",
    "forestgreen",
    "fuchsia",
    "gainsboro",
    "ghostwhite",
    "gold",
    "goldenrod",
    "gray",
    "green",
    "greenyellow",
    "grey",
    "honeydew",
    "hotpink",
    "indianred",
    "indigo",
    "ivory",
    "khaki",
    "lavender",
    "lavenderblush",
    "lawngreen",
    "lemonchiffon",
    "lightblue",
    "lightcoral",
    "lightcyan",
    "lightgoldenrodyellow",
    "lightgray",
    "lightgreen",
    "lightgrey",
    "lightpink",
    "lightsalmon",
    "lightseagreen",
    "lightskyblue",
    "lightslategray",
    "lightslategrey",
    "lightsteelblue",
    "lightyellow",
    "lime",
    "limegreen",
    "linen",
    "magenta",
    "maroon",
    "mediumaquamarine",
    "mediumblue",
    "mediumorchid",
    "mediumpurple",
    "mediumseagreen",
    "mediumslateblue",
    "mediumspringgreen",
    "mediumturquoise",
    "mediumvioletred",
    "midnightblue",
    "mintcream",
    "mistyrose",
    "moccasin",
    "navajowhite",
    "navy",
    "oldlace",
    "olive",
    "olivedrab",
    "orange",
    "orangered",
    "orchid",
    "palegoldenrod",
    "palegreen",
    "paleturquoise",
    "palevioletred",
    "papayawhip",
    "peachpuff",
    "peru",
    "pink",
    "plum",
    "powderblue",
    "purple",
    "rebeccapurple",
    "red",
    "rosybrown",
    "royalblue",
    "saddlebrown",
    "salmon",
    "sandybrown",
    "seagreen",
    "seashell",
    "sienna",
    "silver",
    "skyblue",
    "slateblue",
    "slategray",
    "slategrey",
    "snow",
    "springgreen",
    "steelblue",
    "tan",
    "teal",
    "thistle",
    "tomato",
    "turquoise",
    "violet",
    "wheat",
    "white",
    "whitesmoke",
    "yellow",
    "yellowgreen",
];

const GENERIC_FAMILIES: &[&str] = &[
    "serif",
    "sans-serif",
    "monospace",
    "system-ui",
    "ui-monospace",
    "ui-sans-serif",
    "ui-serif",
    "cursive",
    "fantasy",
];

/// Fonts a mod may name besides the generic families: the ones the app's own
/// stacks already list (fonts.ts, app.css). No arbitrary local font name.
const APP_FONT_FAMILIES: &[&str] = &[
    "apple color emoji",
    "segoe ui emoji",
    "segoe ui symbol",
    "noto color emoji",
    "sfmono-regular",
    "menlo",
    "monaco",
    "consolas",
    "liberation mono",
    "courier new",
    "sf pro text",
    "helvetica neue",
    "blinkmacsystemfont",
    "-apple-system",
];

const BORDER_STYLES: &[&str] = &[
    "none", "solid", "dashed", "dotted", "double", "groove", "ridge", "inset", "outset",
];

const GRADIENT_WORDS: &[&str] = &[
    "to",
    "top",
    "bottom",
    "left",
    "right",
    "center",
    "circle",
    "ellipse",
    "at",
    "closest-side",
    "farthest-side",
    "closest-corner",
    "farthest-corner",
];

/// Theming properties, and nothing else. Layout, visibility, stacking, motion,
/// content and pointer behaviour are not here, so no rule a mod writes can hide,
/// disable, move or cover an interface surface.
fn property_allowed(prop: &str) -> bool {
    const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];
    const CORNERS: [&str; 4] = ["top-left", "top-right", "bottom-left", "bottom-right"];
    if matches!(
        prop,
        "color"
            | "background"
            | "background-color"
            | "border-color"
            | "border-radius"
            | "border-width"
            | "border-style"
            | "outline-color"
            | "box-shadow"
            | "text-shadow"
            | "text-decoration-color"
            | "accent-color"
            | "caret-color"
            | "font-family"
            | "font-weight"
            | "font-style"
            | "letter-spacing"
            | "line-height"
            | "padding"
            | "gap"
    ) {
        return true;
    }
    let side = |prefix: &str, suffix: &str| {
        SIDES
            .iter()
            .any(|s| prop == format!("{prefix}-{s}{suffix}"))
    };
    side("border", "-color")
        || side("border", "-width")
        || side("border", "-style")
        || side("padding", "")
        || CORNERS.iter().any(|c| prop == format!("border-{c}-radius"))
}

/// Splits on `sep` outside parentheses; None for unbalanced or too deeply
/// nested parentheses.
fn split_top_level(s: &str, sep: char) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    for (i, c) in s.char_indices() {
        if c == '(' {
            depth += 1;
            if depth > MAX_VALUE_DEPTH {
                return None;
            }
        } else if c == ')' {
            depth = depth.checked_sub(1)?;
        } else if c == sep && depth == 0 {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    if depth != 0 {
        return None;
    }
    parts.push(&s[start..]);
    Some(parts)
}

/// Splits on whitespace outside parentheses.
fn split_spaces(s: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, None::<usize>);
    for (i, c) in s.char_indices() {
        if c.is_whitespace() && depth == 0 {
            if let Some(st) = start.take() {
                parts.push(&s[st..i]);
            }
            continue;
        }
        if c == '(' {
            depth += 1;
            if depth > MAX_VALUE_DEPTH {
                return None;
            }
        } else if c == ')' {
            depth = depth.checked_sub(1)?;
        }
        start.get_or_insert(i);
    }
    if depth != 0 {
        return None;
    }
    if let Some(st) = start {
        parts.push(&s[st..]);
    }
    Some(parts)
}

/// A number and the unit text after it: `12px` -> (12.0, "px").
fn split_number(tok: &str) -> Option<(f32, &str)> {
    let end = tok
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
        .unwrap_or(tok.len());
    if end == 0 {
        return None;
    }
    let n: f32 = tok[..end].parse().ok()?;
    n.is_finite().then_some((n, &tok[end..]))
}

/// Parses a strict space-separated RGB triplet of three unsigned integers in `0..=255`.
/// Rejects functions, units, signs, decimals, commas, hex, and out-of-range values.
fn parse_rgb_triplet(v: &str) -> Option<[u8; 3]> {
    let parts: Vec<&str> = v.split_whitespace().collect();
    if parts.len() != 3 {
        return None;
    }
    let mut rgb = [0u8; 3];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        rgb[i] = part.parse::<u8>().ok()?;
    }
    Some(rgb)
}

/// `var(--token)` or `var(--token, fallback)` where `--token` is in `allowed`.
fn parse_var_in<'a>(s: &'a str, allowed: &[&str]) -> Option<(&'a str, Option<&'a str>)> {
    let inner = s.strip_prefix("var(")?.strip_suffix(')')?;
    let (name, fallback) = match inner.split_once(',') {
        Some((n, f)) => (n.trim(), Some(f.trim())),
        None => (inner.trim(), None),
    };
    allowed.contains(&name).then_some((name, fallback))
}

fn alpha_token_ok(tok: &str) -> bool {
    // "none" and functions are not accepted: rgb(var(--c-text) / none) is a zero alpha.
    split_number(tok).is_some_and(|(n, unit)| match unit {
        "" => (0.0..=1.0).contains(&n),
        "%" => (0.0..=100.0).contains(&n),
        _ => false,
    })
}

/// Validates `var(--c-*)` or `var(--c-*) / <alpha>` inside `rgb(...)` / `rgba(...)`.
/// An optional fallback inside `var()` must itself be a valid RGB triplet.
fn rgb_var_args_ok(inner: &str) -> bool {
    let Some(parts) = split_top_level(inner, '/') else {
        return false;
    };
    let var_part = match parts.as_slice() {
        [v] => v.trim(),
        [v, alpha] => {
            if !alpha_token_ok(alpha.trim()) {
                return false;
            }
            v.trim()
        }
        _ => return false,
    };
    parse_var_in(var_part, ALLOWED_COLOR_TOKENS)
        .is_some_and(|(_, fallback)| fallback.is_none_or(|f| parse_rgb_triplet(f).is_some()))
}

fn color_args_ok(inner: &str) -> bool {
    if inner.contains(['(', ')']) {
        return false;
    }
    let toks: Vec<&str> = inner
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    (3..=4).contains(&toks.len())
        && toks.iter().all(|t| {
            // "none" is not accepted: rgb(0 0 0 / none) is a zero alpha.
            split_number(t).is_some_and(|(n, unit)| {
                n.abs() <= 1000.0 && matches!(unit, "" | "%" | "deg" | "turn" | "rad" | "grad")
            })
        })
}

/// The colour grammar: hex, a named colour, `rgb()`/`rgba()` with either plain
/// numeric arguments or `var(--c-*)` (optionally `/ <alpha>`), or
/// `hsl()`/`hsla()`/`oklch()` with plain numeric arguments. Bare `var(--c-*)`
/// is rejected because `--c-*` tokens are space-separated RGB triplets, not
/// standalone CSS colours.
fn valid_color(s: &str, depth: usize) -> bool {
    let s = s.trim();
    if s.is_empty() || depth > MAX_VALUE_DEPTH {
        return false;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if s.bytes().all(|b| b.is_ascii_lowercase()) {
        return matches!(s, "transparent" | "currentcolor") || NAMED_COLORS.contains(&s);
    }
    let Some(open) = s.find('(') else {
        return false;
    };
    let Some(inner) = s.strip_suffix(')').map(|t| &t[open + 1..]) else {
        return false;
    };
    match &s[..open] {
        "rgb" | "rgba" => rgb_var_args_ok(inner) || color_args_ok(inner),
        "hsl" | "hsla" | "oklch" => color_args_ok(inner),
        _ => false,
    }
}

/// The colour's alpha when it states one (None: opaque or not knowable).
fn color_alpha(s: &str) -> Option<f32> {
    let s = s.trim();
    if s == "transparent" {
        return Some(0.0);
    }
    if let Some(hex) = s.strip_prefix('#') {
        return match hex.len() {
            4 => u8::from_str_radix(&hex[3..], 16)
                .ok()
                .map(|a| f32::from(a) / 15.0),
            8 => u8::from_str_radix(&hex[6..], 16)
                .ok()
                .map(|a| f32::from(a) / 255.0),
            _ => None,
        };
    }
    let inner = s.split_once('(')?.1.strip_suffix(')')?;
    if let Some(parts) = split_top_level(inner, '/') {
        if parts.len() == 2 {
            let (n, unit) = split_number(parts[1].trim())?;
            return Some(if unit == "%" { n / 100.0 } else { n });
        }
    }
    let toks: Vec<&str> = inner
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if toks.len() != 4 {
        return None;
    }
    let (n, unit) = split_number(toks[3])?;
    Some(if unit == "%" { n / 100.0 } else { n })
}

/// Text that is invisible, or nearly so, hides the interface it sits on.
fn visible_text_color(s: &str) -> bool {
    valid_color(s, 0) && color_alpha(s).is_none_or(|a| a >= 0.3)
}

/// A length with a unit (or a bare 0), within a sane bound. The bound is in px;
/// em, rem and ch get an eighth of it, a percentage is capped at 50 and only
/// where `allow_pct`. A radius token (`--gp-r-*`) is accepted as a length too.
fn length_ok(tok: &str, signed: bool, max_px: f32, allow_pct: bool) -> bool {
    if tok.starts_with("var(") {
        return parse_var_in(tok, ALLOWED_RADIUS_TOKENS)
            .is_some_and(|(_, fallback)| fallback.is_none());
    }
    if tok == "0" {
        return true;
    }
    let Some((n, unit)) = split_number(tok) else {
        return false;
    };
    if !signed && n < 0.0 {
        return false;
    }
    let a = n.abs();
    match unit {
        "px" | "pt" => a <= max_px,
        "em" | "rem" | "ch" => a <= max_px / 8.0,
        "%" => allow_pct && a <= 50.0,
        _ => false,
    }
}

fn lengths_ok(
    v: &str,
    count: std::ops::RangeInclusive<usize>,
    signed: bool,
    max_px: f32,
    pct: bool,
) -> bool {
    split_spaces(v).is_some_and(|toks| {
        count.contains(&toks.len()) && toks.iter().all(|t| length_ok(t, signed, max_px, pct))
    })
}

fn shadow_ok(v: &str, inset_allowed: bool, max_lengths: usize) -> bool {
    if v == "none" {
        return true;
    }
    let Some(items) = split_top_level(v, ',') else {
        return false;
    };
    items.len() <= 4
        && items.iter().all(|item| {
            let Some(toks) = split_spaces(item) else {
                return false;
            };
            let (mut lengths, mut colors, mut insets) = (0usize, 0usize, 0usize);
            for tok in toks {
                if tok == "inset" {
                    insets += 1;
                } else if valid_color(tok, 0) {
                    colors += 1;
                } else if length_ok(tok, lengths < 2, 8.0, false) {
                    // The two offsets may be negative; blur and spread may not.
                    // All of them stop at 8px.
                    lengths += 1;
                } else {
                    return false;
                }
            }
            (2..=max_lengths).contains(&lengths)
                && colors <= 1
                && insets <= usize::from(inset_allowed)
        })
}

fn gradient_token_ok(tok: &str) -> bool {
    if valid_color(tok, 0) || GRADIENT_WORDS.contains(&tok) {
        return true;
    }
    split_number(tok).is_some_and(|(n, unit)| match unit {
        "%" => (-100.0..=200.0).contains(&n),
        "deg" | "turn" | "rad" | "grad" => n.abs() <= 3600.0,
        "px" | "em" | "rem" => n.abs() <= 2000.0,
        _ => false,
    })
}

fn gradient_ok(s: &str) -> bool {
    for name in ["linear-gradient", "radial-gradient", "conic-gradient"] {
        if let Some(rest) = s.strip_prefix(name) {
            let Some(inner) = rest.strip_prefix('(').and_then(|r| r.strip_suffix(')')) else {
                return false;
            };
            let Some(args) = split_top_level(inner, ',') else {
                return false;
            };
            return (2..=12).contains(&args.len())
                && args.iter().all(|arg| {
                    split_spaces(arg).is_some_and(|toks| {
                        !toks.is_empty()
                            && toks.len() <= 4
                            && toks.iter().all(|t| gradient_token_ok(t))
                    })
                });
        }
    }
    false
}

/// Colour layers and gradients only: no url(), no image-set().
fn background_ok(v: &str) -> bool {
    split_top_level(v, ',').is_some_and(|layers| {
        layers.len() <= 4
            && layers.iter().all(|layer| {
                let layer = layer.trim();
                valid_color(layer, 0) || gradient_ok(layer)
            })
    })
}

/// Local family names only, re-serialised quoted: nothing in a name can end
/// the declaration or start another one.
fn font_family_value(v: &str) -> Option<String> {
    if v.len() > 256 {
        return None;
    }
    let names: Vec<&str> = v.split(',').collect();
    if names.len() > 8 {
        return None;
    }
    let mut out = Vec::new();
    for raw in names {
        let raw = raw.trim();
        let unquoted = [('"', '"'), ('\'', '\'')]
            .iter()
            .find_map(|(open, close)| raw.strip_prefix(*open).and_then(|r| r.strip_suffix(*close)))
            .unwrap_or(raw)
            .trim();
        let plain = !unquoted.is_empty()
            && unquoted.len() <= 64
            && unquoted
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b' ' || b == b'-');
        if !plain
            || !(GENERIC_FAMILIES.contains(&unquoted) || APP_FONT_FAMILIES.contains(&unquoted))
        {
            return None;
        }
        out.push(if GENERIC_FAMILIES.contains(&unquoted) {
            unquoted.to_string()
        } else {
            format!("\"{unquoted}\"")
        });
    }
    Some(out.join(", "))
}

fn line_height_ok(v: &str) -> bool {
    if v == "normal" {
        return true;
    }
    split_number(v).is_some_and(|(n, unit)| match unit {
        "" | "em" | "rem" => (0.8..=3.0).contains(&n),
        "px" | "pt" => (8.0..=96.0).contains(&n),
        "%" => (80.0..=300.0).contains(&n),
        _ => false,
    })
}

fn words_ok(v: &str, words: &[&str], count: std::ops::RangeInclusive<usize>) -> bool {
    split_spaces(v)
        .is_some_and(|toks| count.contains(&toks.len()) && toks.iter().all(|t| words.contains(t)))
}

/// The value to emit for `prop`, or None when it is outside that property's
/// grammar. `v` is already escape-decoded and lower-cased, so what is checked
/// is exactly what is written.
fn validate_value(prop: &str, v: &str) -> Option<String> {
    if prop == "font-family" {
        return font_family_value(v);
    }
    let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
    if ALLOWED_COLOR_TOKENS.contains(&prop) {
        return parse_rgb_triplet(&v).map(|_| v);
    }
    let colors = |count: std::ops::RangeInclusive<usize>| {
        split_spaces(&v)
            .is_some_and(|t| count.contains(&t.len()) && t.iter().all(|c| valid_color(c, 0)))
    };
    let ok = match prop {
        "color" => visible_text_color(&v),
        "background" => background_ok(&v),
        "background-color" | "outline-color" | "text-decoration-color" => valid_color(&v, 0),
        "accent-color" | "caret-color" => v == "auto" || valid_color(&v, 0),
        "border-color" => colors(1..=4),
        "border-radius" => lengths_ok(&v, 1..=4, false, 64.0, true),
        "border-width" => split_spaces(&v).is_some_and(|toks| {
            (1..=4).contains(&toks.len())
                && toks.iter().all(|t| {
                    matches!(*t, "thin" | "medium" | "thick") || length_ok(t, false, 8.0, false)
                })
        }),
        "border-style" => words_ok(&v, BORDER_STYLES, 1..=4),
        "box-shadow" => shadow_ok(&v, true, 4),
        "text-shadow" => shadow_ok(&v, false, 3),
        "font-weight" => {
            matches!(v.as_str(), "normal" | "bold" | "bolder" | "lighter")
                || v.parse::<u16>().is_ok_and(|w| (1..=1000).contains(&w))
        }
        "font-style" => matches!(v.as_str(), "normal" | "italic" | "oblique"),
        "letter-spacing" => v == "normal" || length_ok(&v, false, 24.0, false),
        "line-height" => line_height_ok(&v),
        // Absolute units only, at most 24px: a percentage or a huge padding pushes
        // the content of a pane out of view.
        "padding" => lengths_ok(&v, 1..=4, false, 24.0, false),
        "gap" => lengths_ok(&v, 1..=2, false, 24.0, false),
        other if other.starts_with("padding-") => lengths_ok(&v, 1..=1, false, 24.0, false),
        other if other.ends_with("-radius") => lengths_ok(&v, 1..=2, false, 64.0, true),
        other if other.ends_with("-color") => valid_color(&v, 0),
        other if other.ends_with("-width") => {
            matches!(v.as_str(), "thin" | "medium" | "thick") || length_ok(&v, false, 8.0, false)
        }
        other if other.ends_with("-style") => words_ok(&v, BORDER_STYLES, 1..=1),
        _ => false,
    };
    // Last gate, on the text that will be written.
    let safe = v
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b" #.%,()/+-_".contains(&b));
    (ok && safe).then_some(v)
}

fn strip_important(v: &str) -> (String, bool) {
    let v = v.trim();
    if let Some(rest) = v.strip_suffix("important") {
        if let Some(value) = rest.trim_end().strip_suffix('!') {
            return (value.trim_end().to_string(), true);
        }
    }
    (v.to_string(), false)
}

fn srgb_channel_linear(c: u8) -> f64 {
    let s = f64::from(c) / 255.0;
    if s <= 0.03928 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(rgb: [u8; 3]) -> f64 {
    0.2126 * srgb_channel_linear(rgb[0])
        + 0.7152 * srgb_channel_linear(rgb[1])
        + 0.0722 * srgb_channel_linear(rgb[2])
}

fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    let l1 = relative_luminance(a);
    let l2 = relative_luminance(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn shipped_default(mode: ThemeMode, token: &str) -> Option<[u8; 3]> {
    let table = match mode {
        ThemeMode::Dark => SHIPPED_DARK_DEFAULTS,
        ThemeMode::Light => SHIPPED_LIGHT_DEFAULTS,
    };
    table.iter().find(|(k, _)| *k == token).map(|(_, rgb)| *rgb)
}

/// Checks overridden `--c-*` text/background pairs against WCAG AA (4.5:1) and
/// appends warnings when contrast drops below the threshold.
fn check_palette_contrast(
    theme_mode: Option<ThemeMode>,
    overrides: &[(String, [u8; 3])],
    warnings: &mut Vec<String>,
) {
    if overrides.is_empty() {
        return;
    }
    let mut map = std::collections::BTreeMap::<&str, [u8; 3]>::new();
    for (k, rgb) in overrides {
        map.insert(k.as_str(), *rgb);
    }
    const PAIRS: &[(&str, &str)] = &[
        ("--c-text", "--c-bg"),
        ("--c-text", "--c-surface"),
        ("--c-text", "--c-surface-hover"),
        ("--c-text-muted", "--c-bg"),
        ("--c-text-muted", "--c-surface"),
        ("--c-on-accent", "--c-accent"),
    ];
    for &(fg_key, bg_key) in PAIRS {
        let fg_ov = map.get(fg_key).copied();
        let bg_ov = map.get(bg_key).copied();
        let (fg, bg) = match (fg_ov, bg_ov) {
            (Some(f), Some(b)) => (f, b),
            (Some(f), None) => match theme_mode.and_then(|m| shipped_default(m, bg_key)) {
                Some(b) => (f, b),
                None => continue,
            },
            (None, Some(b)) => match theme_mode.and_then(|m| shipped_default(m, fg_key)) {
                Some(f) => (f, b),
                None => continue,
            },
            (None, None) => continue,
        };
        let ratio = contrast_ratio(fg, bg);
        if ratio < WCAG_AA_TEXT_MIN {
            warnings.push(format!(
                "Low contrast ({ratio:.1}:1, WCAG AA requires {WCAG_AA_TEXT_MIN:.1}:1) between {fg_key} and {bg_key}"
            ));
        }
    }
}

struct SanitizedDecls {
    regular: String,
    palette: String,
    palette_values: Vec<(String, [u8; 3])>,
}

fn sanitize_declarations(body: &str, warnings: &mut Vec<String>) -> Result<SanitizedDecls, String> {
    if let Some(reason) = contains_forbidden_token(body) {
        return Err(reason.into());
    }
    if normalized_for_inspection(body).contains(['{', '}']) {
        return Err("A brace inside a declaration is not allowed in mod CSS".into());
    }
    let mut kept_regular = Vec::new();
    let mut kept_palette = Vec::new();
    let mut palette_values = Vec::new();
    for decl in split_declarations(body)? {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((prop_raw, val_raw)) = trimmed.split_once(':') else {
            warnings.push(format!("Skipped malformed CSS declaration '{trimmed}'"));
            continue;
        };
        let prop_raw = prop_raw.trim();
        // The property name is judged as written: an escape in a name is how a
        // forbidden property is spelled past a list, so any escape is refused.
        if prop_raw.is_empty()
            || !prop_raw
                .bytes()
                .all(|b| b.is_ascii_alphabetic() || b == b'-')
        {
            warnings.push(format!(
                "Removed a declaration whose property name is not plain letters and hyphens: '{}'",
                prop_raw.chars().take(40).collect::<String>()
            ));
            continue;
        }
        let prop = prop_raw.to_ascii_lowercase();
        let is_allowed_color_var = ALLOWED_COLOR_TOKENS.contains(&prop.as_str());
        if prop.starts_with("--") {
            if !is_allowed_color_var {
                warnings.push(format!(
                    "Removed custom property '{prop}': a mod may not define one"
                ));
                continue;
            }
        } else if !property_allowed(&prop) {
            warnings.push(format!("Removed '{prop}': a mod may only theme (colours, borders, shadows, fonts, padding)"));
            continue;
        }
        let decoded = normalized_for_inspection(val_raw.trim());
        let (value, important) = strip_important(&decoded);
        if is_allowed_color_var && important {
            warnings.push(format!(
                "Removed '{prop}': !important is not allowed on palette token overrides"
            ));
            continue;
        }
        if value.len() > MAX_VALUE_BYTES {
            warnings.push(format!("Removed '{prop}': value is too long"));
            continue;
        }
        match validate_value(&prop, &value) {
            Some(v) => {
                if is_allowed_color_var {
                    if let Some(rgb) = parse_rgb_triplet(&v) {
                        palette_values.push((prop.clone(), rgb));
                    }
                    kept_palette.push(format!("{prop}: {v}"));
                } else {
                    kept_regular.push(format!(
                        "{prop}: {v}{}",
                        if important { " !important" } else { "" }
                    ));
                }
            }
            None => warnings.push(format!(
                "Removed '{prop}': value is outside what a mod may set"
            )),
        }
    }
    Ok(SanitizedDecls {
        regular: kept_regular.join("; "),
        palette: kept_palette.join("; "),
        palette_values,
    })
}

/// Index of the byte that ends the prelude at \`start\` (a \`{\` or \`;\`), or None
/// at end of input. Strings and escapes are skipped; a stray \`}\` is refused.
fn scan_prelude(css: &str, start: usize) -> Result<Option<usize>, String> {
    let bytes = css.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i)?,
            b'\\' => i += 2,
            b'{' | b';' => return Ok(Some(i)),
            b'}' => return Err("Unbalanced '}' in mod CSS".into()),
            _ => i += 1,
        }
    }
    Ok(None)
}

/// Index of the \`}\` matching the \`{\` just before \`start\`. Braces inside
/// strings or behind a backslash do not count.
fn scan_block_end(css: &str, start: usize) -> Result<usize, String> {
    let bytes = css.as_bytes();
    let (mut i, mut depth) = (start, 1usize);
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                i = skip_string(bytes, i)?;
                continue;
            }
            b'\\' => i += 1,
            b'{' => {
                depth += 1;
                if depth > MAX_BRACE_DEPTH {
                    return Err("Mod CSS is nested too deeply".into());
                }
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    Err("Unbalanced '{' in mod CSS".into())
}

fn sanitize_blocks(css: &str, warnings: &mut Vec<String>, depth: usize) -> Result<String, String> {
    let mut out = String::new();
    let bytes = css.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let Some(end) = scan_prelude(css, i)? else {
            break;
        };
        i = end;
        let prelude = css[start..i].trim();
        if bytes[i] == b';' {
            if prelude.starts_with('@') {
                warnings.push(format!("Blocked top-level at-rule '{prelude}'"));
            }
            i += 1;
            continue;
        }

        let block_start = i + 1;
        let block_end = scan_block_end(css, block_start)?;
        let inner = &css[block_start..block_end];
        i = block_end + 1;

        if prelude.starts_with('@') {
            let prelude_lower = normalized_for_inspection(prelude);
            let plain = prelude.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b' ' | b'(' | b')' | b',' | b':' | b'.' | b'<' | b'>' | b'=' | b'-' | b'@'
                    )
            });
            if plain
                && (prelude_lower.starts_with("@media") || prelude_lower.starts_with("@supports"))
            {
                if depth + 1 > MAX_AT_RULE_DEPTH {
                    return Err("@media/@supports are nested too deeply".into());
                }
                let inner_sanitized = sanitize_blocks(inner, warnings, depth + 1)?;
                if !inner_sanitized.trim().is_empty() {
                    out.push_str(prelude);
                    out.push_str(" {\n");
                    out.push_str(&inner_sanitized);
                    out.push_str("}\n");
                }
            } else {
                warnings.push(format!("Blocked at-rule '{prelude}'"));
            }
            continue;
        }

        match scope_selector_list(prelude) {
            Ok(scoped) => {
                let decls = sanitize_declarations(inner, warnings)?;
                check_palette_contrast(scoped.theme_mode, &decls.palette_values, warnings);
                if !decls.palette.is_empty() {
                    out.push_str(&scoped.palette);
                    out.push_str(" { ");
                    out.push_str(&decls.palette);
                    out.push_str(" }\n");
                }
                if !decls.regular.is_empty() {
                    out.push_str(&scoped.regular);
                    out.push_str(" { ");
                    out.push_str(&decls.regular);
                    out.push_str(" }\n");
                }
            }
            Err(reason) => warnings.push(reason),
        }
    }

    Ok(out)
}

pub fn sanitize_mod_css(raw: &str) -> Result<CssSanitizeResult, String> {
    if raw.len() > MAX_MOD_CSS_BYTES {
        return Err(format!(
            "Mod CSS exceeds {} byte maximum ({} bytes)",
            MAX_MOD_CSS_BYTES,
            raw.len()
        ));
    }
    let no_comments = strip_css_comments(raw)?;
    if let Some(reason) = contains_forbidden_token(&no_comments) {
        return Err(reason.into());
    }
    let mut warnings = Vec::new();
    let css = sanitize_blocks(&no_comments, &mut warnings, 0)?;
    Ok(CssSanitizeResult { css, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "[data-waylode-moddable=\"true\"]";
    const GUARD: &str = ":not([data-waylode-protected], [data-waylode-protected] *)";

    /// Every rule in the output starts with the moddable root.
    fn assert_all_scoped(css: &str) {
        for line in css.lines().filter(|l| l.contains('{')) {
            assert!(
                line.starts_with(&format!("{ROOT} "))
                    || line.starts_with("@media")
                    || line.starts_with("@supports"),
                "unscoped rule: {line}"
            );
        }
    }

    /// One declaration in a rule, after sanitising: the output CSS.
    fn decl(declaration: &str) -> String {
        sanitize_mod_css(&format!(".gp-card {{ {declaration} }}"))
            .unwrap()
            .css
    }

    /// The declaration does not survive: the sheet is refused, or the declaration is
    /// dropped with a warning.
    fn dropped(declaration: &str) {
        if let Ok(res) = sanitize_mod_css(&format!(".gp-card {{ {declaration} }}")) {
            assert!(res.css.is_empty(), "kept: {declaration} -> {}", res.css);
            assert!(!res.warnings.is_empty(), "no warning for: {declaration}");
        }
    }

    fn kept(declaration: &str, expected: &str) {
        assert_eq!(
            decl(declaration).trim(),
            format!("{ROOT} .gp-card{GUARD} {{ {expected} }}")
        );
    }

    #[test]
    fn blocks_url_import_and_escape_obfuscated_expression() {
        assert!(sanitize_mod_css("@import 'https://evil.test/x.css';").is_err());
        assert!(sanitize_mod_css(".gp-card { background: url(https://evil.test/x); }").is_err());
        assert!(sanitize_mod_css(".gp-card { width: ex\\70 ression(alert(1)); }").is_err());
        assert!(
            sanitize_mod_css("/* sneaky */\n.gp-card { background: j\\61vascript:alert(1); }")
                .is_err()
        );
    }

    #[test]
    fn scopes_rules_to_moddable_and_strips_protected_selectors() {
        let input = r#"
            [data-waylode-protected="true"] { display: none !important; }
            body { opacity: 0; }
            .gp-card, .gp-chip { border-width: 2px; z-index: 9999; }
        "#;
        let res = sanitize_mod_css(input).unwrap();
        assert!(!res.css.contains("[data-waylode-protected=\"true\"] {"));
        assert!(!res.css.contains("body {"));
        assert!(res.css.contains(&format!("{ROOT} .gp-card")));
        assert!(res.css.contains("border-width: 2px"));
        assert!(!res.css.contains("z-index") && !res.css.contains("9999"));
        assert!(!res.warnings.is_empty());
    }

    #[test]
    fn handles_media_queries_recursively() {
        let res =
            sanitize_mod_css("@media (min-width: 900px) { .gp-pane { padding: 8px; } }").unwrap();
        assert!(res.css.contains("@media (min-width: 900px)"));
        assert!(res.css.contains(&format!("{ROOT} .gp-pane")));
    }

    #[test]
    fn a_quoted_brace_cannot_close_the_block_and_unscope_what_follows() {
        let payload = ".a { content: \"{\" } body{display:none} \"}\" }";
        assert!(sanitize_mod_css(payload).is_err());
        for variant in [
            ".a { content: '{' } body{display:none} '}' }",
            ".a { content: \"\\\"{\" } body{display:none} \"}\" }",
            ".a { content: \"\\7b\" } body{display:none} \"\\7d\" }",
            ".a { content: \"\\{\" } body{display:none}",
            ".a { content: \"}\" } body{display:none}",
            ".a { content: \"a;b\" }",
            ".a { color: red; } } body{display:none}",
            ".a { content: \"unterminated } body{display:none}",
        ] {
            assert!(sanitize_mod_css(variant).is_err(), "accepted: {variant}");
        }
    }

    #[test]
    fn an_escaped_quote_does_not_end_a_string_early() {
        let res = sanitize_mod_css(".a { font-family: \"x\\\"y\"; } body { color: red }").unwrap();
        assert_all_scoped(&res.css);
        assert!(!res.css.contains("body"));
        assert!(
            !res.css.contains("font-family"),
            "a quote in a family name is refused"
        );
    }

    #[test]
    fn a_comment_cannot_hide_a_brace_from_the_scanner() {
        let res = sanitize_mod_css(".a { /* } */ color: red } body{display:none}").unwrap();
        assert_all_scoped(&res.css);
        assert!(res.css.contains("color: red"));
        assert!(!res.css.contains("body"));
        let res =
            sanitize_mod_css(".a { font-family: \"/*\"; color: red } .b { color: blue } /* */")
                .unwrap();
        assert!(res.css.contains("color: blue"));
    }

    #[test]
    fn every_selector_is_scoped_even_when_it_names_the_root_attribute() {
        let res = sanitize_mod_css("[data-waylode-moddable] .x { color: red }").unwrap();
        assert!(res
            .css
            .starts_with(&format!("{ROOT} [data-waylode-moddable] .x")));
        for escape in [
            ":not([data-waylode-moddable]) [role=dialog]{color:red}",
            ":not(.x) .y{color:red}",
            ":has(.x) .y{color:red}",
            ":is(body) .y{color:red}",
            ":root .y{color:red}",
            "html .y{color:red}",
            "body .y{color:red}",
            "* .y{color:red}",
            "> .y{color:red}",
            "+ .y{color:red}",
            "~ .y{color:red}",
            ".gp-card, body{color:red}",
            "[class*=sett] .y{color:red}",
            "[data-tour^=pal] .y{color:red}",
            "[data-tour$=bar] .y{color:red}",
            "[class~=gp-scrim] .y{color:red}",
            "[lang|=en] .y{color:red}",
        ] {
            let res = sanitize_mod_css(escape).unwrap();
            assert!(res.css.is_empty(), "kept: {escape} -> {}", res.css);
            assert!(!res.warnings.is_empty());
        }
    }

    #[test]
    fn recovery_doors_and_dialogs_cannot_be_targeted() {
        for sel in [
            "[role=dialog]",
            "[role=\"alertdialog\"]",
            ".gp-scrim",
            ".settings-modal",
            ".command-palette",
            ".alert-strip",
            ".shortcuts-modal",
            "#settings-modal-title",
        ] {
            let res = sanitize_mod_css(&format!("{sel} {{ color: red }}")).unwrap();
            assert!(res.css.is_empty(), "kept: {sel}");
        }
    }

    #[test]
    fn nth_functions_are_the_only_selector_arguments() {
        let res = sanitize_mod_css(".gp-card:nth-child(2n+1) { color: red }").unwrap();
        assert!(res.css.contains(":nth-child(2n+1)"));
        assert!(sanitize_mod_css(".gp-card:lang(en) { color: red }")
            .unwrap()
            .css
            .is_empty());
    }

    // ---- the declaration allowlist --------------------------------------

    #[test]
    fn every_bypass_from_the_review_is_dropped() {
        for bypass in [
            "position: fixed",
            "posit\\69on: fixed",
            "position: relative; top: -100vh",
            "z-ind\\65x: 9999",
            "pointer-ev\\65nts: none",
            "--h: none; display: var(--h)",
            "display: none",
            "visibility: hidden",
            "opacity: 0",
            "transform: scale(.01)",
            "transform: scaleX(0)",
            "transform: matrix(0, 0, 0, 0, 0, 0)",
            "scale: 0.0",
            "translate: 9999px",
            "rotate: 90deg",
            "filter: opacity(0)",
            "clip-path: inset(50%)",
            "mask: linear-gradient(black, transparent)",
            "width: 0; height: 0; overflow: hidden",
            "font-size: 0",
            "content: \"x\"",
            "margin: -9999px",
            "top: -100vh",
            "inset: 0",
            "animation: x 1s",
            "transition: all 1s",
            "overflow: hidden",
            "min-width: 100vw",
            "max-height: 0",
        ] {
            dropped(bypass);
        }
    }

    #[test]
    fn a_property_name_with_an_escape_or_odd_characters_is_refused() {
        dropped("c\\6flor: red");
        dropped("colo\\72: red");
        dropped("co lor: red");
        dropped("color9: red");
        dropped("-webkit-text-fill-color: transparent");
        dropped("-x: red");
    }

    #[test]
    fn a_mod_may_not_define_a_custom_property_or_read_one_outside_the_theme() {
        dropped("--accent: red");
        dropped("--h: none");
        dropped("color: var(--not-a-token)");
        dropped("color: var(--h)");
        dropped("color: var(--c-accent)");
        dropped("background-color: var(--c-surface, #fff)");
        dropped("background-color: rgb(var(--c-accent, var(--h)))");
        dropped("padding: var(--c-bg)");
        kept("color: rgb(var(--c-accent))", "color: rgb(var(--c-accent))");
        kept(
            "background-color: rgb(var(--c-surface, 20 26 41))",
            "background-color: rgb(var(--c-surface, 20 26 41))",
        );
        kept(
            "background-color: rgb(var(--c-accent) / 0.2)",
            "background-color: rgb(var(--c-accent) / 0.2)",
        );
    }

    #[test]
    fn colour_values_follow_a_strict_grammar() {
        kept("color: #fff", "color: #fff");
        kept("color: #A0B1C2", "color: #a0b1c2");
        kept(
            "background-color: rgb(1, 2, 3)",
            "background-color: rgb(1, 2, 3)",
        );
        kept(
            "background-color: rgba(1 2 3 / 50%)",
            "background-color: rgba(1 2 3 / 50%)",
        );
        kept(
            "background-color: hsl(120deg 40% 50%)",
            "background-color: hsl(120deg 40% 50%)",
        );
        kept(
            "background-color: oklch(0.6 0.1 200)",
            "background-color: oklch(0.6 0.1 200)",
        );
        kept("border-color: red blue", "border-color: red blue");
        for bad in [
            "color: rgb(0 0 0 / none)",
            "background-color: rgb(none 0 0)",
            "background-color: hsl(0 0% 0% / none)",
            "color: calc(1 + 2)",
            "color: env(x)",
            "color: attr(x)",
            "background-color: rgb(var(--h), 0, 0)",
            "color: rgb(1, 2)",
            "color: rgb(1, 2, 3, 4, 5)",
            "color: #12",
            "color: #ggg",
            "color: notacolour",
            "color: red blue",
            "background-color: rgb(1 2 3 / calc(1))",
        ] {
            dropped(bad);
        }
    }

    #[test]
    fn text_cannot_be_made_invisible() {
        dropped("color: transparent");
        dropped("color: #0000");
        dropped("color: #ffffff00");
        dropped("color: rgba(0, 0, 0, 0)");
        dropped("color: rgb(0 0 0 / 0%)");
        dropped("color: hsla(0, 0%, 0%, .1)");
        kept("color: rgba(0, 0, 0, 0.9)", "color: rgba(0, 0, 0, 0.9)");
        // A transparent background is just a background.
        kept(
            "background-color: transparent",
            "background-color: transparent",
        );
    }

    #[test]
    fn backgrounds_are_colours_and_gradients_only() {
        kept("background: #123", "background: #123");
        kept(
            "background: linear-gradient(to right, red 0%, blue 100%)",
            "background: linear-gradient(to right, red 0%, blue 100%)",
        );
        kept(
            "background: linear-gradient(45deg, rgb(var(--c-bg)), rgb(var(--c-surface)))",
            "background: linear-gradient(45deg, rgb(var(--c-bg)), rgb(var(--c-surface)))",
        );
        dropped("background: linear-gradient(45deg, var(--c-bg), var(--c-surface))");
        for bad in [
            "background: image-set(\"a.png\" 1x)",
            "background: linear-gradient(red)",
            "background: linear-gradient(red, calc(1px))",
            "background: linear-gradient(red, blue",
            "background: linear-gradient(red, blue)(x)",
            "background: none",
            "background: red url",
            "background: repeating-linear-gradient(red, blue)",
        ] {
            dropped(bad);
        }
    }

    #[test]
    fn lengths_need_units_and_stay_non_negative_and_bounded() {
        kept("padding: 8px 4px", "padding: 8px 4px");
        kept("padding-left: 0", "padding-left: 0");
        kept("border-radius: 6px", "border-radius: 6px");
        kept(
            "border-top-left-radius: 4px 8px",
            "border-top-left-radius: 4px 8px",
        );
        kept("border-width: 1px 2px", "border-width: 1px 2px");
        kept("border-style: solid dashed", "border-style: solid dashed");
        kept("border-top-width: thin", "border-top-width: thin");
        kept("gap: 4px 8px", "gap: 4px 8px");
        kept("padding: var(--gp-r-md)", "padding: var(--gp-r-md)");
        for bad in [
            "padding: -4px",
            "padding: 9999px",
            "padding: 4",
            "padding: calc(1px)",
            "padding: 1vw",
            "padding: 80%",
            "padding: 10%",
            "padding: 25px",
            "padding-left: 5%",
            "gap: 5%",
            "padding: 1px 2px 3px 4px 5px",
            "border-radius: -1px",
            "border-width: 99px",
            "border-style: hidden hidden hidden hidden hidden",
            "gap: 1px 2px 3px",
        ] {
            dropped(bad);
        }
    }

    #[test]
    fn shadows_have_bounded_offsets_and_one_colour() {
        kept(
            "box-shadow: 0 1px 4px rgba(0, 0, 0, 0.3)",
            "box-shadow: 0 1px 4px rgba(0, 0, 0, 0.3)",
        );
        kept(
            "box-shadow: inset 0 0 2px red, 0 0 8px blue",
            "box-shadow: inset 0 0 2px red, 0 0 8px blue",
        );
        kept(
            "text-shadow: 1px 1px 2px #000",
            "text-shadow: 1px 1px 2px #000",
        );
        kept("box-shadow: none", "box-shadow: none");
        for bad in [
            "box-shadow: 0 0 9999px red",
            "box-shadow: 0 0 2px 9px red",
            "box-shadow: 0 0 2px -1px red",
            "box-shadow: 0 0 -2px red",
            "box-shadow: 9px 0 2px red",
            "box-shadow: 0 -9px 2px red",
            "text-shadow: 0 0 9px red",
            "box-shadow: 0 0 2px red blue",
            "box-shadow: 1px",
            "text-shadow: inset 1px 1px 2px red",
            "box-shadow: 0 0 0 0 0",
            "box-shadow: 0 0 2px url(x)",
        ] {
            dropped(bad);
        }
    }

    #[test]
    fn fonts_are_local_names_in_a_strict_charset() {
        // Generic families and the fonts the app's own stacks name; no other name.
        kept(
            "font-family: Menlo, monospace",
            "font-family: \"menlo\", monospace",
        );
        kept(
            "font-family: \"Courier New\", ui-monospace",
            "font-family: \"courier new\", ui-monospace",
        );
        kept(
            "font-family: system-ui, sans-serif",
            "font-family: system-ui, sans-serif",
        );
        for arbitrary in [
            "Inter",
            "\"JetBrains Mono\"",
            "Comic Sans MS",
            "Menlo, Inter",
        ] {
            dropped(&format!("font-family: {arbitrary}"));
        }
        kept("font-weight: 600", "font-weight: 600");
        kept("font-weight: bold", "font-weight: bold");
        kept("font-style: italic", "font-style: italic");
        kept("letter-spacing: 0.05em", "letter-spacing: 0.05em");
        kept("line-height: 1.4", "line-height: 1.4");
        for bad in [
            "font-family: x}body{",
            "font-family: \"x\\\"y\"",
            "font-family: Inter/*",
            "font-family: a, b, c, d, e, f, g, h, i",
            "font-weight: 99999",
            "font-weight: heavy",
            "font-style: expression(1)",
            "letter-spacing: 99px",
            "letter-spacing: -1px",
            "letter-spacing: -0.2em",
            "letter-spacing: 25px",
            "line-height: 0",
            "line-height: 50",
        ] {
            let res = sanitize_mod_css(&format!(".gp-card {{ {bad} }}"));
            if let Ok(res) = res {
                assert!(res.css.is_empty(), "kept: {bad} -> {}", res.css);
            }
        }
    }

    #[test]
    fn important_survives_only_on_an_allowed_value() {
        kept("color: red !important", "color: red !important");
        kept("color: red ! important", "color: red !important");
        dropped("display: none !important");
    }

    // ---- depth and robustness --------------------------------------------

    #[test]
    fn at_rule_nesting_is_capped_and_thousands_of_levels_are_an_error_not_a_crash() {
        let shallow = "@media (min-width: 1px) { @media (min-width: 2px) { @media (min-width: 3px) { .a { color: red } } } }";
        assert!(sanitize_mod_css(shallow).is_ok());
        let too_deep = "@media (min-width: 1px) { @media (min-width: 2px) { @media (min-width: 3px) { @media (min-width: 4px) { .a { color: red } } } } }";
        assert!(sanitize_mod_css(too_deep).is_err());
        let thousands = format!(
            "{}.a {{ color: red }}{}",
            "@media (min-width: 1px) {".repeat(9000),
            "}".repeat(9000)
        );
        assert!(sanitize_mod_css(&thousands).is_err());
        let unbalanced = "@media (min-width: 1px) {".repeat(9000);
        assert!(sanitize_mod_css(&unbalanced).is_err());
        let parens = format!(
            ".a {{ color: {}red{} }}",
            "var(".repeat(9000),
            ")".repeat(9000)
        );
        let res = sanitize_mod_css(&parens).unwrap();
        assert!(res.css.is_empty());
    }

    #[test]
    fn hostile_bytes_never_panic() {
        for input in [
            "\\",
            ".a { color: \\",
            ".a { color: \"\\é\" }",
            "é{ color: red }",
            ".é { color: red }",
            "/*",
            ".a { /* é */ color: red }",
            "{",
            "}",
            "@media {",
            "@media (a) { .a { color: red",
            "\u{0}.a { color: red }",
        ] {
            let _ = sanitize_mod_css(input);
        }
    }

    #[test]
    fn the_total_byte_cap_still_applies() {
        let big = format!(".a {{ color: red }}{}", " ".repeat(MAX_MOD_CSS_BYTES));
        assert!(sanitize_mod_css(&big).is_err());
    }

    #[test]
    fn only_four_pseudo_elements_are_allowed_and_never_a_vendor_one() {
        for bad in [
            ".gp-card::-webkit-scrollbar",
            ".gp-card::-webkit-scrollbar-thumb",
            ".gp-card::-moz-selection",
            ".gp-card::-moz-focus-inner",
            ".gp-card::marker",
            ".gp-card::backdrop",
            ".gp-card::part(x)",
            ".gp-card::first-line",
            ".gp-card:before",
            ".gp-card:after",
            ".gp-card:first-letter",
            ".gp-card:-webkit-autofill",
            ".gp-card:-moz-focusring",
        ] {
            let res = sanitize_mod_css(&format!("{bad} {{ color: red }}")).unwrap();
            assert!(res.css.is_empty(), "kept: {bad} -> {}", res.css);
        }
        for good in ["before", "after", "placeholder", "selection"] {
            let res = sanitize_mod_css(&format!(".gp-card::{good} {{ color: red }}")).unwrap();
            assert!(
                res.css.contains(&format!("{ROOT} .gp-card{GUARD}::{good}")),
                "{good}: {}",
                res.css
            );
        }
    }

    #[test]
    fn no_selector_can_have_a_recovery_door_or_its_children_as_its_subject() {
        let res =
            sanitize_mod_css(".gp-icon-btn, .gp-keycap span { background-color: red }").unwrap();
        // Every selector of the list carries the guard, so a rule written for a
        // door's class never matches the door.
        assert_eq!(res.css.matches(GUARD).count(), 2, "{}", res.css);
        // A mod cannot name the attribute itself or reach it with another operator.
        for bad in [
            "[data-waylode-protected] { color: red }",
            "[data-waylode-protected=\"true\"] .x { color: red }",
            ".x[data-waylode-protected] { color: red }",
        ] {
            assert!(sanitize_mod_css(bad).unwrap().css.is_empty(), "{bad}");
        }
    }

    #[test]
    fn rgb_var_color_tokens_and_alpha_floor_are_enforced() {
        kept("color: rgb(var(--c-text))", "color: rgb(var(--c-text))");
        kept(
            "color: rgb(var(--c-text) / 0.5)",
            "color: rgb(var(--c-text) / 0.5)",
        );
        kept(
            "color: rgb(var(--c-text) / 30%)",
            "color: rgb(var(--c-text) / 30%)",
        );
        kept(
            "background-color: rgb(var(--c-accent) / 0.2)",
            "background-color: rgb(var(--c-accent) / 0.2)",
        );
        kept(
            "background-color: rgba(var(--c-accent) / 20%)",
            "background-color: rgba(var(--c-accent) / 20%)",
        );
        kept(
            "border-color: rgb(var(--c-border)) rgb(var(--c-accent) / 0.4)",
            "border-color: rgb(var(--c-border)) rgb(var(--c-accent) / 0.4)",
        );
        for bad in [
            "color: var(--c-accent)",
            "color: var(--c-text)",
            "background-color: var(--c-bg)",
            "color: rgb(var(--c-text) / 0)",
            "color: rgb(var(--c-text) / 0.1)",
            "color: rgb(var(--c-text) / 29%)",
            "color: rgb(var(--c-text) / none)",
            "background-color: rgb(var(--gp-r-md))",
            "background-color: rgb(var(--h))",
            "background-color: rgb(var(--c-bg) 0 0)",
            "background-color: rgb(var(--c-bg), 0.5)",
            "background-color: rgb(var(--c-bg) / calc(0.5))",
            "background-color: rgb(var(--c-bg) / -0.5)",
            "background-color: hsl(var(--c-accent))",
            "background-color: oklch(var(--c-accent))",
            "background-color: rgb(var(--c-bg, #112233))",
            "background-color: rgb(var(--c-bg, 300 0 0))",
        ] {
            dropped(bad);
        }
    }

    #[test]
    fn allowlisted_palette_triplets_pass_and_invalid_values_are_dropped() {
        let res = sanitize_mod_css(
            ".dark { --c-bg: 18 20 30; --c-accent: 110 180 255; }\n\
             .light { --c-bg: 248 249 252; --c-text: 24 30 48; }\n\
             .dark .gp-badge { background-color: rgb(var(--c-accent) / 0.2); }",
        )
        .unwrap();
        assert!(res.warnings.is_empty(), "warnings: {:?}", res.warnings);
        assert!(
            res.css.contains(&format!(
                "html.dark:not([data-custom-theme=\"true\"]) {ROOT}{GUARD} {{ --c-bg: 18 20 30; --c-accent: 110 180 255 }}"
            )),
            "css: {}",
            res.css
        );
        assert!(
            res.css.contains(&format!(
                "html.light:not([data-custom-theme=\"true\"]) {ROOT}{GUARD} {{ --c-bg: 248 249 252; --c-text: 24 30 48 }}"
            )),
            "css: {}",
            res.css
        );
        assert!(
            res.css.contains(&format!(
                "html.dark {ROOT} .gp-badge{GUARD} {{ background-color: rgb(var(--c-accent) / 0.2) }}"
            )),
            "css: {}",
            res.css
        );

        // Every one of the 14 allowlisted --c-* tokens is accepted with a valid triplet.
        assert_eq!(ALLOWED_COLOR_TOKENS.len(), 14);
        for token in ALLOWED_COLOR_TOKENS {
            let single = sanitize_mod_css(&format!(".gp-card {{ {token}: 18 20 30 }}")).unwrap();
            assert!(
                single.css.contains(&format!(
                    "html:not([data-custom-theme=\"true\"]) {ROOT} .gp-card{GUARD} {{ {token}: 18 20 30 }}"
                )),
                "token {token}: {}",
                single.css
            );
        }

        // Malformed triplets, !important, and non-allowlisted custom properties are dropped.
        for bad in [
            "--h: none",
            "--gp-r-md: 8px",
            "--c-on-ok: 0 0 0",
            "--c-bg: 300 0 0",
            "--c-bg: -1 0 0",
            "--c-bg: +1 0 0",
            "--c-bg: 18.5 20 30",
            "--c-bg: 18px 20 30",
            "--c-bg: 18, 20, 30",
            "--c-bg: #112233",
            "--c-bg: rgb(1 2 3)",
            "--c-bg: var(--c-surface)",
            "--c-bg: 18 20",
            "--c-bg: 18 20 30 40",
            "--c-bg: 18 20 30 !important",
        ] {
            dropped(bad);
        }
        assert!(sanitize_mod_css(".dark { --c-bg: url(https://example.com); }").is_err());
    }

    #[test]
    fn palette_contrast_warnings_fire_below_wcag_aa() {
        let low = sanitize_mod_css(".dark { --c-bg: 30 30 30; --c-text: 45 45 45; }").unwrap();
        assert!(
            low.warnings.iter().any(|w| w.contains("Low contrast")
                && w.contains("--c-text")
                && w.contains("--c-bg")),
            "expected contrast warning, got: {:?}",
            low.warnings
        );

        // Single-sided override in .dark checked against shipped dark --c-text (233 237 248).
        let low_single = sanitize_mod_css(".dark { --c-bg: 240 240 240; }").unwrap();
        assert!(
            low_single
                .warnings
                .iter()
                .any(|w| w.contains("Low contrast")
                    && w.contains("--c-text")
                    && w.contains("--c-bg")),
            "expected contrast warning against shipped dark text, got: {:?}",
            low_single.warnings
        );

        // High-contrast override produces no warnings.
        let high = sanitize_mod_css(".dark { --c-bg: 18 20 30; --c-text: 235 240 250; }").unwrap();
        assert!(
            high.warnings.is_empty(),
            "unexpected warnings: {:?}",
            high.warnings
        );
    }

    #[test]
    fn dark_and_light_prefixes_do_not_bypass_selector_refusal() {
        for bad in [
            ".dark [data-waylode-protected] { --c-bg: 0 0 0 }",
            ".dark .settings-modal { --c-bg: 0 0 0 }",
            ".light body { --c-bg: 255 255 255 }",
            ".dark > .gp-card { --c-bg: 0 0 0 }",
            ".dark * { --c-bg: 0 0 0 }",
        ] {
            let res = sanitize_mod_css(bad).unwrap();
            assert!(res.css.is_empty(), "kept: {bad} -> {}", res.css);
            assert!(!res.warnings.is_empty(), "no warning for: {bad}");
        }
        // Class names merely starting with ".dark" are not treated as the html.dark prefix.
        let res = sanitize_mod_css(".dark-card { color: red }").unwrap();
        assert_eq!(
            res.css.trim(),
            format!("{ROOT} .dark-card{GUARD} {{ color: red }}")
        );
    }
}
