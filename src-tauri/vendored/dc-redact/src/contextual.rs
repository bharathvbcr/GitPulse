//! Full contextual credential redaction and detection, with zero dependencies.
//!
//! This module is the single owner of contextual redaction rules previously
//! maintained in GitPulse's `ledger/redact.rs`:
//! - PEM / PGP private-key blocks (multiline and single-line, to footer or EOF)
//! - `Authorization` headers (quoted, embedded, and bare-to-EOL)
//! - `Cookie` / `Set-Cookie` headers (quoted, embedded, and bare-to-EOL)
//! - URL inline passwords (`scheme://user:password@host`)
//! - Named secret assignments (`password=...`, `api_key: ...`, etc.)
//! - Shell secret and userinfo flags (`--token ...`, `-u user:pass`, etc.)
//! - Long URL userinfo tokens (`scheme://<20+ chars with digit>@host`)
//!
//! Written with pure `std` string scanning (no `regex` crate) so `dc-redact`
//! remains dependency-free.

use crate::{SecretMatch, contains_secret, redact_secrets};
use std::borrow::Cow;

/// Canonical field names whose value is a credential.
pub const SECRET_FIELD_NAMES: [&str; 19] = [
    "password",
    "passwd",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "client_secret",
    "secret",
    "token",
    "auth_token",
    "oauth_token",
    "oauth2_bearer",
    "aws_secret_access_key",
    "aws_session_token",
    "aws_access_key_id",
    "authorization",
    "cookie",
    "set_cookie",
    "private_key",
];

/// Trailing words that make a compound name a credential name.
pub const SECRET_FIELD_SUFFIXES: [&str; 8] = [
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "credential",
    "credentials",
];

/// Specific `*_key` compound names that hold cryptographic/signing secrets.
pub const SECRET_KEY_ASSIGNMENT_NAMES: [&str; 5] = [
    "signing_key",
    "encryption_key",
    "master_key",
    "jwt_key",
    "secret_key",
];

const AUTH_SCHEMES: [&str; 6] = [
    "aws4-hmac-sha256",
    "negotiate",
    "bearer",
    "digest",
    "basic",
    "token",
];

const SHELL_SECRET_FLAGS: [&str; 15] = [
    "--aws-secret-access-key",
    "--aws-access-key-id",
    "--aws-session-token",
    "--oauth2-bearer",
    "--client-secret",
    "--refresh-token",
    "--access-token",
    "--oauth-token",
    "--auth-token",
    "--password",
    "--api-key",
    "--passwd",
    "--apikey",
    "--secret",
    "--token",
];

const SHELL_USERINFO_FLAGS: [&str; 4] = ["--proxy-user", "--userpass", "--user", "-u"];

/// Full contextual credential redaction: strips PEM private key blocks,
/// `Authorization`/`Cookie` headers, URL passwords, named secret assignments,
/// shell secret flags, vendor-shaped tokens, and long URL userinfo tokens.
pub fn redact_contextual(text: &str) -> String {
    let stage1 = redact_contextual_pass(Cow::Borrowed(text));
    let stage2 = redact_vendor_segments(stage1);
    let stage3 = redact_userinfo_tokens(stage2);
    if contains_secret(&stage3) {
        redact_secrets(&stage3)
    } else {
        stage3.into_owned()
    }
}

/// Detects a contextual credential on `line` (used by `find_secret_with_mode`
/// in `RedactionMode::Full`).
pub fn find_contextual_secret(line: &str) -> Option<SecretMatch> {
    if redact_private_key_blocks(Cow::Borrowed(line)).as_ref() != line {
        return Some(SecretMatch {
            name: "private key block",
            redacted: "<private key redacted>".to_string(),
        });
    }
    if redact_authorization_headers(Cow::Borrowed(line)).as_ref() != line {
        return Some(SecretMatch {
            name: "http authorization header",
            redacted: "<redacted>".to_string(),
        });
    }
    if redact_cookie_headers(Cow::Borrowed(line)).as_ref() != line {
        return Some(SecretMatch {
            name: "http cookie header",
            redacted: "<redacted>".to_string(),
        });
    }
    if redact_url_passwords(Cow::Borrowed(line)).as_ref() != line {
        return Some(SecretMatch {
            name: "password in a url",
            redacted: "<redacted>".to_string(),
        });
    }
    if redact_named_assignments(Cow::Borrowed(line)).as_ref() != line {
        return Some(SecretMatch {
            name: "credential assigned to a named key",
            redacted: "<redacted>".to_string(),
        });
    }
    if redact_shell_flags(Cow::Borrowed(line)).as_ref() != line {
        return Some(SecretMatch {
            name: "credential on a command line",
            redacted: "<redacted>".to_string(),
        });
    }
    if redact_userinfo_tokens(Cow::Borrowed(line)).as_ref() != line {
        return Some(SecretMatch {
            name: "token in a url",
            redacted: "<redacted>".to_string(),
        });
    }
    None
}

fn redact_contextual_pass(value: Cow<'_, str>) -> Cow<'_, str> {
    let out = redact_private_key_blocks(value);
    let out = redact_authorization_headers(out);
    let out = redact_cookie_headers(out);
    let out = redact_url_passwords(out);
    let out = redact_named_assignments(out);
    redact_shell_flags(out)
}

fn already_redacted_value(raw: &str) -> bool {
    let unquoted = raw
        .strip_prefix('"')
        .map(|v| v.strip_suffix('"').unwrap_or(v))
        .or_else(|| {
            raw.strip_prefix('\'')
                .map(|v| v.strip_suffix('\'').unwrap_or(v))
        })
        .unwrap_or(raw);
    unquoted == "<redacted>"
        || unquoted.starts_with("<redacted>\\n")
        || unquoted.starts_with("<redacted>\\r")
        || unquoted.starts_with("<redacted>\\t")
}

fn quote_wrapped_redacted(raw: &str) -> &'static str {
    match (raw.as_bytes().first(), raw.as_bytes().last()) {
        (Some(b'"'), Some(b'"')) if raw.len() >= 2 => "\"<redacted>\"",
        (Some(b'\''), Some(b'\'')) if raw.len() >= 2 => "'<redacted>'",
        (Some(b'"'), _) => "\"<redacted>",
        (Some(b'\''), _) => "'<redacted>",
        _ => "<redacted>",
    }
}

/// Case-insensitive ASCII prefix check at byte offset `at`.
fn starts_with_ignore_ascii_case(haystack: &str, at: usize, needle: &str) -> bool {
    haystack
        .get(at..at + needle.len())
        .is_some_and(|slice| slice.eq_ignore_ascii_case(needle))
}

/// Finds the next ASCII case-insensitive occurrence of `needle` at or after `from`.
fn find_ignore_ascii_case(haystack: &str, from: usize, needle: &str) -> Option<usize> {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || from + nb.len() > hb.len() {
        return None;
    }
    let first_lo = nb[0].to_ascii_lowercase();
    let first_hi = nb[0].to_ascii_uppercase();
    let mut i = from;
    let limit = hb.len() - nb.len();
    while i <= limit {
        let b = hb[i];
        if (b == first_lo || b == first_hi) && hb[i..i + nb.len()].eq_ignore_ascii_case(nb) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Matches `-----BEGIN[^\r\n]*?PRIVATE KEY(?: BLOCK)?-----` starting at `at`.
/// Returns the byte offset immediately after the closing `-----`.
fn match_pem_marker(text: &str, at: usize, kind: &str) -> Option<usize> {
    if !starts_with_ignore_ascii_case(text, at, kind) {
        return None;
    }
    let after_kind = at + kind.len();
    let line_end = text[after_kind..]
        .find(['\r', '\n'])
        .map_or(text.len(), |n| after_kind + n);
    let line = &text[after_kind..line_end];
    let pk_rel = find_ignore_ascii_case(line, 0, "private key")?;
    let after_pk = after_kind + pk_rel + "private key".len();
    let after_opt_block = if starts_with_ignore_ascii_case(text, after_pk, " block") {
        after_pk + " block".len()
    } else {
        after_pk
    };
    text[after_opt_block..]
        .starts_with("-----")
        .then_some(after_opt_block + 5)
}

/// Redacts PEM private key blocks from the BEGIN header through the END footer
/// (or end-of-input if truncated).
fn redact_private_key_blocks(value: Cow<'_, str>) -> Cow<'_, str> {
    let text: &str = &value;
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut cursor = 0usize;
    while let Some(begin) = find_ignore_ascii_case(text, cursor, "-----begin") {
        let Some(after_header) = match_pem_marker(text, begin, "-----begin") else {
            cursor = begin + 10;
            continue;
        };
        let mut search = after_header;
        let block_end = loop {
            match find_ignore_ascii_case(text, search, "-----end") {
                Some(end_pos) => {
                    if let Some(after_footer) = match_pem_marker(text, end_pos, "-----end") {
                        break after_footer;
                    }
                    search = end_pos + 8;
                }
                None => break text.len(),
            }
        };
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
        buf.push_str(&text[copied..begin]);
        buf.push_str("<private key redacted>");
        copied = block_end;
        cursor = block_end;
    }
    match out {
        None => value,
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
    }
}

fn is_horizontal_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t')
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Parses optional opening quote + `name` + optional closing quote + `\s*[:=]\s*`.
/// Returns `(value_start, name_was_quoted)` if matched at `at`.
fn parse_header_prefix(text: &str, at: usize, name: &str) -> Option<(usize, bool)> {
    let bytes = text.as_bytes();
    let (after_name, quoted) = if matches!(bytes.get(at), Some(b'"' | b'\'')) {
        if !starts_with_ignore_ascii_case(text, at + 1, name) {
            return None;
        }
        let end = at + 1 + name.len();
        if matches!(bytes.get(end), Some(b'"' | b'\'')) {
            (end + 1, true)
        } else {
            (end, false)
        }
    } else {
        if !starts_with_ignore_ascii_case(text, at, name) {
            return None;
        }
        let end = at + name.len();
        if matches!(bytes.get(end), Some(b'"' | b'\'')) {
            (end + 1, true)
        } else {
            (end, false)
        }
    };
    let sep = skip_ws(bytes, after_name);
    if !matches!(bytes.get(sep), Some(b':' | b'=')) {
        return None;
    }
    let val_start = skip_ws(bytes, sep + 1);
    Some((val_start, quoted))
}

/// Matches an optional authorization scheme followed by whitespace at `at`.
/// Returns `(scheme_end, value_start)`.
fn match_auth_scheme(text: &str, at: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    for scheme in AUTH_SCHEMES {
        if starts_with_ignore_ascii_case(text, at, scheme) {
            let after = at + scheme.len();
            if after < bytes.len() && bytes[after].is_ascii_whitespace() {
                let val_start = skip_ws(bytes, after);
                return Some((after, val_start));
            }
        }
    }
    None
}

/// Finds the end of a quoted string `"..."` or `'...'` on the same line (not crossing `\r`/`\n`),
/// skipping backslash-escaped characters so escaped quotes do not terminate the literal early.
fn quoted_same_line_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let quote = *bytes.get(at)?;
    if !matches!(quote, b'"' | b'\'') {
        return None;
    }
    let mut i = at + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' || b == b'\n' {
            return None;
        }
        if b == b'\\' {
            if i + 1 >= bytes.len() || matches!(bytes[i + 1], b'\r' | b'\n') {
                return None;
            }
            i += 2;
            continue;
        }
        if b == quote {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// Finds the end of a quoted string `"..."` or `'...'` on the same line, or the
/// end of the line (`\r`, `\n`, or EOF) when the opening quote is unclosed and
/// non-empty content follows it.
fn quoted_or_unclosed_same_line_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let quote = *bytes.get(at)?;
    if !matches!(quote, b'"' | b'\'') {
        return None;
    }
    if let Some(q_end) = quoted_same_line_end(text, at) {
        return Some(q_end);
    }
    let line_end = text[at + 1..]
        .find(['\r', '\n'])
        .map_or(text.len(), |n| at + 1 + n);
    (line_end > at + 1).then_some(line_end)
}

/// Finds an unescaped closing `"` on the same line (allowing `\.` escapes),
/// matching `((?:\\.|[^"\\\r\n])+?)(")`.
fn embedded_double_quote_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = at;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' || b == b'\n' {
            return None;
        }
        if b == b'\\' {
            if i + 1 >= bytes.len() || matches!(bytes[i + 1], b'\r' | b'\n') {
                return None;
            }
            i += 2;
            continue;
        }
        if b == b'"' {
            return (i > at).then_some(i);
        }
        i += 1;
    }
    None
}

/// Finds a closing `\"` or `\'` or `'` or `"` without crossing `\"`, `'`, `\`, `\r`, `\n`.
/// Returns `(raw_end, quote_end)`.
fn embedded_quote_end(text: &str, at: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = at;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' || b == b'\n' {
            return None;
        }
        if b == b'\\' {
            if matches!(bytes.get(i + 1), Some(b'"' | b'\'')) && i > at {
                return Some((i, i + 2));
            }
            return None;
        }
        if matches!(b, b'"' | b'\'') {
            return (i > at).then_some((i, i + 1));
        }
        i += 1;
    }
    None
}

/// If `bytes[i]` starts a balanced quoted parameter value immediately after `=`
/// (such as Digest `username="alice"` or Cookie `session="abc123"`), returns the
/// byte offset immediately after its closing quote.
fn skip_quoted_param_value(text: &str, at: usize, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if i > at && bytes[i - 1] == b'=' && matches!(bytes.get(i), Some(b'"' | b'\'')) {
        quoted_same_line_end(text, i)
    } else {
        None
    }
}

/// Header-aware variant of `embedded_double_quote_end` that skips balanced
/// `key="value"` / `key='value'` parameter values before looking for an
/// enclosing unescaped `"`.
fn header_embedded_double_quote_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = at;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' || b == b'\n' {
            return None;
        }
        if let Some(next) = skip_quoted_param_value(text, at, i) {
            i = next;
            continue;
        }
        if b == b'\\' {
            if i + 1 >= bytes.len() || matches!(bytes[i + 1], b'\r' | b'\n') {
                return None;
            }
            i += 2;
            continue;
        }
        if b == b'"' {
            return (i > at).then_some(i);
        }
        i += 1;
    }
    None
}

/// Header-aware variant of `embedded_quote_end` that skips balanced
/// `key="value"` / `key='value'` parameter values before looking for an
/// enclosing quote.
fn header_embedded_quote_end(text: &str, at: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = at;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' || b == b'\n' {
            return None;
        }
        if let Some(next) = skip_quoted_param_value(text, at, i) {
            i = next;
            continue;
        }
        if b == b'\\' {
            if matches!(bytes.get(i + 1), Some(b'"' | b'\'')) && i > at {
                return Some((i, i + 2));
            }
            return None;
        }
        if matches!(b, b'"' | b'\'') {
            return (i > at).then_some((i, i + 1));
        }
        i += 1;
    }
    None
}

/// Scans a bare header value from `start..line_end`, allowing balanced
/// `key="value"` / `key='value'` parameters and stopping before an unquoted `\`.
/// Returns `None` if an unbalanced or non-parameter quote appears.
fn header_bare_body_end(text: &str, start: usize, line_end: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < line_end {
        let b = bytes[i];
        if let Some(next) = skip_quoted_param_value(text, start, i) {
            i = next.min(line_end);
            continue;
        }
        if b == b'\\' {
            return Some(i);
        }
        if matches!(b, b'"' | b'\'') {
            return None;
        }
        i += 1;
    }
    Some(line_end)
}

/// Finds a trailing ` <scheme>://...` URL suffix inside `slice`.
fn find_trailing_url(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    for (i, _) in slice.match_indices("://") {
        // Walk backwards over scheme chars `[a-zA-Z0-9+.-]`.
        let mut s = i;
        while s > 0
            && (bytes[s - 1].is_ascii_alphanumeric() || matches!(bytes[s - 1], b'+' | b'.' | b'-'))
        {
            s -= 1;
        }
        if s < i && bytes[s].is_ascii_alphabetic() && s > 0 && is_horizontal_ws(bytes[s - 1]) {
            let mut ws = s;
            while ws > 0 && is_horizontal_ws(bytes[ws - 1]) {
                ws -= 1;
            }
            return Some(ws);
        }
    }
    None
}

/// Redacts `Authorization` headers in all four forms from `ledger/redact.rs`:
/// quoted value, embedded double-quoted, embedded quote, and unquoted-to-EOL.
fn redact_authorization_headers(value: Cow<'_, str>) -> Cow<'_, str> {
    let text: &str = &value;
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut cursor = 0usize;

    while let Some(found) = find_ignore_ascii_case(text, cursor, "authorization") {
        let start = if found > copied && matches!(bytes[found - 1], b'"' | b'\'') {
            found - 1
        } else {
            found
        };
        let Some((val_start, name_quoted)) = parse_header_prefix(text, start, "authorization")
        else {
            cursor = found + "authorization".len();
            continue;
        };

        // Form 1: quoted value `"..."` or `'...'` immediately after `[:=]\s*`
        // (including truncated/unclosed quoted values through end of line).
        if let Some(q_end) = quoted_or_unclosed_same_line_end(text, val_start) {
            let raw = &text[val_start..q_end];
            if !already_redacted_value(raw) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..val_start]);
                buf.push_str(quote_wrapped_redacted(raw));
                copied = q_end;
            }
            cursor = q_end;
            continue;
        }

        // Optional scheme (Bearer / Basic / Digest / Token / Negotiate / AWS4-HMAC-SHA256).
        let (scheme_prefix_end, raw_start) = match match_auth_scheme(text, val_start) {
            Some((_scheme_end, after_ws)) => (after_ws, after_ws),
            None => (val_start, val_start),
        };

        // Form 2 & 3: embedded quote (only when header name was not quoted).
        if !name_quoted {
            if let Some(quote_pos) = header_embedded_double_quote_end(text, raw_start) {
                let raw = &text[raw_start..quote_pos];
                if !already_redacted_value(raw) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[copied..scheme_prefix_end]);
                    buf.push_str("<redacted>\"");
                    copied = quote_pos + 1;
                }
                cursor = quote_pos + 1;
                continue;
            }
            if let Some((raw_end, suffix_end)) = header_embedded_quote_end(text, raw_start) {
                let raw = &text[raw_start..raw_end];
                if !already_redacted_value(raw) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[copied..scheme_prefix_end]);
                    buf.push_str("<redacted>");
                    buf.push_str(&text[raw_end..suffix_end]);
                    copied = suffix_end;
                }
                cursor = suffix_end;
                continue;
            }
        }

        // Form 4: bare to EOL (stopping before trailing `\...` or ` scheme://...`,
        // allowing balanced `key="value"` parameters such as Digest auth).
        let line_end = text[raw_start..]
            .find(['\r', '\n'])
            .map_or(text.len(), |n| raw_start + n);
        if let Some(body_end) = header_bare_body_end(text, raw_start, line_end) {
            let body = &text[raw_start..body_end];
            let (raw_part, url_suffix) = match find_trailing_url(body) {
                Some(url_at) => (&body[..url_at], &body[url_at..]),
                None => (body, ""),
            };
            if !already_redacted_value(raw_part) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..scheme_prefix_end]);
                buf.push_str("<redacted>");
                buf.push_str(url_suffix);
                copied = line_end;
            }
            cursor = line_end;
            continue;
        }

        cursor = val_start;
    }

    match out {
        None => value,
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
    }
}

/// Redacts `Cookie` / `Set-Cookie` headers in all four forms from `ledger/redact.rs`.
fn redact_cookie_headers(value: Cow<'_, str>) -> Cow<'_, str> {
    let text: &str = &value;
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut cursor = 0usize;

    while let Some(found) = find_ignore_ascii_case(text, cursor, "cookie") {
        // Check for optional `set-` immediately before `cookie`.
        let name_start = if found >= 4 && starts_with_ignore_ascii_case(text, found - 4, "set-") {
            found - 4
        } else {
            found
        };
        let name = if name_start < found {
            "set-cookie"
        } else {
            "cookie"
        };
        let start = if name_start > copied && matches!(bytes[name_start - 1], b'"' | b'\'') {
            name_start - 1
        } else {
            name_start
        };
        let Some((val_start, name_quoted)) = parse_header_prefix(text, start, name) else {
            cursor = found + "cookie".len();
            continue;
        };

        // Form 1: quoted value `"..."` or `'...'` (including truncated/unclosed
        // quoted values through end of line).
        if let Some(q_end) = quoted_or_unclosed_same_line_end(text, val_start) {
            let raw = &text[val_start..q_end];
            if !already_redacted_value(raw) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..val_start]);
                buf.push_str(quote_wrapped_redacted(raw));
                copied = q_end;
            }
            cursor = q_end;
            continue;
        }

        // Form 2 & 3: embedded quotes.
        if !name_quoted {
            if let Some(quote_pos) = header_embedded_double_quote_end(text, val_start) {
                let raw = &text[val_start..quote_pos];
                if !already_redacted_value(raw) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[copied..val_start]);
                    buf.push_str("<redacted>\"");
                    copied = quote_pos + 1;
                }
                cursor = quote_pos + 1;
                continue;
            }
            if let Some((raw_end, suffix_end)) = header_embedded_quote_end(text, val_start) {
                let raw = &text[val_start..raw_end];
                if !already_redacted_value(raw) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[copied..val_start]);
                    buf.push_str("<redacted>");
                    buf.push_str(&text[raw_end..suffix_end]);
                    copied = suffix_end;
                }
                cursor = suffix_end;
                continue;
            }
        }

        // Form 4: bare to EOL (non-empty, allowing balanced `key="value"` pairs).
        let line_end = text[val_start..]
            .find(['\r', '\n'])
            .map_or(text.len(), |n| val_start + n);
        if let Some(body_end) = header_bare_body_end(text, val_start, line_end) {
            let body = &text[val_start..body_end];
            if !body.is_empty() {
                if !already_redacted_value(body) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[copied..val_start]);
                    buf.push_str("<redacted>");
                    copied = line_end;
                }
                cursor = line_end;
                continue;
            }
        }

        cursor = val_start;
    }

    match out {
        None => value,
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
    }
}

fn is_header_word_boundary(bytes: &[u8], pos: usize) -> bool {
    pos == 0 || !(bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_')
}

/// [`is_header_word_boundary`] for a line that may be an escaped string: in
/// `\\r\\nCookie: …` written out with backslashes, the `n` before the name
/// belongs to the escape and not to a longer word.
fn is_strict_header_boundary(bytes: &[u8], pos: usize) -> bool {
    if is_header_word_boundary(bytes, pos) {
        return true;
    }
    matches!(bytes[pos - 1], b'n' | b'r' | b't') && pos >= 2 && bytes[pos - 2] == b'\\'
}

/// Where the quote that encloses a bare header closes, given which of `"` and
/// `'` were `open` before the header's name.
///
/// A quote that was not open encloses nothing: in
/// `Cookie: prefs={"theme":"dark"}; sid=…` it is part of the value, and ending
/// there would leave the rest of the header standing.
fn enclosing_quote_end(text: &str, at: usize, open: [bool; 3]) -> Option<usize> {
    let quote = match open {
        [true, ..] => b'"',
        [_, true, _] => b'\'',
        _ => return None,
    };
    let bytes = text.as_bytes();
    let mut i = at;
    while i < bytes.len() {
        if let Some(next) = skip_quoted_param_value(text, at, i) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'\\' => i += 2,
            b if b == quote => return (i > at).then_some(i),
            _ => i += 1,
        }
    }
    None
}

/// [`header_bare_body_end`] for the strict scanners, which withhold the whole
/// value: a backslash inside it (`CORP\\user:…`) does not end it. One that
/// ends the line is a shell continuation and stays.
fn strict_bare_body_end(line: &str, start: usize) -> usize {
    match header_bare_body_end(line, start, line.len()) {
        Some(end) if line[end..].trim_end() == "\\" => end,
        Some(end) if end < line.len() => line.len(),
        Some(end) => end,
        None => line.len(),
    }
}

/// Whether `value` is one redaction marker and nothing else: `<redacted>`,
/// or a `… (N chars)` with at most a kept prefix glued to it.
///
/// [`crate::is_redaction_marker`] reads only the tail, which is right for one
/// assigned value but not for a header's: `realsecret abc… (3 chars)` ends in
/// a marker and still shows a secret before it.
fn is_single_marker(value: &str) -> bool {
    let value = value.trim();
    crate::is_redaction_marker(value)
        && value
            .rfind('…')
            .is_none_or(|at| !value[..at].contains(char::is_whitespace))
}

/// Whether a strict-egress header scanner should withhold `value`: it is not
/// empty and not already one of this crate's redaction markers.
fn strict_withholds(value: &str) -> bool {
    !value.trim().is_empty() && !already_redacted_value(value) && !is_single_marker(value)
}

/// [`strict_withholds`] for an `Authorization` value, read past its scheme:
/// `Bearer ghp_… (40 chars)` is a scheme and a marker, already redacted.
fn strict_withholds_auth(value: &str) -> bool {
    let value = value.trim();
    let value = match_auth_scheme(value, 0).map_or(value, |(_, after)| &value[after..]);
    strict_withholds(value)
}

/// `Set-Cookie` attributes, which carry no credential.
const COOKIE_ATTRIBUTES: &[&str] = &["path", "domain", "expires", "max-age", "samesite"];

/// [`strict_withholds`] for a cookie header, whose value is `name=value`
/// pairs. Each pair is judged on its own: a marker on the last one does not
/// excuse a secret in the one before it.
fn strict_withholds_cookie(value: &str) -> bool {
    value.contains('=')
        && !already_redacted_value(value)
        && value.split(';').any(|pair| {
            pair.split_once('=').is_some_and(|(name, pair_value)| {
                !COOKIE_ATTRIBUTES
                    .iter()
                    .any(|attribute| name.trim().eq_ignore_ascii_case(attribute))
                    && strict_withholds(pair_value)
            })
        })
}

/// Whether the separator that ends the header prefix before `val_start` is
/// `=` rather than `:`.
fn header_separator_is_equals(line: &str, val_start: usize) -> bool {
    line[..val_start].trim_end().ends_with('=')
}

/// Whether the `:` that ends the header prefix before `val_start` opens a
/// type annotation: the field `authorization: Option<String>,` or the
/// binding `let authorization: String = …`.
///
/// Narrower than [`crate::annotates_a_type`], which also takes a capitalised
/// word before `{` for a type: `Authorization: Opaque {{key}}` is a header.
/// Here the type must be all there is, or be followed by `=`, unless it can
/// only be a type: `authorization: Option<String>, user: u64)`.
fn header_annotates_a_type(line: &str, val_start: usize) -> bool {
    /// Longest type read, so a line of comma-joined fields is not rescanned
    /// to its end at every one of them.
    const MAX_TYPE_LEN: usize = 128;
    let head = line[..val_start].trim_end();
    if !head.ends_with(':') {
        return false;
    }
    let rest = &line[val_start..];
    let len = rest
        .bytes()
        .take(MAX_TYPE_LEN + 1)
        .take_while(|b| b.is_ascii_alphanumeric() || b"_:<>&[]*".contains(b))
        .count();
    if len == 0 || len > MAX_TYPE_LEN {
        return false;
    }
    let after = rest[len..].trim_start();
    if after.starts_with([',', ')', ';', '{']) && is_unmistakable_type(&rest[..len]) {
        return true;
    }
    crate::annotates_a_type(line, head.len() - 1)
        && (after.starts_with('=') || after.is_empty() || after[1..].trim_start().is_empty())
}

/// A primitive string-like type, or a generic one, which no header value is.
fn is_unmistakable_type(ty: &str) -> bool {
    let base = ty.trim_start_matches(['&', '*', '[', ']']);
    let base = base.strip_suffix("[]").unwrap_or(base);
    matches!(
        base,
        "str" | "string" | "String" | "byte" | "bytes" | "any" | "unknown" | "bool" | "boolean"
    ) || (base.starts_with(|c: char| c.is_ascii_alphabetic())
        && base.contains('<')
        && base.ends_with('>'))
}

/// Where the value of a quoted header name starts when it is the first string
/// of a list: Go's `http.Header` marshals to `{"Authorization":["Bearer …"]}`.
fn skip_list_open(line: &str, val_start: usize) -> usize {
    let bytes = line.as_bytes();
    if bytes.get(val_start) == Some(&b'[') {
        let first = skip_ws(bytes, val_start + 1);
        if matches!(bytes.get(first), Some(b'"' | b'\'')) {
            return first;
        }
    }
    val_start
}

/// The end of the bare value a *quoted* header name maps to, or `None` when
/// that value is not a credential written out.
///
/// A quoted name is a key in JSON or in code, where what follows unquoted is
/// document structure (`null`, `{…}`, `[…]`) or an expression naming the
/// value (`auth_header`, `self.auth`, `build_auth(`). Anything else ends at
/// the `,`, `}` or `]` that closes the entry, so the rest of the document is
/// left standing.
fn quoted_name_bare_value_end(line: &str, start: usize) -> Option<usize> {
    let rest = &line[start..];
    if rest.starts_with(['{', '[']) {
        return None;
    }
    let word_len = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.')))
        .unwrap_or(rest.len());
    let word = &rest[..word_len];
    let after = rest[word_len..].trim_start_matches([' ', '\t']);
    let closes_entry = after.is_empty() || after.starts_with([',', '}', ']', '\r', '\n']);
    let names_a_value = word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && !word.bytes().any(|b| b.is_ascii_digit());
    if names_a_value && (closes_entry || after.starts_with('(')) {
        return None;
    }
    let end = rest.find([',', '}', ']']).unwrap_or(rest.len());
    Some(start + rest[..end].trim_end().len())
}

/// The value of a header written inside a JSON string, its quotes escaped:
/// `{\"Authorization\": \"Opaque abc123\"}`. `name_end` is the byte after the
/// name. Returns the value's span and where to resume scanning.
///
/// The closing quote is the same run of backslashes and quote that follows
/// the name, so a document escaped twice (`\\\"`) is read the same way.
fn escaped_json_header_value(
    line: &str,
    name_end: usize,
) -> Option<(std::ops::Range<usize>, usize)> {
    let bytes = line.as_bytes();
    let slashes = bytes[name_end..]
        .iter()
        .take_while(|b| **b == b'\\')
        .count();
    let quote_at = name_end + slashes;
    if slashes == 0 || !matches!(bytes.get(quote_at), Some(b'"' | b'\'')) {
        return None;
    }
    let delimiter = &line[name_end..=quote_at];
    let sep = skip_ws(bytes, quote_at + 1);
    if bytes.get(sep) != Some(&b':') {
        return None;
    }
    let open = skip_ws(bytes, sep + 1);
    if !line[open..].starts_with(delimiter) {
        return None;
    }
    let start = open + delimiter.len();
    let (end, next) = match line[start..].find(delimiter) {
        Some(at) => (start + at, start + at + delimiter.len()),
        None => {
            let end = start
                + line[start..]
                    .find(['"', '\''])
                    .unwrap_or(line.len() - start);
            (end, end)
        }
    };
    Some((start..end, next))
}

/// Strict-egress span scanner for `Authorization` headers: the whole value,
/// whatever its scheme or shape. Covers a closed quoted value, an unclosed
/// quote through the end of the line, a value closed by an enclosing quote,
/// a bare value to the end of the line, and a header inside an escaped JSON
/// string.
///
/// `authorization = …` with no known scheme is an assignment in code more
/// often than a header, so the `=` form is read only when a scheme follows.
/// A quoted name is a key of a JSON document or a map in code: its bare value
/// is read by [`quoted_name_bare_value_end`], never to the end of the line.
pub(crate) fn strict_authorization_header_spans(line: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    let mut quotes = crate::OpenQuotes::default();

    while let Some(found) = find_ignore_ascii_case(line, cursor, "authorization") {
        let name_end = found + "authorization".len();
        if !is_strict_header_boundary(bytes, found) {
            cursor = name_end;
            continue;
        }
        let open = quotes.before(line, found);
        if let Some((value, next)) = escaped_json_header_value(line, name_end) {
            if strict_withholds_auth(&line[value.clone()]) {
                spans.push(value);
            }
            cursor = next.max(name_end);
            continue;
        }
        let start = if found > 0 && matches!(bytes[found - 1], b'"' | b'\'') {
            found - 1
        } else {
            found
        };
        let Some((val_start, name_quoted)) = parse_header_prefix(line, start, "authorization")
        else {
            cursor = name_end;
            continue;
        };
        let is_equals = header_separator_is_equals(line, val_start);
        let val_start = if name_quoted {
            skip_list_open(line, val_start)
        } else {
            val_start
        };
        let quoted_value = matches!(bytes.get(val_start), Some(b'"' | b'\''));
        let scheme_at = if quoted_value {
            val_start + 1
        } else {
            val_start
        };
        // `**Authorization:** required` is Markdown emphasis closing around
        // the name, not a value; no credential opens with `*`.
        if bytes.get(val_start) == Some(&b'*')
            || (is_equals && match_auth_scheme(line, scheme_at).is_none())
            || (!name_quoted && !quoted_value && header_annotates_a_type(line, val_start))
        {
            cursor = name_end;
            continue;
        }

        // Form 1: quoted value `"..."` or `'...'`, or an unclosed quote to EOL.
        if quoted_value {
            let inner_end = quoted_same_line_end(line, val_start).map_or(line.len(), |end| end - 1);
            if strict_withholds_auth(&line[val_start + 1..inner_end]) {
                spans.push(val_start + 1..inner_end);
            }
            cursor = inner_end.max(name_end);
            continue;
        }

        // Optional scheme (Bearer / Basic / Digest / Token / Negotiate / AWS4-HMAC-SHA256).
        let scheme = match_auth_scheme(line, val_start);
        let raw_start = scheme.map_or(val_start, |(_, after)| after);

        // `{"Authorization": token }`: the entry closes right after a variable
        // that shares a scheme's name, so there is no value.
        if name_quoted && scheme.is_some() && line[raw_start..].starts_with([',', '}', ']', ')']) {
            cursor = name_end;
            continue;
        }

        // Forms 2 and 3: the value ends at a quote that encloses the header.
        if !name_quoted {
            if let Some(raw_end) = enclosing_quote_end(line, raw_start, open) {
                if strict_withholds_auth(&line[raw_start..raw_end]) {
                    spans.push(raw_start..raw_end);
                }
                cursor = (raw_end + 1).max(name_end);
                continue;
            }
        } else if scheme.is_none() {
            // A quoted name with a bare value and no scheme: a JSON or code
            // entry, which ends where the entry does.
            match quoted_name_bare_value_end(line, raw_start) {
                Some(raw_end) => {
                    if strict_withholds_auth(&line[raw_start..raw_end]) {
                        spans.push(raw_start..raw_end);
                    }
                    cursor = raw_end.max(name_end);
                }
                None => cursor = name_end,
            }
            continue;
        }

        // Form 4: bare to EOL; an unbalanced quote inside it does not end it.
        let line_end = line.len();
        let body_end = strict_bare_body_end(line, raw_start);
        let raw_end = match header_bare_body_end(line, raw_start, line_end) {
            Some(_) => find_trailing_url(&line[raw_start..body_end])
                .map_or(body_end, |url_at| raw_start + url_at),
            None => line_end,
        };
        if strict_withholds_auth(&line[raw_start..raw_end]) {
            spans.push(raw_start..raw_end);
        }
        cursor = line_end;
    }

    spans
}

/// Strict-egress span scanner for `Cookie` and `Set-Cookie` headers: the whole
/// value, in the same forms as [`strict_authorization_header_spans`].
///
/// Only the `:` form is a header: `cookie = …` is an assignment in code. And
/// a cookie is a `name=value` pair, so a value with no `=` in it (the type in
/// `cookie: Cookie,`) is not one.
pub(crate) fn strict_cookie_header_spans(line: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    let mut quotes = crate::OpenQuotes::default();

    while let Some(found) = find_ignore_ascii_case(line, cursor, "cookie") {
        let name_end = found + "cookie".len();
        let name_start = if found >= 4 && starts_with_ignore_ascii_case(line, found - 4, "set-") {
            found - 4
        } else {
            found
        };
        if !is_strict_header_boundary(bytes, name_start) {
            cursor = name_end;
            continue;
        }
        let open = quotes.before(line, name_start);
        if let Some((value, next)) = escaped_json_header_value(line, name_end) {
            if strict_withholds_cookie(&line[value.clone()]) {
                spans.push(value);
            }
            cursor = next.max(name_end);
            continue;
        }
        let name = if name_start < found {
            "set-cookie"
        } else {
            "cookie"
        };
        let start = if name_start > 0 && matches!(bytes[name_start - 1], b'"' | b'\'') {
            name_start - 1
        } else {
            name_start
        };
        let Some((val_start, name_quoted)) = parse_header_prefix(line, start, name) else {
            cursor = name_end;
            continue;
        };
        if header_separator_is_equals(line, val_start) {
            cursor = name_end;
            continue;
        }
        let val_start = if name_quoted {
            skip_list_open(line, val_start)
        } else {
            val_start
        };

        // Form 1: quoted value `"..."` or `'...'`, or an unclosed quote to EOL.
        if matches!(bytes.get(val_start), Some(b'"' | b'\'')) {
            let inner_end = quoted_same_line_end(line, val_start).map_or(line.len(), |end| end - 1);
            if strict_withholds_cookie(&line[val_start + 1..inner_end]) {
                spans.push(val_start + 1..inner_end);
            }
            cursor = inner_end.max(name_end);
            continue;
        }

        // Forms 2 and 3: the value ends at a quote that encloses the header.
        if !name_quoted {
            if let Some(raw_end) = enclosing_quote_end(line, val_start, open) {
                if strict_withholds_cookie(&line[val_start..raw_end]) {
                    spans.push(val_start..raw_end);
                }
                cursor = (raw_end + 1).max(name_end);
                continue;
            }
        } else {
            // A quoted name with a bare value: a JSON or code entry, which
            // ends where the entry does.
            match quoted_name_bare_value_end(line, val_start) {
                Some(raw_end) => {
                    if strict_withholds_cookie(&line[val_start..raw_end]) {
                        spans.push(val_start..raw_end);
                    }
                    cursor = raw_end.max(name_end);
                }
                None => cursor = name_end,
            }
            continue;
        }

        // Form 4: bare to EOL; an unbalanced quote inside it does not end it.
        let line_end = line.len();
        let raw_end = strict_bare_body_end(line, val_start);
        if strict_withholds_cookie(&line[val_start..raw_end]) {
            spans.push(val_start..raw_end);
        }
        cursor = line_end;
    }

    spans
}

/// Redacts URL passwords: `scheme://user:password@` -> `scheme://user:<redacted>@`,
/// skipping `host:8443/@scope/pkg` (port + path) and already-redacted `<redacted>`.
fn redact_url_passwords(value: Cow<'_, str>) -> Cow<'_, str> {
    let text: &str = &value;
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut cursor = 0usize;

    while let Some(rel) = text[cursor..].find("://") {
        let sep = cursor + rel;
        // Validate scheme `[a-zA-Z][a-zA-Z0-9+.-]*`.
        let mut s = sep;
        while s > copied
            && (bytes[s - 1].is_ascii_alphanumeric() || matches!(bytes[s - 1], b'+' | b'.' | b'-'))
        {
            s -= 1;
        }
        if s == sep || !bytes[s].is_ascii_alphabetic() {
            cursor = sep + 3;
            continue;
        }
        let authority_start = sep + 3;
        // Scan user before `:` (no `/`, whitespace, `:`, `@`).
        let mut i = authority_start;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'/' | b':' | b'@')
        {
            i += 1;
        }
        if bytes.get(i) != Some(&b':') {
            cursor = authority_start;
            continue;
        }
        let pw_start = i + 1;
        // Scan password up to the LAST `@` in the token (excluding whitespace, quotes, `<`, `>`, `,`).
        let mut last_at = None;
        let mut j = pw_start;
        while j < bytes.len() {
            let b = bytes[j];
            if b.is_ascii_whitespace() || matches!(b, b'\'' | b'"' | b'<' | b'>' | b',') {
                break;
            }
            if b == b'@' {
                last_at = Some(j);
            }
            j += 1;
        }
        let Some(at_pos) = last_at else {
            cursor = authority_start;
            continue;
        };
        let pw = &text[pw_start..at_pos];
        let looks_like_port = pw
            .split_once('/')
            .is_some_and(|(head, _)| !head.is_empty() && head.bytes().all(|b| b.is_ascii_digit()));
        if !looks_like_port {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[copied..pw_start]);
            buf.push_str("<redacted>@");
            copied = at_pos + 1;
        }
        cursor = at_pos + 1;
    }

    match out {
        None => value,
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
    }
}

/// Checks whether a canonical credential name (excluding `authorization`, `cookie`,
/// `set_cookie`) matches the text ending at `end`, where `_` in the canonical name
/// matches `[_. -]?`.
fn ends_with_credential_name(text: &str, end: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    // All candidate names from SECRET_FIELD_NAMES, SECRET_FIELD_SUFFIXES,
    // SECRET_KEY_ASSIGNMENT_NAMES (excluding authorization/cookie/set_cookie).
    const NAMES: &[&str] = &[
        "aws_secret_access_key",
        "aws_access_key_id",
        "aws_session_token",
        "encryption_key",
        "client_secret",
        "oauth2_bearer",
        "refresh_token",
        "access_token",
        "credentials",
        "oauth_token",
        "private_key",
        "signing_key",
        "auth_token",
        "credential",
        "master_key",
        "secret_key",
        "password",
        "api_key",
        "jwt_key",
        "apikey",
        "passwd",
        "secret",
        "token",
    ];
    for &canonical in NAMES {
        if let Some(start) = match_name_backwards(bytes, end, canonical.as_bytes()) {
            return Some(start);
        }
    }
    None
}

/// Matches `canonical` backwards ending at `end`, where `b'_'` matches zero or one of
/// `_`, `.`, ` `, `-`, and ASCII letters also match the two Unicode code points that
/// simple-case-fold to ASCII (`U+017F` `ſ` -> `s`, `U+212A` `K` -> `k`).
fn match_name_backwards(haystack: &[u8], end: usize, canonical: &[u8]) -> Option<usize> {
    let mut hi = end;
    let mut ci = canonical.len();
    while ci > 0 {
        ci -= 1;
        let cb = canonical[ci];
        if cb == b'_' {
            if hi > 0 && matches!(haystack[hi - 1], b'_' | b'.' | b' ' | b'-') {
                hi -= 1;
            }
            continue;
        }
        if hi > 0 && haystack[hi - 1].eq_ignore_ascii_case(&cb) {
            hi -= 1;
            continue;
        }
        // U+017F LATIN SMALL LETTER LONG S (UTF-8: C5 BF) folds to 's'.
        if cb == b's' && hi >= 2 && haystack[hi - 2..hi] == [0xC5, 0xBF] {
            hi -= 2;
            continue;
        }
        // U+212A KELVIN SIGN (UTF-8: E2 84 AA) folds to 'k'.
        if cb == b'k' && hi >= 3 && haystack[hi - 3..hi] == [0xE2, 0x84, 0xAA] {
            hi -= 3;
            continue;
        }
        return None;
    }
    Some(hi)
}

/// Redacts named secret assignments (`password=...`, `"api_key": "..."`, etc.).
fn redact_named_assignments(value: Cow<'_, str>) -> Cow<'_, str> {
    let text: &str = &value;
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if !matches!(b, b':' | b'=') {
            i += 1;
            continue;
        }
        // Walk backwards past whitespace before `[:=]`.
        let mut name_end = i;
        while name_end > copied && bytes[name_end - 1].is_ascii_whitespace() {
            name_end -= 1;
        }
        // Optional closing quote on the key name.
        let name_quoted = name_end > copied && matches!(bytes[name_end - 1], b'"' | b'\'');
        let inner_end = if name_quoted { name_end - 1 } else { name_end };

        if ends_with_credential_name(text, inner_end).is_none() {
            i += 1;
            continue;
        }

        let val_start = skip_ws(bytes, i + 1);
        if val_start >= bytes.len() {
            i += 1;
            continue;
        }

        // Form A: unquoted name with embedded double-quoted value `((?:\\.|[^"\\\r\n])+?)(")`.
        if !name_quoted
            && !matches!(bytes[val_start], b'"' | b'\'')
            && let Some(quote_pos) = embedded_double_quote_end(text, val_start)
        {
            let raw = &text[val_start..quote_pos];
            if !already_redacted_value(raw) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..val_start]);
                buf.push_str("<redacted>\"");
                copied = quote_pos + 1;
            }
            i = quote_pos + 1;
            continue;
        }

        // Form B: unquoted name with embedded quote `([^"'\\\r\n]+?)(\\?["'])`.
        if !name_quoted
            && !matches!(bytes[val_start], b'"' | b'\'')
            && let Some((raw_end, suffix_end)) = embedded_quote_end(text, val_start)
        {
            let raw = &text[val_start..raw_end];
            if !already_redacted_value(raw) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..val_start]);
                buf.push_str("<redacted>");
                buf.push_str(&text[raw_end..suffix_end]);
                copied = suffix_end;
            }
            i = suffix_end;
            continue;
        }

        // Form C: quoted value `"..."` / `'...'` (closed or unclosed to EOL) or bare token `[^\s,;&\\"'\]]+`.
        if let Some(q_end) = quoted_or_unclosed_same_line_end(text, val_start) {
            let raw = &text[val_start..q_end];
            if !already_redacted_value(raw) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..val_start]);
                buf.push_str(quote_wrapped_redacted(raw));
                copied = q_end;
            }
            i = q_end;
            continue;
        }

        let mut bare_end = val_start;
        while bare_end < bytes.len()
            && !bytes[bare_end].is_ascii_whitespace()
            && !matches!(
                bytes[bare_end],
                b',' | b';' | b'&' | b'\\' | b'"' | b'\'' | b']' | b'}'
            )
        {
            bare_end += 1;
        }
        if bare_end > val_start {
            let raw = &text[val_start..bare_end];
            if !already_redacted_value(raw) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..val_start]);
                buf.push_str("<redacted>");
                copied = bare_end;
            }
            i = bare_end;
            continue;
        }

        i += 1;
    }

    match out {
        None => value,
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
    }
}

/// Redacts shell secret flags (`--token VALUE`, `--password 'secret'`) and
/// shell userinfo flags (`-u user:pass`, `--user "user:pass"`).
fn redact_shell_flags(value: Cow<'_, str>) -> Cow<'_, str> {
    let text: &str = &value;
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'-' {
            i += 1;
            continue;
        }
        // Check secret flags first.
        let mut matched_secret = None;
        for &flag in &SHELL_SECRET_FLAGS {
            if starts_with_ignore_ascii_case(text, i, flag) {
                let after = i + flag.len();
                if after < bytes.len() && bytes[after].is_ascii_whitespace() {
                    matched_secret = Some(skip_ws(bytes, after));
                    break;
                }
            }
        }
        if let Some(val_start) = matched_secret
            && let Some(val_end) = shell_flag_value_end(text, val_start)
        {
            let raw = &text[val_start..val_end];
            if !already_redacted_value(raw) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..val_start]);
                buf.push_str(quote_wrapped_redacted(raw));
                copied = val_end;
            }
            i = val_end;
            continue;
        }

        // Check userinfo flags (`-u user:pass`, `--user user:pass`, etc.).
        let mut matched_userinfo = None;
        for &flag in &SHELL_USERINFO_FLAGS {
            if starts_with_ignore_ascii_case(text, i, flag) {
                let after = i + flag.len();
                if after < bytes.len() && bytes[after].is_ascii_whitespace() {
                    matched_userinfo = Some(skip_ws(bytes, after));
                    break;
                }
            }
        }
        if let Some(val_start) = matched_userinfo
            && let Some(val_end) = shell_userinfo_value_end(text, val_start)
        {
            let raw = &text[val_start..val_end];
            if !already_redacted_value(raw) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..val_start]);
                buf.push_str(quote_wrapped_redacted(raw));
                copied = val_end;
            }
            i = val_end;
            continue;
        }

        i += 1;
    }

    match out {
        None => value,
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
    }
}

fn shell_flag_value_end(text: &str, val_start: usize) -> Option<usize> {
    if let Some(q_end) = quoted_same_line_end(text, val_start) {
        return Some(q_end);
    }
    let bytes = text.as_bytes();
    let mut end = val_start;
    while end < bytes.len()
        && !bytes[end].is_ascii_whitespace()
        && !matches!(bytes[end], b'"' | b'\'' | b'\\')
    {
        end += 1;
    }
    (end > val_start).then_some(end)
}

fn shell_userinfo_value_end(text: &str, val_start: usize) -> Option<usize> {
    if let Some(q_end) = quoted_same_line_end(text, val_start) {
        let inner = &text[val_start + 1..q_end - 1];
        return inner.contains(':').then_some(q_end);
    }
    let bytes = text.as_bytes();
    let mut end = val_start;
    while end < bytes.len()
        && !bytes[end].is_ascii_whitespace()
        && !matches!(bytes[end], b'"' | b'\'' | b'\\')
    {
        end += 1;
    }
    if end <= val_start {
        return None;
    }
    let token = &text[val_start..end];
    let (user, pass) = token.split_once(':')?;
    (!user.is_empty() && !pass.is_empty()).then_some(end)
}

/// Applies `dc-redact`'s vendor + high-confidence detector independently to each
/// delimiter-separated segment (whitespace, `"`, `'`, `,`).
fn redact_vendor_segments(value: Cow<'_, str>) -> Cow<'_, str> {
    let text: &str = &value;
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        if !(ch.is_whitespace() || matches!(ch, '"' | '\'' | ',')) {
            continue;
        }
        if start < index {
            let segment = &text[start..index];
            if contains_secret(segment) {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copied..start]);
                buf.push_str(&redact_secrets(segment));
                copied = index;
            }
        }
        start = index + ch.len_utf8();
    }
    if start < text.len() {
        let segment = &text[start..];
        if contains_secret(segment) {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[copied..start]);
            buf.push_str(&redact_secrets(segment));
            copied = text.len();
        }
    }
    match out {
        None => value,
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
    }
}

/// Redacts long credential-shaped URL userinfo tokens (`https://<20+ chars with digit>@host`).
fn redact_userinfo_tokens(value: Cow<'_, str>) -> Cow<'_, str> {
    let text: &str = &value;
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut cursor = 0usize;

    while let Some(rel) = text[cursor..].find("://") {
        let sep = cursor + rel;
        let mut s = sep;
        while s > copied
            && (bytes[s - 1].is_ascii_alphanumeric() || matches!(bytes[s - 1], b'+' | b'.' | b'-'))
        {
            s -= 1;
        }
        if s == sep || !bytes[s].is_ascii_alphabetic() {
            cursor = sep + 3;
            continue;
        }
        let tok_start = sep + 3;
        let mut j = tok_start;
        while j < bytes.len()
            && (bytes[j].is_ascii_alphanumeric()
                || matches!(bytes[j], b'_' | b'.' | b'~' | b'%' | b'-'))
        {
            j += 1;
        }
        let tok_len = j - tok_start;
        if tok_len >= 20
            && bytes.get(j) == Some(&b'@')
            && bytes[tok_start..j].iter().any(u8::is_ascii_digit)
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[copied..tok_start]);
            buf.push_str("<redacted>@");
            copied = j + 1;
            cursor = j + 1;
            continue;
        }
        cursor = tok_start;
    }

    match out {
        None => value,
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
    }
}
