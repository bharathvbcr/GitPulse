use cssparser::{ParseError, Parser, Token};

pub const MAX_MOD_CSS_BYTES: usize = 64 * 1024;
pub const MAX_SANITIZED_CSS_BYTES: usize = 64 * 1024;
pub const MAX_MOD_CSS_RULES: usize = 256;
pub const MAX_SELECTOR_COST: usize = 16;
pub const MAX_COMBINATOR_DEPTH: usize = 3;
pub const MAX_MOD_SELECTOR_COST: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssSanitizeResult {
    pub css: String,
    pub warnings: Vec<String>,
    pub rule_count: usize,
    pub total_selector_cost: usize,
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
    "manvi",
    "host-load",
    "mavi-approval",
    "mavi-question",
    "agent-decisions",
    "terminal-acknowledge",
    "bypass-acknowledge",
    "bypass-decline",
    "status-unavailable",
    "data-tone",
    "data-variant",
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

const COST_SIMPLE_SELECTOR: usize = 1;
const COST_DESCENDANT_COMBINATOR: usize = 3;
const COST_EXPLICIT_COMBINATOR: usize = 2;
const COST_ATTRIBUTE_SELECTOR: usize = 4;
const COST_NTH_PSEUDO: usize = 4;
const COST_PSEUDO: usize = 1;

/// Validates an attribute selector's inner `[ ... ]` tokens using `cssparser`.
/// Substring and prefix attribute matches (`*=`, `^=`, `$=`, `~=`, `|=`) are
/// refused; only attribute presence (`[attr]`) or exact `=` match (`[attr=val]`)
/// are allowed.
fn validate_attribute_block(parser: &mut Parser<'_>) -> Result<(), String> {
    let mut saw_name = false;
    let mut saw_eq = false;
    let mut saw_value = false;

    while !parser.is_exhausted() {
        let tok = parser
            .next()
            .map_err(|_| "malformed attribute selector".to_string())?;
        match tok {
            Token::Ident(name) => {
                let lower = name.to_ascii_lowercase();
                if PROTECTED_SELECTOR_TOKENS.iter().any(|p| lower.contains(p)) {
                    return Err(
                        "targets a protected root, dialog, palette, settings, alert or supervision surface"
                            .into(),
                    );
                }
                if !saw_name {
                    saw_name = true;
                } else if saw_eq && !saw_value {
                    saw_value = true;
                } else {
                    return Err("malformed attribute selector".into());
                }
            }
            Token::Delim('=') => {
                if !saw_name || saw_eq {
                    return Err("malformed attribute selector".into());
                }
                saw_eq = true;
            }
            Token::SubstringMatch => {
                return Err("the attribute operator *= is not allowed".into());
            }
            Token::PrefixMatch => {
                return Err("the attribute operator ^= is not allowed".into());
            }
            Token::SuffixMatch => {
                return Err("the attribute operator $= is not allowed".into());
            }
            Token::IncludeMatch => {
                return Err("the attribute operator ~= is not allowed".into());
            }
            Token::DashMatch => {
                return Err("the attribute operator |= is not allowed".into());
            }
            _ => return Err("unsupported token in attribute selector".into()),
        }
    }

    if !saw_name || (saw_eq && !saw_value) {
        return Err("malformed attribute selector".into());
    }
    Ok(())
}

/// Parses and scores a single selector with `cssparser`. Returns the selector's
/// matching cost, or a refusal reason if the selector violates security guards,
/// uses a universal `*` selector, exceeds `MAX_COMBINATOR_DEPTH`, or exceeds
/// `MAX_SELECTOR_COST`.
pub fn analyze_selector(sel: &str) -> Result<usize, String> {
    if sel.contains('"') || sel.contains('\'') || sel.contains('\\') || sel.contains('/') {
        return Err("quotes, escapes and comments are not allowed in a selector".into());
    }
    if sel.contains('{') || sel.contains('}') || sel.contains(';') || sel.contains('@') {
        return Err("a selector may not contain { } ; or @".into());
    }

    let lower = normalized_for_inspection(sel);
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    for token in PROTECTED_SELECTOR_TOKENS {
        if compact.contains(token) {
            return Err(
                "targets a protected root, dialog, palette, settings, alert or supervision surface"
                    .into(),
            );
        }
    }

    let mut parser = Parser::new(sel);

    let mut cost: usize = 0;
    let mut combinator_depth: usize = 0;
    let mut has_any_compound = false;
    let mut saw_whitespace_since_compound = false;
    let mut pending_combinator: Option<char> = None;

    let account_combinator = |has_any: &mut bool,
                              saw_ws: &mut bool,
                              pending: &mut Option<char>,
                              depth: &mut usize,
                              total_cost: &mut usize|
     -> Result<(), String> {
        if *has_any {
            if pending.is_some() {
                *pending = None;
                *saw_ws = false;
            } else if *saw_ws {
                *depth += 1;
                *total_cost += COST_DESCENDANT_COMBINATOR;
                *saw_ws = false;
            }
        }
        *has_any = true;
        Ok(())
    };

    while !parser.is_exhausted() {
        let tok = match parser.next_including_whitespace() {
            Ok(t) => t.clone(),
            Err(_) => break,
        };
        match tok {
            Token::WhiteSpace(_) => {
                if has_any_compound && pending_combinator.is_none() {
                    saw_whitespace_since_compound = true;
                }
            }
            Token::Delim('*') => {
                return Err("universal selector '*' is not allowed".into());
            }
            Token::Delim('|') => {
                return Err("namespace combinator '|' is not allowed".into());
            }
            Token::Delim(c @ ('>' | '+' | '~')) => {
                if !has_any_compound {
                    return Err("a selector may not start with a combinator".into());
                }
                if pending_combinator.is_some() {
                    return Err("consecutive combinators are not allowed in a selector".into());
                }
                pending_combinator = Some(c);
                saw_whitespace_since_compound = false;
                combinator_depth += 1;
                cost += COST_EXPLICIT_COMBINATOR;
            }
            Token::Delim('.') => {
                account_combinator(
                    &mut has_any_compound,
                    &mut saw_whitespace_since_compound,
                    &mut pending_combinator,
                    &mut combinator_depth,
                    &mut cost,
                )?;
                match parser.next_including_whitespace() {
                    Ok(Token::Ident(class_name)) => {
                        let lower_name = class_name.to_ascii_lowercase();
                        if matches!(lower_name.as_str(), "html" | "body" | "head") {
                            return Err(format!("a selector may not name <{lower_name}>"));
                        }
                        cost += COST_SIMPLE_SELECTOR;
                    }
                    _ => return Err("expected class name after '.'".into()),
                }
            }
            Token::Ident(ident) => {
                let lower_name = ident.to_ascii_lowercase();
                if matches!(lower_name.as_str(), "html" | "body" | "head") {
                    return Err(format!("a selector may not name <{lower_name}>"));
                }
                account_combinator(
                    &mut has_any_compound,
                    &mut saw_whitespace_since_compound,
                    &mut pending_combinator,
                    &mut combinator_depth,
                    &mut cost,
                )?;
                cost += COST_SIMPLE_SELECTOR;
            }
            Token::IDHash(id) | Token::Hash(id) => {
                let lower_id = id.to_ascii_lowercase();
                if matches!(lower_id.as_str(), "html" | "body" | "head") {
                    return Err(format!("a selector may not name <{lower_id}>"));
                }
                account_combinator(
                    &mut has_any_compound,
                    &mut saw_whitespace_since_compound,
                    &mut pending_combinator,
                    &mut combinator_depth,
                    &mut cost,
                )?;
                cost += COST_SIMPLE_SELECTOR;
            }
            Token::SquareBracketBlock => {
                account_combinator(
                    &mut has_any_compound,
                    &mut saw_whitespace_since_compound,
                    &mut pending_combinator,
                    &mut combinator_depth,
                    &mut cost,
                )?;
                let attr_res: Result<(), ParseError<String>> =
                    parser.parse_nested_block(|nested| {
                        validate_attribute_block(nested).map_err(ParseError::custom)
                    });
                if let Err(err) = attr_res {
                    return Err(match err.kind {
                        cssparser::ParseErrorKind::Custom(msg) => msg,
                        _ => "malformed attribute selector".into(),
                    });
                }
                cost += COST_ATTRIBUTE_SELECTOR;
            }
            Token::Colon => {
                account_combinator(
                    &mut has_any_compound,
                    &mut saw_whitespace_since_compound,
                    &mut pending_combinator,
                    &mut combinator_depth,
                    &mut cost,
                )?;
                let next_tok = parser
                    .next_including_whitespace()
                    .map_err(|_| "expected pseudo-class or pseudo-element after ':'".to_string())?
                    .clone();
                match next_tok {
                    Token::Colon => {
                        let pe_tok = parser
                            .next_including_whitespace()
                            .map_err(|_| "expected pseudo-element name after '::'".to_string())?
                            .clone();
                        match pe_tok {
                            Token::Ident(name) => {
                                let lower_name = name.to_ascii_lowercase();
                                if lower_name.starts_with('-') {
                                    return Err(
                                        "vendor-prefixed pseudo-classes and elements are not allowed"
                                            .into(),
                                    );
                                }
                                if !matches!(
                                    lower_name.as_str(),
                                    "before" | "after" | "placeholder" | "selection"
                                ) {
                                    return Err(format!(
                                        "the pseudo-element ::{lower_name} is not allowed"
                                    ));
                                }
                                cost += COST_PSEUDO;
                            }
                            Token::Function(name) => {
                                let lower_name = name.to_ascii_lowercase();
                                return Err(format!(
                                    "the pseudo-element ::{lower_name} is not allowed"
                                ));
                            }
                            _ => return Err("malformed pseudo-element".into()),
                        }
                    }
                    Token::Ident(name) => {
                        let lower_name = name.to_ascii_lowercase();
                        if lower_name.starts_with('-') {
                            return Err(
                                "vendor-prefixed pseudo-classes and elements are not allowed"
                                    .into(),
                            );
                        }
                        if matches!(
                            lower_name.as_str(),
                            "before" | "after" | "first-line" | "first-letter"
                        ) {
                            return Err(format!(":{lower_name} is not allowed; write the :: form"));
                        }
                        let with_colon = format!(":{lower_name}");
                        if FORBIDDEN_PSEUDOS.contains(&with_colon.as_str()) {
                            return Err(format!("{with_colon}(…) is not allowed in a selector"));
                        }
                        cost += COST_PSEUDO;
                    }
                    Token::Function(name) => {
                        let lower_name = name.to_ascii_lowercase();
                        if lower_name.starts_with('-') {
                            return Err(
                                "vendor-prefixed pseudo-classes and elements are not allowed"
                                    .into(),
                            );
                        }
                        let with_colon = format!(":{lower_name}");
                        if FORBIDDEN_PSEUDOS.contains(&with_colon.as_str()) {
                            return Err(format!("{with_colon}(…) is not allowed in a selector"));
                        }
                        if !NTH_FUNCTIONS.contains(&lower_name.as_str()) {
                            return Err("only :nth-*(an+b) may take arguments in a selector".into());
                        }
                        let nth_res: Result<(), ParseError<()>> =
                            parser.parse_nested_block(|nested| {
                                cssparser::parse_nth(nested)?;
                                nested.expect_exhausted()?;
                                Ok(())
                            });
                        if nth_res.is_err() {
                            return Err("only :nth-*(an+b) may take arguments in a selector".into());
                        }
                        cost += COST_NTH_PSEUDO;
                    }
                    _ => return Err("malformed pseudo-class".into()),
                }
            }
            Token::Comma => {
                return Err("unexpected comma inside single selector".into());
            }
            _ => {
                return Err("unsupported token in selector".into());
            }
        }
    }

    if !has_any_compound {
        return Err("empty selector".into());
    }
    if pending_combinator.is_some() {
        return Err("a selector may not end with a combinator".into());
    }
    if combinator_depth > MAX_COMBINATOR_DEPTH {
        return Err(format!(
            "combinator depth {combinator_depth} exceeds maximum of {MAX_COMBINATOR_DEPTH}"
        ));
    }
    if cost > MAX_SELECTOR_COST {
        return Err(format!(
            "selector cost {cost} exceeds maximum of {MAX_SELECTOR_COST}"
        ));
    }

    Ok(cost)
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

/// Splits a selector list on top-level commas (outside `(...)` and `[...]`).
fn split_selector_list(selectors: &str) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let mut paren_depth: usize = 0;
    let mut bracket_depth: usize = 0;
    let mut start = 0;
    for (i, ch) in selectors.char_indices() {
        match ch {
            '(' => paren_depth += 1,
            ')' => {
                paren_depth = paren_depth
                    .checked_sub(1)
                    .ok_or_else(|| "unbalanced parenthesis in selector".to_string())?;
            }
            '[' => bracket_depth += 1,
            ']' => {
                bracket_depth = bracket_depth
                    .checked_sub(1)
                    .ok_or_else(|| "unbalanced bracket in selector".to_string())?;
            }
            ',' if paren_depth == 0 && bracket_depth == 0 => {
                parts.push(&selectors[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if paren_depth != 0 {
        return Err("unbalanced parenthesis in selector".into());
    }
    if bracket_depth != 0 {
        return Err("unbalanced bracket in selector".into());
    }
    parts.push(&selectors[start..]);
    Ok(parts)
}

fn scope_selector_list(selectors: &str) -> Result<(String, usize), String> {
    let mut scoped = Vec::new();
    let mut total_cost = 0usize;
    for part in split_selector_list(selectors)? {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cost = analyze_selector(trimmed)
            .map_err(|reason| format!("Selector '{trimmed}' refused: {reason}"))?;
        total_cost = total_cost.saturating_add(cost);
        scoped.push(format!(
            "[data-waylode-moddable=\"true\"] {}",
            guard_protected(trimmed)
        ));
    }
    if scoped.is_empty() {
        return Err("Empty selector list".into());
    }
    Ok((scoped.join(", "), total_cost))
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

/// Raw RGB triplet tokens (`r g b`) from `src/app.css`. Because they expand to
/// bare numeric channels rather than a complete CSS color, mods may only use
/// them inside `rgb(var(--c-*))`, `rgb(var(--c-*) / <alpha>)`, or
/// `rgba(var(--c-*), <alpha>)`.
pub const ALLOWED_RGB_TRIPLET_TOKENS: &[&str] = &[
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
    "--c-on-danger",
    "--c-ok",
    "--c-on-ok",
    "--c-warn",
    "--c-on-warn",
    "--c-info",
    "--c-on-info",
    "--c-unknown",
    "--c-on-unknown",
];

/// Full semantic color tokens (`rgb(var(--c-*))`) from `src/app.css` `@theme`.
/// These expand to ready-to-use CSS colors and may be referenced directly via
/// `var(--color-*)` in color properties.
pub const ALLOWED_COLOR_VAR_TOKENS: &[&str] = &[
    "--color-background",
    "--color-surface",
    "--color-surfaceHover",
    "--color-border",
    "--color-accent",
    "--color-textPrimary",
    "--color-textMuted",
    "--color-faint",
    "--color-onAccent",
    "--color-ok",
    "--color-onOk",
    "--color-warn",
    "--color-onWarn",
    "--color-danger",
    "--color-onDanger",
    "--color-info",
    "--color-onInfo",
    "--color-unknown",
    "--color-onUnknown",
];

/// Theme radius length tokens. Only these may be referenced via `var()` in
/// length properties so color tokens cannot be passed where lengths are expected.
pub const ALLOWED_LENGTH_VAR_TOKENS: &[&str] = &[
    "--gp-r-xs",
    "--gp-r-sm",
    "--gp-r-md",
    "--gp-r-lg",
    "--gp-r-xl",
    "--gp-r-full",
];

fn semantic_color_alias_for_triplet(triplet: &str) -> Option<&'static str> {
    match triplet {
        "--c-bg" => Some("--color-background"),
        "--c-surface" => Some("--color-surface"),
        "--c-surface-hover" => Some("--color-surfaceHover"),
        "--c-border" => Some("--color-border"),
        "--c-accent" => Some("--color-accent"),
        "--c-text" => Some("--color-textPrimary"),
        "--c-text-muted" => Some("--color-textMuted"),
        "--c-text-faint" => Some("--color-faint"),
        "--c-on-accent" => Some("--color-onAccent"),
        "--c-ok" => Some("--color-ok"),
        "--c-on-ok" => Some("--color-onOk"),
        "--c-warn" => Some("--color-warn"),
        "--c-on-warn" => Some("--color-onWarn"),
        "--c-danger" => Some("--color-danger"),
        "--c-on-danger" => Some("--color-onDanger"),
        "--c-info" => Some("--color-info"),
        "--c-on-info" => Some("--color-onInfo"),
        "--c-unknown" => Some("--color-unknown"),
        "--c-on-unknown" => Some("--color-onUnknown"),
        _ => None,
    }
}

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

/// `var(--token)` or `var(--token, fallback)`: returns the canonical token name
/// from `allowed` and the optional fallback.
fn parse_var_in<'a>(
    s: &'a str,
    allowed: &[&'static str],
) -> Option<(&'static str, Option<&'a str>)> {
    let inner = s.strip_prefix("var(")?.strip_suffix(')')?;
    let (name, fallback) = match inner.split_once(',') {
        Some((n, f)) => (n.trim(), Some(f.trim())),
        None => (inner.trim(), None),
    };
    let canonical = allowed
        .iter()
        .copied()
        .find(|t| t.eq_ignore_ascii_case(name))?;
    Some((canonical, fallback))
}

fn alpha_token_ok(tok: &str) -> bool {
    // "none" is not accepted: rgb(0 0 0 / none) is a zero alpha.
    split_number(tok)
        .is_some_and(|(n, unit)| (0.0..=1000.0).contains(&n) && matches!(unit, "" | "%"))
}

fn rgb_triplet_fallback_ok(fallback: &str) -> bool {
    if fallback.contains(['(', ')']) {
        return false;
    }
    let toks: Vec<&str> = fallback.split_whitespace().collect();
    toks.len() == 3
        && toks.iter().all(|t| {
            split_number(t).is_some_and(|(n, unit)| n.abs() <= 1000.0 && matches!(unit, "" | "%"))
        })
}

/// Parses `var(--c-*)`, `var(--c-*) / <alpha>`, or `var(--c-*), <alpha>` inside
/// `rgb(...)` / `rgba(...)`. Returns the triplet token name and optional alpha token.
fn parse_rgb_var_args(inner: &str) -> Option<(&'static str, Option<&str>)> {
    let inner = inner.trim();
    let slash_parts = split_top_level(inner, '/')?;
    let (var_part, alpha_part) = match slash_parts.as_slice() {
        [only] => {
            let comma_parts = split_top_level(only.trim(), ',')?;
            match comma_parts.as_slice() {
                [v] => (v.trim(), None),
                [v, a] => (v.trim(), Some(a.trim())),
                _ => return None,
            }
        }
        [v, a] => (v.trim(), Some(a.trim())),
        _ => return None,
    };
    let (token, fallback) = parse_var_in(var_part, ALLOWED_RGB_TRIPLET_TOKENS)?;
    if !fallback.is_none_or(rgb_triplet_fallback_ok) {
        return None;
    }
    if let Some(alpha) = alpha_part {
        if !alpha_token_ok(alpha) {
            return None;
        }
    }
    Some((token, alpha_part))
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

/// The colour grammar: hex, a named colour, rgb()/rgba() with plain numeric
/// arguments or an allowlisted `--c-*` RGB triplet token (with optional alpha),
/// hsl()/hsla()/oklch() with plain numeric arguments, or a semantic `--color-*`
/// token (with an optional colour fallback). Nothing else, so no calc(), env(),
/// attr() or url().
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
        "var" => parse_var_in(s, ALLOWED_COLOR_VAR_TOKENS)
            .is_some_and(|(_, fallback)| fallback.is_none_or(|f| valid_color(f, depth + 1))),
        "rgb" | "rgba" => color_args_ok(inner) || parse_rgb_var_args(inner).is_some(),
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
    let (func, rest) = s.split_once('(')?;
    let inner = rest.strip_suffix(')')?;
    if matches!(func, "rgb" | "rgba") {
        if let Some((_, alpha)) = parse_rgb_var_args(inner) {
            let (n, unit) = split_number(alpha?)?;
            return Some(if unit == "%" { n / 100.0 } else { n });
        }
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

/// Text that is invisible, or nearly so, hides the interface it sits on.
fn visible_text_color(s: &str) -> bool {
    valid_color(s, 0) && color_alpha(s).is_none_or(|a| a >= 0.3)
}

/// A length with a unit (or a bare 0), within a sane bound. The bound is in px;
/// em, rem and ch get an eighth of it, a percentage is capped at 50 and only
/// where `allow_pct`. Only `--gp-r-*` radius tokens are accepted via `var()`.
fn length_ok(tok: &str, signed: bool, max_px: f32, allow_pct: bool) -> bool {
    if tok.starts_with("var(") {
        return parse_var_in(tok, ALLOWED_LENGTH_VAR_TOKENS)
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
        "" | "em" | "rem" => (1.0..=2.0).contains(&n),
        "px" | "pt" => (10.0..=32.0).contains(&n),
        "%" => (100.0..=200.0).contains(&n),
        _ => false,
    })
}

fn words_ok(v: &str, words: &[&str], count: std::ops::RangeInclusive<usize>) -> bool {
    split_spaces(v)
        .is_some_and(|toks| count.contains(&toks.len()) && toks.iter().all(|t| words.contains(t)))
}

/// Restores canonical camelCase spelling for allowlisted `--color-*` custom
/// properties after `normalized_for_inspection` lower-cased the value, because
/// CSS custom property names are case-sensitive in browsers.
fn restore_semantic_color_token_case(v: &str) -> String {
    if !v.contains("--color-") {
        return v.to_string();
    }
    let bytes = v.as_bytes();
    let mut out = String::with_capacity(v.len());
    let mut i = 0;
    while i < bytes.len() {
        if v[i..].starts_with("--color-") {
            let start = i;
            i += "--color-".len();
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            let raw_tok = &v[start..i];
            if let Some(&canonical) = ALLOWED_COLOR_VAR_TOKENS
                .iter()
                .find(|t| t.eq_ignore_ascii_case(raw_tok))
            {
                out.push_str(canonical);
            } else {
                out.push_str(raw_tok);
            }
        } else {
            let ch = v[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn property_accepts_color(prop: &str) -> bool {
    matches!(
        prop,
        "color"
            | "background"
            | "background-color"
            | "border-color"
            | "outline-color"
            | "text-decoration-color"
            | "accent-color"
            | "caret-color"
            | "box-shadow"
            | "text-shadow"
    ) || prop.ends_with("-color")
}

/// Finds the first bare `var(--c-*)` RGB triplet token not directly wrapped in
/// `rgb(...)` or `rgba(...)`, so we can emit an actionable warning.
fn find_bare_rgb_triplet_token(v: &str) -> Option<&'static str> {
    let mut search_from = 0;
    while let Some(rel) = v[search_from..].find("var(") {
        let pos = search_from + rel;
        let before = v[..pos].trim_end();
        let wrapped_in_rgb = before.ends_with("rgb(") || before.ends_with("rgba(");
        let after_var = &v[pos + 4..];
        if !wrapped_in_rgb {
            let tok_start = after_var.trim_start();
            let tok_end = tok_start
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .unwrap_or(tok_start.len());
            let tok = &tok_start[..tok_end];
            if let Some(&canonical) = ALLOWED_RGB_TRIPLET_TOKENS.iter().find(|t| **t == tok) {
                return Some(canonical);
            }
        }
        search_from = pos + 4;
    }
    None
}

/// The value to emit for `prop`, or None when it is outside that property's
/// grammar. `v` is already escape-decoded and lower-cased, so what is checked
/// is exactly what is written (with canonical casing restored for `--color-*`).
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
        "letter-spacing" => v == "normal" || length_ok(&v, false, 4.0, false),
        "line-height" => line_height_ok(&v),
        // Absolute units only, tightly capped: a percentage or oversized spacing
        // pushes supervision cards or pane controls out of view.
        "padding" => lengths_ok(&v, 1..=4, false, 16.0, false),
        "gap" => lengths_ok(&v, 1..=2, false, 12.0, false),
        other if other.starts_with("padding-") => lengths_ok(&v, 1..=1, false, 16.0, false),
        other if other.ends_with("-radius") => lengths_ok(&v, 1..=2, false, 64.0, true),
        other if other.ends_with("-color") => valid_color(&v, 0),
        other if other.ends_with("-width") => {
            matches!(v.as_str(), "thin" | "medium" | "thick") || length_ok(&v, false, 8.0, false)
        }
        other if other.ends_with("-style") => words_ok(&v, BORDER_STYLES, 1..=1),
        _ => false,
    };
    if !ok {
        return None;
    }
    let v = restore_semantic_color_token_case(&v);
    // Last gate, on the text that will be written.
    let safe = v
        .bytes()
        .all(|b| b.is_ascii_alphabetic() || b.is_ascii_digit() || b" #.%,()/+-_".contains(&b));
    safe.then_some(v)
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
    let mut kept = Vec::new();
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
            warnings.push(format!("Removed '{prop}': a mod may only theme (colours, borders, shadows, fonts, padding)"));
            continue;
        }
        let decoded = normalized_for_inspection(val_raw.trim());
        let (value, important) = strip_important(&decoded);
        if important {
            warnings.push(format!(
                "Stripped '!important' from '{prop}': mod declarations may not outrank Waylode styles"
            ));
        }
        if value.len() > MAX_VALUE_BYTES {
            warnings.push(format!("Removed '{prop}': value is too long"));
            continue;
        }
        match validate_value(&prop, &value) {
            Some(v) => kept.push(format!("{prop}: {v}")),
            None => {
                if property_accepts_color(&prop) {
                    if let Some(token) = find_bare_rgb_triplet_token(&value) {
                        if let Some(alias) = semantic_color_alias_for_triplet(token) {
                            warnings.push(format!(
                                "Removed '{prop}': '{token}' is a raw RGB triplet; wrap it as rgb(var({token})) or use var({alias})"
                            ));
                        } else {
                            warnings.push(format!(
                                "Removed '{prop}': '{token}' is a raw RGB triplet; wrap it as rgb(var({token}))"
                            ));
                        }
                        continue;
                    }
                }
                if prop == "color" && valid_color(&value, 0) {
                    warnings.push(
                        "Removed 'color': text opacity must be at least 0.3 so text stays readable"
                            .into(),
                    );
                    continue;
                }
                warnings.push(format!(
                    "Removed '{prop}': value is outside what a mod may set"
                ));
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

#[derive(Default)]
struct SanitizeBudget {
    rule_count: usize,
    total_selector_cost: usize,
    output_bytes: usize,
    warned_rule_cap: bool,
    warned_cost_cap: bool,
    warned_byte_cap: bool,
}

fn sanitize_blocks(
    css: &str,
    warnings: &mut Vec<String>,
    depth: usize,
    budget: &mut SanitizeBudget,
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
                let wrapper_overhead = prelude.len() + " {\n}\n".len();
                if budget.output_bytes + wrapper_overhead > MAX_SANITIZED_CSS_BYTES {
                    if !budget.warned_byte_cap {
                        warnings.push(format!(
                            "Sanitized CSS output exceeded {} byte budget; remaining rules dropped",
                            MAX_SANITIZED_CSS_BYTES
                        ));
                        budget.warned_byte_cap = true;
                    }
                    continue;
                }
                budget.output_bytes += wrapper_overhead;
                let inner_sanitized = sanitize_blocks(inner, warnings, depth + 1, budget)?;
                if !inner_sanitized.trim().is_empty() {
                    out.push_str(prelude);
                    out.push_str(" {\n");
                    out.push_str(&inner_sanitized);
                    out.push_str("}\n");
                } else {
                    budget.output_bytes = budget.output_bytes.saturating_sub(wrapper_overhead);
                }
            } else {
                warnings.push(format!("Blocked at-rule '{prelude}'"));
            }
            continue;
        }

        match scope_selector_list(prelude) {
            Ok((scoped_sel, sel_cost)) => {
                let decls = sanitize_declarations(inner, warnings)?;
                if !decls.is_empty() {
                    if budget.rule_count + 1 > MAX_MOD_CSS_RULES {
                        if !budget.warned_rule_cap {
                            warnings.push(format!(
                                "Mod CSS exceeded maximum of {MAX_MOD_CSS_RULES} rules; remaining rules dropped"
                            ));
                            budget.warned_rule_cap = true;
                        }
                        continue;
                    }
                    if budget.total_selector_cost.saturating_add(sel_cost) > MAX_MOD_SELECTOR_COST {
                        if !budget.warned_cost_cap {
                            warnings.push(format!(
                                "Mod CSS exceeded total selector cost budget ({MAX_MOD_SELECTOR_COST}); remaining rules dropped"
                            ));
                            budget.warned_cost_cap = true;
                        }
                        continue;
                    }
                    let rule_text = format!("{scoped_sel} {{ {decls} }}\n");
                    if budget.output_bytes + rule_text.len() > MAX_SANITIZED_CSS_BYTES {
                        if !budget.warned_byte_cap {
                            warnings.push(format!(
                                "Sanitized CSS output exceeded {} byte budget; remaining rules dropped",
                                MAX_SANITIZED_CSS_BYTES
                            ));
                            budget.warned_byte_cap = true;
                        }
                        continue;
                    }
                    budget.rule_count += 1;
                    budget.total_selector_cost += sel_cost;
                    budget.output_bytes += rule_text.len();
                    out.push_str(&rule_text);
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
    let mut budget = SanitizeBudget::default();
    let css = sanitize_blocks(&no_comments, &mut warnings, 0, &mut budget)?;
    Ok(CssSanitizeResult {
        css,
        warnings,
        rule_count: budget.rule_count,
        total_selector_cost: budget.total_selector_cost,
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
        dropped("background-color: var(--c-accent, var(--h))");
        dropped("color: var(--c-accent)");
        dropped("background-color: var(--c-surface, #fff)");
        kept("color: rgb(var(--c-accent))", "color: rgb(var(--c-accent))");
        kept("color: var(--color-accent)", "color: var(--color-accent)");
        kept(
            "color: var(--color-textPrimary)",
            "color: var(--color-textPrimary)",
        );
        kept(
            "background-color: var(--color-surface, #fff)",
            "background-color: var(--color-surface, #fff)",
        );
    }

    #[test]
    fn rgb_var_triplets_and_semantic_color_aliases_work_with_warnings_for_bare_triplets() {
        kept(
            "background-color: rgb(var(--c-accent))",
            "background-color: rgb(var(--c-accent))",
        );
        kept(
            "background-color: rgb(var(--c-surface) / 50%)",
            "background-color: rgb(var(--c-surface) / 50%)",
        );
        kept(
            "background-color: rgb(var(--c-accent) / 0.15)",
            "background-color: rgb(var(--c-accent) / 0.15)",
        );
        kept(
            "background-color: rgba(var(--c-accent), 0.25)",
            "background-color: rgba(var(--c-accent), 0.25)",
        );
        kept("color: rgb(var(--c-on-ok))", "color: rgb(var(--c-on-ok))");
        kept("color: var(--color-accent)", "color: var(--color-accent)");
        kept(
            "color: var(--color-textPrimary)",
            "color: var(--color-textPrimary)",
        );
        kept(
            "background-color: var(--color-surfaceHover, rgb(var(--c-surface)))",
            "background-color: var(--color-surfaceHover, rgb(var(--c-surface)))",
        );
        kept(
            "color: rgb(var(--c-text) / 0.5)",
            "color: rgb(var(--c-text) / 0.5)",
        );
        kept(
            "color: rgba(var(--c-text), 0.8)",
            "color: rgba(var(--c-text), 0.8)",
        );

        // Bare RGB triplet in a color property is dropped with an actionable warning.
        let bare = sanitize_mod_css(".gp-card { color: var(--c-accent); }").unwrap();
        assert!(bare.css.is_empty(), "bare triplet was kept: {}", bare.css);
        assert!(
            bare.warnings
                .iter()
                .any(|w| w.contains("rgb(var(--c-accent))") && w.contains("var(--color-accent)")),
            "expected actionable bare-triplet warning, got: {:?}",
            bare.warnings
        );

        // Low-alpha rgb(var(--c-*)) text color is dropped with an actionable warning.
        let faint = sanitize_mod_css(".gp-card { color: rgb(var(--c-text) / 0.1); }").unwrap();
        assert!(
            faint.css.is_empty(),
            "low-alpha text was kept: {}",
            faint.css
        );
        assert!(
            faint.warnings.iter().any(|w| w.contains("0.3")),
            "expected actionable opacity-floor warning, got: {:?}",
            faint.warnings
        );

        for bad in [
            "color: rgba(var(--c-text), 0.1)",
            "color: rgb(var(--c-text) / 20%)",
            "background-color: hsl(var(--c-accent))",
            "background-color: oklch(var(--c-accent))",
            "background-color: rgb(var(--color-accent))",
            "background-color: rgb(var(--gp-r-md))",
            "background-color: rgb(var(--c-accent), 0, 0)",
            "background-color: rgb(var(--c-accent) / none)",
            "background-color: rgb(var(--c-accent) / calc(1))",
            "background-color: rgb(var(--c-accent) 0.5)",
            "color: var(--gp-r-md)",
        ] {
            dropped(bad);
        }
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
        kept(
            "background: linear-gradient(45deg, var(--color-background), var(--color-surface))",
            "background: linear-gradient(45deg, var(--color-background), var(--color-surface))",
        );
        for bad in [
            "background: linear-gradient(45deg, var(--c-bg), var(--c-surface))",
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
        kept(
            "border-radius: var(--gp-r-md)",
            "border-radius: var(--gp-r-md)",
        );
        for bad in [
            "padding: var(--c-accent)",
            "padding: var(--color-accent)",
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
    fn important_is_stripped_and_cannot_outrank_native_styles() {
        for input in [
            "color: red !important",
            "color: red ! important",
            "color: red !\\69mportant",
            "color: red !IMPORTANT",
        ] {
            let res = sanitize_mod_css(&format!(".gp-card {{ {input} }}")).unwrap();
            assert_eq!(
                res.css.trim(),
                format!("{ROOT} .gp-card{GUARD} {{ color: red }}")
            );
            assert!(
                !res.css.contains("!important"),
                "leaked !important for: {input}"
            );
            assert!(
                res.warnings.iter().any(|w| w.contains("!important")),
                "missing warning for: {input}"
            );
        }
        dropped("display: none !important");
        dropped("color: red !important !important");
    }

    #[test]
    fn supervision_selector_tokens_are_refused() {
        for sel in [
            "[data-manvi-chip]",
            "[data-testid=manvi-status]",
            "[data-host-load-trigger]",
            "[data-host-load-panel]",
            ".mavi-approval",
            ".mavi-question",
            ".agent-decisions",
            "[data-terminal-acknowledge]",
            "[data-testid=bypass-acknowledge]",
            "[data-testid=bypass-decline]",
            "[data-testid=status-unavailable]",
            ".gp-chip[data-tone=danger]",
            ".gp-btn[data-variant=primary]",
        ] {
            let res = sanitize_mod_css(&format!("{sel} {{ color: red }}")).unwrap();
            assert!(res.css.is_empty(), "kept supervision selector: {sel}");
            assert!(!res.warnings.is_empty(), "missing warning for: {sel}");
        }
    }

    #[test]
    fn tightened_spacing_caps_reject_oversized_values() {
        kept("padding: 16px", "padding: 16px");
        kept("padding-top: 12px", "padding-top: 12px");
        kept("gap: 12px", "gap: 12px");
        kept("letter-spacing: 4px", "letter-spacing: 4px");
        kept("line-height: 2", "line-height: 2");
        kept("line-height: 32px", "line-height: 32px");
        kept("line-height: 200%", "line-height: 200%");
        for oversized in [
            "padding: 17px",
            "padding: 24px",
            "padding-left: 20px",
            "gap: 13px",
            "gap: 24px",
            "letter-spacing: 5px",
            "letter-spacing: 24px",
            "line-height: 0.9",
            "line-height: 2.1",
            "line-height: 3",
            "line-height: 8px",
            "line-height: 33px",
            "line-height: 96px",
            "line-height: 80%",
            "line-height: 201%",
        ] {
            dropped(oversized);
        }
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

    // ---- AST selector cost scoring and per-mod budgets -------------------

    #[test]
    fn ast_parser_blocks_universal_selector_anywhere_including_descendants() {
        for bad in [
            "* { color: red }",
            "div * { color: red }",
            ".gp-card > * { color: red }",
            ".gp-card + * { color: red }",
            ".gp-card ~ * { color: red }",
            ".gp-card * .x { color: red }",
        ] {
            let res = sanitize_mod_css(bad).unwrap();
            assert!(
                res.css.is_empty(),
                "kept universal selector: {bad} -> {}",
                res.css
            );
            assert!(
                res.warnings
                    .iter()
                    .any(|w| w.contains("universal selector '*'")),
                "missing universal warning for {bad}: {:?}",
                res.warnings
            );
        }
    }

    #[test]
    fn ast_parser_scores_selector_cost_and_blocks_deep_combinator_chains() {
        // Simple class selector: cost 1
        assert_eq!(analyze_selector(".gp-card").unwrap(), 1);
        // Descendant combinator: .gp-card (1) + descendant (3) + span (1) = 5
        assert_eq!(analyze_selector(".gp-card span").unwrap(), 5);
        // Child combinator: .gp-card (1) + child (2) + span (1) = 4
        assert_eq!(analyze_selector(".gp-card > span").unwrap(), 4);
        // Attribute selector: .gp-card (1) + [data-size=sm] (4) = 5
        assert_eq!(analyze_selector(".gp-card[data-size=sm]").unwrap(), 5);
        // :nth-child: .gp-card (1) + :nth-child(2n+1) (4) = 5
        assert_eq!(analyze_selector(".gp-card:nth-child(2n+1)").unwrap(), 5);
        // :nth-child with `of` selector list is rejected
        assert!(analyze_selector(".gp-card:nth-child(2n+1 of .other)").is_err());

        // Deep combinator chain (depth 4 > MAX_COMBINATOR_DEPTH 3) is blocked.
        let deep = sanitize_mod_css(".a .b .c .d .e { color: red }").unwrap();
        assert!(deep.css.is_empty());
        assert!(
            deep.warnings.iter().any(|w| w.contains("combinator depth")),
            "{:?}",
            deep.warnings
        );

        let deep_child = sanitize_mod_css(".a > .b > .c > .d > .e { color: red }").unwrap();
        assert!(deep_child.css.is_empty());

        // Expensive selector exceeding MAX_SELECTOR_COST (16) even at depth <= 3:
        // .a[data-x=a][data-y=b] .b[data-z=c]:nth-child(2n+1)
        // = 1 + 4 + 4 + 3 + 1 + 4 + 4 = 21 > 16
        let expensive =
            sanitize_mod_css(".a[data-x=a][data-y=b] .b[data-z=c]:nth-child(2n+1) { color: red }")
                .unwrap();
        assert!(expensive.css.is_empty());
        assert!(
            expensive
                .warnings
                .iter()
                .any(|w| w.contains("selector cost")),
            "{:?}",
            expensive.warnings
        );
    }

    #[test]
    fn enforces_rule_count_cap_and_reports_warning() {
        let input = ".gp-card { color: red }\n".repeat(MAX_MOD_CSS_RULES + 50);
        let res = sanitize_mod_css(&input).unwrap();
        assert_eq!(res.rule_count, MAX_MOD_CSS_RULES);
        assert!(
            res.warnings
                .iter()
                .any(|w| w.contains(&format!("maximum of {MAX_MOD_CSS_RULES} rules"))),
            "{:?}",
            res.warnings
        );
    }

    #[test]
    fn enforces_per_mod_selector_cost_budget() {
        // Each rule has cost: .a[data-x=a] .b[data-y=b] = 1 + 4 + 3 + 1 + 4 = 13 <= 16.
        // 100 rules * 13 = 1300 > MAX_MOD_SELECTOR_COST (1024).
        let input = ".a[data-x=a] .b[data-y=b] { color: red }\n".repeat(100);
        let res = sanitize_mod_css(&input).unwrap();
        assert!(res.total_selector_cost <= MAX_MOD_SELECTOR_COST);
        assert_eq!(res.rule_count, MAX_MOD_SELECTOR_COST / 13);
        assert!(
            res.warnings
                .iter()
                .any(|w| w.contains("selector cost budget")),
            "{:?}",
            res.warnings
        );
    }

    #[test]
    fn enforces_sanitized_output_byte_budget() {
        // Each comma-separated selector adds 89 bytes of scoping/guard overhead,
        // so raw input under 64 KiB can easily expand past MAX_SANITIZED_CSS_BYTES.
        // A rule with 12 short selectors `.a, .b, ...` expands to ~1200 bytes.
        let rule = ".a,.b,.c,.d,.e,.f,.g,.h,.i,.j,.k,.l { color: red }\n";
        let input = rule.repeat(80);
        assert!(input.len() < MAX_MOD_CSS_BYTES);
        let res = sanitize_mod_css(&input).unwrap();
        assert!(
            res.css.len() <= MAX_SANITIZED_CSS_BYTES,
            "sanitized output {} exceeded cap {}",
            res.css.len(),
            MAX_SANITIZED_CSS_BYTES
        );
        assert!(
            res.warnings.iter().any(|w| w.contains("byte budget")),
            "{:?}",
            res.warnings
        );
    }
}
