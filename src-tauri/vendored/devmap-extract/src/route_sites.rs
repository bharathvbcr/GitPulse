//! Pure-text HTTP client call site scanner shared by indexing (`devmap-store`)
//! and query fallback (`devmap-query`).
//!
//! Ungated: depends only on `regex`, so `--no-default-features` query builds
//! and full builds share the exact same extraction rules.

use std::collections::BTreeSet;

use regex::Regex;

/// Lines of context read after a call site when looking for response keys.
const SCAN_WINDOW: usize = 40;

/// Longest a call's text is followed: lines and bytes. A request's arguments
/// are a few lines; a runaway paren is a minified bundle or a string with an
/// unbalanced bracket in it.
const CALL_TEXT_LINES: usize = 12;
const CALL_TEXT_BYTES: usize = 2_048;

struct SitePatterns {
    fetch_open: Regex,
    fetch_method: Regex,
    verbed: Regex,
    wrapper_open: Regex,
    resp_var: Regex,
    json_var: Regex,
    destructure: Regex,
}

fn patterns() -> &'static SitePatterns {
    static P: std::sync::OnceLock<SitePatterns> = std::sync::OnceLock::new();
    P.get_or_init(|| SitePatterns {
        fetch_open: Regex::new(r"(?i)\bfetch\s*\(").unwrap(),
        fetch_method: Regex::new(r#"(?i)\bmethod\s*:\s*(?:(['"`])(\w+)['"`])?"#).unwrap(),
        wrapper_open: Regex::new(
            r"(?i)\b([\w$]*(?:client|api|http|fetcher|requester|request|ky|got|superagent)[\w$]*)\s*\.\s*(get|post|put|patch|delete)\s*(?:<[^()]*>)?\s*\(",
        )
        .unwrap(),
        verbed: Regex::new(
            r#"(?i)\b(?:axios(?:\.default)?|requests|httpx)\.(get|post|put|patch|delete)\s*\(\s*['"`]([^'"`]+)['"`]"#,
        )
        .unwrap(),
        resp_var: Regex::new(
            r"(?i)(?:const|let|var)\s+(\w+)\s*=\s*(?:await\s+)?(?:fetch|axios|requests|httpx)",
        )
        .unwrap(),
        json_var: Regex::new(r"(?i)(?:const|let|var)\s+(\w+)\s*=\s*(?:await\s+)?(\w+)\.json\s*\(")
            .unwrap(),
        destructure: Regex::new(r"(?i)const\s*\{\s*([^}]+)\s*\}\s*=\s*(?:await\s+)?").unwrap(),
    })
}

/// One indexed HTTP client call site row (or unreadable-shape marker row when
/// `url` is empty and `unreadable_count > 0`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScannedRouteSiteRow {
    /// 1-indexed line number in the file.
    pub line: usize,
    /// Matched URL literal (empty for unreadable-only marker rows).
    pub url: String,
    /// HTTP verb (`GET`, `POST`, ..., or `ANY`; empty for unreadable-only rows).
    pub verb: String,
    /// Response variable name inferred from the scan window.
    pub response_var: String,
    /// Sorted list of response property keys accessed in the scan window.
    pub accessed_keys: Vec<String>,
    /// Number of unreadable client call sites on this line (non-zero only on
    /// unreadable marker rows where `url` is empty).
    pub unreadable_count: usize,
}

/// All HTTP client call site rows extracted from a single source file.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScannedRouteSites {
    /// Byte length of the scanned source text.
    pub source_bytes: u64,
    /// Rows in exact source order (by line, unreadable marker before matched sites).
    pub rows: Vec<ScannedRouteSiteRow>,
}

/// [`scan_source`] for the file at `path`, with each site as the index may
/// keep or show it. Everything that stores or prints a scanned site goes
/// through [`withhold_site`]; `scan_source` alone sees the text as written.
pub fn scan_file(path: &str, text: &str) -> ScannedRouteSites {
    let mut scanned = scan_source(text);
    for row in &mut scanned.rows {
        withhold_site(path, row);
    }
    scanned
}

/// Leaves of `site` what the index may hold of a call in the file at `path`,
/// and says whether that is less than it held.
///
/// A URL is a string literal the file writes and can carry a credential
/// (`?password=`, `user:pass@host`), and so can a key or a verb. Outside a
/// secret file they follow [`crate::secret::literal_value_for`]. For a secret
/// file see [`withhold_site_values`].
pub fn withhold_site(path: &str, site: &mut ScannedRouteSiteRow) -> bool {
    if crate::secret::is_secret_path(path) {
        return withhold_site_values(site);
    }
    let texts = [&mut site.url, &mut site.verb, &mut site.response_var];
    let mut changed = false;
    for text in texts.into_iter().chain(&mut site.accessed_keys) {
        if let std::borrow::Cow::Owned(kept) = crate::secret::literal_value_for(path, text) {
            changed |= kept != *text;
            *text = kept;
        }
    }
    changed
}

/// [`withhold_site`] for a site that is taken for one of a secret file,
/// whatever its path: where the call is and which verb it uses stay.
///
/// Its URL is a value, a key it reads can be written as one (`r['..']`), and
/// both the keys and the response variable are found by pattern, so also
/// inside a string. A row that counts calls whose URL could not be read has
/// none of these in a fresh scan, and then keeps none.
pub fn withhold_site_values(site: &mut ScannedRouteSiteRow) -> bool {
    let unreadable = site.url.is_empty() && site.unreadable_count > 0;
    let (url, verb) = if unreadable {
        ("", "")
    } else {
        let verb = crate::secret::known_verb(&site.verb);
        (crate::secret::WITHHELD_LITERAL_VALUE, verb)
    };
    let kept = ScannedRouteSiteRow {
        line: site.line,
        url: url.to_string(),
        verb: verb.to_string(),
        response_var: String::new(),
        accessed_keys: Vec::new(),
        unreadable_count: site.unreadable_count,
    };
    let changed = kept != *site;
    *site = kept;
    changed
}

/// Whether a site's URL is the marker a secret file's values are stored as.
/// The marker is not a path: its `<...>` form normalizes to a wildcard
/// segment, which would match any one-segment route.
pub fn site_url_is_withheld(url: &str) -> bool {
    url == crate::secret::WITHHELD_LITERAL_VALUE
}

/// Scan `text` for HTTP client call sites (`fetch`, `axios`, `requests`,
/// `httpx`, and HTTP client wrappers) and unreadable dynamic-URL call sites.
pub fn scan_source(text: &str) -> ScannedRouteSites {
    let source_bytes = text.len() as u64;
    // Fast path: every client call pattern requires an opening parenthesis.
    if !text.contains('(') {
        return ScannedRouteSites {
            source_bytes,
            rows: Vec::new(),
        };
    }
    let pat = patterns();
    let lines: Vec<&str> = text.lines().collect();
    let mut rows = Vec::new();

    for (index, line) in lines.iter().enumerate() {
        if !line.contains('(') {
            continue;
        }
        let mut found: Vec<(String, String)> = Vec::new();
        let mut unreadable = 0usize;
        for open in pat.fetch_open.find_iter(line) {
            let call = call_text(&lines, index, open.end());
            match first_string_argument(&call) {
                Some((url, rest)) => {
                    found.push((url, fetch_verb(&rest)));
                }
                None => unreadable += 1,
            }
        }
        for caps in pat.verbed.captures_iter(line) {
            found.push((caps[2].to_string(), caps[1].to_ascii_uppercase()));
        }
        for caps in pat.wrapper_open.captures_iter(line) {
            let whole = caps.get(0).expect("group 0");
            if pat.verbed.is_match(&line[whole.start()..]) {
                // Already read as axios / requests / httpx above.
                continue;
            }
            let call = call_text(&lines, index, whole.end());
            match first_string_argument(&call) {
                // Only a URL-shaped literal is a request: `config.get('timeout')`
                // on a receiver that merely contains `api` is not one.
                Some((url, _))
                    if url.starts_with('/') || url.contains("://") || url.starts_with("${") =>
                {
                    found.push((url, caps[2].to_ascii_uppercase()));
                }
                Some(_) => {}
                None => unreadable += 1,
            }
        }
        let line_no = index + 1;
        if unreadable > 0 {
            rows.push(ScannedRouteSiteRow {
                line: line_no,
                url: String::new(),
                verb: String::new(),
                response_var: String::new(),
                accessed_keys: Vec::new(),
                unreadable_count: unreadable,
            });
        }
        for (url, verb) in found {
            let (response_var, accessed_keys) = extract_response_keys(line_no, &lines);
            rows.push(ScannedRouteSiteRow {
                line: line_no,
                url: url.trim().to_string(),
                verb,
                response_var,
                accessed_keys,
                unreadable_count: 0,
            });
        }
    }

    ScannedRouteSites { source_bytes, rows }
}

/// The text of a call from just after its open paren to the matching close,
/// read across lines. Brackets inside string literals do not count; an
/// unterminated call is cut at the bounds above, and what was read is returned.
fn call_text(lines: &[&str], line_index: usize, column: usize) -> String {
    let mut text = String::new();
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (offset, line) in lines
        .iter()
        .enumerate()
        .skip(line_index)
        .take(CALL_TEXT_LINES)
    {
        let from = if offset == line_index { column } else { 0 };
        for character in line.get(from..).unwrap_or("").chars() {
            if text.len() >= CALL_TEXT_BYTES {
                return text;
            }
            match quote {
                Some(open) => {
                    if escaped {
                        escaped = false;
                    } else if character == '\\' {
                        escaped = true;
                    } else if character == open {
                        quote = None;
                    }
                }
                None => match character {
                    '\'' | '"' | '`' => quote = Some(character),
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            return text;
                        }
                    }
                    _ => {}
                },
            }
            text.push(character);
        }
        text.push('\n');
    }
    text
}

/// The leading string literal of a call's arguments and the text after it.
fn first_string_argument(call: &str) -> Option<(String, String)> {
    let trimmed = call.trim_start();
    let quote = trimmed
        .chars()
        .next()
        .filter(|c| matches!(c, '\'' | '"' | '`'))?;
    let body = &trimmed[1..];
    let mut end = None;
    let mut escaped = false;
    for (index, character) in body.char_indices() {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == quote {
            end = Some(index);
            break;
        }
    }
    let end = end?;
    let url = body[..end].trim().to_string();
    (!url.is_empty()).then(|| (url, body[end + 1..].to_string()))
}

/// The verb a `fetch` options object states.
fn fetch_verb(after_url: &str) -> String {
    match patterns().fetch_method.captures(after_url) {
        None => "GET".to_string(),
        Some(caps) => match caps.get(2) {
            Some(verb) => verb.as_str().to_ascii_uppercase(),
            None => "ANY".to_string(),
        },
    }
}

fn extract_response_keys(line: usize, lines: &[&str]) -> (String, Vec<String>) {
    let pat = patterns();
    let end = (line - 1 + SCAN_WINDOW).min(lines.len());
    let window = &lines[line - 1..end];

    let mut response_var = String::new();
    for text in window {
        if let Some(caps) = pat.resp_var.captures(text) {
            response_var = caps[1].to_string();
            break;
        }
    }
    let mut data_var = response_var.clone();
    for text in window {
        if let Some(caps) = pat.json_var.captures(text) {
            if response_var.is_empty() || caps[2] == response_var {
                data_var = caps[1].to_string();
                break;
            }
        }
    }
    let var = if data_var.is_empty() {
        response_var
    } else {
        data_var
    };
    let keys = consumer_keys(window, &var);
    (var, keys)
}

/// Keys a consumer reads off the response, by any of the three spellings.
fn consumer_keys(window: &[&str], response_var: &str) -> Vec<String> {
    let pat = patterns();
    let text = window.join("\n");
    let mut keys: BTreeSet<String> = BTreeSet::new();

    if !response_var.is_empty() {
        let quoted = regex::escape(response_var);
        if let Ok(dot) = Regex::new(&format!(r"\b{quoted}\.(\w+)")) {
            for caps in dot.captures_iter(&text) {
                keys.insert(caps[1].to_string());
            }
        }
        if let Ok(bracket) = Regex::new(&format!(r#"\b{quoted}\s*\[\s*['"](\w+)['"]\s*\]"#)) {
            for caps in bracket.captures_iter(&text) {
                keys.insert(caps[1].to_string());
            }
        }
    }
    for caps in pat.destructure.captures_iter(&text) {
        for part in caps[1].split(',') {
            let name = part.split(':').next().unwrap_or("").trim();
            if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                keys.insert(name.to_string());
            }
        }
    }
    keys.into_iter().collect()
}

#[cfg(test)]
mod withheld_url_tests {
    use super::*;
    use crate::secret::WITHHELD_LITERAL_VALUE;

    /// Assembled at run time, and shaped unlike a placeholder, so the
    /// credential-shape rule sees a value.
    fn password() -> String {
        ["q7", "Rw", "zK", "39", "vL", "tB", "x4", "Hn"].concat()
    }

    /// A scanned site's URL follows the literal rule: withheld in a secret
    /// file, credential shape redacted elsewhere, untouched otherwise. The
    /// unreadable-shape marker row keeps its empty URL.
    #[test]
    fn scan_file_withholds_credentials_in_site_urls() {
        let password = password();
        let query = ["pass", "word=", &password].concat();
        let source = format!(
            "export async function load(u) {{\n  const res = await fetch('/api/items?{query}');\n  await fetch(u);\n  return res;\n}}\n"
        );
        let raw = scan_source(&source);
        assert!(
            raw.rows.iter().any(|row| row.url.contains(&password)),
            "premise: the scan reads the URL as written: {raw:?}"
        );

        let withheld = scan_file("secrets/client.ts", &source);
        assert_eq!(withheld.rows.len(), raw.rows.len());
        assert_eq!(withheld.source_bytes, raw.source_bytes);
        // Nothing of a row is printed: a failure here means it holds the value.
        for row in &withheld.rows {
            if row.unreadable_count > 0 {
                assert!(row.url.is_empty());
            } else {
                assert!(row.url == WITHHELD_LITERAL_VALUE);
                assert!(site_url_is_withheld(&row.url));
            }
        }

        let ordinary = scan_file("src/client.ts", &source);
        let urls: Vec<&str> = ordinary
            .rows
            .iter()
            .filter(|row| !row.url.is_empty())
            .map(|row| row.url.as_str())
            .collect();
        assert_eq!(urls.len(), 1, "{ordinary:?}");
        assert!(!urls[0].contains(&password), "{urls:?}");
        assert!(urls[0].starts_with("/api/items?"), "{urls:?}");
        assert!(!site_url_is_withheld(urls[0]));

        let plain = "fetch('/api/items?page=2');\n";
        assert_eq!(scan_file("src/client.ts", plain), scan_source(plain));
    }

    /// Every other text of a site is the file's as well: the keys it reads, by
    /// each of their spellings, the variable, and a verb that is none.
    #[test]
    fn scan_file_keeps_no_text_of_a_call_in_a_secret_file() {
        let source = "\
const hidden_var = await fetch('/api/items', { method: 'hidden_verb' });
use(hidden_var['hidden_quoted'], hidden_var.hidden_dotted);
const { hidden_part, other: hidden_name } = await hidden_var.json();
await fetch(u);
await axios.post('/api/hidden');
";
        let raw = scan_source(source);
        let shown = format!("{raw:?}").to_lowercase();
        for text in [
            "hidden_var",
            "hidden_verb",
            "hidden_quoted",
            "hidden_dotted",
            "hidden_part",
            "/api/hidden",
        ] {
            assert!(shown.contains(text), "premise, {text}: {raw:?}");
        }
        assert_eq!(scan_file("src/client.ts", source), raw, "an ordinary file");

        let mut kept = scan_file("secrets/client.ts", source);
        assert!(
            !format!("{kept:?}").to_lowercase().contains("hidden"),
            "{kept:?}"
        );
        let rows: Vec<_> = kept
            .rows
            .iter()
            .map(|row| (row.line, row.verb.as_str(), row.unreadable_count))
            .collect();
        assert_eq!(rows, [(1, "ANY", 0), (4, "", 1), (5, "POST", 0)]);
        for row in &mut kept.rows {
            assert!(row.accessed_keys.is_empty() && row.response_var.is_empty());
            assert!(!withhold_site("secrets/client.ts", row), "it is stable");
        }
        // A fresh scan leaves these empty; what wrote an old row is not known.
        let mut old = kept.rows[1].clone();
        old.verb = "HIDDEN".to_string();
        old.response_var = "hidden".to_string();
        old.accessed_keys = vec!["hidden".to_string()];
        assert!(withhold_site_values(&mut old));
        assert_eq!(old, kept.rows[1]);
    }
}
