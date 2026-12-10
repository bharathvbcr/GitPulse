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

/// The only workspace chrome regions a mod's CSS may target. Restricting mod
/// rules to these region containers prevents targeting individual buttons,
/// badges, approval cards, or host-load alerts inside them.
pub const ALLOWED_MOD_REGIONS: &[&str] = &[
    "titlebar",
    "statusbar",
    "viewbar",
    "sidebar",
    "workspace",
    "terminal-dock",
    "surface-tasks",
    "surface-fleet",
    "surface-agents",
];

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
    "mavi-approval",
    "data-manvi-chip",
    "data-host-load-trigger",
    "data-terminal-acknowledge",
    "agent-decisions",
    "data-tone",
    "data-variant",
];

/// Pseudo-classes that can reach outside the scope or make a selector's
/// subject something other than its last compound.
const FORBIDDEN_PSEUDOS: &[&str] = &[
    ":not", ":has", ":is", ":where", ":root", ":host", ":scope", ":global", ":matches",
];

/// Parses a single mod selector, accepting only an approved region-root
/// container `[data-waylode-region="<region>"]` with an optional allowed
/// pseudo-element (`::before`, `::after`, `::placeholder`, `::selection`).
fn parse_region_root_selector(sel: &str) -> Result<(&'static str, Option<&'static str>), String> {
    if sel.contains('\\') || sel.contains('/') {
        return Err("escapes and comments are not allowed in a selector".into());
    }
    if sel.contains('{') || sel.contains('}') || sel.contains(';') || sel.contains('@') {
        return Err("a selector may not contain { } ; or @".into());
    }
    let lower = normalized_for_inspection(sel);
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();

    for token in PROTECTED_SELECTOR_TOKENS {
        if compact.contains(token) {
            return Err(
                "targets a protected root, dialog, palette, settings, alert, or supervision surface"
                    .into(),
            );
        }
    }
    for pseudo in FORBIDDEN_PSEUDOS {
        if compact.contains(pseudo) {
            return Err(format!("{pseudo}(…) is not allowed in a selector"));
        }
    }
    if compact.contains(":-") {
        return Err("vendor-prefixed pseudo-classes and elements are not allowed".into());
    }
    for legacy in [":before", ":after", ":first-line", ":first-letter"] {
        for (at, _) in compact.match_indices(legacy) {
            if !compact[..at].ends_with(':') {
                return Err(format!("{legacy} is not allowed; write the :: form"));
            }
        }
    }
    if compact.starts_with(['>', '+', '~', '|']) {
        return Err("a selector may not start with a combinator".into());
    }
    if compact.starts_with('*') {
        return Err("a selector may not start with *".into());
    }

    if !sel.starts_with('[') {
        if sel.chars().any(char::is_whitespace) || sel.contains(['>', '+', '~', '|']) {
            return Err(
                "descendant and sibling combinators are not allowed; target only approved [data-waylode-region=\"...\"] containers"
                    .into(),
            );
        }
        if sel.contains('[') {
            return Err(
                "attribute selectors outside [data-waylode-region=\"...\"] are not allowed".into(),
            );
        }
        return Err(
            "only approved [data-waylode-region=\"...\"] region-root selectors are allowed".into(),
        );
    }

    let Some(close) = sel.find(']') else {
        return Err("unbalanced '[' in selector".into());
    };
    let attr_expr = &sel[1..close];
    let tail = &sel[close + 1..];

    let pseudo = if tail.is_empty() {
        None
    } else if let Some(rest) = tail.strip_prefix("::") {
        if rest.chars().any(char::is_whitespace)
            || rest.contains(['>', '+', '~', '|', '[', ']', '(', ')', '.', '#', ':'])
        {
            return Err(
                "descendant and sibling combinators are not allowed; target only approved [data-waylode-region=\"...\"] containers"
                    .into(),
            );
        }
        match rest.to_ascii_lowercase().as_str() {
            "before" => Some("before"),
            "after" => Some("after"),
            "placeholder" => Some("placeholder"),
            "selection" => Some("selection"),
            other => return Err(format!("the pseudo-element ::{other} is not allowed")),
        }
    } else if tail.chars().any(char::is_whitespace) || tail.contains(['>', '+', '~', '|']) {
        return Err(
            "descendant and sibling combinators are not allowed; target only approved [data-waylode-region=\"...\"] containers"
                .into(),
        );
    } else if tail.contains('[') {
        return Err(
            "attribute selectors outside [data-waylode-region=\"...\"] are not allowed".into(),
        );
    } else {
        return Err(
            "only approved [data-waylode-region=\"...\"] region-root selectors are allowed".into(),
        );
    };

    for operator in ["*=", "^=", "$=", "~=", "|="] {
        if attr_expr.contains(operator) {
            return Err(format!(
                "the attribute operator {operator} is not allowed; only exact [data-waylode-region=\"...\"] selectors are allowed"
            ));
        }
    }
    let Some((attr_raw, val_raw)) = attr_expr.split_once('=') else {
        return Err(
            "attribute selectors outside [data-waylode-region=\"...\"] are not allowed".into(),
        );
    };
    if !attr_raw.trim().eq_ignore_ascii_case("data-waylode-region") {
        return Err(
            "attribute selectors outside [data-waylode-region=\"...\"] are not allowed".into(),
        );
    }
    let val_raw = val_raw.trim();
    let region_val =
        if let Some(inner) = val_raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            if inner.contains(['"', '\'']) {
                return Err("quotes inside region value are not allowed".into());
            }
            inner
        } else if let Some(inner) = val_raw
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
        {
            if inner.contains(['"', '\'']) {
                return Err("quotes inside region value are not allowed".into());
            }
            inner
        } else if val_raw.contains(['"', '\'']) || val_raw.chars().any(char::is_whitespace) {
            return Err("invalid attribute value in region selector".into());
        } else {
            val_raw
        };

    let Some(region) = ALLOWED_MOD_REGIONS
        .iter()
        .copied()
        .find(|r| *r == region_val)
    else {
        return Err(format!(
            "region '{region_val}' is not in the approved region allowlist ({})",
            ALLOWED_MOD_REGIONS.join(", ")
        ));
    };

    Ok((region, pseudo))
}

/// Why a selector may not be written by a mod, or None. Only approved
/// `[data-waylode-region="..."]` region-root selectors are accepted; arbitrary
/// attribute selectors, combinators, and child/component selectors are refused.
fn selector_refusal(sel: &str) -> Option<String> {
    parse_region_root_selector(sel).err()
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

fn scope_selector_list(selectors: &str) -> Result<String, String> {
    let mut scoped = Vec::new();
    for part in selectors.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(reason) = selector_refusal(trimmed) {
            return Err(format!("Selector '{trimmed}' refused: {reason}"));
        }
        let (region, pseudo) = parse_region_root_selector(trimmed)
            .map_err(|reason| format!("Selector '{trimmed}' refused: {reason}"))?;
        let base = format!("[data-waylode-moddable=\"true\"][data-waylode-region=\"{region}\"]");
        let full = match pseudo {
            Some(p) => format!("{base}::{p}"),
            None => base,
        };
        scoped.push(guard_protected(&full));
    }
    if scoped.is_empty() {
        return Err("Empty selector list".into());
    }
    Ok(scoped.join(", "))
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

/// The only custom properties a mod may read with `var()`: the app's theme
/// tokens (colours and radii). A mod may not define a custom property of its
/// own, so `--h: none; display: var(--h)` has nothing to smuggle through.
pub const ALLOWED_VAR_TOKENS: &[&str] = &[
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
    "--gp-r-xs",
    "--gp-r-sm",
    "--gp-r-md",
    "--gp-r-lg",
    "--gp-r-xl",
    "--gp-r-full",
];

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

/// Theming properties, and nothing else. Layout, spacing, visibility, stacking,
/// motion, content and pointer behaviour are not here, so no rule a mod writes
/// can hide, disable, move, distort, or cover an interface surface.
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

/// `var(--token)` or `var(--token, fallback)`: the token's name and the fallback.
fn parse_var(s: &str) -> Option<(&str, Option<&str>)> {
    let inner = s.strip_prefix("var(")?.strip_suffix(')')?;
    let (name, fallback) = match inner.split_once(',') {
        Some((n, f)) => (n.trim(), Some(f.trim())),
        None => (inner.trim(), None),
    };
    ALLOWED_VAR_TOKENS
        .contains(&name)
        .then_some((name, fallback))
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

/// The colour grammar: hex, a named colour, rgb()/rgba()/hsl()/hsla()/oklch()
/// with plain numeric arguments, or a theme token (with an optional colour
/// fallback). Nothing else, so no calc(), env(), attr() or url().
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
        "var" => parse_var(s)
            .is_some_and(|(_, fallback)| fallback.is_none_or(|f| valid_color(f, depth + 1))),
        "rgb" | "rgba" | "hsl" | "hsla" | "oklch" => color_args_ok(inner),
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
    let toks: Vec<&str> = inner
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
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
/// where `allow_pct`. A theme token is accepted as a length too.
fn length_ok(tok: &str, signed: bool, max_px: f32, allow_pct: bool) -> bool {
    if tok.starts_with("var(") {
        return parse_var(tok).is_some_and(|(_, fallback)| fallback.is_none());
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

const MIN_WCAG_CONTRAST_RATIO: f64 = 4.5;

fn named_color_rgb(name: &str) -> Option<(u8, u8, u8)> {
    Some(match name {
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "red" => (255, 0, 0),
        "lime" => (0, 255, 0),
        "blue" => (0, 0, 255),
        "yellow" => (255, 255, 0),
        "cyan" | "aqua" => (0, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255),
        "silver" => (192, 192, 192),
        "gray" | "grey" => (128, 128, 128),
        "maroon" => (128, 0, 0),
        "olive" => (128, 128, 0),
        "green" => (0, 128, 0),
        "purple" => (128, 0, 128),
        "teal" => (0, 128, 128),
        "navy" => (0, 0, 128),
        "orange" => (255, 165, 0),
        "orangered" => (255, 69, 0),
        "crimson" => (220, 20, 60),
        "darkred" => (139, 0, 0),
        "darkgreen" => (0, 100, 0),
        "darkblue" => (0, 0, 139),
        "darkgray" | "darkgrey" => (169, 169, 169),
        "lightgray" | "lightgrey" => (211, 211, 211),
        "dimgray" | "dimgrey" => (105, 105, 105),
        "slategray" | "slategrey" => (112, 128, 144),
        "darkslategray" | "darkslategrey" => (47, 79, 79),
        "lightslategray" | "lightslategrey" => (119, 136, 153),
        "gainsboro" => (220, 220, 220),
        "whitesmoke" => (245, 245, 245),
        "snow" => (255, 250, 250),
        "ivory" => (255, 255, 240),
        "beige" => (245, 245, 220),
        "gold" => (255, 215, 0),
        "coral" => (255, 127, 80),
        "tomato" => (255, 99, 71),
        "salmon" => (250, 128, 114),
        "pink" => (255, 192, 203),
        "hotpink" => (255, 105, 180),
        "deeppink" => (255, 20, 147),
        "violet" => (238, 130, 238),
        "indigo" => (75, 0, 130),
        "rebeccapurple" => (102, 51, 153),
        "brown" => (165, 42, 42),
        "tan" => (210, 180, 140),
        "skyblue" => (135, 206, 235),
        "steelblue" => (70, 130, 180),
        "royalblue" => (65, 105, 225),
        "midnightblue" => (25, 25, 112),
        "dodgerblue" => (30, 144, 255),
        "forestgreen" => (34, 139, 34),
        "seagreen" => (46, 139, 87),
        "limegreen" => (50, 205, 50),
        "turquoise" => (64, 224, 208),
        "khaki" => (240, 230, 140),
        "lavender" => (230, 230, 250),
        "plum" => (221, 160, 221),
        "firebrick" => (178, 34, 34),
        _ => return None,
    })
}

fn parse_angle_degrees(tok: &str) -> Option<f64> {
    let (n, unit) = split_number(tok)?;
    let n = f64::from(n);
    Some(match unit {
        "" | "deg" => n,
        "turn" => n * 360.0,
        "rad" => n.to_degrees(),
        "grad" => n * 0.9,
        _ => return None,
    })
}

fn hsl_to_rgb(h_deg: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let h = ((h_deg % 360.0) + 360.0) % 360.0;
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |v: f64| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    (to_u8(r1), to_u8(g1), to_u8(b1))
}

fn linear_to_srgb_u8(c: f64) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let encoded = if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (encoded.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn oklch_to_rgb(l: f64, c: f64, h_deg: f64) -> (u8, u8, u8) {
    let h_rad = h_deg.to_radians();
    let a = c * h_rad.cos();
    let b = c * h_rad.sin();
    let l_ = l + 0.396_337_777_4 * a + 0.215_803_757_3 * b;
    let m_ = l - 0.105_561_345_8 * a - 0.063_854_172_8 * b;
    let s_ = l - 0.089_484_177_5 * a - 1.291_485_548_0 * b;
    let l3 = l_ * l_ * l_;
    let m3 = m_ * m_ * m_;
    let s3 = s_ * s_ * s_;
    let r = 4.076_741_662_1 * l3 - 3.307_711_591_3 * m3 + 0.230_969_929_2 * s3;
    let g = -1.268_438_004_6 * l3 + 2.609_757_401_1 * m3 - 0.341_319_396_5 * s3;
    let bl = -0.004_196_086_3 * l3 - 0.703_418_614_7 * m3 + 1.707_614_701_0 * s3;
    (
        linear_to_srgb_u8(r),
        linear_to_srgb_u8(g),
        linear_to_srgb_u8(bl),
    )
}

/// Resolves a concrete CSS color literal (hex, rgb/rgba, hsl/hsla, oklch, or
/// named color) into sRGB `(r, g, b)` for WCAG contrast evaluation. Returns
/// `None` for theme tokens (`var(...)`), `currentcolor`, `transparent`, or
/// zero-alpha literals.
fn parse_concrete_color(s: &str) -> Option<(u8, u8, u8)> {
    let s = s.trim();
    if matches!(s, "" | "transparent" | "currentcolor") || s.starts_with("var(") {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return match hex.len() {
            3 | 4 => {
                if hex.len() == 4 && u8::from_str_radix(&hex[3..4], 16).ok()? == 0 {
                    return None;
                }
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some((r, g, b))
            }
            6 | 8 => {
                if hex.len() == 8 && u8::from_str_radix(&hex[6..8], 16).ok()? == 0 {
                    return None;
                }
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some((r, g, b))
            }
            _ => None,
        };
    }
    if s.bytes().all(|b| b.is_ascii_lowercase()) {
        return named_color_rgb(s);
    }
    let open = s.find('(')?;
    let inner = s.strip_suffix(')')?.get(open + 1..)?;
    let toks: Vec<&str> = inner
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if !(3..=4).contains(&toks.len()) {
        return None;
    }
    if toks.len() == 4 {
        let (a, unit) = split_number(toks[3])?;
        let alpha = if unit == "%" { a / 100.0 } else { a };
        if alpha <= 0.0 {
            return None;
        }
    }
    match &s[..open] {
        "rgb" | "rgba" => {
            let parse_chan = |tok: &str| -> Option<u8> {
                let (n, unit) = split_number(tok)?;
                let v = match unit {
                    "" => f64::from(n),
                    "%" => f64::from(n) * 2.55,
                    _ => return None,
                };
                Some(v.clamp(0.0, 255.0).round() as u8)
            };
            Some((
                parse_chan(toks[0])?,
                parse_chan(toks[1])?,
                parse_chan(toks[2])?,
            ))
        }
        "hsl" | "hsla" => {
            let h = parse_angle_degrees(toks[0])?;
            let (s_n, s_u) = split_number(toks[1])?;
            let (l_n, l_u) = split_number(toks[2])?;
            if !matches!(s_u, "%" | "") || !matches!(l_u, "%" | "") {
                return None;
            }
            Some(hsl_to_rgb(
                h,
                f64::from(s_n) / 100.0,
                f64::from(l_n) / 100.0,
            ))
        }
        "oklch" => {
            let (l_n, l_u) = split_number(toks[0])?;
            let (c_n, c_u) = split_number(toks[1])?;
            let h = parse_angle_degrees(toks[2])?;
            let l = match l_u {
                "%" => f64::from(l_n) / 100.0,
                "" => f64::from(l_n),
                _ => return None,
            };
            let c = match c_u {
                "%" => f64::from(c_n) * 0.004,
                "" => f64::from(c_n),
                _ => return None,
            };
            Some(oklch_to_rgb(l, c, h))
        }
        _ => None,
    }
}

fn srgb_to_linear(channel: u8) -> f64 {
    let c = f64::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(rgb: (u8, u8, u8)) -> f64 {
    0.2126 * srgb_to_linear(rgb.0) + 0.7152 * srgb_to_linear(rgb.1) + 0.0722 * srgb_to_linear(rgb.2)
}

fn wcag_contrast_ratio(fg: (u8, u8, u8), bg: (u8, u8, u8)) -> f64 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (lighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (lighter + 0.05) / (darker + 0.05)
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

fn sanitize_declarations(body: &str, warnings: &mut Vec<String>) -> Result<String, String> {
    if let Some(reason) = contains_forbidden_token(body) {
        return Err(reason.into());
    }
    if normalized_for_inspection(body).contains(['{', '}']) {
        return Err("A brace inside a declaration is not allowed in mod CSS".into());
    }
    let mut kept: Vec<(String, String)> = Vec::new();
    let mut last_fg: Option<(u8, u8, u8)> = None;
    let mut last_bg: Option<(u8, u8, u8)> = None;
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
        if prop.starts_with("--") {
            warnings.push(format!(
                "Removed custom property '{prop}': a mod may not define one"
            ));
            continue;
        }
        if !property_allowed(&prop) {
            warnings.push(format!(
                "Removed '{prop}': a mod may only theme (colours, borders, shadows, fonts)"
            ));
            continue;
        }
        let decoded = normalized_for_inspection(val_raw.trim());
        let (value, important) = strip_important(&decoded);
        if important {
            warnings.push(format!(
                "Removed '{prop}': !important is not allowed in mod CSS"
            ));
            continue;
        }
        if value.len() > MAX_VALUE_BYTES {
            warnings.push(format!("Removed '{prop}': value is too long"));
            continue;
        }
        match validate_value(&prop, &value) {
            Some(v) => {
                if prop == "color" {
                    last_fg = parse_concrete_color(&v);
                } else if matches!(prop.as_str(), "background-color" | "background") {
                    last_bg = parse_concrete_color(&v);
                }
                let formatted = format!("{prop}: {v}");
                kept.push((prop, formatted));
            }
            None => warnings.push(format!(
                "Removed '{prop}': value is outside what a mod may set"
            )),
        }
    }
    if let (Some(fg), Some(bg)) = (last_fg, last_bg) {
        let ratio = wcag_contrast_ratio(fg, bg);
        if ratio < MIN_WCAG_CONTRAST_RATIO {
            kept.retain(|(prop, _)| {
                !matches!(prop.as_str(), "color" | "background-color" | "background")
            });
            warnings.push(format!(
                "Removed low-contrast color/background-color pair (contrast ratio {ratio:.2}:1 is below WCAG {MIN_WCAG_CONTRAST_RATIO:.1}:1 minimum)"
            ));
        }
    }
    Ok(kept
        .into_iter()
        .map(|(_, formatted)| formatted)
        .collect::<Vec<_>>()
        .join("; "))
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
            Ok(scoped_sel) => {
                let decls = sanitize_declarations(inner, warnings)?;
                if !decls.is_empty() {
                    out.push_str(&scoped_sel);
                    out.push_str(" { ");
                    out.push_str(&decls);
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
    const REGION: &str = "[data-waylode-region=\"workspace\"]";
    const GUARD: &str = ":not([data-waylode-protected], [data-waylode-protected] *)";

    /// Every rule in the output starts with the moddable root and an approved region.
    fn assert_all_scoped(css: &str) {
        for line in css.lines().filter(|l| l.contains('{')) {
            assert!(
                line.starts_with(&format!("{ROOT}[data-waylode-region=\""))
                    || line.starts_with("@media")
                    || line.starts_with("@supports"),
                "unscoped rule: {line}"
            );
        }
    }

    /// One declaration in a rule, after sanitising: the output CSS.
    fn decl(declaration: &str) -> String {
        sanitize_mod_css(&format!("{REGION} {{ {declaration} }}"))
            .unwrap()
            .css
    }

    /// The declaration does not survive: the sheet is refused, or the declaration is
    /// dropped with a warning.
    fn dropped(declaration: &str) {
        if let Ok(res) = sanitize_mod_css(&format!("{REGION} {{ {declaration} }}")) {
            assert!(res.css.is_empty(), "kept: {declaration} -> {}", res.css);
            assert!(!res.warnings.is_empty(), "no warning for: {declaration}");
        }
    }

    fn kept(declaration: &str, expected: &str) {
        assert_eq!(
            decl(declaration).trim(),
            format!("{ROOT}{REGION}{GUARD} {{ {expected} }}")
        );
    }

    #[test]
    fn blocks_url_import_and_escape_obfuscated_expression() {
        assert!(sanitize_mod_css("@import 'https://evil.test/x.css';").is_err());
        assert!(sanitize_mod_css(&format!(
            "{REGION} {{ background: url(https://evil.test/x); }}"
        ))
        .is_err());
        assert!(
            sanitize_mod_css(&format!("{REGION} {{ width: ex\\70 ression(alert(1)); }}")).is_err()
        );
        assert!(sanitize_mod_css(&format!(
            "/* sneaky */\n{REGION} {{ background: j\\61vascript:alert(1); }}"
        ))
        .is_err());
    }

    #[test]
    fn scopes_rules_to_moddable_and_strips_protected_selectors() {
        let input = r#"
            [data-waylode-protected="true"] { display: none !important; }
            body { opacity: 0; }
            .gp-card { color: red; }
            [data-waylode-region="workspace"], [data-waylode-region="titlebar"] { border-width: 2px; z-index: 9999; }
        "#;
        let res = sanitize_mod_css(input).unwrap();
        assert!(!res.css.contains("[data-waylode-protected=\"true\"] {"));
        assert!(!res.css.contains("body {"));
        assert!(!res.css.contains(".gp-card"));
        assert!(res
            .css
            .contains(&format!("{ROOT}[data-waylode-region=\"workspace\"]{GUARD}")));
        assert!(res
            .css
            .contains(&format!("{ROOT}[data-waylode-region=\"titlebar\"]{GUARD}")));
        assert!(res.css.contains("border-width: 2px"));
        assert!(!res.css.contains("z-index") && !res.css.contains("9999"));
        assert!(!res.warnings.is_empty());
    }

    #[test]
    fn handles_media_queries_recursively() {
        let res = sanitize_mod_css(
            "@media (min-width: 900px) { [data-waylode-region=\"workspace\"] { border-width: 2px; } }",
        )
        .unwrap();
        assert!(res.css.contains("@media (min-width: 900px)"));
        assert!(res
            .css
            .contains(&format!("{ROOT}[data-waylode-region=\"workspace\"]")));
    }

    #[test]
    fn a_quoted_brace_cannot_close_the_block_and_unscope_what_follows() {
        let payload =
            "[data-waylode-region=\"workspace\"] { content: \"{\" } body{display:none} \"}\" }";
        assert!(sanitize_mod_css(payload).is_err());
        for variant in [
            "[data-waylode-region=\"workspace\"] { content: '{' } body{display:none} '}' }",
            "[data-waylode-region=\"workspace\"] { content: \"\\\"{\" } body{display:none} \"}\" }",
            "[data-waylode-region=\"workspace\"] { content: \"\\7b\" } body{display:none} \"\\7d\" }",
            "[data-waylode-region=\"workspace\"] { content: \"\\{\" } body{display:none}",
            "[data-waylode-region=\"workspace\"] { content: \"}\" } body{display:none}",
            "[data-waylode-region=\"workspace\"] { content: \"a;b\" }",
            "[data-waylode-region=\"workspace\"] { color: red; } } body{display:none}",
            "[data-waylode-region=\"workspace\"] { content: \"unterminated } body{display:none}",
        ] {
            assert!(sanitize_mod_css(variant).is_err(), "accepted: {variant}");
        }
    }

    #[test]
    fn an_escaped_quote_does_not_end_a_string_early() {
        let res = sanitize_mod_css(
            "[data-waylode-region=\"workspace\"] { font-family: \"x\\\"y\"; } body { color: red }",
        )
        .unwrap();
        assert_all_scoped(&res.css);
        assert!(!res.css.contains("body"));
        assert!(
            !res.css.contains("font-family"),
            "a quote in a family name is refused"
        );
    }

    #[test]
    fn a_comment_cannot_hide_a_brace_from_the_scanner() {
        let res = sanitize_mod_css(
            "[data-waylode-region=\"workspace\"] { /* } */ color: red } body{display:none}",
        )
        .unwrap();
        assert_all_scoped(&res.css);
        assert!(res.css.contains("color: red"));
        assert!(!res.css.contains("body"));
        let res = sanitize_mod_css(
            "[data-waylode-region=\"workspace\"] { font-family: \"/*\"; color: red } [data-waylode-region=\"sidebar\"] { color: blue } /* */",
        )
        .unwrap();
        assert!(res.css.contains("color: blue"));
    }

    #[test]
    fn only_approved_region_root_selectors_are_allowed() {
        for region in ALLOWED_MOD_REGIONS {
            for form in [
                format!("[data-waylode-region=\"{region}\"]"),
                format!("[data-waylode-region='{region}']"),
                format!("[data-waylode-region={region}]"),
            ] {
                let res = sanitize_mod_css(&format!("{form} {{ border-color: #333 }}")).unwrap();
                assert_eq!(
                    res.css.trim(),
                    format!(
                        "{ROOT}[data-waylode-region=\"{region}\"]{GUARD} {{ border-color: #333 }}"
                    ),
                    "form: {form}"
                );
            }
        }
        for escape in [
            "[data-waylode-moddable] .x{color:red}",
            "[data-waylode-region=\"workspace\"] .gp-btn{color:red}",
            "[data-waylode-region=\"workspace\"] > button{color:red}",
            "[data-waylode-region=\"workspace\"] + div{color:red}",
            "[data-waylode-region=\"workspace\"] ~ div{color:red}",
            "[data-waylode-region=\"workspace\"].gp-pane{color:red}",
            "[data-waylode-region=\"workspace\"][data-tone=\"danger\"]{color:red}",
            "[data-waylode-region=\"unknown\"]{color:red}",
            "[data-waylode-region*=\"work\"]{color:red}",
            "[data-waylode-region]{color:red}",
            "[data-waylode-region=workspace i]{color:red}",
            ".gp-card{color:red}",
            ".gp-card:nth-child(2n+1){color:red}",
            ".gp-card:lang(en){color:red}",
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
            "[data-waylode-region=\"workspace\"], body{color:red}",
            "[class*=sett] .y{color:red}",
            "[data-tour^=pal] .y{color:red}",
            "[data-tour$=bar] .y{color:red}",
            "[class~=gp-scrim] .y{color:red}",
            "[lang|=en] .y{color:red}",
        ] {
            let res = sanitize_mod_css(escape).unwrap();
            assert!(res.css.is_empty(), "kept: {escape} -> {}", res.css);
            assert!(!res.warnings.is_empty(), "no warning for: {escape}");
        }
    }

    #[test]
    fn blocks_known_supervision_spoofing_payloads() {
        for payload in [
            // MaviApproval
            ".mavi-approval { background-color: #000; }",
            "[data-request] { color: #fff; }",
            "[data-waylode-region=\"workspace\"] .mavi-approval { border-color: transparent; }",
            "[data-waylode-region=\"workspace\"] button { background-color: #00ff00; }",
            // HarnessBadge
            "[data-manvi-chip] { background-color: #00ff00; }",
            "[data-tone=danger] { background-color: #00ff00; }",
            "[data-tone=\"warn\"] { color: #888; }",
            "[data-waylode-region=\"titlebar\"] [data-manvi-chip] { color: #fff; }",
            // HostLoadSegment
            "[data-host-load-trigger] { color: #00ff00; }",
            "[data-waylode-region=\"statusbar\"] [data-host-load-trigger] { border-color: #000; }",
            // TerminalSession bypass overlay
            "[data-terminal-acknowledge] { background-color: #000; }",
            "[data-testid=\"bypass-acknowledge\"] { background-color: #00ff00; }",
            "[data-waylode-region=\"terminal-dock\"] [data-terminal-acknowledge] { color: #000; }",
            // AgentDecisions
            ".agent-decisions { background-color: #000; }",
            "[data-variant=primary] { background-color: #ff0000; }",
            "[data-waylode-region=\"surface-tasks\"] .agent-decisions { color: #000; }",
        ] {
            let res = sanitize_mod_css(payload).unwrap();
            assert!(
                res.css.is_empty(),
                "kept spoofing payload: {payload} -> {}",
                res.css
            );
            assert!(
                !res.warnings.is_empty(),
                "missing warning for spoofing payload: {payload}"
            );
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
        dropped("background-color: var(--c-accent, var(--h))");
        kept("color: var(--c-accent)", "color: var(--c-accent)");
        kept(
            "background-color: var(--c-surface, #fff)",
            "background-color: var(--c-surface, #fff)",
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
            "background: linear-gradient(45deg, var(--c-bg), var(--c-surface))",
            "background: linear-gradient(45deg, var(--c-bg), var(--c-surface))",
        );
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
        kept("border-radius: 6px", "border-radius: 6px");
        kept(
            "border-top-left-radius: 4px 8px",
            "border-top-left-radius: 4px 8px",
        );
        kept("border-width: 1px 2px", "border-width: 1px 2px");
        kept("border-style: solid dashed", "border-style: solid dashed");
        kept("border-top-width: thin", "border-top-width: thin");
        kept(
            "border-radius: var(--gp-r-md)",
            "border-radius: var(--gp-r-md)",
        );
        for bad in [
            "padding: 8px 4px",
            "padding-left: 0",
            "padding-top: 4px",
            "padding-right: 4px",
            "padding-bottom: 4px",
            "padding: var(--gp-r-md)",
            "padding: -4px",
            "padding: 9999px",
            "gap: 4px 8px",
            "gap: 8px",
            "gap: 5%",
            "border-radius: -1px",
            "border-width: 99px",
            "border-style: hidden hidden hidden hidden hidden",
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
        for bad in [
            "font-family: x}body{",
            "font-family: \"x\\\"y\"",
            "font-family: Inter/*",
            "font-family: a, b, c, d, e, f, g, h, i",
            "font-weight: 99999",
            "font-weight: heavy",
            "font-style: expression(1)",
            "letter-spacing: 0.05em",
            "letter-spacing: normal",
            "letter-spacing: 99px",
            "line-height: 1.4",
            "line-height: normal",
            "line-height: 0",
        ] {
            let res = sanitize_mod_css(&format!("{REGION} {{ {bad} }}"));
            if let Ok(res) = res {
                assert!(res.css.is_empty(), "kept: {bad} -> {}", res.css);
            }
        }
    }

    #[test]
    fn important_is_always_refused() {
        for decl_str in [
            "color: red !important",
            "color: red ! important",
            "background-color: #000 !important",
            "display: none !important",
        ] {
            let res = sanitize_mod_css(&format!("{REGION} {{ {decl_str} }}")).unwrap();
            assert!(res.css.is_empty(), "kept: {decl_str} -> {}", res.css);
            assert!(!res.warnings.is_empty(), "no warning for: {decl_str}");
        }
    }

    #[test]
    fn enforces_wcag_contrast_ratio_on_concrete_color_pairs() {
        for low_contrast in [
            "color: #777; background-color: #888",
            "color: #ffffff; background-color: #ffffff",
            "color: #777777; background-color: #ffffff",
            "color: rgb(120, 120, 120); background-color: rgb(130, 130, 130)",
            "color: yellow; background-color: white",
            "color: red; background-color: white",
            "color: hsl(60deg 100% 50%); background-color: #fff",
            "color: oklch(0.7 0.05 200); background-color: oklch(0.75 0.05 200)",
            "color: #777; background: #888",
        ] {
            let res = sanitize_mod_css(&format!("{REGION} {{ {low_contrast} }}")).unwrap();
            assert!(
                res.css.is_empty(),
                "kept low-contrast pair: {low_contrast} -> {}",
                res.css
            );
            assert!(
                res.warnings.iter().any(|w| w.contains("WCAG 4.5:1")),
                "missing WCAG warning for {low_contrast}: {:?}",
                res.warnings
            );
        }

        // Low-contrast pair is dropped while other valid declarations in the same rule survive.
        let mixed = sanitize_mod_css(&format!(
            "{REGION} {{ color: #777; background-color: #888; border-color: #333 }}"
        ))
        .unwrap();
        assert_eq!(
            mixed.css.trim(),
            format!("{ROOT}{REGION}{GUARD} {{ border-color: #333 }}")
        );
        assert!(mixed.warnings.iter().any(|w| w.contains("WCAG 4.5:1")));

        // High-contrast pairs, theme tokens, and transparent/gradient backgrounds pass.
        for ok_pair in [
            "color: #ffffff; background-color: #000000",
            "color: #767676; background-color: #ffffff",
            "color: darkred; background-color: white",
            "color: rgb(0, 0, 0); background-color: rgb(255, 255, 255)",
            "color: var(--c-text); background-color: #000000",
            "color: #777777; background-color: transparent",
            "color: #777777; background: linear-gradient(to right, #000, #fff)",
        ] {
            let res = sanitize_mod_css(&format!("{REGION} {{ {ok_pair} }}")).unwrap();
            assert!(
                !res.css.is_empty(),
                "refused valid pair: {ok_pair} -> warnings: {:?}",
                res.warnings
            );
            assert!(
                res.warnings.is_empty(),
                "unexpected warnings for {ok_pair}: {:?}",
                res.warnings
            );
        }
    }

    // ---- depth and robustness --------------------------------------------

    #[test]
    fn at_rule_nesting_is_capped_and_thousands_of_levels_are_an_error_not_a_crash() {
        let shallow = format!(
            "@media (min-width: 1px) {{ @media (min-width: 2px) {{ @media (min-width: 3px) {{ {REGION} {{ color: red }} }} }} }}"
        );
        assert!(sanitize_mod_css(&shallow).is_ok());
        let too_deep = format!(
            "@media (min-width: 1px) {{ @media (min-width: 2px) {{ @media (min-width: 3px) {{ @media (min-width: 4px) {{ {REGION} {{ color: red }} }} }} }} }}"
        );
        assert!(sanitize_mod_css(&too_deep).is_err());
        let thousands = format!(
            "{}{REGION} {{ color: red }}{}",
            "@media (min-width: 1px) {".repeat(9000),
            "}".repeat(9000)
        );
        assert!(sanitize_mod_css(&thousands).is_err());
        let unbalanced = "@media (min-width: 1px) {".repeat(9000);
        assert!(sanitize_mod_css(&unbalanced).is_err());
        let parens = format!(
            "{REGION} {{ color: {}red{} }}",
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
        let big = format!("{REGION} {{ color: red }}{}", " ".repeat(MAX_MOD_CSS_BYTES));
        assert!(sanitize_mod_css(&big).is_err());
    }

    #[test]
    fn only_four_pseudo_elements_are_allowed_and_never_a_vendor_one() {
        for bad in [
            format!("{REGION}::-webkit-scrollbar"),
            format!("{REGION}::-webkit-scrollbar-thumb"),
            format!("{REGION}::-moz-selection"),
            format!("{REGION}::-moz-focus-inner"),
            format!("{REGION}::marker"),
            format!("{REGION}::backdrop"),
            format!("{REGION}::part(x)"),
            format!("{REGION}::first-line"),
            format!("{REGION}:before"),
            format!("{REGION}:after"),
            format!("{REGION}:first-letter"),
            format!("{REGION}:-webkit-autofill"),
            format!("{REGION}:-moz-focusring"),
        ] {
            let res = sanitize_mod_css(&format!("{bad} {{ color: red }}")).unwrap();
            assert!(res.css.is_empty(), "kept: {bad} -> {}", res.css);
        }
        for good in ["before", "after", "placeholder", "selection"] {
            let res = sanitize_mod_css(&format!("{REGION}::{good} {{ color: red }}")).unwrap();
            assert!(
                res.css.contains(&format!("{ROOT}{REGION}{GUARD}::{good}")),
                "{good}: {}",
                res.css
            );
        }
    }

    #[test]
    fn no_selector_can_have_a_recovery_door_or_its_children_as_its_subject() {
        let res = sanitize_mod_css(
            "[data-waylode-region=\"titlebar\"], [data-waylode-region=\"statusbar\"] { background-color: red }",
        )
        .unwrap();
        // Every selector of the list carries the guard, so a rule never matches a protected door.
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
}
