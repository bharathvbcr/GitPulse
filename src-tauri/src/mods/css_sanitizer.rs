pub const MAX_MOD_CSS_BYTES: usize = 64 * 1024;
pub const MAX_MOD_CSS_RULES: usize = 250;
pub const MAX_MOD_CSS_DECLARATIONS: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssSanitizeResult {
    pub css: String,
    pub warnings: Vec<String>,
    pub rule_count: usize,
    pub declaration_count: usize,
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
    // Universal wildcards anywhere in a selector (including `div *` or `.a > *`)
    // are refused to prevent broad style cascades and selector-matching overhead.
    if compact.contains('*') {
        return Some("a selector may not contain the universal * selector".into());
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
        scoped.push(format!(
            "[data-waylode-moddable=\"true\"] {}",
            guard_protected(trimmed)
        ));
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

/// Theme color tokens defined as bare RGB triplets (`R G B`) in `src/app.css`.
/// These must be wrapped in `rgb(var(--c-*))` / `rgba(var(--c-*) / <alpha>)`
/// rather than used bare or inside length properties.
pub const ALLOWED_COLOR_VAR_TOKENS: &[&str] = &[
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

/// Theme radius length tokens allowed in length properties (`padding`, `border-radius`, etc.).
pub const ALLOWED_RADIUS_VAR_TOKENS: &[&str] = &[
    "--gp-r-xs",
    "--gp-r-sm",
    "--gp-r-md",
    "--gp-r-lg",
    "--gp-r-xl",
    "--gp-r-full",
];

/// Theme text color tokens pre-verified against Waylode's shipped surfaces.
const PREVERIFIED_TEXT_COLOR_TOKENS: &[&str] = &[
    "--c-text",
    "--c-text-muted",
    "--c-text-faint",
    "--c-on-accent",
];

/// WCAG 2 AA minimum contrast ratio for text (matches `TEXT_MIN` in `src/lib/ui/color/guard.ts`).
const TEXT_CONTRAST_MIN: f64 = 4.5;

/// Shipped dark theme base surfaces (`--c-bg`, `--c-surface` in `src/app.css`).
const DARK_BASE_SURFACES: [[u8; 3]; 2] = [[11, 14, 23], [20, 26, 41]];
/// Shipped light theme base surfaces (`--c-bg`, `--c-surface` in `src/app.css`).
const LIGHT_BASE_SURFACES: [[u8; 3]; 2] = [[243, 244, 250], [255, 255, 255]];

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

/// `var(--token)` or `var(--token, fallback)` restricted to `allowlist` with no
/// nested parentheses.
fn parse_var_in<'a>(s: &'a str, allowlist: &[&str]) -> Option<(&'a str, Option<&'a str>)> {
    let inner = s.strip_prefix("var(")?.strip_suffix(')')?;
    if inner.contains(['(', ')']) {
        return None;
    }
    let (name, fallback) = match inner.split_once(',') {
        Some((n, f)) => (n.trim(), Some(f.trim())),
        None => (inner.trim(), None),
    };
    allowlist.contains(&name).then_some((name, fallback))
}

/// Parses an alpha token (`0..=1` or `0%..=100%`).
fn parse_alpha_token(tok: &str) -> Option<f32> {
    let (n, unit) = split_number(tok.trim())?;
    match unit {
        "" if (0.0..=1.0).contains(&n) => Some(n),
        "%" if (0.0..=100.0).contains(&n) => Some(n / 100.0),
        _ => None,
    }
}

/// Parses a plain numeric RGB triplet (`r g b` or `r, g, b`, numbers or `%`)
/// into 8-bit channels. Rejects nested functions or non-numeric tokens.
fn parse_rgb_triplet(s: &str) -> Option<[u8; 3]> {
    if s.contains(['(', ')']) {
        return None;
    }
    let toks: Vec<&str> = s
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if toks.len() != 3 {
        return None;
    }
    let mut rgb = [0u8; 3];
    for (idx, tok) in toks.iter().enumerate() {
        let (n, unit) = split_number(tok)?;
        let channel = match unit {
            "" if n.abs() <= 1000.0 => n.clamp(0.0, 255.0).round() as u8,
            "%" if n.abs() <= 1000.0 => (n.clamp(0.0, 100.0) * 2.55).round() as u8,
            _ => return None,
        };
        rgb[idx] = channel;
    }
    Some(rgb)
}

#[derive(Debug, Clone, Copy)]
struct RgbVarColor<'a> {
    token: &'a str,
    alpha: Option<f32>,
}

/// Parses `var(--c-*)`, `var(--c-*, r g b)`, and optional `/ <alpha>` or `, <alpha>`
/// inside `rgb(...)` or `rgba(...)`.
fn parse_rgb_var_inner(inner: &str) -> Option<RgbVarColor<'_>> {
    let inner = inner.trim();
    if !inner.starts_with("var(") {
        return None;
    }
    let close = inner.find(')')?;
    let var_part = &inner[..=close];
    let rest = inner[close + 1..].trim();
    let (token, fallback) = parse_var_in(var_part, ALLOWED_COLOR_VAR_TOKENS)?;
    if let Some(fb) = fallback {
        parse_rgb_triplet(fb)?;
    }
    let alpha = if rest.is_empty() {
        None
    } else if let Some(after_sep) = rest.strip_prefix('/').or_else(|| rest.strip_prefix(',')) {
        let a_str = after_sep.trim();
        if a_str.contains(['(', ')', '/', ',']) || a_str.split_whitespace().count() != 1 {
            return None;
        }
        Some(parse_alpha_token(a_str)?)
    } else {
        return None;
    };
    Some(RgbVarColor { token, alpha })
}

fn color_args_ok(inner: &str, allow_rgb_var: bool) -> bool {
    if allow_rgb_var && inner.trim_start().starts_with("var(") {
        return parse_rgb_var_inner(inner).is_some();
    }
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

/// The colour grammar: hex, a named colour, rgb()/rgba() with plain numeric
/// arguments or `var(--c-*)` (with optional numeric fallback and alpha), or
/// hsl()/hsla()/oklch() with plain numeric arguments. Bare `var(--c-*)` is
/// rejected because `--c-*` tokens are bare RGB triplets.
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
        "rgb" | "rgba" => color_args_ok(inner, true),
        "hsl" | "hsla" | "oklch" => color_args_ok(inner, false),
        _ => false,
    }
}

/// Shipped dark and light RGB triplets for every allowed `--c-*` token
/// (kept in sync with `src/app.css`).
fn theme_token_rgb_pair(token: &str) -> Option<([u8; 3], [u8; 3])> {
    Some(match token {
        "--c-bg" => ([11, 14, 23], [243, 244, 250]),
        "--c-surface" => ([20, 26, 41], [255, 255, 255]),
        "--c-surface-hover" => ([31, 39, 58], [236, 238, 248]),
        "--c-border" => ([44, 54, 78], [96, 104, 136]),
        "--c-accent" => ([128, 158, 255], [48, 64, 175]),
        "--c-on-accent" => ([3, 3, 6], [255, 255, 255]),
        "--c-text" => ([233, 237, 248], [34, 40, 62]),
        "--c-text-muted" => ([148, 161, 190], [99, 108, 134]),
        "--c-text-faint" => ([130, 143, 171], [99, 108, 134]),
        "--c-danger" => ([255, 148, 149], [157, 52, 59]),
        "--c-ok" => ([103, 210, 131], [0, 113, 49]),
        "--c-warn" => ([239, 168, 49], [126, 84, 0]),
        "--c-info" => ([100, 193, 255], [0, 100, 149]),
        "--c-unknown" => ([158, 158, 158], [99, 99, 99]),
        _ => return None,
    })
}

/// WCAG 2 relative luminance matching `src/lib/ui/color/oklch.ts`.
fn relative_luminance(rgb: [u8; 3]) -> f64 {
    let lin = |c: u8| {
        let v = f64::from(c) / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

/// WCAG 2 contrast ratio in `[1.0, 21.0]`.
fn contrast_ratio(fg: [u8; 3], bg: [u8; 3]) -> f64 {
    let a = relative_luminance(fg);
    let b = relative_luminance(bg);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Porter-Duff source-over alpha compositing in sRGB.
fn composite_over(fg: [u8; 3], alpha: f32, bg: [u8; 3]) -> [u8; 3] {
    let a = f64::from(alpha.clamp(0.0, 1.0));
    let inv = 1.0 - a;
    [
        (f64::from(fg[0]) * a + f64::from(bg[0]) * inv).round() as u8,
        (f64::from(fg[1]) * a + f64::from(bg[1]) * inv).round() as u8,
        (f64::from(fg[2]) * a + f64::from(bg[2]) * inv).round() as u8,
    ]
}

fn named_color_rgb(name: &str) -> Option<[u8; 3]> {
    Some(match name {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [255, 0, 0],
        "lime" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "cyan" | "aqua" => [0, 255, 255],
        "magenta" | "fuchsia" => [255, 0, 255],
        "silver" => [192, 192, 192],
        "gray" | "grey" => [128, 128, 128],
        "maroon" => [128, 0, 0],
        "olive" => [128, 128, 0],
        "green" => [0, 128, 0],
        "purple" => [128, 0, 128],
        "teal" => [0, 128, 128],
        "navy" => [0, 0, 128],
        "orange" => [255, 165, 0],
        "gold" => [255, 215, 0],
        "pink" => [255, 192, 203],
        "crimson" => [220, 20, 60],
        "coral" => [255, 127, 80],
        "tomato" => [255, 99, 71],
        "indigo" => [75, 0, 130],
        "violet" => [238, 130, 238],
        "rebeccapurple" => [102, 51, 153],
        "midnightblue" => [25, 25, 112],
        "darkslategray" | "darkslategrey" => [47, 79, 79],
        "lightgray" | "lightgrey" => [211, 211, 211],
        "darkgray" | "darkgrey" => [169, 169, 169],
        "dimgray" | "dimgrey" => [105, 105, 105],
        "whitesmoke" => [245, 245, 245],
        "snow" => [255, 250, 250],
        "ivory" => [255, 255, 240],
        "gainsboro" => [220, 220, 220],
        "steelblue" => [70, 130, 180],
        "dodgerblue" => [30, 144, 255],
        "skyblue" => [135, 206, 235],
        "forestgreen" => [34, 139, 34],
        "seagreen" => [46, 139, 87],
        "firebrick" => [178, 34, 34],
        "darkred" => [139, 0, 0],
        "darkblue" => [0, 0, 139],
        "darkgreen" => [0, 100, 0],
        _ => return None,
    })
}

fn hsl_to_rgb(h_deg: f64, s_pct: f64, l_pct: f64) -> [u8; 3] {
    let h = h_deg.rem_euclid(360.0) / 60.0;
    let s = (s_pct / 100.0).clamp(0.0, 1.0);
    let l = (l_pct / 100.0).clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [
        ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

fn oklch_to_rgb(l: f64, c: f64, h_deg: f64) -> [u8; 3] {
    let rad = h_deg.to_radians();
    let a = c * rad.cos();
    let b = c * rad.sin();
    let l_ = l + 0.3963377774 * a + 0.2158037573 * b;
    let m_ = l - 0.1055613458 * a - 0.0638541728 * b;
    let s_ = l - 0.0894841775 * a - 1.291485548 * b;
    let lc = l_.powi(3);
    let mc = m_.powi(3);
    let sc = s_.powi(3);
    let lin_r = 4.0767416621 * lc - 3.3077115913 * mc + 0.2309699292 * sc;
    let lin_g = -1.2684380046 * lc + 2.6097574011 * mc - 0.3413193965 * sc;
    let lin_b = -0.0041960863 * lc - 0.7034186147 * mc + 1.707614701 * sc;
    let encode = |lin: f64| {
        let clamped = lin.clamp(0.0, 1.0);
        let srgb = if clamped <= 0.0031308 {
            clamped * 12.92
        } else {
            1.055 * clamped.powf(1.0 / 2.4) - 0.055
        };
        (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    [encode(lin_r), encode(lin_g), encode(lin_b)]
}

fn parse_angle_deg(tok: &str) -> Option<f64> {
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

#[derive(Debug, Clone, Copy)]
enum ParsedColor {
    CurrentColor,
    Literal {
        rgb: [u8; 3],
        alpha: f32,
    },
    ThemeToken {
        preverified_text: bool,
        dark: [u8; 3],
        light: [u8; 3],
        alpha: f32,
    },
}

fn parse_color_for_contrast(s: &str) -> Option<ParsedColor> {
    let s = s.trim();
    if s == "currentcolor" {
        return Some(ParsedColor::CurrentColor);
    }
    if s == "transparent" {
        return Some(ParsedColor::Literal {
            rgb: [0, 0, 0],
            alpha: 0.0,
        });
    }
    if let Some(hex) = s.strip_prefix('#') {
        let h = |slice: &str| u8::from_str_radix(slice, 16).ok();
        return match hex.len() {
            3 => Some(ParsedColor::Literal {
                rgb: [
                    h(&hex[0..1])? * 17,
                    h(&hex[1..2])? * 17,
                    h(&hex[2..3])? * 17,
                ],
                alpha: 1.0,
            }),
            4 => Some(ParsedColor::Literal {
                rgb: [
                    h(&hex[0..1])? * 17,
                    h(&hex[1..2])? * 17,
                    h(&hex[2..3])? * 17,
                ],
                alpha: f32::from(h(&hex[3..4])?) / 15.0,
            }),
            6 => Some(ParsedColor::Literal {
                rgb: [h(&hex[0..2])?, h(&hex[2..4])?, h(&hex[4..6])?],
                alpha: 1.0,
            }),
            8 => Some(ParsedColor::Literal {
                rgb: [h(&hex[0..2])?, h(&hex[2..4])?, h(&hex[4..6])?],
                alpha: f32::from(h(&hex[6..8])?) / 255.0,
            }),
            _ => None,
        };
    }
    if s.bytes().all(|b| b.is_ascii_lowercase()) {
        return named_color_rgb(s).map(|rgb| ParsedColor::Literal { rgb, alpha: 1.0 });
    }
    let open = s.find('(')?;
    let inner = s.strip_suffix(')')?.get(open + 1..)?;
    let func = &s[..open];
    if matches!(func, "rgb" | "rgba") && inner.trim_start().starts_with("var(") {
        let parsed = parse_rgb_var_inner(inner)?;
        let (dark, light) = theme_token_rgb_pair(parsed.token)?;
        return Some(ParsedColor::ThemeToken {
            preverified_text: PREVERIFIED_TEXT_COLOR_TOKENS.contains(&parsed.token),
            dark,
            light,
            alpha: parsed.alpha.unwrap_or(1.0),
        });
    }
    let toks: Vec<&str> = inner
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if !(3..=4).contains(&toks.len()) {
        return None;
    }
    let alpha = if toks.len() == 4 {
        let (n, unit) = split_number(toks[3])?;
        if unit == "%" {
            (n / 100.0).clamp(0.0, 1.0)
        } else {
            n.clamp(0.0, 1.0)
        }
    } else {
        1.0
    };
    match func {
        "rgb" | "rgba" => {
            let mut rgb = [0u8; 3];
            for (idx, tok) in toks[..3].iter().enumerate() {
                let (n, unit) = split_number(tok)?;
                rgb[idx] = if unit == "%" {
                    (n.clamp(0.0, 100.0) * 2.55).round() as u8
                } else {
                    n.clamp(0.0, 255.0).round() as u8
                };
            }
            Some(ParsedColor::Literal { rgb, alpha })
        }
        "hsl" | "hsla" => {
            let h = parse_angle_deg(toks[0])?;
            let (s_val, _) = split_number(toks[1])?;
            let (l_val, _) = split_number(toks[2])?;
            Some(ParsedColor::Literal {
                rgb: hsl_to_rgb(h, f64::from(s_val), f64::from(l_val)),
                alpha,
            })
        }
        "oklch" => {
            let (l_raw, l_unit) = split_number(toks[0])?;
            let l = if l_unit == "%" {
                f64::from(l_raw) / 100.0
            } else {
                f64::from(l_raw)
            };
            let (c_raw, c_unit) = split_number(toks[1])?;
            let c = if c_unit == "%" {
                f64::from(c_raw) / 100.0 * 0.4
            } else {
                f64::from(c_raw)
            };
            let h = parse_angle_deg(toks[2])?;
            Some(ParsedColor::Literal {
                rgb: oklch_to_rgb(l, c, h),
                alpha,
            })
        }
        _ => None,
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
    let open = s.find('(')?;
    let inner = s.strip_suffix(')')?.get(open + 1..)?;
    if matches!(&s[..open], "rgb" | "rgba") && inner.trim_start().starts_with("var(") {
        return parse_rgb_var_inner(inner)?.alpha;
    }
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

/// Effective dark and light background surfaces for a rule. When a companion
/// `background-color` is declared, opaque backgrounds are checked directly and
/// translucent backgrounds are composited over the shipped dark/light surfaces.
fn effective_backgrounds(companion_bg: Option<ParsedColor>) -> (Vec<[u8; 3]>, Vec<[u8; 3]>) {
    match companion_bg {
        None | Some(ParsedColor::CurrentColor) => {
            (DARK_BASE_SURFACES.to_vec(), LIGHT_BASE_SURFACES.to_vec())
        }
        Some(ParsedColor::Literal { rgb, alpha }) => {
            if alpha >= 0.999 {
                (vec![rgb], vec![rgb])
            } else {
                let dark = DARK_BASE_SURFACES
                    .iter()
                    .map(|&s| composite_over(rgb, alpha, s))
                    .collect();
                let light = LIGHT_BASE_SURFACES
                    .iter()
                    .map(|&s| composite_over(rgb, alpha, s))
                    .collect();
                (dark, light)
            }
        }
        Some(ParsedColor::ThemeToken {
            dark, light, alpha, ..
        }) => {
            if alpha >= 0.999 {
                (vec![dark], vec![light])
            } else {
                let dark_bgs = DARK_BASE_SURFACES
                    .iter()
                    .map(|&s| composite_over(dark, alpha, s))
                    .collect();
                let light_bgs = LIGHT_BASE_SURFACES
                    .iter()
                    .map(|&s| composite_over(light, alpha, s))
                    .collect();
                (dark_bgs, light_bgs)
            }
        }
    }
}

/// Checks that a text `color` declaration is valid and meets the 4.5:1 WCAG AA
/// contrast floor against an explicit companion `background-color` or the
/// shipped dark and light base surfaces (`--c-bg` and `--c-surface`).
fn check_text_color_contrast(s: &str, companion_bg: Option<ParsedColor>) -> Result<(), String> {
    if !valid_color(s, 0) {
        return Err("Removed 'color': value is outside what a mod may set".into());
    }
    if color_alpha(s).is_some_and(|a| a < 0.3) {
        return Err(
            "Removed 'color': text color is too transparent to meet the 4.5:1 WCAG AA contrast minimum"
                .into(),
        );
    }
    let Some(parsed) = parse_color_for_contrast(s) else {
        // Named colors without a static RGB entry cannot be verified against both themes.
        return Err(
            "Removed 'color': unable to statically verify 4.5:1 WCAG AA contrast for this color"
                .into(),
        );
    };
    match parsed {
        ParsedColor::CurrentColor => Ok(()),
        ParsedColor::ThemeToken {
            preverified_text,
            dark,
            light,
            alpha,
        } => {
            if preverified_text && alpha >= 0.999 && companion_bg.is_none() {
                return Ok(());
            }
            let (dark_bgs, light_bgs) = effective_backgrounds(companion_bg);
            let mut worst = f64::INFINITY;
            for bg in dark_bgs {
                let fg = composite_over(dark, alpha, bg);
                worst = worst.min(contrast_ratio(fg, bg));
            }
            for bg in light_bgs {
                let fg = composite_over(light, alpha, bg);
                worst = worst.min(contrast_ratio(fg, bg));
            }
            if worst < TEXT_CONTRAST_MIN {
                return Err(format!(
                    "Removed 'color': contrast ratio ({worst:.2}:1) is below the {TEXT_CONTRAST_MIN:.1}:1 WCAG AA minimum"
                ));
            }
            Ok(())
        }
        ParsedColor::Literal { rgb, alpha } => {
            let (dark_bgs, light_bgs) = effective_backgrounds(companion_bg);
            let mut worst = f64::INFINITY;
            for bg in dark_bgs.into_iter().chain(light_bgs) {
                let fg = composite_over(rgb, alpha, bg);
                worst = worst.min(contrast_ratio(fg, bg));
            }
            if worst < TEXT_CONTRAST_MIN {
                return Err(format!(
                    "Removed 'color': contrast ratio ({worst:.2}:1) is below the {TEXT_CONTRAST_MIN:.1}:1 WCAG AA minimum"
                ));
            }
            Ok(())
        }
    }
}

/// Text that is invisible or fails the 4.5:1 WCAG AA contrast floor is refused.
fn visible_text_color(s: &str) -> bool {
    check_text_color_contrast(s, None).is_ok()
}

/// A length with a unit (or a bare 0), within a sane bound. The bound is in px;
/// em, rem and ch get an eighth of it, a percentage is capped at 50 and only
/// where `allow_pct`. Only `--gp-r-*` radius tokens are accepted via `var()`.
fn length_ok(tok: &str, signed: bool, max_px: f32, allow_pct: bool) -> bool {
    if tok.starts_with("var(") {
        return parse_var_in(tok, ALLOWED_RADIUS_VAR_TOKENS)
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

#[derive(Debug, Default, Clone, Copy)]
struct CssCounts {
    rules: usize,
    declarations: usize,
}

fn sanitize_declarations(
    body: &str,
    warnings: &mut Vec<String>,
    counts: &mut CssCounts,
) -> Result<String, String> {
    if let Some(reason) = contains_forbidden_token(body) {
        return Err(reason.into());
    }
    if normalized_for_inspection(body).contains(['{', '}']) {
        return Err("A brace inside a declaration is not allowed in mod CSS".into());
    }

    enum PendingDecl {
        Ready {
            prop: String,
            value: String,
            important: bool,
        },
        Color {
            value: String,
            important: bool,
        },
    }

    let mut pending = Vec::new();
    let mut companion_bg_color: Option<ParsedColor> = None;
    let mut companion_bg_shorthand: Option<ParsedColor> = None;

    for decl in split_declarations(body)? {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        counts.declarations += 1;
        if counts.declarations > MAX_MOD_CSS_DECLARATIONS {
            return Err(format!(
                "Mod CSS exceeds maximum of {MAX_MOD_CSS_DECLARATIONS} declarations"
            ));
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
            warnings.push(format!("Removed '{prop}': a mod may only theme (colours, borders, shadows, fonts, padding)"));
            continue;
        }
        let decoded = normalized_for_inspection(val_raw.trim());
        let (value, important) = strip_important(&decoded);
        if value.len() > MAX_VALUE_BYTES {
            warnings.push(format!("Removed '{prop}': value is too long"));
            continue;
        }
        if prop == "color" {
            let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
            pending.push(PendingDecl::Color {
                value: normalized,
                important,
            });
            continue;
        }
        match validate_value(&prop, &value) {
            Some(v) => {
                if prop == "background-color" {
                    companion_bg_color = parse_color_for_contrast(&v);
                } else if prop == "background" && valid_color(&v, 0) {
                    companion_bg_shorthand = parse_color_for_contrast(&v);
                }
                pending.push(PendingDecl::Ready {
                    prop,
                    value: v,
                    important,
                });
            }
            None => warnings.push(format!(
                "Removed '{prop}': value is outside what a mod may set"
            )),
        }
    }

    let companion_bg = companion_bg_color.or(companion_bg_shorthand);
    let mut kept = Vec::with_capacity(pending.len());
    for item in pending {
        match item {
            PendingDecl::Ready {
                prop,
                value,
                important,
            } => kept.push(format!(
                "{prop}: {value}{}",
                if important { " !important" } else { "" }
            )),
            PendingDecl::Color { value, important } => {
                let safe = value.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b" #.%,()/+-_".contains(&b)
                });
                if !safe {
                    warnings.push("Removed 'color': value is outside what a mod may set".into());
                    continue;
                }
                match check_text_color_contrast(&value, companion_bg) {
                    Ok(()) => kept.push(format!(
                        "color: {value}{}",
                        if important { " !important" } else { "" }
                    )),
                    Err(msg) => warnings.push(msg),
                }
            }
        }
    }
    Ok(kept.join("; "))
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

fn sanitize_blocks(
    css: &str,
    warnings: &mut Vec<String>,
    depth: usize,
    counts: &mut CssCounts,
) -> Result<String, String> {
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
                let inner_sanitized = sanitize_blocks(inner, warnings, depth + 1, counts)?;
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

        counts.rules += 1;
        if counts.rules > MAX_MOD_CSS_RULES {
            return Err(format!(
                "Mod CSS exceeds maximum of {MAX_MOD_CSS_RULES} rules"
            ));
        }

        match scope_selector_list(prelude) {
            Ok(scoped_sel) => {
                let decls = sanitize_declarations(inner, warnings, counts)?;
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
    let mut counts = CssCounts::default();
    let css = sanitize_blocks(&no_comments, &mut warnings, 0, &mut counts)?;
    Ok(CssSanitizeResult {
        css,
        warnings,
        rule_count: counts.rules,
        declaration_count: counts.declarations,
    })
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
        let res =
            sanitize_mod_css(".a { /* } */ background-color: red } body{display:none}").unwrap();
        assert_all_scoped(&res.css);
        assert!(res.css.contains("background-color: red"));
        assert!(!res.css.contains("body"));
        let res = sanitize_mod_css(
            ".a { font-family: \"/*\"; background-color: red } .b { background-color: blue } /* */",
        )
        .unwrap();
        assert!(res.css.contains("background-color: blue"));
    }

    #[test]
    fn every_selector_is_scoped_even_when_it_names_the_root_attribute() {
        let res = sanitize_mod_css("[data-waylode-moddable] .x { background-color: red }").unwrap();
        assert!(res
            .css
            .starts_with(&format!("{ROOT} [data-waylode-moddable] .x")));
        for escape in [
            ":not([data-waylode-moddable]) [role=dialog]{color:rgb(var(--c-text))}",
            ":not(.x) .y{color:rgb(var(--c-text))}",
            ":has(.x) .y{color:rgb(var(--c-text))}",
            ":is(body) .y{color:rgb(var(--c-text))}",
            ":root .y{color:rgb(var(--c-text))}",
            "html .y{color:rgb(var(--c-text))}",
            "body .y{color:rgb(var(--c-text))}",
            "* .y{color:rgb(var(--c-text))}",
            "div *{color:rgb(var(--c-text))}",
            ".gp-card > *{color:rgb(var(--c-text))}",
            ".gp-card + *{color:rgb(var(--c-text))}",
            ".gp-card *:hover{color:rgb(var(--c-text))}",
            "> .y{color:rgb(var(--c-text))}",
            "+ .y{color:rgb(var(--c-text))}",
            "~ .y{color:rgb(var(--c-text))}",
            ".gp-card, body{color:rgb(var(--c-text))}",
            "[class*=sett] .y{color:rgb(var(--c-text))}",
            "[data-tour^=pal] .y{color:rgb(var(--c-text))}",
            "[data-tour$=bar] .y{color:rgb(var(--c-text))}",
            "[class~=gp-scrim] .y{color:rgb(var(--c-text))}",
            "[lang|=en] .y{color:rgb(var(--c-text))}",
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
            let res = sanitize_mod_css(&format!("{sel} {{ background-color: red }}")).unwrap();
            assert!(res.css.is_empty(), "kept: {sel}");
        }
    }

    #[test]
    fn nth_functions_are_the_only_selector_arguments() {
        let res = sanitize_mod_css(".gp-card:nth-child(2n+1) { background-color: red }").unwrap();
        assert!(res.css.contains(":nth-child(2n+1)"));
        assert!(
            sanitize_mod_css(".gp-card:lang(en) { background-color: red }")
                .unwrap()
                .css
                .is_empty()
        );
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
        dropped("background-color: var(--c-accent, var(--h))");
        dropped("background-color: rgb(var(--h))");
        dropped("background-color: rgb(var(--gp-r-md))");
        dropped("background-color: rgb(var(--c-accent, calc(1)))");
        dropped("background-color: rgb(var(--c-accent, env(x)))");
        dropped("background-color: rgb(var(--c-accent, attr(x)))");
        dropped("background-color: rgb(var(--c-accent, var(--c-bg)))");
        dropped("background-color: rgb(var(--c-accent) / calc(1))");
        dropped("background-color: hsl(var(--c-accent))");
        dropped("padding: var(--c-bg)");
        dropped("border-radius: var(--c-accent)");
        kept("color: rgb(var(--c-accent))", "color: rgb(var(--c-accent))");
        kept(
            "background-color: rgb(var(--c-surface) / 0.75)",
            "background-color: rgb(var(--c-surface) / 0.75)",
        );
        kept(
            "background-color: rgba(var(--c-surface, 20 26 41) / 80%)",
            "background-color: rgba(var(--c-surface, 20 26 41) / 80%)",
        );
        kept(
            "background-color: rgba(var(--c-accent), 0.5)",
            "background-color: rgba(var(--c-accent), 0.5)",
        );
    }

    #[test]
    fn colour_values_follow_a_strict_grammar() {
        kept("background-color: #fff", "background-color: #fff");
        kept("background-color: #A0B1C2", "background-color: #a0b1c2");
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
            "background-color: rgb(var(--c-accent), 0, 0)",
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
    fn text_cannot_be_made_invisible_or_low_contrast() {
        dropped("color: transparent");
        dropped("color: #0000");
        dropped("color: #ffffff00");
        dropped("color: rgba(0, 0, 0, 0)");
        dropped("color: rgb(0 0 0 / 0%)");
        dropped("color: hsla(0, 0%, 0%, .1)");
        // Low-contrast literal colors against dark/light base surfaces are dropped with a contrast warning.
        for low_contrast in [
            "color: #0b0e17",
            "color: #141a29",
            "color: #ffffff",
            "color: rgb(var(--c-text) / 0.1)",
            "color: rgb(var(--c-bg))",
        ] {
            let res = sanitize_mod_css(&format!(".gp-card {{ {low_contrast} }}")).unwrap();
            assert!(
                res.css.is_empty(),
                "kept low contrast: {low_contrast} -> {}",
                res.css
            );
            assert!(
                res.warnings.iter().any(|w| w.contains("contrast")),
                "expected contrast warning for {low_contrast}, got {:?}",
                res.warnings
            );
        }
        // Matching color and background-color pair drops color with a contrast warning.
        let same_pair =
            sanitize_mod_css(".gp-card { background-color: #141a29; color: #141a29; }").unwrap();
        assert!(same_pair.css.contains("background-color: #141a29"));
        assert!(!same_pair.css.contains("; color:"));
        assert!(same_pair.warnings.iter().any(|w| w.contains("contrast")));

        // Explicit contrasting companion background-color allows literal text colors.
        kept(
            "color: rgba(0, 0, 0, 0.9); background-color: #ffffff",
            "color: rgba(0, 0, 0, 0.9); background-color: #ffffff",
        );
        kept(
            "color: #ffffff; background-color: #0b0e17",
            "color: #ffffff; background-color: #0b0e17",
        );
        // Pre-verified theme text tokens pass without an explicit background.
        for token in [
            "--c-text",
            "--c-text-muted",
            "--c-text-faint",
            "--c-on-accent",
        ] {
            let expr = format!("color: rgb(var({token}))");
            kept(&expr, &expr);
        }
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
            "background: linear-gradient(45deg, rgb(var(--c-bg)), rgb(var(--c-surface) / 0.8))",
            "background: linear-gradient(45deg, rgb(var(--c-bg)), rgb(var(--c-surface) / 0.8))",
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
            "background: linear-gradient(45deg, var(--c-bg), var(--c-surface))",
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
        kept(
            "color: rgb(var(--c-text)) !important",
            "color: rgb(var(--c-text)) !important",
        );
        kept(
            "color: rgb(var(--c-text)) ! important",
            "color: rgb(var(--c-text)) !important",
        );
        dropped("display: none !important");
    }

    #[test]
    fn per_mod_rule_and_declaration_caps_reject_excessive_stylesheets() {
        let at_rule_cap = ".gp-card { padding: 4px; }\n".repeat(MAX_MOD_CSS_RULES);
        let ok = sanitize_mod_css(&at_rule_cap).unwrap();
        assert_eq!(ok.rule_count, MAX_MOD_CSS_RULES);
        assert_eq!(ok.declaration_count, MAX_MOD_CSS_RULES);

        let over_rule_cap = ".gp-card { padding: 4px; }\n".repeat(MAX_MOD_CSS_RULES + 1);
        let err = sanitize_mod_css(&over_rule_cap).unwrap_err();
        assert!(err.contains("rules"), "unexpected error: {err}");

        let decls = "padding: 4px; ".repeat(MAX_MOD_CSS_DECLARATIONS + 1);
        let over_decl_cap = format!(".gp-card {{ {decls} }}");
        let err = sanitize_mod_css(&over_decl_cap).unwrap_err();
        assert!(err.contains("declarations"), "unexpected error: {err}");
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
            let res =
                sanitize_mod_css(&format!(".gp-card::{good} {{ color: rgb(var(--c-text)) }}"))
                    .unwrap();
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
}
