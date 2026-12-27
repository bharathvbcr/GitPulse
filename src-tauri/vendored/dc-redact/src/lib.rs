//! The credential table, and the one rule for finding and redacting what it
//! names.
//!
//! `dc-verify`'s secret gate blocks a commit on it, every other gate there
//! routes its evidence through it, and GitPulse's action ledger redacts with
//! it before anything reaches disk. Those must agree about where secrets are,
//! so there is one table and they all read it.
//!
//! It is a crate of its own, with no dependencies, so that a consumer which
//! needs only redaction can link it without the rest of `dc-verify`. That is
//! not tidiness: `dc-verify` compiles tree-sitter for its stub detection, and
//! cargo admits one package per `links = "tree-sitter"`, so GitPulse — which
//! also links MarkDev's highlighter on a different tree-sitter — could not
//! take the table at all while it lived there. A second copy of the table
//! would have been the alternative, and a second table is how a key redacted
//! by one consumer leaks out of another.
//!
//! # What a value is judged on
//!
//! A credential-named key (`password=`, `"token": `, `--password`) is followed
//! by a value that may be a secret or may be a reference to one, and the
//! detectors decide which by reading the value: its length, whether it reads as
//! an identifier or as words, whether it is a placeholder. That judgement reads
//! at most the first `MAX_JUDGED_VALUE` (512) bytes of the value, cut at a
//! character boundary. The detectors ask at every separator of a line, and the
//! value after a separator can run to the end of it, so an unbounded read made
//! a long line of repeated `password=` quadratic; the bound makes a line cost
//! time proportional to its length (`tests/scaling.rs` measures 100 KB against
//! 400 KB). A real password, key or token is far shorter than 512 bytes. The
//! bound is on the judgement only: a value judged a secret is redacted whole,
//! however long, and a value whose first 512 bytes read as words or an
//! identifier is not judged by anything past them.
//!
//! # Same-line joins
//!
//! The scan reads one line at a time. On one line, a run of two or more quoted
//! literals separated only by whitespace or one `+` is also scanned once as one
//! joined literal, so a key written as two quoted halves is the key it reads as. The
//! line as written is always scanned first, and a match in the joined copy
//! counts only when it starts in one literal and ends in a later one. A split
//! across lines and a headerless PEM body stay misses.

mod contextual;

pub use contextual::{
    SECRET_FIELD_NAMES, SECRET_FIELD_SUFFIXES, SECRET_KEY_ASSIGNMENT_NAMES, redact_contextual,
};

/// A credential shape worth stopping a commit for.
struct SecretPattern {
    name: &'static str,
    /// Literal prefix the value starts with.
    prefix: &'static str,
    /// Minimum length of the whole token, including the prefix.
    min_len: usize,
    /// Which characters everything after the prefix must be written in.
    body: Body,
}

/// The characters a key's body is written in, after its prefix.
///
/// It exists for the short, ambiguous prefixes. `sk-` occurs inside ordinary
/// English and ordinary identifiers — `task-`, `disk-`, `risk-` all contain it
/// — and a length floor alone would turn a long enough kebab-case name into a
/// reported credential. The vendors whose keys are a narrower alphabet than a
/// token run can say so, and then the shape does the work the prefix cannot.
#[derive(Clone, Copy)]
enum Body {
    /// Any key character ([`is_key_char`]).
    Any,
    /// Letters and digits only.
    Alphanumeric,
    /// Upper-case letters and digits only: how AWS writes every key id. For
    /// a prefix as short as `A3T`, the case is what keeps the start of a
    /// mixed-case base64 run from reading as a key.
    UpperAlphanumeric,
    /// Letters, digits, `-` and `_`: the URL-safe base64 alphabet without
    /// padding. Runs stop at `/`, `.`, `+`, and `=`.
    UrlSafe,
    /// Any key character, and `%` and `\`: a browser cookie copied from a
    /// header or a JSON export keeps its percent-encoding and its escapes, and
    /// a run that ended at the first `%` left the rest of the cookie visible.
    Cookie,
    /// Exact-length hexadecimal body (`n` ASCII hex digits). Stops at `/`, `.`,
    /// `+`, `=`, `@`, etc., while continuing through `-` and `_` so longer
    /// identifiers like `key-<hex>-suffix` are rejected by the length check.
    HexExact(usize),
    /// A structure the vendor's key has, checked by the function: numeric
    /// parts, a fixed encoded host, a digit a short key always carries.
    Shape(fn(&str) -> bool),
}

impl Body {
    /// Whether `c` continues a key's run past the prefix.
    fn continues(self, c: char) -> bool {
        match self {
            Body::Alphanumeric | Body::UpperAlphanumeric => c.is_ascii_alphanumeric(),
            Body::UrlSafe | Body::HexExact(_) => {
                c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
            }
            Body::Cookie => is_key_char(c) || matches!(c, '%' | '\\'),
            Body::Any | Body::Shape(_) => is_key_char(c),
        }
    }

    fn admits(self, body: &str) -> bool {
        match self {
            Body::Any | Body::Cookie => true,
            Body::Shape(shape) => shape(body),
            Body::Alphanumeric => body.bytes().all(|b| b.is_ascii_alphanumeric()),
            Body::UpperAlphanumeric => body
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
            Body::UrlSafe => body
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            Body::HexExact(len) => body.len() == len && body.bytes().all(|b| b.is_ascii_hexdigit()),
        }
    }
}

struct PemPrefixMatches<'a> {
    content: &'a str,
    needle: &'static [u8],
    pos: usize,
}

impl Iterator for PemPrefixMatches<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        while self.pos + self.needle.len() <= self.content.len() {
            let rel = self.content[self.pos..].find("-----")?;
            let start = self.pos + rel;
            let end = start + self.needle.len();
            if end > self.content.len() {
                self.pos = self.content.len();
                return None;
            }
            if self.content.as_bytes()[start..end].eq_ignore_ascii_case(self.needle) {
                self.pos = end;
                return Some(start);
            }
            self.pos = start + 1;
        }
        None
    }
}

fn pem_prefix_matches<'a>(content: &'a str, needle: &'static [u8]) -> PemPrefixMatches<'a> {
    PemPrefixMatches {
        content,
        needle,
        pos: 0,
    }
}

enum PrefixMatchStarts<'a> {
    Exact(std::str::MatchIndices<'a, &'static str>),
    Pem(PemPrefixMatches<'a>),
}

impl Iterator for PrefixMatchStarts<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        match self {
            Self::Exact(it) => it.next().map(|(start, _)| start),
            Self::Pem(it) => it.next(),
        }
    }
}

impl SecretPattern {
    /// Validated UTF-8 byte spans. Rejected prefixes do not hide subsequent
    /// candidates; a matched token is consumed once, including nested prefixes.
    fn spans<'a>(
        &'a self,
        content: &'a str,
        boundary: &'a dyn Fn(usize) -> bool,
    ) -> impl Iterator<Item = std::ops::Range<usize>> + 'a {
        let pem_begin = self.prefix == "-----BEGIN";
        let pem_end = self.prefix == "-----END";
        let pem = pem_begin || pem_end;
        let bytes = content.as_bytes();
        let mut quote_pos = 0;
        let mut quote_state: Option<u8> = None;
        let mut token_end = 0;
        let mut consumed = 0;
        let matches = if pem_begin {
            PrefixMatchStarts::Pem(pem_prefix_matches(content, b"-----begin"))
        } else if pem_end {
            PrefixMatchStarts::Pem(pem_prefix_matches(content, b"-----end"))
        } else {
            PrefixMatchStarts::Exact(content.match_indices(self.prefix))
        };
        matches.filter_map(move |start| {
            // A PEM header or footer opens with its own dashes, which are the
            // boundary; one glued to the word before it is still a header.
            if start < consumed || !(pem || starts_a_token(content, start) || boundary(start)) {
                return None;
            }
            let end = if pem_begin {
                let (header_end, header_label) =
                    pem_private_header(content, start + self.prefix.len())?;
                quote_state = advance_quote_state(bytes, quote_pos, start, quote_state);
                quote_pos = start;
                let limit = match quote_state {
                    Some(q) => find_unescaped_quote(bytes, header_end, q).unwrap_or(content.len()),
                    None => content.len(),
                };
                let end = first_pem_private_footer_end_matching(
                    &content[..limit],
                    header_end,
                    header_label,
                )
                .unwrap_or(limit);
                quote_pos = end;
                end
            } else if pem_end {
                pem_private_footer_end(content, start + self.prefix.len())?
            } else {
                // Reuse the token boundary when rejected prefixes occur in
                // one long token, avoiding repeated scans of the same suffix.
                // The run is measured after the prefix: the webhook's
                // prefix carries `:`, which no key's body does.
                let body = start + self.prefix.len();
                if body >= token_end {
                    token_end = body
                        + content[body..]
                            .find(|c: char| !self.body.continues(c))
                            .unwrap_or(content.len() - body);
                }
                // A period closing a sentence is not part of the key.
                let end = start + content[start..token_end].trim_end_matches('.').len();
                let token = &content[start..end];
                if token.len() < self.min_len || !self.body.admits(&token[self.prefix.len()..]) {
                    return None;
                }
                end
            };
            consumed = end;
            Some(start..end)
        })
    }
}

/// Reports whether `at` begins a token rather than landing inside a word.
///
/// Punctuation and quotes count as boundaries — a key is nearly always
/// preceded by `=`, `:`, `"` or a space — while a letter, digit or underscore
/// means the prefix is part of a longer identifier and not a credential.
fn starts_a_token(content: &str, at: usize) -> bool {
    match content[..at].chars().next_back() {
        None => true,
        Some(c) => !(c.is_ascii_alphanumeric() || c == '_'),
    }
}

/// Whether `c` can be part of a prefixed key's body.
///
/// Keys with broader alphabets (`Body::Any`, `Body::Shape`) continue through
/// letters, digits and `-_./+=`, while `Body::Alphanumeric` and
/// `Body::UpperAlphanumeric` stop at punctuation and `Body::UrlSafe` stops at
/// `/`, `.`, `+`, and `=` so a key followed by those characters is still
/// matched. Anything else — a bracket, a backtick, `;`, `:`, `|`, `@` — ends
/// the key, where a space, a quote and a comma once were the only characters
/// that did, and a key in parentheses passed the gate whole.
fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '=')
}

/// The end and label of a private-key PEM header whose `-----BEGIN` ends at `label_at`,
/// in RFC 7468's shape: one space, a label of printable ASCII other than `-`,
/// then `-----`. The label must name a private key.
///
/// Accepting any text up to the next `-----` let a header span other content.
/// A redacted header keeps its `-----BEGIN`, so the redactor's own output then
/// joined a later `… PRIVATE KEY-----` into a new match and was flagged again.
fn pem_private_header(content: &str, label_at: usize) -> Option<(usize, &str)> {
    let label_start = label_at + content[label_at..].strip_prefix(' ').map(|_| 1)?;
    let label_len = content[label_start..]
        .find(|c: char| c == '-' || !(c == ' ' || c.is_ascii_graphic()))
        .unwrap_or(content.len() - label_start);
    let label = &content[label_start..label_start + label_len];
    let end = label_start + label_len;
    (content[end..].starts_with("-----") && label.to_ascii_lowercase().contains("private key"))
        .then_some((end + 5, label))
}

/// The end and label of a private-key PEM footer whose `-----END` ends at `label_at`,
/// mirroring [`pem_private_header`] in RFC 7468's shape.
fn pem_private_footer(content: &str, label_at: usize) -> Option<(usize, &str)> {
    let label_start = label_at + content[label_at..].strip_prefix(' ').map(|_| 1)?;
    let label_len = content[label_start..]
        .find(|c: char| c == '-' || !(c == ' ' || c.is_ascii_graphic()))
        .unwrap_or(content.len() - label_start);
    let label = &content[label_start..label_start + label_len];
    let end = label_start + label_len;
    (content[end..].starts_with("-----") && label.to_ascii_lowercase().contains("private key"))
        .then_some((end + 5, label))
}

/// The end offset of a private-key PEM footer whose `-----END` ends at `label_at`.
fn pem_private_footer_end(content: &str, label_at: usize) -> Option<usize> {
    pem_private_footer(content, label_at).map(|(end, _)| end)
}

/// The end offset of the first private-key PEM footer on `line` at or after `from`.
fn first_pem_private_footer_end(line: &str, from: usize) -> Option<usize> {
    let prefix = b"-----end";
    for rel in pem_prefix_matches(&line[from..], prefix) {
        let start = from + rel;
        if let Some(end) = pem_private_footer_end(line, start + prefix.len()) {
            return Some(end);
        }
    }
    None
}

/// The end offset of the first private-key PEM footer on `line` at or after `from`,
/// preferring a footer whose label matches `header_label` (case-insensitively) and
/// falling back to the first private-key footer if none matches exactly.
fn first_pem_private_footer_end_matching(
    line: &str,
    from: usize,
    header_label: &str,
) -> Option<usize> {
    let prefix = b"-----end";
    let mut first_any = None;
    for rel in pem_prefix_matches(&line[from..], prefix) {
        let start = from + rel;
        if let Some((end, label)) = pem_private_footer(line, start + prefix.len()) {
            if label.eq_ignore_ascii_case(header_label) {
                return Some(end);
            }
            first_any.get_or_insert(end);
        }
    }
    first_any
}

/// Advances enclosing quote state across `bytes[from..to]`, handling backslash
/// escapes inside quotes and ignoring single-quote apostrophes inside English words.
fn advance_quote_state(bytes: &[u8], from: usize, to: usize, mut quote: Option<u8>) -> Option<u8> {
    let mut i = from;
    while i < to {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'`' {
                    quote = Some(b);
                } else if b == b'\'' {
                    let prev_alpha = i > 0 && bytes[i - 1].is_ascii_alphabetic();
                    let next_alpha = i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphabetic();
                    if !(prev_alpha && next_alpha) {
                        quote = Some(b);
                    }
                }
            }
        }
        i += 1;
    }
    quote
}

/// Returns the byte offset of the first unescaped `quote` in `bytes[from..]`.
fn find_unescaped_quote(bytes: &[u8], from: usize, quote: u8) -> Option<usize> {
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Whether `line` opens a private-key PEM block that is not closed on the same line
/// (neither by a same-line footer nor by a closing quote of its enclosing string literal).
fn opens_unclosed_pem_block(line: &str) -> bool {
    let prefix = b"-----begin";
    let bytes = line.as_bytes();
    let mut quote_pos = 0;
    let mut quote_state: Option<u8> = None;
    let mut consumed = 0;
    let mut opens = false;
    for start in pem_prefix_matches(line, prefix) {
        if start < consumed {
            continue;
        }
        let Some((header_end, header_label)) = pem_private_header(line, start + prefix.len())
        else {
            continue;
        };
        quote_state = advance_quote_state(bytes, quote_pos, start, quote_state);
        let closing_quote = quote_state.and_then(|q| find_unescaped_quote(bytes, header_end, q));
        let limit = closing_quote.unwrap_or(line.len());
        if let Some(footer_end) =
            first_pem_private_footer_end_matching(&line[..limit], header_end, header_label)
        {
            consumed = footer_end;
            quote_pos = footer_end;
            opens = false;
        } else if let Some(close) = closing_quote {
            consumed = close;
            quote_pos = close;
            opens = false;
        } else {
            return true;
        }
    }
    opens
}

/// Matches a partially rewritten PEM private-key block on a single line:
/// a redacted `-----BEGIN… (N chars)` prefix followed by a private-key footer
/// within the same quoted literal (or unquoted line).
fn pem_partial_block_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    _options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    let prefix = b"-----begin";
    if pem_prefix_matches(line, b"-----end").next().is_none()
        || pem_prefix_matches(line, prefix).next().is_none()
    {
        return Vec::new();
    }
    let bytes = line.as_bytes();
    let mut quote_pos = 0;
    let mut quote_state: Option<u8> = None;
    let mut consumed = 0;
    let mut spans = Vec::new();
    for start in pem_prefix_matches(line, prefix) {
        if start < consumed {
            continue;
        }
        let after_prefix = &line[start + prefix.len()..];
        let rest = if let Some(r) = after_prefix.strip_prefix("… (") {
            r
        } else if let Some(r) = after_prefix.strip_prefix("... (") {
            r
        } else {
            continue;
        };
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len == 0 || !rest[digits_len..].starts_with(" chars)") {
            continue;
        }
        let marker_end =
            start + prefix.len() + (after_prefix.len() - rest.len()) + digits_len + " chars)".len();
        quote_state = advance_quote_state(bytes, quote_pos, start, quote_state);
        quote_pos = start;
        let limit = match quote_state {
            Some(q) => find_unescaped_quote(bytes, marker_end, q).unwrap_or(line.len()),
            None => line.len(),
        };
        if let Some(footer_end) = first_pem_private_footer_end(&line[..limit], marker_end) {
            spans.push(start..footer_end);
            consumed = footer_end;
            quote_pos = footer_end;
        } else if first_pem_private_footer_end(line, marker_end).is_none() {
            break;
        }
    }
    spans
}

/// Whether `line` starts with a unified diff marker (`+`, `-`, or space) before a PEM header.
fn is_diff_prefixed_pem_header(line: &str) -> bool {
    matches!(line.as_bytes().first(), Some(b'+' | b'-' | b' '))
        && line[1..]
            .trim_start()
            .as_bytes()
            .get(..10)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"-----begin"))
}

/// Redacts a body or footer slice inside a multiline PEM private key block.
///
/// Preserves a leading single-byte unified diff marker (`+`, `-`, or space) only
/// when the opening PEM header itself carried one, so non-diff base64 lines
/// starting with `+` never leak their first character.
fn redact_pem_segment(segment: &str, diff_mode: bool) -> String {
    if segment.is_empty() {
        return String::new();
    }
    if diff_mode && matches!(segment.as_bytes().first(), Some(b'+' | b'-' | b' ')) {
        let body = &segment[1..];
        if body.is_empty() {
            return segment.to_string();
        }
        return format!("{}{}", &segment[..1], redact(body, 0));
    }
    redact(segment, 0)
}

/// Vendor-prefixed key shapes.
///
/// Matching on a documented prefix plus a length floor, rather than on entropy,
/// is the deliberate choice here. Entropy scoring flags base64 blobs, minified
/// assets, test fixtures, and hashes — and a secret scanner that cries wolf is
/// one whose findings get waved through, which is strictly worse than not
/// having it. These prefixes are published by their vendors and do not occur by
/// accident.
///
/// What that design does not excuse is being incomplete inside a family it
/// already claims. `ghp_` was listed and `gho_`/`ghs_`/`ghu_`/`ghr_` were not;
/// `xoxb-` was listed and `xoxp-`/`xoxa-`/`xapp-` were not; `AKIA` was listed
/// and `ASIA` — the temporary credential that grants the same access — was not;
/// `sk-proj-` was listed and the legacy `sk-` OpenAI key was not; GitLab,
/// HuggingFace and npm had no entry at all. Every one of those passed the gate
/// clean. Order matters as much as membership: the scan stops at its first
/// match, so a longer prefix must be listed before any shorter one it starts
/// with, or the finding would name the wrong vendor.
///
/// Two evasions remain, and they are written down rather than left implied,
/// because a gate is only safe to rely on while what it cannot see is known:
///
///   - **A key split across lines.** `const k = "sk-ant-" +` on one line and
///     `"api03-…"` on the next is not detected; the scan reads one line at a
///     time. On one line, a run of quoted literals separated only by
///     whitespace or by one `+` is joined and scanned as one token
///     ([`join_quoted_literals`]), but only a match that starts in one literal
///     and ends in a later one is taken from that join. A secret wholly inside
///     one literal is read on the original line, so the literal before it
///     cannot hide the token start. A Rust raw string (`r`, `br`, `cr`, or
///     `bcr`, any ASCII case, then one or more hashes) is not a join. Joining
///     lines first would mean deciding
///     where a logical line ends in every language a repository contains, and
///     getting that wrong brings back the false positives this design exists
///     to avoid.
///   - **A PEM body without its header.** The private-key pattern requires a
///     header whose label says `private key`, because matching the
///     dashes alone flagged certificates and public keys — ordinary
///     trust-store content — and taught operators to wave findings through.
///
/// Both are accepted. This gate catches a credential pasted into a file, which
/// is how credentials reach commits; neither evasion is a reason to widen the
/// match into a shape that fires on ordinary code.
///
/// Credentials with no vendor prefix — a password, an AWS secret key, a
/// bearer token, a JWT, a URL's inline password — are not here; they are
/// found by their context, in [`CONTEXT_PATTERNS`].
///
/// Formats the vendor does not publish are taken from Kingfisher's bundled
/// rules (MongoDB's Kingfisher, Apache-2.0, 2.16.0), and say so where they
/// appear: a prefix, an alphabet and a length are facts about a key, not
/// Kingfisher's expressions, and none of its patterns is copied here.
const SECRET_PATTERNS: &[SecretPattern] = &[
    SecretPattern {
        name: "anthropic api key",
        prefix: "sk-ant-",
        min_len: 24,
        body: Body::Any,
    },
    SecretPattern {
        name: "openai project api key",
        prefix: "sk-proj-",
        min_len: 24,
        body: Body::Any,
    },
    // Stripe: `sk_`/`rk_`, the mode, and ten or more letters and digits —
    // Kingfisher's stripe-access-token rule, which also admits a `prod` mode
    // that Stripe's docs do not show. The floor was 24, which passed a short
    // key. The body is checked by `stripe_body`: base64's alphabet, so an
    // `sk_test_fixture_…` identifier is not a key while the base64 bodies
    // other vendors issue under `sk_live_` still are, and a body with no
    // digit must still be the 16 characters the old floor asked.
    SecretPattern {
        name: "stripe live key",
        prefix: "sk_live_",
        min_len: 18,
        body: Body::Shape(stripe_body),
    },
    SecretPattern {
        name: "stripe test key",
        prefix: "sk_test_",
        min_len: 18,
        body: Body::Shape(stripe_body),
    },
    SecretPattern {
        name: "stripe prod key",
        prefix: "sk_prod_",
        min_len: 18,
        body: Body::Shape(stripe_body),
    },
    SecretPattern {
        name: "stripe restricted test key",
        prefix: "rk_test_",
        min_len: 18,
        body: Body::Shape(stripe_body),
    },
    SecretPattern {
        name: "stripe restricted live key",
        prefix: "rk_live_",
        min_len: 18,
        body: Body::Shape(stripe_body),
    },
    SecretPattern {
        name: "stripe restricted prod key",
        prefix: "rk_prod_",
        min_len: 18,
        body: Body::Shape(stripe_body),
    },
    // OpenAI admin keys: the Admin API Keys reference's create example returns
    // a value beginning `sk-admin-`
    // (https://platform.openai.com/docs/api-reference/admin-api-keys/create).
    // The docs state no length; the floor is this table's usual one for a
    // vendor prefix long enough not to occur in prose.
    SecretPattern {
        name: "openai admin api key",
        prefix: "sk-admin-",
        min_len: 24,
        body: Body::Any,
    },
    // OpenAI service-account keys: `sk-svcacct-`, then a body written in the
    // URL-safe alphabet with `-` and `_`, which is why the legacy `sk-` rule
    // below (alphanumeric bodies only) never saw them. Gitleaks'
    // `openai-api-key` rule names `sk-(?:proj|svcacct|admin)-` as one family
    // (https://github.com/gitleaks/gitleaks, config/gitleaks.toml); OpenAI
    // states no length, so the floor matches the sibling prefixes above.
    SecretPattern {
        name: "openai service account api key",
        prefix: "sk-svcacct-",
        min_len: 24,
        body: Body::Any,
    },
    // OpenRouter: `sk-or-v1-` plus 64 hex characters, 73 in all. The format is
    // read off the key examples on
    // https://openrouter.ai/docs/api-reference/api-keys/create-api-key and is
    // not stated there as a rule, so the floor sits well below 73.
    SecretPattern {
        name: "openrouter api key",
        prefix: "sk-or-v1-",
        min_len: 40,
        body: Body::Any,
    },
    // Last of the `sk` family, because it is a prefix of the ones above and the
    // scan stops at its first match. The floor is high — a legacy OpenAI key is
    // `sk-` plus 48 characters — so `sk-test`, an `sk-` in prose, and this
    // file's own pattern literals stay below it.
    SecretPattern {
        name: "openai api key",
        prefix: "sk-",
        min_len: 45,
        body: Body::Alphanumeric,
    },
    // Stripe endpoint signing secret: "a signing secret beginning with
    // `whsec_`" (https://docs.stripe.com/webhooks). No length is stated.
    SecretPattern {
        name: "stripe webhook signing secret",
        prefix: "whsec_",
        min_len: 24,
        body: Body::Any,
    },
    SecretPattern {
        name: "xai api key",
        prefix: "xai-",
        min_len: 20,
        body: Body::Any,
    },
    SecretPattern {
        name: "google api key",
        prefix: "AIza",
        min_len: 30,
        body: Body::Any,
    },
    // Gemini's `AQ.` key: `AQ.Ab8RN6` and 44 URL-safe characters. This is
    // Kingfisher's rule. Google's API-key pages (AI Studio's, which makes
    // every new key an auth key from 2026-05-28, and Cloud's "Manage API
    // keys") describe auth keys but state no format.
    SecretPattern {
        name: "google gemini api key",
        prefix: "AQ.Ab8RN6",
        min_len: 53,
        body: Body::UrlSafe,
    },
    // Google OAuth 2.0 access token. Google's Compute Engine guide prints one
    // as `ya29.AHES6ZRN3-…` (59 characters) and its IAM downscoping guide as
    // `ya29.dr.AbCDeFg-…`, so the body carries dots and is left open; the
    // prefix is Google's alone:
    // https://docs.cloud.google.com/compute/docs/access/authenticate-workloads
    // https://docs.cloud.google.com/iam/docs/create-downscoped-short-lived-credentials
    // Google states no alphabet, only that an access token is at most 2048
    // bytes (https://developers.google.com/identity/protocols/oauth2), so a
    // narrower body would risk refusing a real token and passing it whole.
    SecretPattern {
        name: "google oauth access token",
        prefix: "ya29.",
        min_len: 30,
        body: Body::Any,
    },
    // Google OAuth 2.0 refresh token, printed as `1//xEoDL4iW3cxlI7yDbSRFYNG01k…`
    // (46 characters) in https://developers.google.com/identity/protocols/oauth2/native-app.
    // `1//` is also a URL's or a path's `…1//…` and Python's floor division,
    // so the body must be URL-safe (no `/` or `.`) and the floor sits above a
    // `1//`-prefixed UUID.
    SecretPattern {
        name: "google oauth refresh token",
        prefix: "1//",
        min_len: 40,
        body: Body::UrlSafe,
    },
    // Google OAuth 2.0 client secret: `GOCSPX-` and a URL-safe body. Google
    // publishes the prefix only by example and states no length: its codelab
    // shows `"client_secret": "GOCSPX-abcd1234-…"`, a 26-character body, in
    // https://codelabs.developers.google.com/generate_creatives_google_ads.
    // Secret scanners expect a 28-character body, 35 characters in all
    // (GitLab's secret-detection rule is `GOCSPX-[a-zA-Z0-9_-]{28}`). The floor
    // of 30, a 23-character body, sits under both, and the body is left open,
    // because a real secret refused by either check is a secret passed whole.
    SecretPattern {
        name: "google oauth client secret",
        prefix: "GOCSPX-",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "github personal access token",
        prefix: "ghp_",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "github oauth token",
        prefix: "gho_",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "github app server token",
        prefix: "ghs_",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "github app user token",
        prefix: "ghu_",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "github refresh token",
        prefix: "ghr_",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "github pat",
        prefix: "github_pat_",
        min_len: 40,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab personal access token",
        prefix: "glpat-",
        min_len: 26,
        body: Body::Any,
    },
    // GitLab token prefixes, from the table at
    // https://docs.gitlab.com/security/tokens/ , which states no length or
    // character set. GitLab's own secret-detection rules do
    // (gitlab-org/security-products/secret-detection/secret-detection-rules,
    // rules/mit/gitlab/gitlab.toml): every classic token is its prefix and a
    // 20-character body of `[0-9a-zA-Z_-]`, and the routable, partitioned and
    // versioned forms are longer. So a floor is the prefix plus 20 at most:
    // `gldt-`, `glrt-` and `glft-` tokens are 25 characters, and the floor of
    // 26 they shared with `glpat-` passed every one of them whole. `glwt-` is
    // listed there only in its routable form (45 or more); its floor is still
    // prefix plus 20, because a floor above a real token is a token passed,
    // and one below it costs nothing for a prefix this distinctive. No floor
    // is raised to a family's longer documented body: that would trade recall
    // for nothing measured.
    SecretPattern {
        name: "gitlab deploy token",
        prefix: "gldt-",
        min_len: 25,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab runner authentication token",
        prefix: "glrt-",
        min_len: 25,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab runner registration-created token",
        prefix: "glrtr-",
        min_len: 26,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab oauth application secret",
        prefix: "gloas-",
        min_len: 26,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab ci job token",
        prefix: "glcbt-",
        min_len: 26,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab trigger token",
        prefix: "glptt-",
        min_len: 26,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab feed token",
        prefix: "glft-",
        min_len: 25,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab incoming mail token",
        prefix: "glimt-",
        min_len: 26,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab agent for kubernetes token",
        prefix: "glagent-",
        min_len: 26,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab workspace token",
        prefix: "glwt-",
        min_len: 25,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab scim token",
        prefix: "glsoat-",
        min_len: 26,
        body: Body::Any,
    },
    SecretPattern {
        name: "gitlab feature flags client token",
        prefix: "glffct-",
        min_len: 26,
        body: Body::Any,
    },
    // GitLab's runner registration token, deprecated but still accepted:
    // `GR1348941` and 20 characters (GitLab's secret-detection rules,
    // gitlab_runner_registration_token, and Kingfisher's).
    SecretPattern {
        name: "gitlab runner registration token",
        prefix: "GR1348941",
        min_len: 29,
        body: Body::UrlSafe,
    },
    // GitLab's session cookie: `_gitlab_session=` and 32 characters
    // (Kingfisher's rule), or the cell-routed `cell-<n>-` and 64 hex
    // (GitLab's gitlab_session_cookie rule). A session cookie is a signed-in
    // browser: whoever holds it is that user until it expires.
    SecretPattern {
        name: "gitlab session cookie",
        prefix: "_gitlab_session=",
        min_len: 48,
        body: Body::UrlSafe,
    },
    // Slack token rotation: an app that opts in gets access tokens
    // `xoxe.xoxp-…`, `xoxe.xoxb-…` and `xoxe.xapp-…` and refresh tokens
    // `xoxe-1-…` (https://docs.slack.dev/authentication/using-token-rotation;
    // https://docs.slack.dev/authentication/tokens names `xoxe.xapp-`). No
    // length is stated, so the floor is the other Slack tokens'. The rotated
    // forms come before `xoxp-`, `xoxb-` and `xapp-`: a `.` is a token
    // boundary, and the inner prefix would otherwise name the token.
    SecretPattern {
        name: "slack rotated user token",
        prefix: "xoxe.xoxp-",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "slack rotated bot token",
        prefix: "xoxe.xoxb-",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "slack rotated app-level token",
        prefix: "xoxe.xapp-",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "slack refresh token",
        prefix: "xoxe-",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "slack bot token",
        prefix: "xoxb-",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "slack user token",
        prefix: "xoxp-",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "slack workspace token",
        prefix: "xoxa-",
        min_len: 30,
        body: Body::Any,
    },
    SecretPattern {
        name: "slack app-level token",
        prefix: "xapp-",
        min_len: 30,
        body: Body::Any,
    },
    // Slack's older and browser-session tokens, none of which Slack's token
    // page names; the shapes are Kingfisher's rules. Each short one carries
    // a structure the body must have, which is what lets its floor sit low.
    //   - `xoxo-`/`xoxs-` legacy tokens: three numeric parts and a hex secret.
    //   - `xoxa-`/`xoxr-` legacy workspace tokens: an optional `<digit>-`,
    //     then eight or more letters and digits. A long `xoxa-` token is
    //     already the workspace token above.
    //   - `xoxc-` session token: three numeric parts and 64 hex, 99 at least.
    //   - `xoxd-` session cookie: 100 or more characters, URL-encoded.
    SecretPattern {
        name: "slack legacy token",
        prefix: "xoxo-",
        min_len: 12,
        body: Body::Shape(slack_legacy_body),
    },
    SecretPattern {
        name: "slack legacy token",
        prefix: "xoxs-",
        min_len: 12,
        body: Body::Shape(slack_legacy_body),
    },
    SecretPattern {
        name: "slack workspace token",
        prefix: "xoxa-",
        min_len: 13,
        body: Body::Shape(slack_legacy_workspace_body),
    },
    SecretPattern {
        name: "slack legacy workspace token",
        prefix: "xoxr-",
        min_len: 13,
        body: Body::Shape(slack_legacy_workspace_body),
    },
    SecretPattern {
        name: "slack session token",
        prefix: "xoxc-",
        min_len: 99,
        body: Body::Any,
    },
    SecretPattern {
        name: "slack session cookie",
        prefix: "xoxd-",
        min_len: 105,
        body: Body::Cookie,
    },
    // The URL is the credential: whoever has it can post to the channel.
    SecretPattern {
        name: "slack incoming webhook",
        prefix: "https://hooks.slack.com/services/",
        min_len: 60,
        body: Body::Any,
    },
    // `SG.` + 22 + `.` + 43. The floor is the whole shape, so `SG.` in prose
    // never reaches it.
    SecretPattern {
        name: "sendgrid api key",
        prefix: "SG.",
        min_len: 69,
        body: Body::Any,
    },
    SecretPattern {
        name: "shopify access token",
        prefix: "shpat_",
        min_len: 38,
        body: Body::Alphanumeric,
    },
    SecretPattern {
        name: "shopify custom app token",
        prefix: "shpca_",
        min_len: 38,
        body: Body::Alphanumeric,
    },
    SecretPattern {
        name: "shopify private app token",
        prefix: "shppa_",
        min_len: 38,
        body: Body::Alphanumeric,
    },
    SecretPattern {
        name: "shopify shared secret",
        prefix: "shpss_",
        min_len: 38,
        body: Body::Alphanumeric,
    },
    SecretPattern {
        name: "aws access key id",
        prefix: "AKIA",
        min_len: 20,
        body: Body::Alphanumeric,
    },
    // Temporary credentials, and no less dangerous for it: an ASIA key plus its
    // session token is the same access as a long-lived one for as long as it
    // lasts, and it was the shape a leaked assume-role snippet carried.
    SecretPattern {
        name: "aws temporary access key id",
        prefix: "ASIA",
        min_len: 20,
        body: Body::Alphanumeric,
    },
    // The other credential ids in AWS's unique-ID prefix table
    // (https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_identifiers.html#identifiers-prefixes):
    // `ABIA`, an AWS STS service bearer token, and `ACCA`, a context-specific
    // credential. Like `AKIA` they are 20 characters.
    SecretPattern {
        name: "aws sts service bearer token id",
        prefix: "ABIA",
        min_len: 20,
        body: Body::UpperAlphanumeric,
    },
    SecretPattern {
        name: "aws context-specific credential id",
        prefix: "ACCA",
        min_len: 20,
        body: Body::UpperAlphanumeric,
    },
    // `A3T` and one more character: an access key id prefix that secret
    // scanners match beside `AKIA` (gitleaks' and Betterleaks'
    // `A3T[A-Z0-9]`). AWS's prefix table does not list it, so this is a
    // scanner convention, not a documented format. Three characters is a
    // short prefix, so the body must be upper case and digits, as every AWS
    // key id is, and a mixed-case base64 run that starts `A3T` is refused.
    SecretPattern {
        name: "aws access key id",
        prefix: "A3T",
        min_len: 20,
        body: Body::UpperAlphanumeric,
    },
    // Amazon Bedrock short-term API key: `bedrock-api-key-`, the base64 of a
    // presigned URL with embedded credentials, then `&Version=1` (AWS's
    // aws-bedrock-token-generator README, "Token Format"). The URL is on
    // `bedrock.amazonaws.com`, 21 bytes, so its base64 is a fixed 28
    // characters the body must open with; `&` ends the run, so the suffix
    // stays visible and the credential does not.
    SecretPattern {
        name: "aws bedrock short-term api key",
        prefix: "bedrock-api-key-",
        min_len: 44,
        body: Body::Shape(bedrock_presigned_body),
    },
    // Amazon Bedrock long-term API key: `ABSK` and 109 to 269 base64
    // characters. Kingfisher's rule; AWS's user guide describes the key, the
    // `ServiceApiKeyValue` of CreateServiceSpecificCredential, but not its
    // format. The base64 alphabet and the length keep `ABSK…` names out.
    SecretPattern {
        name: "aws bedrock long-term api key",
        prefix: "ABSK",
        min_len: 113,
        body: Body::Shape(base64_body),
    },
    SecretPattern {
        name: "huggingface token",
        prefix: "hf_",
        min_len: 30,
        body: Body::Any,
    },
    // HuggingFace organisation API token, deprecated but still in old
    // organisations' hands: `huggingface_hub`'s login refuses a token that
    // `startswith("api_org")` (src/huggingface_hub/_login.py). HuggingFace
    // documents no length; scanners give the body as 34 letters, 42 in all.
    // The body is letters and digits, so an `api_org_…` identifier is not one.
    SecretPattern {
        name: "huggingface organization token",
        prefix: "api_org_",
        min_len: 40,
        body: Body::Alphanumeric,
    },
    // npm: `npm_` and 36 letters and digits, 40 in all. With any key
    // character admitted, every `fn npm_…()` test name was a token. The floor
    // stays where it was, below the real length.
    SecretPattern {
        name: "npm access token",
        prefix: "npm_",
        min_len: 36,
        body: Body::Alphanumeric,
    },
    // PyPI API token: `pypi-` and a base64 macaroon; the secret-reporting
    // docs give the pattern as `pypi-[A-Za-z0-9-_]{85,}`, 90 bytes with the
    // prefix (https://docs.pypi.org/api/secrets/).
    SecretPattern {
        name: "pypi api token",
        prefix: "pypi-",
        min_len: 90,
        body: Body::Any,
    },
    // DigitalOcean: `dop_v1_` personal access token, `doo_v1_` OAuth access
    // token, `dor_v1_` OAuth refresh token
    // (https://www.digitalocean.com/blog/updated-api-tokens-new-management-features,
    // repeated in https://docs.digitalocean.com/reference/api/reference/security/).
    // No length is stated.
    SecretPattern {
        name: "digitalocean personal access token",
        prefix: "dop_v1_",
        min_len: 32,
        body: Body::Any,
    },
    SecretPattern {
        name: "digitalocean oauth access token",
        prefix: "doo_v1_",
        min_len: 32,
        body: Body::Any,
    },
    SecretPattern {
        name: "digitalocean oauth refresh token",
        prefix: "dor_v1_",
        min_len: 32,
        body: Body::Any,
    },
    // Replicate: "40-character strings that always start with `r8_`"
    // (https://replicate.com/docs/topics/security/api-tokens).
    SecretPattern {
        name: "replicate api token",
        prefix: "r8_",
        min_len: 40,
        body: Body::Any,
    },
    // Linear: personal API keys `lin_api_` and OAuth tokens `lin_oauth_`, from
    // the changelog entry that introduced the prefixes so GitHub could scan for
    // them (https://linear.app/changelog). No length is stated.
    SecretPattern {
        name: "linear api key",
        prefix: "lin_api_",
        min_len: 32,
        body: Body::Any,
    },
    SecretPattern {
        name: "linear oauth token",
        prefix: "lin_oauth_",
        min_len: 32,
        body: Body::Any,
    },
    // Notion: new Public API tokens begin `ntn_` in place of `secret_` since
    // 2024-09-25 (https://developers.notion.com/page/changelog). Notion advises
    // against validating tokens by pattern; this is a leak detector, which
    // errs the other way, and the old `secret_` prefix is left out as too
    // common a word to stop a commit for.
    SecretPattern {
        name: "notion api token",
        prefix: "ntn_",
        min_len: 30,
        body: Body::Any,
    },
    // Groq: `gsk_` and 52 letters and digits, TruffleHog's `groq` detector
    // (`gsk_[a-zA-Z0-9]{52}`, https://github.com/trufflesecurity/trufflehog,
    // pkg/detectors/groq). Groq's documentation does not state the format. The
    // floor sits below that length, and the alphanumeric body keeps a
    // `gsk_config_value` identifier from reading as a key.
    SecretPattern {
        name: "groq api key",
        prefix: "gsk_",
        min_len: 48,
        body: Body::Alphanumeric,
    },
    // Atlassian API tokens: `ATATT3` and a long run of URL-safe base64 with
    // `=`, 186 characters after the prefix in Gitleaks'
    // `atlassian-api-token` rule (config/gitleaks.toml). Atlassian documents
    // no length, and other scanners anchor on the prefix alone, so the floor is
    // half of that.
    SecretPattern {
        name: "atlassian api token",
        prefix: "ATATT3",
        min_len: 100,
        body: Body::Shape(atlassian_body),
    },
    // Databricks personal access token: `dapi`, 32 hex digits and an optional
    // `-` and digit (Kingfisher's imported Betterleaks rule
    // `dapi[a-f0-9]{32}(?:-\d)?`; AWS Secrets Manager's partner documentation
    // describes it as "dapi followed by 32 hexadecimal characters",
    // https://docs.aws.amazon.com/secretsmanager/latest/userguide/mes-partner-DatabricksPAT.html).
    // `dapi` begins ordinary words, so only the hex body makes it a key.
    SecretPattern {
        name: "databricks personal access token",
        prefix: "dapi",
        min_len: 36,
        body: Body::Shape(databricks_body),
    },
    // HashiCorp Vault tokens: service (`hvs.`), batch (`hvb.`), and recovery
    // (`hvr.`) prefixes followed by at least 20 URL-safe characters.
    SecretPattern {
        name: "hashicorp vault service token",
        prefix: "hvs.",
        min_len: 24,
        body: Body::UrlSafe,
    },
    SecretPattern {
        name: "hashicorp vault batch token",
        prefix: "hvb.",
        min_len: 24,
        body: Body::UrlSafe,
    },
    SecretPattern {
        name: "hashicorp vault recovery token",
        prefix: "hvr.",
        min_len: 24,
        body: Body::UrlSafe,
    },
    // PlanetScale service tokens: `pscale_tkn_` followed by 20+ token chars.
    SecretPattern {
        name: "planetscale token",
        prefix: "pscale_tkn_",
        min_len: 31,
        body: Body::Any,
    },
    // Doppler service tokens: `dp.st.` followed by an optional environment slug
    // and token body (dots allowed in the body, e.g. `dp.st.prd.<body...>`).
    SecretPattern {
        name: "doppler token",
        prefix: "dp.st.",
        min_len: 30,
        body: Body::Any,
    },
    // Mailgun API key: `key-` followed by exactly 32 hex digits.
    SecretPattern {
        name: "mailgun api key",
        prefix: "key-",
        min_len: 36,
        body: Body::HexExact(32),
    },
    // Twilio API key SID: `SK` followed by exactly 32 hex digits.
    SecretPattern {
        name: "twilio api key",
        prefix: "SK",
        min_len: 34,
        body: Body::HexExact(32),
    },
    SecretPattern {
        name: "private key block",
        prefix: "-----BEGIN",
        min_len: 20,
        body: Body::Any,
    },
    SecretPattern {
        name: "private key block",
        prefix: "-----END",
        min_len: 18,
        body: Body::Any,
    },
];

/// Whether every byte of `body` is in standard base64's alphabet, padding
/// included.
fn base64_body(body: &str) -> bool {
    body.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// Atlassian's body: the URL-safe base64 alphabet, and `=`.
fn atlassian_body(body: &str) -> bool {
    body.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
}

/// Databricks' body: at least 32 hex digits, then optionally `-` and digits.
fn databricks_body(body: &str) -> bool {
    let hex = match body.rsplit_once('-') {
        Some((hex, suffix)) if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) => {
            hex
        }
        _ => body,
    };
    hex.len() >= 32 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Stripe's body: base64's alphabet — letters and digits for Stripe's own
/// keys, `+`, `/` and `=` for the base64 keys other vendors issue under the
/// same prefixes — so an `sk_test_fixture_loader` identifier is refused. A
/// body under 16 characters must hold a digit: a random key's does, and a
/// short camelCase name (`sk_live_dashboardView`) does not.
fn stripe_body(body: &str) -> bool {
    base64_body(body) && (body.len() >= 16 || body.bytes().any(|b| b.is_ascii_digit()))
}

/// The base64 of `bedrock.amazonaws.com`, where every presigned URL a
/// Bedrock short-term key encodes begins. It is 21 bytes, a multiple of
/// three, so the encoding of what follows starts on a fresh quantum and these
/// 28 characters open every such key unchanged.
const BEDROCK_HOST_BASE64: &str = "YmVkcm9jay5hbWF6b25hd3MuY29t";

fn bedrock_presigned_body(body: &str) -> bool {
    body.starts_with(BEDROCK_HOST_BASE64) && base64_body(body)
}

/// A Slack legacy token's body: three numeric parts, then a hex secret.
fn slack_legacy_body(body: &str) -> bool {
    let mut parts = body.splitn(4, '-');
    let numeric =
        |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    numeric(parts.next())
        && numeric(parts.next())
        && numeric(parts.next())
        && parts
            .next()
            .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A Slack legacy workspace token's body: an optional `<digit>-`, then eight
/// or more letters and digits before anything else.
fn slack_legacy_workspace_body(body: &str) -> bool {
    let rest = match body.as_bytes() {
        [d, b'-', ..] if d.is_ascii_digit() => &body[2..],
        _ => body,
    };
    rest.bytes().take_while(u8::is_ascii_alphanumeric).count() >= 8
}

/// A credential with no vendor prefix, recognised by what surrounds it.
///
/// The prefix table alone measured recall 0.500 on the hand-labelled corpus in
/// `dc-verify/tests/corpus/secrets.tsv`: every password, AWS secret key, JWT,
/// bearer token and URL with a password in it passed clean. Each detector here
/// is as narrow as the prefix rule's reason demands — a scanner that cries
/// wolf gets waved through — so each requires the *literal* value and refuses
/// a reference to one: an environment lookup, a template, a variable, a
/// placeholder.
type ContextSpanFn = fn(&str, &dyn Fn(usize) -> bool, ScanOptions) -> Vec<std::ops::Range<usize>>;

struct ContextPattern {
    name: &'static str,
    /// Bytes of a match the redaction keeps visible.
    keep: usize,
    /// Bytes of which a match holds at least one. A line with none of them is
    /// not searched.
    needs: ByteSet,
    /// Words of which a line with a match holds at least one, in either case:
    /// the lists the detector itself reads. Empty where it reads none.
    words: &'static [&'static [&'static str]],
    /// Bytes of the shortest match.
    min_len: usize,
    spans: ContextSpanFn,
}

/// A set of bytes: the ASCII ones by value, every other byte as one.
#[derive(Clone, Copy)]
struct ByteSet {
    ascii: u128,
    other: bool,
}

impl ByteSet {
    const fn of(bytes: &[u8]) -> Self {
        // Two bits of a byte choose the word, six the bit in it: every line is
        // read here, so without a branch.
        let mut seen = [0u64; 4];
        let mut at = 0;
        while at < bytes.len() {
            seen[(bytes[at] >> 6) as usize] |= 1 << (bytes[at] & 63);
            at += 1;
        }
        ByteSet {
            ascii: seen[0] as u128 | ((seen[1] as u128) << 64),
            other: seen[2] | seen[3] != 0,
        }
    }

    fn meets(self, other: ByteSet) -> bool {
        self.ascii & other.ascii != 0 || (self.other && other.other)
    }
}

/// The pairs of neighbouring bytes in a line, by the low five bits of each. Those
/// are the same for both cases of a letter, so a word whose pairs are not all
/// here is not in the line in any case. The other way round it may be missing
/// all the same.
#[derive(Clone, Copy)]
struct BytePairs([u64; 16]);

impl BytePairs {
    const NONE: Self = BytePairs([0; 16]);

    fn of(line: &str) -> Self {
        let mut pairs = Self::NONE;
        for pair in line.as_bytes().windows(2) {
            let at = Self::at(pair);
            pairs.0[at >> 6] |= 1 << (at & 63);
        }
        pairs
    }

    fn at(pair: &[u8]) -> usize {
        (usize::from(pair[0] & 31) << 5) | usize::from(pair[1] & 31)
    }

    /// Whether the line may hold `word`. False is certain.
    fn may_hold(&self, word: &str) -> bool {
        word.as_bytes().windows(2).all(|pair| {
            let at = Self::at(pair);
            (self.0[at >> 6] >> (at & 63)) & 1 == 1
        })
    }
}

/// Which of [`SECRET_PATTERNS`] a line could match, from its bytes and length
/// alone: bit `n` is row `n`.
///
/// Every literal and string-made name in a build is scanned against the whole
/// table, nearly all of them short words that hold no `-`, `_` or digit any
/// prefix starts with. A pattern left out here would have found nothing: its
/// prefix has a byte the line lacks, or its shortest token is longer than the
/// line.
struct PatternGate {
    /// By ASCII byte: the patterns whose prefix does not contain it.
    without: [u128; 128],
    /// Every byte some prefix contains.
    prefix_bytes: u128,
    /// By line length: the patterns a line that long has room for. A longer
    /// line has room for all of them.
    room: [u128; 128],
}

static PATTERN_GATE: PatternGate = PatternGate::build();

impl PatternGate {
    const fn build() -> Self {
        assert!(SECRET_PATTERNS.len() <= u128::BITS as usize);
        let mut gate = PatternGate {
            without: [u128::MAX; 128],
            prefix_bytes: 0,
            room: [0; 128],
        };
        let mut row = 0;
        while row < SECRET_PATTERNS.len() {
            let pattern = &SECRET_PATTERNS[row];
            let prefix = pattern.prefix.as_bytes();
            // The PEM rows match in either case and state no token length, so
            // only their dashes are asked for.
            let pem = prefix[0] == b'-';
            let mut at = 0;
            while at < prefix.len() {
                let byte = prefix[at];
                assert!(byte.is_ascii());
                if !pem || byte == b'-' {
                    gate.without[byte as usize] &= !(1 << row);
                    gate.prefix_bytes |= 1 << byte;
                }
                at += 1;
            }
            let shortest = if pem { prefix.len() } else { pattern.min_len };
            assert!(shortest < gate.room.len());
            let mut len = shortest;
            while len < gate.room.len() {
                gate.room[len] |= 1 << row;
                len += 1;
            }
            row += 1;
        }
        gate
    }

    fn rows(&self, line: &str, bytes: ByteSet) -> u128 {
        let mut rows = self.room[line.len().min(self.room.len() - 1)];
        let mut absent = self.prefix_bytes & !bytes.ascii;
        while rows != 0 && absent != 0 {
            rows &= self.without[absent.trailing_zeros() as usize];
            absent &= absent - 1;
        }
        rows
    }
}

impl ContextPattern {
    /// Whether `line` has the bytes and the length of a match.
    fn has_room(&self, line: &str, bytes: ByteSet) -> bool {
        self.needs.meets(bytes) && line.len() >= self.min_len
    }

    fn may_hold_a_word(&self, pairs: &BytePairs) -> bool {
        self.words.is_empty()
            || self
                .words
                .iter()
                .copied()
                .flatten()
                .any(|w| pairs.may_hold(w))
    }
}

/// Searched after [`SECRET_PATTERNS`], so a vendor-shaped value is named by its
/// vendor even where it is also assigned to a credential-named key.
const CONTEXT_PATTERNS: &[ContextPattern] = &[
    ContextPattern {
        name: "private key block",
        keep: "-----BEGIN".len(),
        needs: ByteSet::of(b"-"),
        words: &[],
        min_len: 0,
        spans: pem_partial_block_spans,
    },
    ContextPattern {
        name: "json web token",
        keep: 3,
        needs: ByteSet::of(b"."),
        words: &[],
        // `<10>.<10>.`, an unsigned one.
        min_len: 22,
        spans: jwt_spans,
    },
    ContextPattern {
        name: "discord bot token",
        keep: 0,
        needs: ByteSet::of(b"."),
        words: &[],
        // `<24>.<6>.<27>`.
        min_len: 59,
        spans: discord_bot_token_spans,
    },
    ContextPattern {
        name: "telegram bot token",
        keep: 0,
        needs: ByteSet::of(b":"),
        words: &[],
        // `<8>:<35>`.
        min_len: 44,
        spans: telegram_bot_token_spans,
    },
    ContextPattern {
        name: "http authorization credential",
        keep: 0,
        needs: ByteSet::of(b" \t"),
        words: &[AUTH_SCHEMES],
        min_len: 0,
        spans: auth_scheme_spans,
    },
    ContextPattern {
        name: "http cookie credential",
        keep: 0,
        needs: ByteSet::of(b":"),
        words: &[&["cookie"]],
        min_len: 0,
        spans: cookie_header_spans,
    },
    ContextPattern {
        name: "http auth header",
        keep: 0,
        needs: ByteSet::of(b":="),
        words: &[AUTH_HEADERS],
        min_len: 0,
        spans: auth_header_spans,
    },
    ContextPattern {
        name: "password in a url",
        keep: 0,
        needs: ByteSet::of(b":"),
        words: &[&["://"]],
        min_len: 0,
        spans: url_password_spans,
    },
    ContextPattern {
        name: "gitlab incoming email token",
        keep: 0,
        needs: ByteSet::of(b"+"),
        words: &[&["incoming+"]],
        min_len: 0,
        spans: gitlab_incoming_email_spans,
    },
    ContextPattern {
        name: "password on a command line",
        keep: 0,
        // A second word, which any Unicode white space can start.
        needs: ByteSet::of(b" \t\n\x0b\x0c\r\x80"),
        words: &[
            CLI_ATTACHED,
            CLI_CLIENTS,
            CLI_LONG_FLAGS,
            &[CLI_DOCKER, NETRC_PASSWORD],
        ],
        min_len: 0,
        spans: cli_password_spans,
    },
    ContextPattern {
        name: "http authorization header",
        keep: 0,
        needs: ByteSet::of(b":="),
        words: &[],
        min_len: 0,
        spans: strict_authorization_header_spans,
    },
    ContextPattern {
        name: "http cookie header",
        keep: 0,
        needs: ByteSet::of(b":"),
        words: &[],
        min_len: 0,
        spans: strict_cookie_header_spans,
    },
    ContextPattern {
        name: "credential assigned to a named key",
        keep: 0,
        needs: ByteSet::of(b":="),
        words: &[CREDENTIAL_WORDS, CREDENTIAL_ENDINGS, &[CREDENTIAL_KEY]],
        min_len: 0,
        spans: assignment_spans,
    },
];

/// The whole value of an `Authorization` header, under
/// [`RedactionMode::StrictEgress`] only. [`auth_scheme_spans`] wants a known
/// scheme and a token-shaped value; this takes an opaque or custom-scheme one.
fn strict_authorization_header_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    if options.is_strict() {
        contextual::strict_authorization_header_spans(line)
    } else {
        Vec::new()
    }
}

/// The whole value of a `Cookie` or `Set-Cookie` header, under
/// [`RedactionMode::StrictEgress`] only. [`cookie_header_spans`] wants a
/// token-shaped pair; this takes a short or unusual one.
fn strict_cookie_header_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    if options.is_strict() {
        contextual::strict_cookie_header_spans(line)
    } else {
        Vec::new()
    }
}

/// Shortest literal password or secret the context detectors report. Below it
/// sit fixtures (`"test"`), flags and enum values.
const MIN_LITERAL_LEN: usize = 8;

/// One quoted literal on `line`.
struct Lit {
    /// First byte of the literal, including a string prefix.
    start: usize,
    /// The opening quote. A triple quote still records its first byte.
    quote_at: usize,
    /// First byte of the raw interior.
    content: usize,
    /// The closing quote, or `line.len()` when the literal never closes.
    content_end: usize,
    /// One past the closing delimiter, or `line.len()` when it never closes.
    end: usize,
    /// Closed, and not a format string, a verbatim string, or an identifier
    /// glued to the quote. Only joinable literals are concatenated.
    joinable: bool,
    /// A plain quote that never closed. The scan treats the quote as an
    /// ordinary character and goes on at the next one, so an apostrophe in a
    /// comment does not swallow the well-formed literals after it.
    resync: bool,
}

fn is_prefix_letter(b: u8) -> bool {
    matches!(
        b,
        b'r' | b'R' | b'u' | b'U' | b'b' | b'B' | b'f' | b'F' | b'c' | b'C'
    )
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// A hashed Rust raw string: `r#"..."#`, `br#"..."#`, `cr#"..."#`, or
/// `bcr#"..."#`, with the prefix in any ASCII case and one or more hashes.
/// The hashes are part of the delimiter, so quotes inside it are not string
/// boundaries and the span is not joinable. The same prefixes with no hash
/// (`r"..."`, `br"..."`, `cr"..."`) stay ordinary prefixed literals and stay
/// joinable. An identifier glued on the front (`xr#"..."#`) is not a raw
/// string. An unclosed or mismatched closer runs to the end of the line and
/// is not joinable.
fn try_raw_hash(line: &str, i: usize) -> Option<Lit> {
    let b = line.as_bytes();
    if i >= b.len() || !matches!(b[i].to_ascii_lowercase(), b'b' | b'c' | b'r') {
        return None;
    }
    // Longest first, so `bcr` is not read as `br` plus a stray `c`.
    const PREFIXES: [&[u8]; 4] = [b"bcr", b"br", b"cr", b"r"];
    let prefix_len = PREFIXES.into_iter().find_map(|prefix| {
        let end = i.checked_add(prefix.len())?;
        let got = b.get(i..end)?;
        got.iter()
            .zip(prefix)
            .all(|(got, want)| got.eq_ignore_ascii_case(want))
            .then_some(prefix.len())
    })?;
    // `foo_r#"..."#` and `xr#"..."#` are identifiers, not raw strings.
    if i > 0 && is_ident_byte(b[i - 1]) {
        return None;
    }
    let mut hash_end = i + prefix_len;
    if hash_end >= b.len() || b[hash_end] != b'#' {
        return None;
    }
    while hash_end < b.len() && b[hash_end] == b'#' {
        hash_end += 1;
    }
    let hashes = hash_end - (i + prefix_len);
    if hash_end >= b.len() || b[hash_end] != b'"' {
        return None;
    }
    let quote_at = hash_end;
    let content = quote_at + 1;
    let mut k = content;
    while k < b.len() {
        if b[k] == b'"'
            && let Some(end) = k.checked_add(1 + hashes)
            && end <= b.len()
            && b[k + 1..end].iter().all(|c| *c == b'#')
        {
            return Some(Lit {
                start: i,
                quote_at,
                content,
                content_end: k,
                end,
                joinable: false,
                resync: false,
            });
        }
        k += 1;
    }
    Some(Lit {
        start: i,
        quote_at,
        content,
        content_end: line.len(),
        end: line.len(),
        joinable: false,
        resync: false,
    })
}

/// The literal at `i`: a hashed Rust raw string, or an ordinary quote.
fn at_literal(line: &str, i: usize, dead: &Dead) -> Option<Lit> {
    try_raw_hash(line, i).or_else(|| try_literal(line, i, dead))
}

/// The ordinary literal that starts at `i`, if one does.
///
/// An unclosed quote is a literal through the end of the line and is not
/// joinable, so a `+` inside it stays text: the bytes are copied unchanged
/// and a secret written there is still scanned. Format strings (`f`, `fr`,
/// `rf`) and C# verbatim `@"..."` are recognised so they are not joined, and
/// then skipped the same way. Backticks and macro calls are not literals.
/// Hashed Rust raw strings are handled by [`try_raw_hash`] before this runs.
fn try_literal(line: &str, i: usize, dead: &Dead) -> Option<Lit> {
    let b = line.as_bytes();
    if i >= b.len() {
        return None;
    }
    let prev_ident = i > 0 && is_ident_byte(b[i - 1]);
    let (quote_at, format_prefix) = if b[i] == b'"' || b[i] == b'\'' {
        (i, false)
    } else if prev_ident || !is_prefix_letter(b[i]) {
        return None;
    } else {
        let mut j = i;
        while j < b.len() && j - i < 2 && is_prefix_letter(b[j]) {
            j += 1;
        }
        if j < b.len() && is_prefix_letter(b[j]) {
            return None;
        }
        if j >= b.len() || (b[j] != b'"' && b[j] != b'\'') {
            return None;
        }
        let format = b[i..j].contains(&b'f') || b[i..j].contains(&b'F');
        (j, format)
    };
    let quote = b[quote_at];
    let verbatim = quote == b'"' && quote_at > 0 && b[quote_at - 1] == b'@';
    let glued = quote_at == i && prev_ident;
    let triple = quote_at + 2 < b.len() && b[quote_at + 1] == quote && b[quote_at + 2] == quote;
    let single = usize::from(quote == b'\'');
    let kind = if triple {
        2 + single
    } else if verbatim {
        4
    } else {
        single
    };
    let closer = if dead.0[kind].get() {
        None
    } else if triple {
        close_triple(b, quote_at, quote)
    } else if verbatim {
        close_verbatim(b, quote_at)
    } else {
        close_quoted(line, quote_at, quote)
    };
    // A scan of this kind that ran off the end means no later opener of the
    // same kind closes either (an escaped quote is skipped the same way from
    // wherever it is reached), so the answer is remembered rather than found
    // again at every later opener: that is what keeps `"\"\"\"…` linear.
    if closer.is_none() {
        dead.0[kind].set(true);
    }
    let unclosed_open = if triple { quote_at + 3 } else { quote_at + 1 };
    let (content, content_end, end) = closer.unwrap_or((unclosed_open, line.len(), line.len()));
    let closed = content_end < line.len();
    // `"$URL"` and `"Bearer ${TOKEN}"` are references written as literals.
    // Joining one onto the string beside it pulls the reference into a value
    // the scanners already found, and the redaction of that line changes.
    let reference = closed && interior_is_reference(line, content, content_end);
    Some(Lit {
        start: i,
        quote_at,
        content,
        content_end,
        end,
        joinable: closed && !format_prefix && !verbatim && !glued && !reference,
        resync: !closed,
    })
}

/// A quoted interior that names a value rather than being one: a shell
/// `$var` (or `\$var`, as it is written inside an eval or a heredoc), a
/// template, or a printf format with a conversion in it (`'KEY=%s\n'`). A `$`
/// later in a password is still a character.
fn interior_is_reference(line: &str, content: usize, content_end: usize) -> bool {
    let v = &line[content..content_end];
    v.starts_with('$')
        || v.starts_with("\\$")
        || ["${", "$(", "{{", "%("].iter().any(|t| v.contains(t))
        || has_printf_conversion(v)
}

/// Whether `v` holds a printf conversion: `%`, optional flags, width and
/// precision, then a conversion letter (`%s`, `%q`, `%v`, `%-8.3f`). `%%` is
/// a literal percent sign and is not one.
fn has_printf_conversion(v: &str) -> bool {
    let b = v.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            i += 1;
            continue;
        }
        if b.get(i + 1) == Some(&b'%') {
            i += 2;
            continue;
        }
        let mut j = i + 1;
        while j < b.len() && matches!(b[j], b'-' | b'+' | b'#' | b' ' | b'0'..=b'9' | b'.' | b'*') {
            j += 1;
        }
        if j < b.len() && b"sdqvxXfFeEgGcTtpbouUi".contains(&b[j]) {
            return true;
        }
        i = j.max(i + 1);
    }
    false
}

/// `(content_end, end)` of a single-quoted literal, honouring backslash escapes.
fn close_quoted(line: &str, quote_at: usize, quote: u8) -> Option<(usize, usize, usize)> {
    let b = line.as_bytes();
    let mut i = quote_at + 1;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 1;
            if i >= b.len() {
                break;
            }
            i += line[i..].chars().next()?.len_utf8();
            continue;
        }
        if b[i] == quote {
            return Some((quote_at + 1, i, i + 1));
        }
        i += line[i..].chars().next()?.len_utf8();
    }
    None
}

fn close_triple(b: &[u8], quote_at: usize, quote: u8) -> Option<(usize, usize, usize)> {
    let mut i = quote_at + 3;
    while i + 2 < b.len() {
        if b[i] == quote && b[i + 1] == quote && b[i + 2] == quote {
            return Some((quote_at + 3, i, i + 3));
        }
        i += 1;
    }
    None
}

fn close_verbatim(b: &[u8], quote_at: usize) -> Option<(usize, usize, usize)> {
    let mut i = quote_at + 1;
    while i < b.len() {
        if b[i] == b'"' {
            if i + 1 < b.len() && b[i + 1] == b'"' {
                i += 2;
                continue;
            }
            return Some((quote_at + 1, i, i + 1));
        }
        i += 1;
    }
    None
}

fn skip_hspace(b: &[u8], mut j: usize) -> usize {
    while j < b.len() && matches!(b[j], b' ' | b'\t' | 0x0c) {
        j += 1;
    }
    j
}

/// The next joinable literal after `i` when only whitespace, or whitespace
/// around one `+`, separates them.
fn join_sep(line: &str, i: usize, dead: &Dead) -> Option<Lit> {
    let b = line.as_bytes();
    let j = skip_hspace(b, i);
    if let Some(lit) = at_literal(line, j, dead)
        && lit.joinable
    {
        return Some(lit);
    }
    if j < b.len() && b[j] == b'+' && !matches!(b.get(j + 1).copied(), Some(b'+' | b'=')) {
        let k = skip_hspace(b, j + 1);
        if let Some(lit) = at_literal(line, k, dead)
            && lit.joinable
        {
            return Some(lit);
        }
    }
    None
}

/// Quote kinds whose closer was looked for and not found, one flag each: plain
/// `"`, plain `'`, triple `"`, triple `'`, and C# verbatim. See `try_literal`.
#[derive(Default)]
struct Dead([std::cell::Cell<bool>; 5]);

/// Appends `range` of `line` to `out`.
fn push_slice(out: &mut String, line: &str, range: std::ops::Range<usize>) {
    out.push_str(&line[range]);
}

/// Whether `line` holds a run of two or more joinable literals. Stops at the
/// second literal of the first run, so a line with no join costs one pass and
/// a line with one costs the distance to it.
fn has_quoted_join(line: &str, dead: &Dead) -> bool {
    let mut i = 0;
    while i < line.len() {
        match at_literal(line, i, dead) {
            Some(first) if !first.resync => {
                if first.joinable && join_sep(line, first.end, dead).is_some() {
                    return true;
                }
                i = first.end;
            }
            _ => i += line[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    false
}

/// Maximum iterative decoding passes applied by [`build_shadow_view`].
/// Capping at two passes handles single-layer encodings (`%XX`, `\uXXXX`) and
/// composed encodings (`\u00252D` -> `%2D` -> `-`, `%252D` -> `%2D` -> `-`)
/// while preventing quadratic or exponential work on adversarial `%25` chains.
const MAX_DECODE_PASSES: usize = 2;

/// One contiguous slice of a [`ShadowStep`]'s output and where it came from
/// in the step's input.
///
/// - When `identity` is true, `dst[dst_start..dst_end]` is a byte-for-byte
///   copy of `src[src_start..src_end]` (`dst_end - dst_start == src_end - src_start`).
/// - When `identity` is false, `dst[dst_start..dst_end]` is an atomic decoded
///   unit (such as `%2D` -> `-` or `\u005f` -> `_`) whose bytes all map back to
///   the full original span `src_start..src_end`.
/// - When `is_piece` is true, this segment opens a joined quoted-literal piece.
///
/// A line of tiny joined literals keeps one of these per literal, so the two
/// flags share a word with `src_end` instead of padding the struct by another.
struct ShadowSegment {
    dst_start: usize,
    src_start: usize,
    /// `src_end << 2 | identity << 1 | is_piece`. An offset into a `str` is at
    /// most `isize::MAX`; the constructor checks the one bit that leaves over.
    src_end_and_flags: usize,
}

impl ShadowSegment {
    const IS_PIECE: usize = 1;
    const IDENTITY: usize = 2;
    const FLAGS: usize = Self::IS_PIECE | Self::IDENTITY;

    fn new(dst_start: usize, src: std::ops::Range<usize>, identity: bool, is_piece: bool) -> Self {
        assert!(src.end <= usize::MAX >> 2, "line too long to map");
        Self {
            dst_start,
            src_start: src.start,
            src_end_and_flags: (src.end << 2)
                | (usize::from(identity) * Self::IDENTITY)
                | (usize::from(is_piece) * Self::IS_PIECE),
        }
    }

    fn src_end(&self) -> usize {
        self.src_end_and_flags >> 2
    }

    fn set_src_end(&mut self, src_end: usize) {
        assert!(src_end <= usize::MAX >> 2, "line too long to map");
        self.src_end_and_flags = (src_end << 2) | (self.src_end_and_flags & Self::FLAGS);
    }

    fn identity(&self) -> bool {
        self.src_end_and_flags & Self::IDENTITY != 0
    }

    fn is_piece(&self) -> bool {
        self.src_end_and_flags & Self::IS_PIECE != 0
    }
}

/// A single linear transformation step from `src` to `dst` with exact `O(log S)`
/// backward and forward offset mapping.
struct ShadowStep {
    segments: Vec<ShadowSegment>,
    src_len: usize,
    dst_len: usize,
}

impl ShadowStep {
    fn seg_dst_end(&self, idx: usize) -> usize {
        self.segments
            .get(idx + 1)
            .map_or(self.dst_len, |s| s.dst_start)
    }

    /// Maps a single byte offset `p` in `dst` to its source range in `src`.
    fn map_byte(&self, p: usize) -> Option<std::ops::Range<usize>> {
        if p >= self.dst_len {
            return None;
        }
        let idx = self
            .segments
            .partition_point(|s| s.dst_start <= p)
            .checked_sub(1)?;
        let seg = &self.segments[idx];
        if seg.identity() {
            let orig = seg.src_start + (p - seg.dst_start);
            if orig < self.src_len {
                Some(orig..orig + 1)
            } else {
                None
            }
        } else {
            Some(seg.src_start..seg.src_end())
        }
    }

    /// Maps a non-empty range `span` in `dst` back to the enclosing range in `src`.
    fn map_range(&self, span: &std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
        if span.start >= span.end || span.end > self.dst_len {
            return None;
        }
        let lo = self.map_byte(span.start)?.start;
        let hi = self.map_byte(span.end - 1)?.end;
        (lo <= hi && hi <= self.src_len).then_some(lo..hi)
    }

    /// Maps a source range `a..b` forward to the corresponding range in `dst`.
    fn forward_range(&self, range: &std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
        if range.start > range.end || range.end > self.src_len {
            return None;
        }
        let first_idx = self
            .segments
            .partition_point(|s| s.src_end() <= range.start);
        if first_idx >= self.segments.len() {
            return Some(self.dst_len..self.dst_len);
        }
        let first = &self.segments[first_idx];
        let dst_lo = if range.start <= first.src_start {
            first.dst_start
        } else if first.identity() {
            first.dst_start + (range.start - first.src_start)
        } else {
            first.dst_start
        };
        let last_idx = self
            .segments
            .partition_point(|s| s.src_start < range.end)
            .checked_sub(1)?;
        let last = &self.segments[last_idx];
        let last_dst_end = self.seg_dst_end(last_idx);
        let dst_hi = if range.end >= last.src_end() {
            last_dst_end
        } else if last.identity() {
            last.dst_start + (range.end - last.src_start)
        } else {
            last_dst_end
        };
        Some(dst_lo.min(self.dst_len)..dst_hi.min(self.dst_len))
    }

    /// The piece segment index holding `dst` byte `p` in a join step, if any.
    fn piece_at(&self, p: usize) -> Option<usize> {
        let idx = self
            .segments
            .partition_point(|s| s.dst_start <= p)
            .checked_sub(1)?;
        if !self.segments[idx].is_piece() {
            return None;
        }
        let end = self.seg_dst_end(idx);
        (p < end).then_some(idx)
    }

    /// Whether `span` starts in one joined piece and ends in a later one.
    fn crosses_pieces(&self, span: &std::ops::Range<usize>) -> bool {
        if span.start >= span.end {
            return false;
        }
        match (self.piece_at(span.start), self.piece_at(span.end - 1)) {
            (Some(first), Some(last)) => last > first,
            _ => false,
        }
    }

    /// Whether `span` lies wholly inside a single joined piece.
    fn in_single_piece(&self, span: &std::ops::Range<usize>) -> bool {
        if span.start >= span.end {
            return false;
        }
        match (self.piece_at(span.start), self.piece_at(span.end - 1)) {
            (Some(first), Some(last)) => first == last,
            _ => false,
        }
    }

    /// Whether a joined piece opens at `dst` position `p`.
    fn is_piece_start(&self, p: usize) -> bool {
        let mut k = self.segments.partition_point(|s| s.dst_start < p);
        while let Some(seg) = self.segments.get(k)
            && seg.dst_start == p
        {
            if seg.is_piece() {
                return true;
            }
            k += 1;
        }
        false
    }

    /// Whether any non-identity (decoded) segment in this step overlaps `range`.
    fn overlaps_decoded(&self, range: &std::ops::Range<usize>) -> bool {
        if range.start >= range.end || self.segments.is_empty() {
            return false;
        }
        let start_idx = self
            .segments
            .partition_point(|s| s.dst_start <= range.start)
            .saturating_sub(1);
        for idx in start_idx..self.segments.len() {
            let seg = &self.segments[idx];
            if seg.dst_start >= range.end {
                break;
            }
            let seg_end = self.seg_dst_end(idx);
            if !seg.identity() && seg_end > range.start {
                return true;
            }
        }
        false
    }
}

/// A transformed shadow copy of a line — composing same-line quoted literal
/// joining and up to [`MAX_DECODE_PASSES`] bounded passes of URL percent
/// decoding (`%XX`) and JSON Unicode unescaping (`\uXXXX`) — together with
/// exact byte-offset maps back to the original line.
struct ShadowView {
    shadow: String,
    steps: Vec<ShadowStep>,
    has_join: bool,
    has_decoding: bool,
}

impl ShadowView {
    /// Maps a span in `self.shadow` back through every transform step to the
    /// enclosing byte range in the original line.
    fn orig_range(&self, span: &std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
        let mut cur = span.clone();
        for step in self.steps.iter().rev() {
            cur = step.map_range(&cur)?;
        }
        Some(cur)
    }

    /// Maps `span` in `self.shadow` backward through any decode steps to the
    /// coordinate space of step 0 (the join step).
    fn range_at_join_step(&self, span: &std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
        if !self.has_join {
            return None;
        }
        let mut cur = span.clone();
        for step in self.steps[1..].iter().rev() {
            cur = step.map_range(&cur)?;
        }
        Some(cur)
    }

    /// Whether `span` crosses joined quoted-literal pieces.
    fn crosses(&self, span: &std::ops::Range<usize>) -> bool {
        self.range_at_join_step(span)
            .is_some_and(|mapped| self.steps[0].crosses_pieces(&mapped))
    }

    /// Whether `span` is wholly contained within a single joined piece.
    fn in_single_piece(&self, span: &std::ops::Range<usize>) -> bool {
        self.range_at_join_step(span)
            .is_some_and(|mapped| self.steps[0].in_single_piece(&mapped))
    }

    /// Whether a joined piece opens at shadow position `p`.
    fn is_piece_start(&self, p: usize) -> bool {
        if !self.has_join {
            return false;
        }
        let mut pos = p;
        for step in self.steps[1..].iter().rev() {
            let Some(mapped) = step.map_byte(pos) else {
                return false;
            };
            pos = mapped.start;
        }
        self.steps[0].is_piece_start(pos)
    }

    /// Whether `span` (or the 2 bytes immediately preceding it, which may have
    /// decoded a boundary/operator like `%20`, `%3D`, or `\u0022`) was touched
    /// by a decode step.
    fn touched_by_decode(&self, span: &std::ops::Range<usize>) -> bool {
        if !self.has_decoding {
            return false;
        }
        let decode_start = usize::from(self.has_join);
        let mut cur = span.start.saturating_sub(2)..span.end;
        for step in self.steps[decode_start..].iter().rev() {
            if step.overlaps_decoded(&cur) {
                return true;
            }
            let Some(mapped) = step.map_range(&cur) else {
                return true;
            };
            cur = mapped;
        }
        false
    }

    /// Whether a detection at `span` in `self.shadow` should be accepted.
    ///
    /// When only quoted-literal joining ran (`!has_decoding`), a match counts
    /// only when it crosses pieces, preserving byte-identical behaviour with
    /// the raw scan. When decoding also ran, any match outside a single
    /// unmodified joined piece (or touched by decoding) is accepted.
    fn accepts(&self, span: &std::ops::Range<usize>) -> bool {
        if !self.has_decoding {
            return self.crosses(span);
        }
        self.crosses(span) || !self.in_single_piece(span) || self.touched_by_decode(span)
    }

    /// The shadow text corresponding to original line bytes `a..b`, used to
    /// render a clean prefix-preserving redaction marker.
    fn shadow_text(&self, a: usize, b: usize) -> &str {
        let mut cur = a..b;
        for step in &self.steps {
            let Some(next) = step.forward_range(&cur) else {
                return "";
            };
            cur = next;
        }
        let mut lo = cur.start.min(self.shadow.len());
        while lo > 0 && !self.shadow.is_char_boundary(lo) {
            lo -= 1;
        }
        let mut hi = cur.end.min(self.shadow.len());
        while hi < self.shadow.len() && !self.shadow.is_char_boundary(hi) {
            hi += 1;
        }
        if lo <= hi { &self.shadow[lo..hi] } else { "" }
    }
}

fn push_identity_segment(
    segments: &mut Vec<ShadowSegment>,
    dst_start: usize,
    src_start: usize,
    src_end: usize,
    is_piece: bool,
) {
    if src_start >= src_end {
        if is_piece {
            segments.push(ShadowSegment::new(
                dst_start,
                src_start..src_end,
                true,
                true,
            ));
        }
        return;
    }
    if !is_piece
        && let Some(last) = segments.last_mut()
        && last.identity()
        && !last.is_piece()
        && last.src_end() == src_start
        && last.dst_start + (last.src_end() - last.src_start) == dst_start
    {
        last.set_src_end(src_end);
        return;
    }
    segments.push(ShadowSegment::new(
        dst_start,
        src_start..src_end,
        true,
        is_piece,
    ));
}

/// Same-line quoted literal joining as a [`ShadowStep`].
///
/// `None` when there is no joinable run, so plain lines allocate nothing.
fn join_quoted_literals_step(line: &str) -> Option<(String, ShadowStep)> {
    let b = line.as_bytes();
    // Two literals that both close.
    let quotes = b.iter().filter(|c| matches!(c, b'"' | b'\'')).count();
    if quotes < 4 {
        return None;
    }
    let dead = Dead::default();
    if !has_quoted_join(line, &dead) {
        return None;
    }
    let mut shadow = String::with_capacity(line.len());
    // One segment per literal and one per run, of two literals or more, after
    // the text before the first. Room for them all: a list that grows is copied
    // each time, and the copies it leaves behind can stay resident.
    let mut segments = Vec::with_capacity(1 + quotes - quotes / 4);
    let mut i = 0;
    while i < line.len() {
        match at_literal(line, i, &dead) {
            Some(first) if !first.resync => {
                let second = if first.joinable {
                    join_sep(line, first.end, &dead)
                } else {
                    None
                };
                let Some(second) = second else {
                    let dst_start = shadow.len();
                    push_slice(&mut shadow, line, first.start..first.end);
                    push_identity_segment(&mut segments, dst_start, first.start, first.end, false);
                    i = first.end;
                    continue;
                };
                let dst_open = shadow.len();
                push_slice(&mut shadow, line, first.start..first.quote_at + 1);
                push_identity_segment(
                    &mut segments,
                    dst_open,
                    first.start,
                    first.quote_at + 1,
                    false,
                );
                let mut lit = first;
                let mut next = Some(second);
                loop {
                    let dst_piece = shadow.len();
                    push_slice(&mut shadow, line, lit.content..lit.content_end);
                    push_identity_segment(
                        &mut segments,
                        dst_piece,
                        lit.content,
                        lit.content_end,
                        true,
                    );
                    let Some(n) = next.take() else { break };
                    lit = n;
                    next = join_sep(line, lit.end, &dead);
                }
                let dst_close = shadow.len();
                push_slice(&mut shadow, line, lit.content_end..lit.content_end + 1);
                push_identity_segment(
                    &mut segments,
                    dst_close,
                    lit.content_end,
                    lit.content_end + 1,
                    false,
                );
                i = lit.end;
            }
            _ => {
                let n = line[i..].chars().next().map_or(1, char::len_utf8);
                let dst_start = shadow.len();
                push_slice(&mut shadow, line, i..i + n);
                push_identity_segment(&mut segments, dst_start, i, i + n, false);
                i += n;
            }
        }
    }
    let dst_len = shadow.len();
    Some((
        shadow,
        ShadowStep {
            segments,
            src_len: line.len(),
            dst_len,
        },
    ))
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[inline]
fn parse_hex_u8(hi: u8, lo: u8) -> Option<u8> {
    Some((hex_val(hi)? << 4) | hex_val(lo)?)
}

#[inline]
fn parse_hex_u16(b: &[u8]) -> Option<u16> {
    if b.len() < 4 {
        return None;
    }
    Some(
        ((hex_val(b[0])? as u16) << 12)
            | ((hex_val(b[1])? as u16) << 8)
            | ((hex_val(b[2])? as u16) << 4)
            | (hex_val(b[3])? as u16),
    )
}

/// Attempts to decode a `%XX` (or valid multi-byte UTF-8 `%XX...`) sequence at
/// `bytes[i]`, returning `(decoded_char, consumed_src_bytes)`.
fn decode_percent_at(bytes: &[u8], i: usize) -> Option<(char, usize)> {
    if i + 2 >= bytes.len() || bytes[i] != b'%' {
        return None;
    }
    let b0 = parse_hex_u8(bytes[i + 1], bytes[i + 2])?;
    if b0 < 0x80 {
        return Some((b0 as char, 3));
    }
    let expected = if b0 & 0xE0 == 0xC0 {
        2
    } else if b0 & 0xF0 == 0xE0 {
        3
    } else if b0 & 0xF8 == 0xF0 {
        4
    } else {
        return None;
    };
    if i + expected * 3 > bytes.len() {
        return None;
    }
    let mut buf = [0u8; 4];
    buf[0] = b0;
    for (k, slot) in buf.iter_mut().enumerate().take(expected).skip(1) {
        let off = i + k * 3;
        if bytes[off] != b'%' {
            return None;
        }
        *slot = parse_hex_u8(bytes[off + 1], bytes[off + 2])?;
    }
    let s = std::str::from_utf8(&buf[..expected]).ok()?;
    let ch = s.chars().next()?;
    (ch.len_utf8() == expected).then_some((ch, expected * 3))
}

/// Attempts to decode a JSON `\uXXXX` escape (including UTF-16 surrogate pairs)
/// at `bytes[i]`, returning `(decoded_char, consumed_src_bytes)`.
fn decode_json_unicode_at(bytes: &[u8], i: usize) -> Option<(char, usize)> {
    if i + 5 >= bytes.len() || bytes[i] != b'\\' || bytes[i + 1] != b'u' {
        return None;
    }
    let code = parse_hex_u16(&bytes[i + 2..i + 6])?;
    if (0xD800..=0xDBFF).contains(&code) {
        if i + 11 < bytes.len() && bytes[i + 6] == b'\\' && bytes[i + 7] == b'u' {
            let low = parse_hex_u16(&bytes[i + 8..i + 12])?;
            if (0xDC00..=0xDFFF).contains(&low) {
                let scalar = 0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                return char::from_u32(scalar).map(|ch| (ch, 12));
            }
        }
        return None;
    }
    char::from_u32(code as u32).map(|ch| (ch, 6))
}

/// Fast check before allocating: does `src` contain at least one decodable
/// `%XX` or `\uXXXX` sequence?
fn has_decodable_escape(src: &str) -> bool {
    let bytes = src.as_bytes();
    if !bytes.contains(&b'%') && !bytes.contains(&b'\\') {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && decode_percent_at(bytes, i).is_some() {
            return true;
        }
        if bytes[i] == b'\\' && decode_json_unicode_at(bytes, i).is_some() {
            return true;
        }
        i += 1;
    }
    false
}

/// Single linear pass decoding `%XX` and `\uXXXX` escapes with exact offset
/// mapping. Returns `None` when `src` contains no decodable escape.
fn decode_escapes_step(src: &str) -> Option<(String, ShadowStep)> {
    if !has_decodable_escape(src) {
        return None;
    }
    let bytes = src.as_bytes();
    let mut dst = String::with_capacity(src.len());
    let mut segments = Vec::new();
    let mut i = 0;
    let mut plain_start = 0;
    while i < bytes.len() {
        let decoded = if bytes[i] == b'%' {
            decode_percent_at(bytes, i)
        } else if bytes[i] == b'\\' {
            decode_json_unicode_at(bytes, i)
        } else {
            None
        };
        if let Some((ch, consumed)) = decoded {
            if plain_start < i {
                let dst_start = dst.len();
                dst.push_str(&src[plain_start..i]);
                push_identity_segment(&mut segments, dst_start, plain_start, i, false);
            }
            let dst_start = dst.len();
            dst.push(ch);
            segments.push(ShadowSegment::new(dst_start, i..i + consumed, false, false));
            i += consumed;
            plain_start = i;
        } else {
            i += src[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    if plain_start < src.len() {
        let dst_start = dst.len();
        dst.push_str(&src[plain_start..]);
        push_identity_segment(&mut segments, dst_start, plain_start, src.len(), false);
    }
    let dst_len = dst.len();
    Some((
        dst,
        ShadowStep {
            segments,
            src_len: src.len(),
            dst_len,
        },
    ))
}

/// Builds the unified [`ShadowView`] for `line` by composing optional same-line
/// quoted literal joining and up to [`MAX_DECODE_PASSES`] bounded passes of
/// URL percent-decoding and JSON Unicode unescaping.
///
/// Returns `None` when no transform applies, so plain lines allocate nothing
/// and incur only fast byte checks.
fn build_shadow_view(line: &str) -> Option<ShadowView> {
    let mut steps = Vec::new();
    let mut current: Option<String> = None;
    let mut has_join = false;
    let mut has_decoding = false;

    if let Some((joined, step)) = join_quoted_literals_step(line) {
        steps.push(step);
        current = Some(joined);
        has_join = true;
    }

    for _ in 0..MAX_DECODE_PASSES {
        let src = current.as_deref().unwrap_or(line);
        let Some((decoded, step)) = decode_escapes_step(src) else {
            break;
        };
        steps.push(step);
        current = Some(decoded);
        has_decoding = true;
    }

    current.map(|shadow| ShadowView {
        shadow,
        steps,
        has_join,
        has_decoding,
    })
}

/// Every credential on `line`, from both tables, as (name, span, bytes kept).
///
/// Spans refer to `line` as passed. A joined shadow is a different line; only
/// a span that crosses its pieces is mapped back onto the original.
fn detections(
    line: &str,
    options: ScanOptions,
) -> impl Iterator<Item = (&'static str, std::ops::Range<usize>, usize)> + '_ {
    detections_at(line, &|_| false, options)
}

/// [`detections`] where `boundary(p)` also says that a token may start at byte
/// `p`: the start of a joined piece, which is the quote that opens a literal.
fn detections_at<'a>(
    line: &'a str,
    boundary: &'a dyn Fn(usize) -> bool,
    options: ScanOptions,
) -> impl Iterator<Item = (&'static str, std::ops::Range<usize>, usize)> + 'a {
    let bytes = ByteSet::of(line.as_bytes());
    let rows = PATTERN_GATE.rows(line, bytes);
    // A short plain word, as most texts are, asks no row for its words.
    let asked = rows != 0
        || CONTEXT_PATTERNS
            .iter()
            .any(|p| !p.words.is_empty() && p.has_room(line, bytes));
    let pairs = if asked {
        BytePairs::of(line)
    } else {
        BytePairs::NONE
    };
    let possible = (0..SECRET_PATTERNS.len())
        .filter(move |row| (rows >> row) & 1 == 1)
        .map(|row| &SECRET_PATTERNS[row])
        .filter(move |p| pairs.may_hold(p.prefix));
    let prefixed = possible.flat_map(move |p| {
        p.spans(line, boundary)
            .map(move |s| (p.name, s, p.prefix.len()))
    });
    let contextual = CONTEXT_PATTERNS
        .iter()
        .filter(move |p| p.has_room(line, bytes) && p.may_hold_a_word(&pairs));
    let contextual = contextual.flat_map(move |p| {
        (p.spans)(line, boundary, options)
            .into_iter()
            .map(move |s| (p.name, s, p.keep))
    });
    prefixed.chain(contextual)
}

/// Maximum trailing base64url header window inspected first in
/// [`find_jwt_header_start`]. Most JOSE headers are small JSON objects;
/// scanning the trailing window first finds normal-sized headers glued after
/// long prefixes before falling back to oversized-header inspection.
const MAX_JWT_HEADER_LEN: usize = 4096;

/// Maximum total base64url bytes decoded while inspecting oversized JOSE
/// header prefixes (`seg[..scan_from]`) in [`find_jwt_header_start`]. Bounding
/// decode work keeps adversarial segments strictly linear; exceeding the
/// budget after `jwt_tail` or `jwe_tail` matched fails closed.
const MAX_JWT_HEADER_DECODE_BUDGET: usize = 64 * 1024;

/// A JWT (RFC 7519, 3 base64url segments) or JWE (RFC 7516, 5 base64url
/// segments). The first segment is a base64url-encoded JSON object (`ey…` or
/// `ew…`); a JWT's second segment is also a JSON object, and a signed or
/// encrypted token is a bearer credential until it expires.
///
/// Each run of base64url characters, dots, and valid trailing `=` padding (1 or
/// 2 bytes before `.` or a non-base64url byte) is split on `.` once in linear
/// time and scanned across adjacent 5-segment JWE and 3-segment JWT windows.
fn jwt_spans(
    line: &str,
    boundary: &dyn Fn(usize) -> bool,
    _options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if !is_jwt_run_byte(bytes[at]) {
            at += 1;
            continue;
        }
        let end = jwt_run_end(bytes, at);
        jwt_in_run(line, at, end, boundary, &mut spans);
        at = end;
    }
    spans
}

/// Structural detector for Discord bot tokens (`<p1>.<p2>.<p3>`):
/// - `p1`: 24..=28 URL-safe base64 chars starting with `M`, `N`, or `O`
///   (base64 of a Discord snowflake ID)
/// - `p2`: 6 URL-safe base64 chars (timestamp)
/// - `p3`: 27..=38 URL-safe base64 chars (HMAC)
/// - At least one ASCII digit across the token to reject dotted CamelCase
///   identifiers.
fn discord_bot_token_spans(
    line: &str,
    boundary: &dyn Fn(usize) -> bool,
    _options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if !(is_jwt_b64url_byte(bytes[at]) || bytes[at] == b'.') {
            at += 1;
            continue;
        }
        let mut end = at;
        while end < bytes.len() && (is_jwt_b64url_byte(bytes[end]) || bytes[end] == b'.') {
            end += 1;
        }
        let trimmed_end = at + line[at..end].trim_end_matches('.').len();
        if trimmed_end > at && (starts_a_token(line, at) || boundary(at)) {
            let run = &line[at..trimmed_end];
            let mut parts = run.split('.');
            if let (Some(p1), Some(p2), Some(p3), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
                && (24..=28).contains(&p1.len())
                && matches!(p1.as_bytes().first(), Some(b'M' | b'N' | b'O'))
                && p2.len() == 6
                && (27..=38).contains(&p3.len())
                && run.bytes().any(|b| b.is_ascii_digit())
            {
                spans.push(at..trimmed_end);
            }
        }
        at = end;
    }
    spans
}

/// Structural detector for Telegram bot tokens (`<8..10 digits>:<35 URL-safe chars>`).
///
/// Accepts both a standard token boundary before the numeric bot ID and the
/// `bot` URL path prefix (`https://api.telegram.org/bot<id>:<token>/...`).
/// Requires mixed upper and lower ASCII letters in the 35-character secret so
/// Unix timestamps followed by lowercase identifiers or hex hashes are ignored.
fn telegram_bot_token_spans(
    line: &str,
    boundary: &dyn Fn(usize) -> bool,
    _options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut pos = 0;
    while let Some(rel) = line[pos..].find(':') {
        let colon = pos + rel;
        pos = colon + 1;

        let mut id_start = colon;
        while id_start > 0 && bytes[id_start - 1].is_ascii_digit() {
            id_start -= 1;
        }
        let id_len = colon - id_start;
        if !(8..=10).contains(&id_len) {
            continue;
        }
        let has_bot_prefix = id_start >= 3
            && bytes[id_start - 3..id_start].eq_ignore_ascii_case(b"bot")
            && (starts_a_token(line, id_start - 3) || boundary(id_start - 3));
        if !(starts_a_token(line, id_start) || boundary(id_start) || has_bot_prefix) {
            continue;
        }

        let sec_start = colon + 1;
        let mut sec_end = sec_start;
        while sec_end < bytes.len() && is_jwt_b64url_byte(bytes[sec_end]) {
            sec_end += 1;
        }
        if sec_end - sec_start != 35 {
            continue;
        }
        let sec = &bytes[sec_start..sec_end];
        let has_upper = sec.iter().any(u8::is_ascii_uppercase);
        let has_lower = sec.iter().any(u8::is_ascii_lowercase);
        if has_upper && has_lower {
            spans.push(id_start..sec_end);
            pos = sec_end;
        }
    }
    spans
}

fn is_jwt_b64url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
}

fn is_jwt_run_byte(b: u8) -> bool {
    is_jwt_b64url_byte(b) || b == b'.'
}

/// Returns the end of a JWT/JWE candidate run starting at `start`.
///
/// `=` stays in the run only as valid padding of one or two bytes before `.` or
/// a non-run character; any other `=` (such as `token=value` or `===`) ends the
/// run before `=`.
fn jwt_run_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() {
        let b = bytes[end];
        if is_jwt_run_byte(b) {
            end += 1;
        } else if b == b'=' {
            let mut eq_end = end;
            while eq_end < bytes.len() && bytes[eq_end] == b'=' {
                eq_end += 1;
            }
            let eq_len = eq_end - end;
            let next = bytes.get(eq_end).copied();
            if eq_len <= 2 && !next.is_some_and(is_jwt_b64url_byte) {
                end = eq_end;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    end
}

/// The JWTs and JWEs in the run `line[start..end]`: split on `.` in linear
/// time and inspect each 5-segment JWE window and 3-segment JWT window.
fn jwt_in_run(
    line: &str,
    start: usize,
    end: usize,
    boundary: &dyn Fn(usize) -> bool,
    spans: &mut Vec<std::ops::Range<usize>>,
) {
    let run = &line[start..end];
    if !run.contains('.') {
        return;
    }
    let mut segs: Vec<(usize, usize)> = Vec::new();
    let mut seg_start = start;
    for (offset, b) in run.bytes().enumerate() {
        if b == b'.' {
            segs.push((seg_start, start + offset));
            seg_start = start + offset + 1;
        }
    }
    segs.push((seg_start, end));
    if segs.len() < 3 {
        return;
    }

    for i in 0..=segs.len() - 3 {
        let (s0, e0) = segs[i];
        if e0 - s0 < 10 {
            continue;
        }
        let (s1, e1) = segs[i + 1];
        let (s2, e2) = segs[i + 2];
        let seg1 = &line[s1..e1];
        let seg2 = &line[s2..e2];

        let jwt_payload_ok =
            seg1.len() >= 10 && starts_with_json_obj_b64url(seg1) && is_json_object_b64url(seg1);
        let jwt_signed_tail = jwt_payload_ok && seg2.len() >= 10 && is_base64url_part(seg2);
        let jwt_unsigned_tail = jwt_payload_ok && seg2.is_empty();

        let jwe_tail = if i + 4 < segs.len() {
            let (s3, e3) = segs[i + 3];
            let (s4, e4) = segs[i + 4];
            let seg3 = &line[s3..e3];
            let seg4 = &line[s4..e4];
            (seg1.is_empty() || is_base64url_part(seg1))
                && seg2.len() >= 10
                && is_base64url_part(seg2)
                && !seg3.is_empty()
                && is_base64url_part(seg3)
                && seg4.len() >= 10
                && is_base64url_part(seg4)
        } else {
            false
        };

        if !jwt_signed_tail && !jwt_unsigned_tail && !jwe_tail {
            continue;
        }

        let Some(header) = find_jwt_header_start(line, s0, e0, boundary) else {
            continue;
        };

        let jwt_tail = jwt_signed_tail || (jwt_unsigned_tail && header.alg_none);
        if jwe_tail && (!jwt_tail || header.has_enc) {
            spans.push(header.start..segs[i + 4].1);
        } else if jwt_tail {
            spans.push(header.start..e2);
        }
    }
}

struct JwtHeader {
    start: usize,
    has_enc: bool,
    alg_none: bool,
}

/// Finds the leftmost valid JOSE header start inside `line[seg_start..seg_end]`
/// at a token or piece boundary.
///
/// Scans the trailing [`MAX_JWT_HEADER_LEN`] window first. If `seg` is longer
/// and the trailing window finds no header, scans `seg[..scan_from]` under
/// [`MAX_JWT_HEADER_DECODE_BUDGET`] and fails closed on budget exhaustion.
fn find_jwt_header_start(
    line: &str,
    seg_start: usize,
    seg_end: usize,
    boundary: &dyn Fn(usize) -> bool,
) -> Option<JwtHeader> {
    let seg = &line[seg_start..seg_end];
    let scan_from = seg.len().saturating_sub(MAX_JWT_HEADER_LEN);
    let bytes = &seg.as_bytes()[scan_from..];
    let mut pos = 0;
    while pos + 10 <= bytes.len() {
        if matches!(bytes[pos], b'e' | b'I' | b'C' | b'D')
            && starts_with_json_obj_b64url(&seg[scan_from + pos..])
        {
            let at = seg_start + scan_from + pos;
            if (starts_a_token(line, at) || boundary(at))
                && let Some(decoded) = decode_base64url(&line[at..seg_end])
                && is_json_object(&decoded)
            {
                let has_enc = std::str::from_utf8(&decoded).is_ok_and(|s| s.contains("\"enc\""));
                let alg_none = json_header_has_alg_none(&decoded);
                return Some(JwtHeader {
                    start: at,
                    has_enc,
                    alg_none,
                });
            }
        }
        pos += 1;
    }
    if scan_from > 0 {
        let all_bytes = seg.as_bytes();
        let mut budget = MAX_JWT_HEADER_DECODE_BUDGET;
        for pos in 0..scan_from {
            if matches!(all_bytes[pos], b'e' | b'I' | b'C' | b'D')
                && starts_with_json_obj_b64url(&seg[pos..])
            {
                let at = seg_start + pos;
                if starts_a_token(line, at) || boundary(at) {
                    let candidate_len = seg_end - at;
                    if candidate_len > budget {
                        return Some(JwtHeader {
                            start: at,
                            has_enc: false,
                            alg_none: false,
                        });
                    }
                    budget -= candidate_len;
                    if let Some(decoded) = decode_base64url(&line[at..seg_end])
                        && is_json_object(&decoded)
                    {
                        let has_enc =
                            std::str::from_utf8(&decoded).is_ok_and(|s| s.contains("\"enc\""));
                        let alg_none = json_header_has_alg_none(&decoded);
                        return Some(JwtHeader {
                            start: at,
                            has_enc,
                            alg_none,
                        });
                    }
                }
            }
        }
    }
    None
}

/// O(1) check that a base64url slice starts with either `{` followed by a valid
/// JSON object continuation byte (`"`, ` `, `\t`, `\n`, or `\r`), or optional
/// leading ASCII JSON whitespace (` `, `\t`, `\n`, `\r`) followed by `{` or
/// further ASCII JSON whitespace.
fn starts_with_json_obj_b64url(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 3 || !matches!(bytes[0], b'e' | b'I' | b'C' | b'D') {
        return false;
    }
    let Some(b0) = base64url_val(bytes[0]) else {
        return false;
    };
    let Some(b1) = base64url_val(bytes[1]) else {
        return false;
    };
    let Some(b2) = base64url_val(bytes[2]) else {
        return false;
    };
    let decoded_first = (b0 << 2) | (b1 >> 4);
    let decoded_second = ((b1 & 0x0f) << 4) | (b2 >> 2);
    match decoded_first {
        b'{' => matches!(decoded_second, b'"' | b' ' | b'\t' | b'\n' | b'\r'),
        b' ' | b'\t' | b'\n' | b'\r' => {
            matches!(decoded_second, b'{' | b' ' | b'\t' | b'\n' | b'\r')
        }
        _ => false,
    }
}

/// Whether a validated JSON object has a top-level `"alg"` string set to `"none"`
/// (ASCII case-insensitive).
fn json_header_has_alg_none(bytes: &[u8]) -> bool {
    let mut i = 0;
    json_skip_ws(bytes, &mut i);
    if bytes.get(i) != Some(&b'{') {
        return false;
    }
    i += 1;
    json_skip_ws(bytes, &mut i);
    if bytes.get(i) == Some(&b'}') {
        return false;
    }
    loop {
        let key_start = i;
        if !json_parse_string(bytes, &mut i) {
            return false;
        }
        let key = &bytes[key_start..i];
        json_skip_ws(bytes, &mut i);
        if bytes.get(i) != Some(&b':') {
            return false;
        }
        i += 1;
        json_skip_ws(bytes, &mut i);
        if key == b"\"alg\"" && bytes.get(i) == Some(&b'"') {
            let val_start = i;
            if !json_parse_string(bytes, &mut i) {
                return false;
            }
            if bytes[val_start + 1..i - 1].eq_ignore_ascii_case(b"none") {
                return true;
            }
        } else if !json_parse_value(bytes, &mut i, 32) {
            return false;
        }
        json_skip_ws(bytes, &mut i);
        match bytes.get(i) {
            Some(&b',') => {
                i += 1;
                json_skip_ws(bytes, &mut i);
            }
            _ => return false,
        }
    }
}

/// Whether `seg` is a valid base64url segment (URL-safe alphabet with optional
/// trailing `=` padding of at most two bytes).
fn is_base64url_part(seg: &str) -> bool {
    let body = seg.trim_end_matches('=');
    let pad = seg.len() - body.len();
    !body.is_empty()
        && pad <= 2
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn is_json_object_b64url(seg: &str) -> bool {
    decode_base64url(seg).is_some_and(|decoded| is_json_object(&decoded))
}

/// Strict RFC 8259 check that `bytes` is UTF-8 containing a single non-empty
/// JSON object with no trailing data.
fn is_json_object(bytes: &[u8]) -> bool {
    if std::str::from_utf8(bytes).is_err() {
        return false;
    }
    let mut i = 0;
    json_skip_ws(bytes, &mut i);
    if !json_parse_object(bytes, &mut i, 32, true) {
        return false;
    }
    json_skip_ws(bytes, &mut i);
    i == bytes.len()
}

fn json_skip_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b'\n' | b'\r') {
        *i += 1;
    }
}

fn json_parse_object(bytes: &[u8], i: &mut usize, depth: usize, require_non_empty: bool) -> bool {
    if depth == 0 || bytes.get(*i) != Some(&b'{') {
        return false;
    }
    *i += 1;
    json_skip_ws(bytes, i);
    if bytes.get(*i) == Some(&b'}') {
        *i += 1;
        return !require_non_empty;
    }
    loop {
        if !json_parse_string(bytes, i) {
            return false;
        }
        json_skip_ws(bytes, i);
        if bytes.get(*i) != Some(&b':') {
            return false;
        }
        *i += 1;
        json_skip_ws(bytes, i);
        if !json_parse_value(bytes, i, depth - 1) {
            return false;
        }
        json_skip_ws(bytes, i);
        match bytes.get(*i) {
            Some(&b',') => {
                *i += 1;
                json_skip_ws(bytes, i);
            }
            Some(&b'}') => {
                *i += 1;
                return true;
            }
            _ => return false,
        }
    }
}

fn json_parse_array(bytes: &[u8], i: &mut usize, depth: usize) -> bool {
    if depth == 0 || bytes.get(*i) != Some(&b'[') {
        return false;
    }
    *i += 1;
    json_skip_ws(bytes, i);
    if bytes.get(*i) == Some(&b']') {
        *i += 1;
        return true;
    }
    loop {
        if !json_parse_value(bytes, i, depth - 1) {
            return false;
        }
        json_skip_ws(bytes, i);
        match bytes.get(*i) {
            Some(&b',') => {
                *i += 1;
                json_skip_ws(bytes, i);
            }
            Some(&b']') => {
                *i += 1;
                return true;
            }
            _ => return false,
        }
    }
}

fn json_parse_value(bytes: &[u8], i: &mut usize, depth: usize) -> bool {
    match bytes.get(*i) {
        Some(&b'"') => json_parse_string(bytes, i),
        Some(&b'{') => json_parse_object(bytes, i, depth, false),
        Some(&b'[') => json_parse_array(bytes, i, depth),
        Some(&b't') if bytes[*i..].starts_with(b"true") => {
            *i += 4;
            true
        }
        Some(&b'f') if bytes[*i..].starts_with(b"false") => {
            *i += 5;
            true
        }
        Some(&b'n') if bytes[*i..].starts_with(b"null") => {
            *i += 4;
            true
        }
        Some(b'-' | b'0'..=b'9') => json_parse_number(bytes, i),
        _ => false,
    }
}

fn json_parse_string(bytes: &[u8], i: &mut usize) -> bool {
    if bytes.get(*i) != Some(&b'"') {
        return false;
    }
    *i += 1;
    while *i < bytes.len() {
        match bytes[*i] {
            b'"' => {
                *i += 1;
                return true;
            }
            b'\\' => {
                *i += 1;
                match bytes.get(*i) {
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => *i += 1,
                    Some(&b'u') => {
                        *i += 1;
                        if bytes
                            .get(*i..*i + 4)
                            .is_none_or(|h| !h.iter().all(u8::is_ascii_hexdigit))
                        {
                            return false;
                        }
                        *i += 4;
                    }
                    _ => return false,
                }
            }
            0x00..=0x1f => return false,
            _ => *i += 1,
        }
    }
    false
}

fn json_parse_number(bytes: &[u8], i: &mut usize) -> bool {
    if bytes.get(*i) == Some(&b'-') {
        *i += 1;
    }
    match bytes.get(*i) {
        Some(&b'0') => *i += 1,
        Some(b'1'..=b'9') => {
            *i += 1;
            while *i < bytes.len() && bytes[*i].is_ascii_digit() {
                *i += 1;
            }
        }
        _ => return false,
    }
    if bytes.get(*i) == Some(&b'.') {
        *i += 1;
        let start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i == start {
            return false;
        }
    }
    if matches!(bytes.get(*i), Some(b'e' | b'E')) {
        *i += 1;
        if matches!(bytes.get(*i), Some(b'+' | b'-')) {
            *i += 1;
        }
        let start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i == start {
            return false;
        }
    }
    true
}

/// What [`auth_scheme_spans`] looks for, in lower case.
const AUTH_SCHEMES: &[&str] = &[
    "bearer",
    "token",
    "basic",
    "negotiate",
    "digest",
    "aws4-hmac-sha256",
];

/// An HTTP authorization credential: `Bearer <token>` or `Token <token>`
/// whose token is a literal — long, with both a letter and a digit, so
/// `Bearer ${TOKEN}` and prose do not match — `Negotiate <token>`,
/// `Digest ...response="<hex>"`, `AWS4-HMAC-SHA256 ...`, or `Basic <base64>`
/// whose value decodes to `user:password`.
fn auth_scheme_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    _options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    let lowered = line.to_ascii_lowercase();
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    for scheme in AUTH_SCHEMES.iter().copied() {
        for (at, word) in lowered.match_indices(scheme) {
            if !starts_a_token(line, at) {
                continue;
            }
            let after = at + word.len();
            if !matches!(bytes.get(after), Some(b' ' | b'\t')) {
                continue;
            }
            let mut start = after + 1;
            while matches!(bytes.get(start), Some(b' ' | b'\t')) {
                start += 1;
            }
            if scheme == "digest" {
                let end = line[start..]
                    .find(['\r', '\n', '"', '\''])
                    .map_or(line.len(), |n| start + n);
                // Digest params often include quoted fields (`username="...", response="..."`),
                // so scan to EOL/closing header quote if `response=` is present.
                let line_end = line[start..]
                    .find(['\r', '\n'])
                    .map_or(line.len(), |n| start + n);
                let rest = &lowered[start..line_end];
                if let Some(resp_rel) = rest.find("response=") {
                    let vstart = start + resp_rel + "response=".len();
                    let quoted = bytes.get(vstart) == Some(&b'"');
                    let val_from = if quoted { vstart + 1 } else { vstart };
                    let vlen = line[val_from..line_end]
                        .find(|c: char| !c.is_ascii_hexdigit())
                        .unwrap_or(line_end - val_from);
                    if vlen >= 16 {
                        spans.push(val_from..val_from + vlen);
                    }
                } else {
                    let _ = end;
                }
                continue;
            }
            if scheme == "aws4-hmac-sha256" {
                let line_end = line[start..]
                    .find(['\r', '\n'])
                    .map_or(line.len(), |n| start + n);
                let rest = &lowered[start..line_end];
                if let Some(sig_rel) = rest.find("signature=") {
                    let vstart = start + sig_rel + "signature=".len();
                    let vlen = line[vstart..line_end]
                        .find(|c: char| !c.is_ascii_hexdigit())
                        .unwrap_or(line_end - vstart);
                    if vlen >= 16 {
                        spans.push(vstart..vstart + vlen);
                    }
                }
                continue;
            }
            let len = line[start..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || "-._~+/=".contains(c)))
                .unwrap_or(line.len() - start);
            let token = &line[start..start + len];
            let literal = if scheme == "basic" {
                decode_base64(token).is_some_and(|d| d.len() >= 3 && d.contains(&b':'))
            } else {
                token.len() >= 16
                    && token.bytes().any(|b| b.is_ascii_digit())
                    && token.bytes().any(|b| b.is_ascii_alphabetic())
            };
            if literal {
                spans.push(start..start + len);
            }
        }
    }
    spans
}

/// An HTTP `Cookie:` or `Set-Cookie:` header carrying a literal credential
/// value (e.g. `Cookie: session=a8f9c2e1b4d7093f` or `Set-Cookie: sid=...; HttpOnly`).
///
/// Requires a concrete non-placeholder value containing both a letter and a
/// digit (or >= 16 chars of token characters) so type annotations, boolean
/// flags, and example docs do not false-positive.
fn cookie_header_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    let lowered = line.to_ascii_lowercase();
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = lowered[cursor..].find("cookie") {
        let at = cursor + rel;
        let name_start = if at >= 4 && &lowered.as_bytes()[at - 4..at] == b"set-" {
            at - 4
        } else {
            at
        };
        if !starts_a_token(line, name_start) {
            cursor = at + 6;
            continue;
        }
        let after_name = at + 6;
        // Skip optional closing quote around header name (`"Cookie": ...`).
        let mut p = after_name;
        if matches!(bytes.get(p), Some(b'"' | b'\'')) {
            p += 1;
        }
        while matches!(bytes.get(p), Some(b' ' | b'\t')) {
            p += 1;
        }
        if bytes.get(p) != Some(&b':') {
            cursor = after_name;
            continue;
        }
        p += 1;
        while matches!(bytes.get(p), Some(b' ' | b'\t')) {
            p += 1;
        }
        // Optional opening quote around header value.
        let quote = bytes.get(p).copied().filter(|b| matches!(b, b'"' | b'\''));
        let val_start = if quote.is_some() { p + 1 } else { p };
        let val_end = match quote {
            Some(q) => line[val_start..]
                .find(|c: char| c as u8 == q || c == '\r' || c == '\n')
                .map_or(line.len(), |n| val_start + n),
            None => line[val_start..]
                .find(['\r', '\n'])
                .map_or(line.len(), |n| val_start + n),
        };
        let raw_val = line[val_start..val_end].trim_end();
        if raw_val.is_empty() || raw_val == "<redacted>" || options.excuses_placeholder(raw_val) {
            cursor = val_end;
            continue;
        }
        // Inspect `;`-separated pairs; skip Set-Cookie metadata attributes.
        let mut seg_offset = 0usize;
        for part in raw_val.split(';') {
            let trimmed = part.trim();
            let lead_ws = part.len() - part.trim_start().len();
            if let Some((k, v)) = trimmed.split_once('=') {
                let k_low = k.trim().to_ascii_lowercase();
                let is_attr = matches!(
                    k_low.as_str(),
                    "path" | "domain" | "expires" | "max-age" | "samesite" | "priority"
                );
                let v_trimmed = v.trim();
                let (v, inner_offset) = if v_trimmed.len() >= 2
                    && ((v_trimmed.starts_with('"') && v_trimmed.ends_with('"'))
                        || (v_trimmed.starts_with('\'') && v_trimmed.ends_with('\'')))
                {
                    (&v_trimmed[1..v_trimmed.len() - 1], 1usize)
                } else {
                    (v_trimmed, 0usize)
                };
                if !is_attr
                    && v.len() >= MIN_LITERAL_LEN
                    && !options.excuses_placeholder(v)
                    && v != "<redacted>"
                    && (options.is_strict() || (!v.contains("${") && !v.contains("{{")))
                    && v.bytes().any(|b| b.is_ascii_digit())
                    && v.bytes().any(|b| b.is_ascii_alphabetic())
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=%".contains(&b))
                {
                    let eq_pos = trimmed.find('=').unwrap_or(0);
                    let after_eq = &trimmed[eq_pos + 1..];
                    let v_ws = after_eq.len() - after_eq.trim_start().len();
                    let span_start =
                        val_start + seg_offset + lead_ws + eq_pos + 1 + v_ws + inner_offset;
                    let span_end = span_start + v.len();
                    if span_end <= line.len() {
                        spans.push(span_start..span_end);
                    }
                }
            }
            seg_offset += part.len() + 1;
        }
        cursor = val_end;
    }
    spans
}

/// What [`auth_header_spans`] looks for, in lower case.
const AUTH_HEADERS: &[&str] = &[
    "private-token",
    "x-api-key",
    "x-auth-token",
    "x-access-token",
];

/// Explicit HTTP authentication headers whose value is a credential even when
/// it carries no vendor prefix or `Bearer`/`Basic` scheme (e.g. GitLab's
/// `PRIVATE-TOKEN: <token>`, `X-API-Key: <token>`, `X-Auth-Token: <token>`,
/// `X-Access-Token: <token>`).
fn auth_header_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    let lowered = line.to_ascii_lowercase();
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    for header in AUTH_HEADERS {
        let mut scanned_until = 0usize;
        for (at, word) in lowered.match_indices(header) {
            if at < scanned_until
                || !starts_a_token(line, at)
                || at.checked_sub(1).is_some_and(|prev| bytes[prev] == b'-')
            {
                continue;
            }
            let mut pos = at + word.len();
            while matches!(bytes.get(pos), Some(b' ' | b'\t')) {
                pos += 1;
            }
            if !matches!(bytes.get(pos), Some(b':' | b'=')) {
                continue;
            }
            pos += 1;
            while matches!(bytes.get(pos), Some(b' ' | b'\t')) {
                pos += 1;
            }
            let quote = matches!(bytes.get(pos), Some(b'"' | b'\'')).then(|| {
                let q = bytes[pos];
                pos += 1;
                q
            });
            let start = pos;
            let len = if let Some(q) = quote {
                let mut end = start;
                while end < bytes.len() {
                    if bytes[end] == b'\\' && end + 1 < bytes.len() {
                        end += 2;
                        continue;
                    }
                    if bytes[end] == q {
                        break;
                    }
                    end += 1;
                }
                end - start
            } else {
                line[start..]
                    .find(|c: char| c.is_whitespace() || ",;\"'`)]\\".contains(c))
                    .unwrap_or(line.len() - start)
            };
            scanned_until = start + len;
            let value = &line[start..start + len];
            if value.len() >= 4
                && !options.excuses_placeholder(value)
                && !(options.is_strict() && is_redaction_marker_at(line, &(start..start + len)))
            {
                spans.push(start..start + len);
            }
        }
    }
    spans
}

/// Standard base64, padded or not; `None` for anything that is not.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let body = text.trim_end_matches('=');
    if body.len() < 4 || text.len() - body.len() > 2 {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in body.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn base64url_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

/// URL-safe base64 (RFC 4648 §5), padded or not; `None` for anything that is not.
fn decode_base64url(text: &str) -> Option<Vec<u8>> {
    let body = text.trim_end_matches('=');
    let pad = text.len() - body.len();
    if body.len() < 4 || pad > 2 || body.len() % 4 == 1 {
        return None;
    }
    if pad > 0 && !(body.len() + pad).is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in body.bytes() {
        let v = base64url_val(b)?;
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// `scheme://user:password@host` or single-token `scheme://<token>@host`:
/// the credential in URL userinfo, when it is a literal.
fn url_password_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    const GENERIC: &[&str] = &["pass", "password", "passwd", "pwd", "secret", "test"];
    line.match_indices("://")
        .filter_map(|(at, sep)| {
            let authority_start = at + sep.len();
            let rest = &line[authority_start..];
            let authority = &rest[..rest
                .find(|c: char| c.is_whitespace() || "/?#\"'`".contains(c))
                .unwrap_or(rest.len())];
            let userinfo = &authority[..authority.rfind('@')?];
            if let Some(colon) = userinfo.find(':') {
                let (user, password) = (&userinfo[..colon], &userinfo[colon + 1..]);
                let start = authority_start + colon + 1;
                // No length floor: in a URL's userinfo the context says what the
                // value is, and a short password on a real host is still one. What
                // is excused is a generic word and a password that repeats the
                // user name — a documented default like RabbitMQ's `guest:guest`.
                let generic = GENERIC.contains(&password.to_ascii_lowercase().as_str());
                (!password.is_empty()
                    && !generic
                    && password != user
                    && !options.excuses_placeholder(password))
                .then(|| start..start + password.len())
            } else {
                // Single-token URL userinfo (`https://<token>@host/repo.git`):
                // require token-like shape (length + mixed letter/digit) so plain
                // usernames like `ssh://git@github.com` or `https://alice@host`
                // are never false positives.
                let generic = GENERIC.contains(&userinfo.to_ascii_lowercase().as_str());
                let token_shaped = userinfo.len() >= 12
                    && userinfo.bytes().any(|b| b.is_ascii_digit())
                    && userinfo.bytes().any(|b| b.is_ascii_alphabetic());
                (token_shaped && !generic && !options.excuses_placeholder(userinfo))
                    .then(|| authority_start..authority_start + userinfo.len())
            }
        })
        .collect()
}

/// The token in a GitLab incoming-email address:
/// `incoming+<project path>-<project id>-<token>-issue@<host>`, and the
/// `-issue-<n>` and `-merge-request` forms (Kingfisher's
/// gitlab-incoming-mail-address-token rule). Whoever has the address can open
/// issues and merge requests as the user it belongs to.
///
/// The token is what follows the last `-<digits>-` before the suffix — the
/// project id, which the path before it may also contain digits beside —
/// and it is judged as every literal is, so a `<your-token>` slot or a short
/// word is not one.
fn gitlab_incoming_email_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    /// Longest local part read. RFC 5321 allows 64 octets; a long project
    /// path can pass that, and the bound keeps a line of `incoming+` from
    /// being rescanned to its end from every one.
    const MAX_LOCAL: usize = 256;
    const LEAD: &str = "incoming+";
    let mut spans = Vec::new();
    for (at, _) in line.match_indices(LEAD) {
        if !starts_a_token(line, at) {
            continue;
        }
        let from = at + LEAD.len();
        let rest = &line.as_bytes()[from..];
        let window = &rest[..rest.len().min(MAX_LOCAL + 1)];
        let Some(len) = window
            .iter()
            .position(|&b| !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
        else {
            continue;
        };
        if window[len] != b'@' {
            continue;
        }
        let local = &line[from..from + len];
        let Some(body) = local.strip_suffix("-merge-request").or_else(|| {
            let issue = local.rfind("-issue")?;
            let after = &local[issue + "-issue".len()..];
            let numbered = after
                .strip_prefix('-')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            (after.is_empty() || numbered).then(|| &local[..issue])
        }) else {
            continue;
        };
        // The token starts after the last `-<digits>-`, or `<digits>-` at the
        // start of the local part.
        let bytes = body.as_bytes();
        let token_start = (0..bytes.len()).rev().find(|&dash| {
            bytes[dash] == b'-' && dash + 1 < bytes.len() && {
                let digits = bytes[..dash]
                    .iter()
                    .rev()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                digits > 0 && (digits == dash || bytes[dash - digits - 1] == b'-')
            }
        });
        let Some(dash) = token_start else { continue };
        let token = &body[dash + 1..];
        let token_ok = token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        if token_ok && token.len() >= MIN_LITERAL_LEN && !options.excuses_placeholder(token) {
            let start = from + dash + 1;
            spans.push(start..start + token.len());
        }
    }
    spans
}

/// `<credential-named key> = <literal>`, in the spellings source, config and
/// shell files use: `k = "v"`, `k := "v"`, `K=v`, `k: v`, `"k": "v"`.
///
/// The key decides whether the value is asked about at all, so a name is read
/// as words (`awsSecretAccessKey`, `DB_PASSWORD`, `_authToken`) and must hold
/// one that names a credential and not end in one that names something *about*
/// a credential — `token_ttl`, `secret_name`, `PASSWORD_MIN_LENGTH`. The value
/// must then be a literal: no template, environment lookup, call, member
/// access or variable name.
/// Finds sorted, non-overlapping byte ranges `(start, end)` of balanced,
/// closed template expressions on `line` whose interior `=` and `:` separators
/// are template syntax rather than credential assignments.
///
/// Tracks inline block comments (`/* ... */`), line comments (`//`, excluding
/// `://` and `///` URL sequences), quotes (`"`, `'`, `` ` ``) with backslash
/// escapes, and balanced brace depth in a single `O(n)` pass. Template frames
/// are scoped to the lexical context in which they opened so openers inside
/// comments or quotes can never leak into surrounding code, and unclosed
/// templates are discarded fail-closed.
fn template_suppressed_ranges(line: &str, allow_double_brace: bool) -> Vec<(usize, usize)> {
    if !line.contains("${") && !(allow_double_brace && line.contains("{{")) {
        return Vec::new();
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TemplateKind {
        DollarBrace,
        DoubleBrace,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Scope {
        Code,
        Quote(u8),
        BlockComment,
        LineComment,
    }

    #[derive(Clone, Copy)]
    struct Frame {
        kind: TemplateKind,
        start: usize,
        depth: usize,
        scope: Scope,
    }

    fn push_suppressed(ranges: &mut Vec<(usize, usize)>, start: usize, end: usize) {
        while ranges.last().is_some_and(|&(s, _)| s >= start) {
            ranges.pop();
        }
        ranges.push((start, end));
    }

    let bytes = line.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut scope = Scope::Code;
    let mut escaped = false;
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        let prev = i.checked_sub(1).map(|j| bytes[j]);
        let next = bytes.get(i + 1).copied();

        match scope {
            Scope::BlockComment => {
                if b == b'*' && next == Some(b'/') {
                    scope = Scope::Code;
                    while stack
                        .last()
                        .is_some_and(|frame| frame.scope == Scope::BlockComment)
                    {
                        stack.pop();
                    }
                    i += 2;
                    continue;
                }
            }
            Scope::LineComment => {}
            Scope::Quote(q) => {
                if escaped {
                    escaped = false;
                    i += 1;
                    continue;
                }
                if b == b'\\' {
                    escaped = true;
                    i += 1;
                    continue;
                }
                if b == q {
                    scope = Scope::Code;
                    while stack
                        .last()
                        .is_some_and(|frame| frame.scope == Scope::Quote(q))
                    {
                        stack.pop();
                    }
                    i += 1;
                    continue;
                }
            }
            Scope::Code => {
                if b == b'/' && next == Some(b'*') {
                    scope = Scope::BlockComment;
                    i += 2;
                    continue;
                }
                if b == b'/' && next == Some(b'/') && prev != Some(b':') && prev != Some(b'/') {
                    scope = Scope::LineComment;
                    i += 2;
                    continue;
                }
                let opens_quote = matches!(b, b'"' | b'`')
                    || (b == b'\''
                        && !(prev.is_some_and(|p| p.is_ascii_alphanumeric())
                            && next.is_some_and(|n| n.is_ascii_alphanumeric())));
                if opens_quote {
                    scope = Scope::Quote(b);
                    escaped = false;
                    i += 1;
                    continue;
                }
            }
        }

        let in_comment = matches!(scope, Scope::BlockComment | Scope::LineComment);

        if b == b'$' && next == Some(b'{') {
            stack.push(Frame {
                kind: TemplateKind::DollarBrace,
                start: i,
                depth: 1,
                scope,
            });
            i += 2;
            continue;
        }
        if allow_double_brace && !in_comment && b == b'{' && next == Some(b'{') {
            stack.push(Frame {
                kind: TemplateKind::DoubleBrace,
                start: i,
                depth: 1,
                scope,
            });
            i += 2;
            continue;
        }
        if b == b'{' {
            if let Some(top) = stack.last_mut()
                && top.scope == scope
                && top.kind == TemplateKind::DollarBrace
            {
                top.depth += 1;
            }
            i += 1;
            continue;
        }
        if b == b'}'
            && let Some(top) = stack.last_mut()
            && top.scope == scope
        {
            match top.kind {
                TemplateKind::DollarBrace => {
                    top.depth -= 1;
                    if top.depth == 0 {
                        let frame = stack.pop().unwrap();
                        push_suppressed(&mut ranges, frame.start, i);
                    }
                    i += 1;
                    continue;
                }
                TemplateKind::DoubleBrace if next == Some(b'}') => {
                    let frame = stack.pop().unwrap();
                    push_suppressed(&mut ranges, frame.start, i);
                    i += 2;
                    continue;
                }
                TemplateKind::DoubleBrace => {}
            }
        }
        i += 1;
    }

    ranges
}

fn assignment_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let suppressed =
        template_suppressed_ranges(line, options.templates == TemplatePolicy::AllowDoubleBrace);
    let mut sup_idx = 0;
    let mut ends = ValueEnds::default();
    for (i, &b) in bytes.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| bytes[j]);
        let next = bytes.get(i + 1).copied();
        let value_from = match b {
            b'=' if matches!(next, Some(b'=' | b'>'))
                || matches!(prev, Some(b'=' | b'!' | b'<' | b'>' | b':')) =>
            {
                continue;
            }
            b'=' => i + 1,
            b':' if next == Some(b'=') => i + 2,
            b':' if matches!(next, Some(b':' | b'/')) || prev == Some(b':') => continue,
            b':' => i + 1,
            _ => continue,
        };
        // Inside a balanced, closed `${…}` (or `{{…}}` when enabled by policy)
        // outside comments, a separator is template syntax (`${API_KEY:?missing}`),
        // not an assignment.
        while sup_idx < suppressed.len() && suppressed[sup_idx].1 <= i {
            sup_idx += 1;
        }
        if sup_idx < suppressed.len() && suppressed[sup_idx].0 <= i {
            continue;
        }
        let Some(key) = declared_name(line, i) else {
            continue;
        };
        if !names_a_credential(key) {
            continue;
        }
        if b == b':' && value_from == i + 1 && annotates_a_type(line, i) {
            continue;
        }
        if let Some(span) = literal_after(line, value_from, &mut ends, options) {
            spans.push(span);
        }
    }
    spans
}

/// The name a separator at `sep` assigns to. Usually [`key_before`]; for a
/// typed declaration — `const ADMIN_PASSWORD: &str =`, `val token: String =`,
/// `var secret string =` — the word before `=` is the type, and the name is
/// the one before that.
fn declared_name(line: &str, sep: usize) -> Option<&str> {
    let key = key_before(line, sep)?;
    if !line[sep..].starts_with('=') || !looks_like_a_type(key) {
        return Some(key);
    }
    let key_start = line[..sep].trim_end().len() - key.len();
    let head = line[..key_start].trim_end();
    let head = head.trim_end_matches(['&', '*', '[', ']']).trim_end();
    let head = head.trim_suffix(':').trim_end();
    key_before(line, head.len()).or(Some(key))
}

fn looks_like_a_type(word: &str) -> bool {
    matches!(word, "str" | "string" | "bytes" | "byte" | "char")
        || word.starts_with(|c: char| c.is_ascii_uppercase())
            && word.chars().any(|c| c.is_ascii_lowercase())
}

/// The key a separator at `sep` assigns to: a quoted string, or the run of
/// identifier characters, directly before it.
fn key_before(line: &str, sep: usize) -> Option<&str> {
    let head = line[..sep].trim_end();
    if let Some(quote) = head.chars().next_back().filter(|c| matches!(c, '"' | '\'')) {
        let inner = &head[..head.len() - 1];
        let open = inner.rfind(quote)?;
        return Some(&inner[open + 1..]);
    }
    // The boundary character's own width, not 1: a non-ASCII character before
    // the key would otherwise put the slice inside it, and a panic here takes
    // down the secret gate and GitPulse's ledger writer with it.
    let start = head
        .char_indices()
        .rev()
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
        .map_or(0, |(at, c)| at + c.len_utf8());
    let key = &head[start..];
    (!key.is_empty()).then_some(key)
}

/// Splits an identifier into lowercase words at `_`, `-`, `.` and camelCase
/// boundaries, so `APIKey`, `api_key` and `apiKey` all read `api`, `key`.
fn words(identifier: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in identifier.split(|c: char| !c.is_ascii_alphanumeric()) {
        let chars: Vec<char> = part.chars().collect();
        let mut word = String::new();
        for (i, &c) in chars.iter().enumerate() {
            let boundary = i > 0
                && c.is_ascii_uppercase()
                && (chars[i - 1].is_ascii_lowercase()
                    || chars.get(i + 1).is_some_and(char::is_ascii_lowercase)
                        && chars[i - 1].is_ascii_uppercase());
            if boundary && !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
            word.push(c.to_ascii_lowercase());
        }
        if !word.is_empty() {
            out.push(word);
        }
    }
    out
}

/// A word that names a credential on its own.
const CREDENTIAL_WORDS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "secret",
    "token",
    "apikey",
    "credential",
    "credentials",
    "auth",
];
/// A word that names one directly before [`CREDENTIAL_KEY`].
const CREDENTIAL_KEYS: &[&str] = &[
    "api",
    "access",
    "private",
    "account",
    "signing",
    "encryption",
    "master",
    "jwt",
    "secret",
];
const CREDENTIAL_KEY: &str = "key";
// Distinctive enough to match at the end of a fused word: `PGPASSWORD`,
// `dbpasswd`, `password2`. Only at the end: `passwordless` names a way of
// not having one. `token` is not fused at all — `tokenizer` contains it.
const CREDENTIAL_ENDINGS: &[&str] = &["password", "passwd", "passphrase"];

fn names_a_credential(key: &str) -> bool {
    // A last word that makes the key a fact *about* a credential.
    const ABOUT: &[&str] = &[
        "name",
        "names",
        "id",
        "ids",
        "endpoint",
        "url",
        "uri",
        "path",
        "file",
        "dir",
        "ttl",
        "len",
        "length",
        "size",
        "count",
        "type",
        "header",
        "prefix",
        "suffix",
        "field",
        "ref",
        "env",
        "var",
        "hint",
        "policy",
        "min",
        "max",
        "regex",
        "pattern",
        "label",
        "format",
        "kind",
        "mode",
        "version",
        "enabled",
        "required",
        "timeout",
        "expiry",
        "expires",
        "hash",
        "digest",
        "source",
        "provider",
        "method",
        "scheme",
        "strategy",
        "flow",
        "mechanism",
        "backend",
        "helper",
        "store",
        "manager",
        "handler",
        "class",
    ];
    let w = words(key);
    if w.last().is_some_and(|last| ABOUT.contains(&last.as_str())) {
        return false;
    }
    w.iter().any(|x| {
        let x = x.trim_end_matches(|c: char| c.is_ascii_digit());
        CREDENTIAL_WORDS.contains(&x) || CREDENTIAL_ENDINGS.iter().any(|f| x.ends_with(f))
    }) || w
        .windows(2)
        .any(|p| p[1] == CREDENTIAL_KEY && CREDENTIAL_KEYS.contains(&p[0].as_str()))
}

/// The first position at or after a query where a scan stops, remembered.
///
/// [`assignment_spans`] asks where a value ends at every separator of a line,
/// and its queries only move forward. Without the memory each one rescans to
/// the same stop, which on a line of separators is quadratic; with it, a stop
/// found once answers every later query that starts at or before it.
#[derive(Default)]
struct NextStop {
    /// (where the scan that found it started, the stop), the stop being the
    /// line's length when there is none.
    found: Option<(usize, usize)>,
}

impl NextStop {
    fn at_or_after(&mut self, line: &str, from: usize, stop: impl Fn(char) -> bool) -> usize {
        if let Some((started, at)) = self.found
            && started <= from
            && from <= at
        {
            return at;
        }
        let at = from + line[from..].find(stop).unwrap_or(line.len() - from);
        self.found = Some((from, at));
        at
    }

    /// The matching unescaped closing `quote` for a literal opened at
    /// `quote_at`, or `line.len()` when unclosed.
    fn closing_quote(&mut self, line: &str, quote_at: usize, quote: u8) -> usize {
        let from = quote_at + 1;
        if let Some((started, at)) = self.found
            && started <= from
            && from <= at
        {
            return at;
        }
        let at = close_quoted(line, quote_at, quote).map_or(line.len(), |(_, end, _)| end);
        self.found = Some((from, at));
        at
    }
}

/// The scans [`literal_after`] makes, one memory per kind of stop.
#[derive(Default)]
struct ValueEnds {
    /// The end of an unquoted value: whitespace or a delimiter.
    unquoted: NextStop,
    /// How far an unquoted secret's redaction reaches past a comma.
    continued: NextStop,
    /// The closing quote, per quote character.
    quotes: [NextStop; 3],
    /// (where the last comma chain began, where it ended).
    chain: Option<(usize, usize)>,
    /// Which quotes are open at the value being read.
    open_quotes: OpenQuotes,
}

/// Which quote characters are open at a position of a line: an unescaped one
/// was seen an odd number of times before it.
///
/// [`literal_after`] asks at positions that only move forward, so the count
/// is carried on from the last one rather than restarted from the line's
/// start, which on a line of unclosed quotes would be quadratic.
#[derive(Default)]
struct OpenQuotes {
    scanned: usize,
    escaped: bool,
    /// `"`, `'` and `` ` ``, in the order [`literal_after`] indexes them.
    open: [bool; 3],
}

impl OpenQuotes {
    fn before(&mut self, line: &str, at: usize) -> [bool; 3] {
        if at < self.scanned {
            *self = Self::default();
        }
        for &b in &line.as_bytes()[self.scanned..at] {
            if self.escaped {
                self.escaped = false;
                continue;
            }
            match b {
                b'\\' => self.escaped = true,
                b'"' => self.open[0] ^= true,
                b'\'' => self.open[1] ^= true,
                b'`' => self.open[2] ^= true,
                _ => {}
            }
        }
        self.scanned = at;
        self.open
    }
}

impl ValueEnds {
    /// Where an unquoted value ending at `end` is redacted to: on past each
    /// comma that is not followed by whitespace, to the next stop.
    ///
    /// The hop from a comma depends only on where it is, so every comma inside
    /// a chain already walked ends at the chain's end. Walking it again from
    /// each one made a line of `password=` and a comma-joined value, repeated,
    /// quadratic — one chain, as long as the line, started at every separator.
    fn reach_past_commas(&mut self, line: &str, end: usize) -> usize {
        if !line[end..].starts_with(',') {
            return end;
        }
        if let Some((from, last)) = self.chain
            && from <= end
            && end <= last
        {
            return last;
        }
        let mut whole = end;
        while line[whole..].starts_with(',') {
            let next = whole + 1;
            if next == line.len() || line[next..].starts_with(char::is_whitespace) {
                break;
            }
            whole = self
                .continued
                .at_or_after(line, next, |c| c.is_whitespace() || ",;)}]\"'".contains(c));
        }
        self.chain = Some((end, whole));
        whole
    }
}

/// The span of the literal value starting at or after `from`, when it is one
/// a credential could be.
///
/// An unquoted value is *judged* up to its first delimiter, so `token:someVar,`
/// in minified code reads `someVar`. A value that is a secret is *redacted* up
/// to whitespace, a closing bracket or a `, ` — a comma inside it is part of
/// it (`api_key: Ab12…Xy,zzzz` is one YAML value), and stopping at that comma
/// left the rest of the secret on display.
fn literal_after(
    line: &str,
    from: usize,
    ends: &mut ValueEnds,
    options: ScanOptions,
) -> Option<std::ops::Range<usize>> {
    let rest = &line[from..];
    let start = from + (rest.len() - rest.trim_start().len());
    let rest = &line[start..];
    let first = rest.chars().next()?;
    if let Some(q) = ['"', '\'', '`'].iter().position(|c| *c == first) {
        let close = ends.quotes[q].closing_quote(line, start, first as u8);
        let span = start + 1..close;
        if options.is_strict() {
            if is_redaction_marker_at(line, &span) {
                return None;
            }
            // A quote that never closes has no end to judge the value by:
            // whatever follows it on the line is withheld, short or spaced.
            //
            // Only when the quote opens a value, though. In `"token=")`, a
            // Markdown `` `token:` `` and `re.compile('password=')` the
            // quote after the separator closes the string the key sits in:
            // one of its kind is already open. That one is judged below
            // exactly as the default profile judges it.
            if close == line.len() {
                let open = ends.open_quotes.before(line, start);
                if !open[q] {
                    // `{"msg": "password='abc"}`: the value sits inside a
                    // double-quoted string and ends where that string does,
                    // so the document around it keeps its shape.
                    let end = if q != 0 && open[0] {
                        ends.quotes[0].closing_quote(line, start, b'"')
                    } else {
                        close
                    };
                    let span = start + 1..end;
                    if is_redaction_marker_at(line, &span) {
                        return None;
                    }
                    if !line[span.clone()].trim().is_empty() {
                        return Some(span);
                    }
                }
            }
        }
        return is_literal_secret(&line[span.clone()], true, options).then_some(span);
    }
    let end = ends.unquoted.at_or_after(line, start, |c| {
        c.is_whitespace() || ",;)}]\"'`".contains(c)
    });
    if options.is_strict() && is_redaction_marker_at(line, &(start..end)) {
        return None;
    }
    if !is_literal_secret(&line[start..end], false, options) {
        return None;
    }
    Some(start..ends.reach_past_commas(line, end))
}

/// Whether `value` reads as a literal password or secret rather than a
/// reference to one. `quoted` relaxes the expression test: inside quotes a
/// `.` or `(` is a character, not member access or a call.
fn is_literal_secret(value: &str, quoted: bool, options: ScanOptions) -> bool {
    // Judged on its first `MAX_JUDGED_VALUE` bytes. The detectors ask this at
    // every separator, and the value after a separator can run to the end of
    // the line: `password=` repeated made each ask read the whole rest, so a
    // 400 KB line cost forty seconds. Every property read below is settled
    // within a credential's first kilobyte, and the redaction span is
    // unaffected: it still covers the whole value.
    let value = judged_prefix(value);
    let has_digit = value.bytes().any(|b| b.is_ascii_digit());
    // A name, not a value: `session_token`, `settings.api_token`, `apiToken`,
    // and the kebab-case settings a credential-ish key often holds —
    // `same-origin`, `oidc-provider`, `refresh-token`.
    let reads_as_identifier = !has_digit
        && (value.contains(['_', '.', '-'])
            || value
                .as_bytes()
                .windows(2)
                .any(|p| p[0].is_ascii_lowercase() && p[1].is_ascii_uppercase()));
    // A name with a number on the end: `hashedPassword1`,
    // `hashed_password_2024`. The rest must be words, not a random run with a
    // digit at the end — `Summer2024` is one word, and stays a password.
    let stem = value
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .trim_end_matches(['_', '-']);
    //
    // Strict egress does not make this excuse for a quoted value: inside
    // quotes it is a literal, not a reference, and `"fake-password-123"` is
    // as likely a password as a name.
    let numbered_name = !(quoted && options.is_strict())
        && (!quoted || stem.contains(['_', '-']))
        && stem.len() < value.len()
        && !stem.bytes().any(|b| b.is_ascii_digit())
        && reads_as_words(stem, 2);
    // A qualified name: `v1.Token`, `config.Secrets`. Its last part is a
    // word, which a dotted token's random tail is not.
    let qualified_name = !quoted
        && value.contains('.')
        && value.split('.').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphabetic())
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        && value
            .rsplit('.')
            .next()
            .is_some_and(|last| reads_as_words(last, 1));
    // An increment or decrement of a bare name: `++latest`, `--remaining`.
    // Only those two: a password may start with one `!`, `-`, `+` or `*`
    // (`!Welcomeback`), and a single operator says too little to excuse it.
    // The operand is letters and `_` alone — no digit — as a name is.
    let operand = value
        .strip_prefix("++")
        .or_else(|| value.strip_prefix("--"))
        .unwrap_or(value);
    let operated_name = operand.len() < value.len()
        && !operand.is_empty()
        && operand
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b == b'_');
    // An expression rather than a literal: a call, an index, a member access
    // or path (`Duration::ZERO`), a block or object literal or format slot
    // (`{scrubbed}`, which the unquoted value's end at `}` cuts to
    // `{scrubbed`), an operator applied.
    // Strict egress reads an unquoted `{{…` as a value: a secret wrapped in
    // template braces is still shown to whoever reads the output.
    let brace_expr = value.starts_with('{') && !(options.is_strict() && value.starts_with("{{"));
    let expression = !quoted
        && (value.contains(['(', '['])
            || brace_expr
            || value.contains("::")
            || value.contains('.') && !has_digit
            || qualified_name
            || operated_name);
    let plain_word = value.bytes().all(|b| b.is_ascii_lowercase()) && value.len() < 12;
    value.chars().count() >= MIN_LITERAL_LEN
        && !value.contains(char::is_whitespace)
        && !value.contains("://")
        && !value.bytes().all(|b| b.is_ascii_digit())
        && !reads_as_identifier
        && !numbered_name
        && !expression
        && !plain_word
        && !options.excuses_placeholder(value)
}

/// Most bytes of a value [`is_literal_secret`] reads. A real password, key or
/// token is far shorter; the bound is what keeps judging a value at every
/// separator of a long line linear.
const MAX_JUDGED_VALUE: usize = 512;

/// `value` cut to at most [`MAX_JUDGED_VALUE`] bytes at a character boundary.
fn judged_prefix(value: &str) -> &str {
    if value.len() <= MAX_JUDGED_VALUE {
        return value;
    }
    let mut end = MAX_JUDGED_VALUE;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

/// Whether `text` is at least `min` and at most four words of three or more
/// letters each — how an identifier reads, and how a random token does not.
fn reads_as_words(text: &str, min: usize) -> bool {
    let w = words(text);
    (min..=4).contains(&w.len())
        && w.iter()
            .all(|x| x.len() >= 3 && x.bytes().all(|b| b.is_ascii_alphabetic()))
}

/// The clients of the MySQL family, which take `-p<password>`.
const CLI_ATTACHED: &[&str] = &[
    "mysql",
    "mysqldump",
    "mysqladmin",
    "mysqlimport",
    "mariadb",
    "mariadb-dump",
];
const CLI_CLIENTS: &[&str] = &["sshpass", "curl"];
const CLI_DOCKER: &str = "docker";
const CLI_LONG_FLAGS: &[&str] = &["--password", "--passwd", "--passphrase"];
const NETRC_PASSWORD: &str = "password";

/// A password given to a command-line client, in the spellings each client
/// documents:
///
///   - the MySQL family's attached `-p<password>` (a detached `-p` prompts, and
///     is not one) and `sshpass -p <password>`;
///   - `curl -u user:password`, `--user user:password`, `-uuser:password`
///     (curl manual, <https://curl.se/docs/manpage.html>: `-u name:password`);
///   - `docker login -p <password>`, `--password <password>`, `-p<password>`
///     (<https://docs.docker.com/reference/cli/docker/login/>: `-p, --password`,
///     where `-` reads standard input and is no credential);
///   - any `--password <value>`, `--passwd <value>` or `--passphrase <value>`;
///   - a `.netrc` entry's `password <value>`, alone on a line or after
///     `machine`/`login`/`default` on one
///     (<https://everything.curl.dev/usingcurl/netrc.html>: entries may span
///     lines or sit on one).
///
/// Only after the client's own name, because `-p` and `-u` mean something else
/// to nearly every other command (`mkdir -p`, `ssh -u`). Every value is judged
/// by the rule the other detectors use: a literal, not a reference to one.
fn cli_password_spans(
    line: &str,
    _boundary: &dyn Fn(usize) -> bool,
    options: ScanOptions,
) -> Vec<std::ops::Range<usize>> {
    let words: Vec<(usize, &str)> = line
        .split_whitespace()
        .map(|w| (w.as_ptr() as usize - line.as_ptr() as usize, w))
        .collect();
    let mut spans = Vec::new();
    let mut client: Option<&str> = None;
    // Whether this command is a `.netrc` entry: it names a machine, a login or
    // the default, or the line starts with `password`.
    let netrc_entry = words.first().is_some_and(|&(_, w)| w == NETRC_PASSWORD)
        || words
            .iter()
            .any(|&(_, w)| matches!(w, "machine" | "login" | "default"));
    let next_word_at = |i: usize| words.get(i + 1).map(|&(at, _)| at);
    for (i, &(at, word)) in words.iter().enumerate() {
        // The client's name, with what is glued to its front taken off: a
        // directory, and the `=`, `(`, backtick or quote that a command
        // recorded as `command=curl`, run as `$(curl …)` or written inside a
        // string literal puts there. Reading only a bare `curl` passed the
        // password after every one of those.
        let program = word
            .rsplit(['/', '=', '(', '`', '"', '\''])
            .next()
            .unwrap_or(word);
        if CLI_ATTACHED.contains(&program) || CLI_CLIENTS.contains(&program) {
            client = Some(program);
            continue;
        }
        if program == CLI_DOCKER && words.get(i + 1).is_some_and(|&(_, w)| w == "login") {
            client = Some("docker login");
            continue;
        }
        if matches!(word, "|" | "&&" | "||" | ";") {
            client = None;
            continue;
        }
        // A flag or keyword whose value is the next word.
        let detached = CLI_LONG_FLAGS.contains(&word) || (netrc_entry && word == NETRC_PASSWORD);
        let start = if detached {
            next_word_at(i)
        } else {
            match client {
                Some("sshpass" | "docker login") if word == "-p" => next_word_at(i),
                Some("docker login")
                    if word.len() > 2 && word.starts_with("-p") && !word.starts_with("--") =>
                {
                    Some(at + 2)
                }
                Some("curl") if matches!(word, "-u" | "--user") => next_word_at(i),
                Some("curl") if word.starts_with("--user=") => Some(at + "--user=".len()),
                Some("curl")
                    if word.len() > 2 && word.starts_with("-u") && !word.starts_with("--") =>
                {
                    Some(at + 2)
                }
                Some(c)
                    if CLI_ATTACHED.contains(&c)
                        && word.len() > 2
                        && word.starts_with("-p")
                        && !word.starts_with("--") =>
                {
                    Some(at + 2)
                }
                _ => None,
            }
        };
        let Some(mut start) = start else { continue };
        // The whole shell word, which a quoted space does not end:
        // `-pS3cr3t"x y"` is one argument, and redacting only the part before
        // the space left the rest of the password visible.
        let end = shell_word_end(line, start);
        // curl's value is `user:password`; the credential is what follows the
        // first colon, and a user with no colon makes curl prompt.
        if client == Some("curl") && !detached {
            match line[start..end].find(':') {
                Some(colon) => start += colon + 1,
                None => continue,
            }
        }
        let raw = &line[start..end];
        // A flag after `--password` is the next option, not its value.
        if raw.is_empty() || (CLI_LONG_FLAGS.contains(&word) && raw.starts_with('-')) {
            continue;
        }
        let quoted = raw.contains(['"', '\'']);
        // Judged without its quotes and its quoted spaces: after `-p` the
        // context already says this is a password, so a space in it is a
        // character of the password, not a sign of prose.
        let value: String = raw
            .chars()
            .filter(|c| !matches!(c, '"' | '\'') && !c.is_whitespace())
            .collect();
        // A command read inside a backtick or a `$(…)` ends at the closer,
        // which a value glued to it — ``…`curl -u user:password`, …`` in
        // prose — would otherwise carry into its judging, hiding the generic
        // word it is. Only the judging drops it; the redaction keeps the word
        // whole, and a value with no closer is judged as written.
        let unclosed = value.trim_end_matches([',', ';', '.', ':']);
        let judged = if unclosed.ends_with(['`', ')']) {
            unclosed.trim_end_matches(['`', ')'])
        } else {
            value.as_str()
        };
        if is_literal_secret(judged, quoted, options)
            && !(options.is_strict() && is_redaction_marker_at(line, &(start..end)))
        {
            spans.push(start..end);
        }
    }
    spans
}

/// Where the shell word starting at `start` ends: the first whitespace outside
/// quotes, or the end of the line when a quote is never closed.
fn shell_word_end(line: &str, start: usize) -> usize {
    let mut quote: Option<char> = None;
    for (i, c) in line[start..].char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => return start + i,
            None => {}
        }
    }
    line.len()
}

/// Whether `value` is one of this crate's own redaction markers: `<redacted>`,
/// `<private key redacted>`, or text ending in the `… (N chars)` every
/// replacement is rendered as.
///
/// [`RedactionMode::StrictEgress`] excuses these and nothing else that
/// [`is_placeholder`] does. Without the excuse its output would be redacted
/// again on every pass and never settle; with only this excuse a value that
/// merely looks like a placeholder is still withheld.
pub(crate) fn is_redaction_marker(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed == "<redacted>" || trimmed == "<private key redacted>" {
        return true;
    }
    // The count closes the value, so only its tail is read: a detector asks
    // this at every separator of a line, of a value that can run to its end.
    let mut tail_from = trimmed.len().saturating_sub(MAX_MARKER_COUNT);
    while !trimmed.is_char_boundary(tail_from) {
        tail_from += 1;
    }
    let tail = &trimmed[tail_from..];
    tail.rfind("… (")
        .is_some_and(|pos| is_marker_count(&tail[pos + '…'.len_utf8()..]))
}

/// Most bytes of a marker's `… (N chars)` tail: the ellipsis, the wrapping
/// text and a count as long as a `usize` prints.
const MAX_MARKER_COUNT: usize = 40;

/// Whether `tail` is exactly the ` (N chars)` that closes a redaction marker.
fn is_marker_count(tail: &str) -> bool {
    let Some(rest) = tail.strip_prefix(" (") else {
        return false;
    };
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    digits > 0 && &rest[digits..] == " chars)"
}

/// [`is_redaction_marker`] for the value at `span` of `line`, which also
/// accepts a value cut at the marker's own space: an unquoted value ends at
/// whitespace, so of `ghp_… (40 chars)` a detector is handed `ghp_…` and the
/// count is the text after it.
fn is_redaction_marker_at(line: &str, span: &std::ops::Range<usize>) -> bool {
    let value = &line[span.clone()];
    if is_redaction_marker(value) {
        return true;
    }
    value.ends_with('…') && {
        let tail = &line.as_bytes()[span.end..];
        let tail = &tail[..tail.len().min(MAX_MARKER_COUNT)];
        let count_end = tail.iter().position(|b| *b == b')').map_or(0, |at| at + 1);
        std::str::from_utf8(&tail[..count_end]).is_ok_and(is_marker_count)
    }
}

/// A value standing in for a credential rather than being one: a template, a
/// shell expansion, a documented placeholder, a masked or fake value.
fn is_placeholder(value: &str) -> bool {
    let lowered = value.to_ascii_lowercase();
    value.starts_with('$')
        || is_angle_bracket_placeholder(value)
        || is_double_brace_template(value)
        || has_brace_slot(value)
        || ["${", "$(", "%("].iter().any(|t| value.contains(t))
        || is_placeholder_word_value(&lowered)
        || value
            .chars()
            .all(|c| c == value.chars().next().unwrap_or(c))
        || value.contains('…')
}

/// Whether `value` is a pure whole-value angle-bracket placeholder such as
/// `<your-token>` or `<API_KEY>`, rather than a secret containing `<...>`.
fn is_angle_bracket_placeholder(value: &str) -> bool {
    let Some(inner) = value.strip_prefix('<').and_then(|v| v.strip_suffix('>')) else {
        return false;
    };
    !inner.is_empty()
        && inner.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b' ' | b':' | b'/')
        })
}

/// Whether `value` is an exact whole-value `{{...}}` template expression such
/// as `{{.Values.password}}`, rather than a secret containing `{{`.
fn is_double_brace_template(value: &str) -> bool {
    let Some(inner) = value.strip_prefix("{{").and_then(|v| v.strip_suffix("}}")) else {
        return false;
    };
    !inner.contains("{{") && !inner.contains("}}")
}

/// Whether `lowered` is a pure placeholder word (`fake`, `dummy`, `sample`,
/// `changeme`, `placeholder`, `redacted`, etc.) or a pure alphabetic `_`/`-`
/// placeholder phrase composed solely of placeholder words and generic
/// credential nouns (with no digits or special characters).
fn is_placeholder_word_value(lowered: &str) -> bool {
    const WORDS: &[&str] = &[
        "fake",
        "dummy",
        "placeholder",
        "changeme",
        "change_me",
        "change-me",
        "your",
        "redacted",
        "sample",
    ];
    const NOUNS: &[&str] = &[
        "token",
        "secret",
        "key",
        "password",
        "passwd",
        "pass",
        "api",
        "auth",
        "value",
        "val",
        "here",
        "for",
        "test",
        "tests",
        "example",
        "me",
        "id",
        "client",
        "access",
        "refresh",
        "session",
        "bearer",
        "credential",
        "credentials",
        "private",
        "public",
        "cookie",
        "header",
    ];
    if WORDS.contains(&lowered) {
        return true;
    }
    if !lowered
        .bytes()
        .all(|b| b.is_ascii_lowercase() || matches!(b, b'_' | b'-'))
    {
        return false;
    }
    let mut has_word = false;
    let mut part_count = 0usize;
    for part in lowered.split(['_', '-']).filter(|p| !p.is_empty()) {
        part_count += 1;
        if WORDS.contains(&part) {
            has_word = true;
        } else if !NOUNS.contains(&part) {
            return false;
        }
    }
    has_word && part_count > 0
}

/// Whether `value` holds a single-brace template slot — `{}`, `{token}`,
/// `{pw:?}`, `{0}` — the interpolation of a Rust or Python format string,
/// which a program fills in. Like the angle-bracket slot, it needs its closing
/// brace, and its inside must read as a name or a format spec: braces around
/// anything else are characters of a literal. Escaped `{{` pairs are skipped
/// so double-brace substrings inside a secret do not trigger single-brace
/// exemption. One pass, so a value of unclosed braces costs no more than its
/// length.
fn has_brace_slot(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut open = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'{' && bytes.get(i + 1) == Some(&b'{') {
            open = false;
            i += 2;
            continue;
        }
        match b {
            b'{' => open = true,
            b'}' if open => return true,
            _ if open
                && !(b.is_ascii_alphanumeric()
                    || matches!(b, b'_' | b'.' | b':' | b'?' | b'#')) =>
            {
                open = false;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// Whether the `:` at `colon` opens a type annotation rather than a value:
/// `MIN_TOKEN_INTERVAL: Duration = …`, `let token: String = …`, a parameter
/// `token_delay: Duration)`, a field `password: Password,`. The name before
/// the colon is a credential's; what follows it is a type, and reading that
/// type as the literal assigned flagged `Duration` as a token.
///
/// A type followed by `=` is annotated whatever it looks like. One followed by
/// `)`, `,`, `;` or `{` is only when it reads as a capitalised name of words,
/// because a YAML flow mapping writes a password the same way.
fn annotates_a_type(line: &str, colon: usize) -> bool {
    /// Longest type read. A type is short; the bound keeps a line of `:`s
    /// from being rescanned to its end at every one of them.
    const MAX_TYPE_LEN: usize = 128;
    let rest = line[colon + 1..].trim_start();
    let scan = &rest.as_bytes()[..rest.len().min(MAX_TYPE_LEN + 1)];
    let len = scan
        .iter()
        .position(|&b| {
            !(b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b':' | b'<' | b'>' | b'&' | b'[' | b']' | b'*'))
        })
        .unwrap_or(scan.len());
    if len == 0 || len > MAX_TYPE_LEN {
        return false;
    }
    let ty = &rest[..len];
    let after = rest[len..].trim_start();
    // Spaced: `QWxhZGRpbg=`, a base64 value's own padding, is glued to it.
    let spaced = after.len() < rest.len() - len;
    let assigned = spaced && after.starts_with('=') && !after[1..].starts_with(['=', '>']);
    let named_type = after.starts_with([')', ',', ';', '{'])
        && ty.starts_with(|c: char| c.is_ascii_uppercase())
        && reads_as_words(ty, 1);
    assigned || named_type
}

/// Policy for suppressing assignment separators (`=`, `:`) inside template
/// delimiters on a line.
///
/// Balanced, closed `${...}` parameter expansions outside comments are always
/// suppressed. Unquoted `{{...}}` collides with Go composite literals
/// (`[]Cred{{Password: "..."}}`) and JSX object props (`config={{ apiKey: "..." }}`),
/// so `{{...}}` suppression is opt-in for dedicated template files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TemplatePolicy {
    /// Suppress only balanced `${...}` expansions (default for raw text and
    /// programming-language source files).
    #[default]
    DollarBraceOnly,
    /// Suppress balanced `${...}` expansions and closed `{{...}}` blocks (for
    /// dedicated template files such as `.tmpl`, `.gotmpl`, `.j2`, `.hbs`).
    AllowDoubleBrace,
}

/// Configuration for secret scanning and redaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct ScanOptions {
    /// Whether closed `{{...}}` blocks suppress interior `=` and `:` separators.
    pub templates: TemplatePolicy,
    /// How much the detectors excuse. Only [`RedactionMode::StrictEgress`]
    /// changes what the `*_with_options` functions do: it turns off the
    /// placeholder excuses. [`RedactionMode::Full`] is a separate pipeline,
    /// reached through the `*_with_mode` functions, and reads here as the
    /// default.
    pub mode: RedactionMode,
}

impl ScanOptions {
    /// Default fail-closed scan options for raw text and source files.
    pub const fn new() -> Self {
        Self {
            templates: TemplatePolicy::DollarBraceOnly,
            mode: RedactionMode::HighConfidence,
        }
    }

    /// Returns a copy of these options with the given [`TemplatePolicy`].
    pub const fn with_templates(mut self, templates: TemplatePolicy) -> Self {
        self.templates = templates;
        self
    }

    /// Returns a copy of these options with the given [`RedactionMode`].
    pub const fn with_mode(mut self, mode: RedactionMode) -> Self {
        self.mode = mode;
        self
    }

    /// Whether these options ask for [`RedactionMode::StrictEgress`].
    const fn is_strict(self) -> bool {
        matches!(self.mode, RedactionMode::StrictEgress)
    }

    /// Whether `value` is left alone as a stand-in for a credential. Outside
    /// strict egress that is anything [`is_placeholder`] accepts; under it,
    /// only one of this crate's own redaction markers.
    fn excuses_placeholder(self, value: &str) -> bool {
        if self.is_strict() {
            is_redaction_marker(value)
        } else {
            is_placeholder(value)
        }
    }
}

/// Controls how aggressively secrets are detected and redacted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RedactionMode {
    /// High-confidence vendor and contextual detection (low false-positive
    /// rate; safe for source-code secret gates like `dc-verify` and
    /// `leak_scan`).
    #[default]
    HighConfidence,
    /// Full contextual redaction for logs, command lines, headers, and ledger
    /// records: strips PEM private key bodies, `Authorization` and
    /// `Cookie`/`Set-Cookie` headers, URL passwords/userinfo tokens, named
    /// credential assignments, and shell secret flags in addition to vendor
    /// tokens.
    Full,
    /// Fail-closed profile for text that is about to leave the machine
    /// (`dcredact`, the evidence `dc-verify` quotes in a report). It runs the
    /// [`RedactionMode::HighConfidence`] detectors with their placeholder
    /// excuses turned off: a value assigned to a credential name, a URL
    /// password, a cookie or an auth header is withheld even when it looks
    /// like a template, a shell expansion or a documented fake
    /// (`"<prod-token-9f8e>"`, `"{{live_key_9f8e}}"`, `"fake-password-123"`).
    /// It also withholds the whole value of an `Authorization`, `Cookie` or
    /// `Set-Cookie` header whatever its scheme or shape, and the rest of the
    /// line after a quote that opens a credential's value and never closes.
    /// Only this crate's own redaction markers are excused, so the output is
    /// stable when redacted again. Unlike [`RedactionMode::Full`] it leaves a
    /// reference alone: `password = get_password()` is not a literal.
    StrictEgress,
}

/// Redacts credentials in `text` according to `mode`.
pub fn redact_secrets_with_mode(text: &str, mode: RedactionMode) -> String {
    match mode {
        RedactionMode::HighConfidence => redact_secrets(text),
        RedactionMode::Full => redact_contextual(text),
        RedactionMode::StrictEgress => {
            redact_secrets_with_options(text, ScanOptions::new().with_mode(mode))
        }
    }
}

/// [`redact_secrets_report`] according to `mode`.
///
/// [`RedactionMode::Full`] has no per-span account to give: its `spans` is 1
/// when anything was replaced and 0 otherwise, and its `kinds` names the first
/// shape found on each line.
pub fn redact_secrets_report_with_mode(text: &str, mode: RedactionMode) -> RedactionReport {
    match mode {
        RedactionMode::HighConfidence => redact_secrets_report(text),
        RedactionMode::Full => {
            let redacted = redact_contextual(text);
            let spans = usize::from(redacted != text);
            let kinds = if spans > 0 {
                text.lines()
                    .filter_map(|line| find_secret_with_mode(line, RedactionMode::Full))
                    .map(|found| found.name)
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
            RedactionReport {
                text: redacted,
                spans,
                kinds,
            }
        }
        RedactionMode::StrictEgress => {
            redact_secrets_report_with_options(text, ScanOptions::new().with_mode(mode))
        }
    }
}

/// Searches `line` for a credential according to `mode`.
pub fn find_secret_with_mode(line: &str, mode: RedactionMode) -> Option<SecretMatch> {
    match mode {
        RedactionMode::HighConfidence => find_secret(line),
        RedactionMode::Full => {
            find_secret(line).or_else(|| contextual::find_contextual_secret(line))
        }
        RedactionMode::StrictEgress => {
            find_secret_with_options(line, ScanOptions::new().with_mode(mode))
        }
    }
}

/// Reports whether `text` carries any credential under `mode`.
pub fn contains_secret_with_mode(text: &str, mode: RedactionMode) -> bool {
    match mode {
        RedactionMode::HighConfidence => contains_secret(text),
        RedactionMode::Full => {
            contains_secret(text)
                || text
                    .lines()
                    .any(|line| contextual::find_contextual_secret(line).is_some())
        }
        RedactionMode::StrictEgress => {
            contains_secret_with_options(text, ScanOptions::new().with_mode(mode))
        }
    }
}

/// A credential found on a line: which shape it has, and the token rendered
/// the way every report shows it — the identifying prefix, then its length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretMatch {
    /// The vendor shape, e.g. `"github personal access token"`.
    pub name: &'static str,
    /// The token with everything after its prefix withheld.
    pub redacted: String,
}

/// Returns the first credential shape, in table order, that `line` carries.
///
/// The single seam through which every consumer — the secret gate, and the
/// evidence builder every other gate routes its quotes through — decides what
/// counts as a credential. Two shapes share one rule set or they disagree
/// about where secrets are, which is how a key redacted by one gate leaks out
/// of another's evidence field. Table order is what makes the most specific
/// vendor win when one prefix starts another.
pub fn find_secret(line: &str) -> Option<SecretMatch> {
    find_secret_with_options(line, ScanOptions::default())
}

/// [`find_secret`] with explicit [`ScanOptions`] (such as enabling `{{...}}`
/// template suppression for dedicated template files).
pub fn find_secret_with_options(line: &str, options: ScanOptions) -> Option<SecretMatch> {
    if let Some((name, span, keep)) = detections(line, options).next() {
        return Some(SecretMatch {
            name,
            redacted: redact(&line[span], keep),
        });
    }
    // Nothing on the original line. Scan the unified shadow view (same-line
    // quoted joins and bounded URL/JSON decoding).
    let shadow = build_shadow_view(line)?;
    let boundary = |p: usize| shadow.is_piece_start(p);
    detections_at(&shadow.shadow, &boundary, options)
        .find(|(_, span, _)| shadow.accepts(span))
        .map(|(name, span, keep)| SecretMatch {
            name,
            redacted: redact(&shadow.shadow[span], keep),
        })
}

/// Redacts vendor-shaped credentials in an arbitrary string.
///
/// GitPulse's action ledger is the caller this exists for. It redacts at write
/// time rather than at display time: display-time redaction protects the screen
/// and nothing else, because the secret is already on disk.
///
/// Each match is replaced with the same prefix-preserving rendering the secret
/// gate reports. A token is replaced wherever it appears, not only at its
/// first occurrence.
pub fn redact_secrets(text: &str) -> String {
    redact_secrets_with_options(text, ScanOptions::default())
}

/// [`redact_secrets`] with explicit [`ScanOptions`].
pub fn redact_secrets_with_options(text: &str, options: ScanOptions) -> String {
    redact_text(text, options, None)
}

/// What [`redact_secrets_report`] answers: the redacted text and an exact
/// account of what was replaced in it.
///
/// `non_exhaustive`: fields may be added later without breaking a vendored copy.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RedactionReport {
    /// Exactly [`redact_secrets`]`(text)`, byte for byte.
    pub text: String,
    /// Replacements made, counting every merged span of every pass. A line
    /// that never converged and was redacted whole counts that whole-line
    /// replacement as one more span.
    pub spans: usize,
    /// Every vendor shape a detection matched, sorted and de-duplicated. A
    /// shape whose match overlapped another's, and so shared its span, is
    /// still named.
    pub kinds: Vec<&'static str>,
}

/// [`redact_secrets`] that also reports how many spans it replaced and which
/// shapes it matched, where [`find_secret`] names only the first shape on a
/// line. Additive: the output text is identical to `redact_secrets`.
pub fn redact_secrets_report(text: &str) -> RedactionReport {
    redact_secrets_report_with_options(text, ScanOptions::default())
}

/// [`redact_secrets_report`] with explicit [`ScanOptions`].
pub fn redact_secrets_report_with_options(text: &str, options: ScanOptions) -> RedactionReport {
    let mut tally = Tally::default();
    let text = redact_text(text, options, Some(&mut tally));
    RedactionReport {
        text,
        spans: tally.spans,
        kinds: tally.kinds.into_iter().collect(),
    }
}

/// What a report accumulates while a redaction runs.
#[derive(Default)]
struct Tally {
    spans: usize,
    kinds: std::collections::BTreeSet<&'static str>,
}

fn redact_text(text: &str, options: ScanOptions, mut tally: Option<&mut Tally>) -> String {
    // One line at a time, as `contains_secret` reads, plus cross-line state for
    // PEM private-key blocks so base64 body lines between a private-key header
    // and its matching footer (or EOF, failing closed) are redacted without
    // altering line endings or breaking single-line template detection.
    let mut out = String::with_capacity(text.len());
    let mut in_pem_block = false;
    let mut pem_diff_mode = false;
    for segment in text.split_inclusive('\n') {
        let line = segment.trim_suffix('\n');
        let line = line.trim_suffix('\r');
        if in_pem_block {
            if let Some(footer_end) = first_pem_private_footer_end(line, 0) {
                out.push_str(&redact_pem_segment(&line[..footer_end], pem_diff_mode));
                let tail = &line[footer_end..];
                if !tail.is_empty() {
                    out.push_str(&redact_line(tail, options, tally.as_deref_mut()));
                }
                in_pem_block = opens_unclosed_pem_block(tail);
                pem_diff_mode = in_pem_block && is_diff_prefixed_pem_header(tail);
            } else {
                out.push_str(&redact_pem_segment(line, pem_diff_mode));
            }
        } else {
            out.push_str(&redact_line(line, options, tally.as_deref_mut()));
            if opens_unclosed_pem_block(line) {
                in_pem_block = true;
                pem_diff_mode = is_diff_prefixed_pem_header(line);
            }
        }
        out.push_str(&segment[line.len()..]);
    }
    out
}

/// Passes [`redact_line`] makes before it stops trusting the detectors to
/// converge. Each pass replaces original text with a marker no detector reads,
/// so a line converges in at most as many passes as it has nested credentials;
/// the cap bounds the work on a line built to defeat that.
const MAX_REDACTION_PASSES: usize = 16;

/// [`redact_secrets`] for one line, repeated until a pass finds nothing.
///
/// One pass is not enough. A credential can hide a neighbour: two JWTs joined
/// by `-` are one dotted run, only the second has exactly two dots after it,
/// and once it is redacted the first is a JWT on its own — left in the clear by
/// a single pass. Redaction must leave nothing a scan would still stop, so it
/// runs until a scan stops nothing. A line that has not converged at the cap
/// is redacted whole: fail closed, never return a line still carrying one.
fn redact_line(line: &str, options: ScanOptions, mut tally: Option<&mut Tally>) -> String {
    let mut text = redact_pass(line, options, tally.as_deref_mut());
    if text == line {
        return text;
    }
    for _ in 1..MAX_REDACTION_PASSES {
        let next = redact_pass(&text, options, tally.as_deref_mut());
        if next == text {
            return text;
        }
        text = next;
    }
    if let Some(tally) = tally {
        tally.spans += 1;
    }
    redact(line, 0)
}

/// One redaction pass over a line: every detection, overlaps merged.
///
/// Detections are found on the line as written and, when the line holds a
/// same-line join, on the joined copy (only matches that cross pieces). They
/// are merged in line coordinates exactly as a line with no join is, and a
/// merged span's marker is rendered from the whole merged text, so a line
/// with no join comes out byte for byte as it always did.
fn redact_pass(text: &str, options: ScanOptions, mut tally: Option<&mut Tally>) -> String {
    // (span in `text`, bytes kept, found on the joined copy)
    let mut hits: Vec<(std::ops::Range<usize>, usize, bool)> = Vec::new();
    for (name, span, keep) in detections(text, options) {
        if let Some(tally) = tally.as_deref_mut() {
            tally.kinds.insert(name);
        }
        hits.push((span, keep, false));
    }
    let shadow = build_shadow_view(text);
    if let Some(shadow) = &shadow {
        let boundary = |p: usize| shadow.is_piece_start(p);
        for (name, span, keep) in detections_at(&shadow.shadow, &boundary, options) {
            if !shadow.accepts(&span) {
                continue;
            }
            if let Some(tally) = tally.as_deref_mut() {
                tally.kinds.insert(name);
            }
            match shadow.orig_range(&span) {
                Some(orig) if orig.end <= text.len() => hits.push((orig, keep, true)),
                // A span that cannot be placed on the line is still a
                // credential: redact the line whole rather than leave it.
                _ => {
                    if let Some(tally) = tally {
                        tally.spans += 1;
                    }
                    return redact(text, 0);
                }
            }
        }
    }
    // Preserve byte offsets until every family has been checked. Sorting and
    // merging overlaps keeps the most specific prefix at a shared start and
    // prevents replacement text from being interpreted as another credential.
    // The prefix is chosen before the length: a vendor key and a context match
    // that start together merge into the longer span, and that span still
    // shows the vendor's prefix, which says what leaked and nothing more.
    hits.sort_by_key(|(span, keep, _)| {
        (
            span.start,
            std::cmp::Reverse(*keep),
            std::cmp::Reverse(span.end),
        )
    });
    let mut merged: Vec<(std::ops::Range<usize>, usize, bool)> = Vec::new();
    for (span, keep, on_copy) in hits {
        if let Some((previous, _, previous_on_copy)) = merged.last_mut()
            && span.start < previous.end
        {
            previous.end = previous.end.max(span.end);
            *previous_on_copy |= on_copy;
            continue;
        }
        merged.push((span, keep, on_copy));
    }
    if let Some(tally) = tally {
        tally.spans += merged.len();
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (span, keep, on_copy) in merged {
        // Widened, never narrowed, to character boundaries: a bad span may
        // redact too much of a line, and cannot leave part of one in the clear.
        let mut start = span.start.min(text.len());
        while !text.is_char_boundary(start) {
            start -= 1;
        }
        let mut end = span.end.min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        let start = start.max(copied);
        out.push_str(&text[copied..start]);
        match &shadow {
            Some(shadow) if on_copy => {
                out.push_str(&redact(shadow.shadow_text(start, end), keep));
            }
            _ => out.push_str(&redact(&text[start..end], keep)),
        }
        copied = end;
    }
    out.push_str(&text[copied..]);
    out
}

/// Reports whether `text` carries anything the secret gate would stop.
///
/// Callers that must *refuse* rather than redact use this: a value that cannot
/// be safely stored is not the same as one that was stored redacted.
pub fn contains_secret(text: &str) -> bool {
    contains_secret_with_options(text, ScanOptions::default())
}

/// [`contains_secret`] with explicit [`ScanOptions`].
pub fn contains_secret_with_options(text: &str, options: ScanOptions) -> bool {
    text.lines().any(|line| {
        detections(line, options).next().is_some()
            || build_shadow_view(line).is_some_and(|shadow| {
                let boundary = |p: usize| shadow.is_piece_start(p);
                detections_at(&shadow.shadow, &boundary, options)
                    .any(|(_, span, _)| shadow.accepts(&span))
            })
    })
}

/// redact keeps the identifying prefix and hides the rest.
fn redact(token: &str, keep: usize) -> String {
    let mut keep = keep.min(token.len());
    while keep > 0 && !token.is_char_boundary(keep) {
        keep -= 1;
    }
    format!("{}… ({} chars)", &token[..keep], token.len())
}

#[cfg(test)]
mod redaction_tests {
    use super::*;

    /// A fixture written so that its source line is not a credential:
    /// `masked` is the value with a `¦` placed where it breaks the shape a
    /// detector reads — a key's separator, a URL's `://`, a client's name, a
    /// JWT's `eyJ` — and the value under test is `masked` without it. See
    /// `no_line_of_src_is_flagged_by_find_secret`. The string is leaked so a
    /// fixture is a `&'static str` like the literal it stands for.
    fn fixture(masked: &str) -> &'static str {
        assert!(
            masked.contains('¦'),
            "a fixture must carry its mask: {masked}"
        );
        Box::leak(masked.replace('¦', "").into_boxed_str())
    }

    /// A GitHub classic token shape, split so that no source line is one (see
    /// `no_line_of_this_file_is_itself_a_vendor_token`).
    const GITHUB_TOKEN: &str = concat!("ghp_", "0123456789abcdefghijklmnopqrstuvwxyzA");

    #[test]
    fn report_counts_every_span_and_names_every_shape_on_one_line() {
        let aws = concat!("AK", "IAQYPD7W3KXN2MZB5T");
        let text = format!("A={GITHUB_TOKEN} B={aws}\nplain\nC={GITHUB_TOKEN}\n");
        let report = redact_secrets_report(&text);
        assert_eq!(report.text, redact_secrets(&text));
        assert_eq!(report.spans, 3, "{}", report.text);
        assert_eq!(
            report.kinds,
            vec!["aws access key id", "github personal access token"]
        );
        let clean = redact_secrets_report("nothing here\n");
        assert_eq!((clean.spans, clean.kinds.len()), (0, 0));
    }

    #[test]
    fn redacts_a_credential_in_an_argv_line() {
        let argv =
            format!(r#"["git","push","https://x-access-token:{GITHUB_TOKEN}@github.com/o/r"]"#);
        let out = redact_secrets(&argv);
        assert!(!out.contains(GITHUB_TOKEN), "{out}");
        assert!(
            out.contains("ghp_"),
            "the shape is still identifiable: {out}"
        );
        assert!(out.contains("chars)"), "the length is reported: {out}");
    }

    #[test]
    fn leaves_ordinary_text_byte_for_byte_alone() {
        for ordinary in [
            "git commit -m 'fix the task-runner and disk-cache'",
            "cargo test --workspace",
            "",
            "no credentials here at all",
        ] {
            assert_eq!(redact_secrets(ordinary), ordinary, "rewrote {ordinary:?}");
        }
    }

    #[test]
    fn redacts_every_occurrence_not_just_the_first() {
        let key = GITHUB_TOKEN;
        let text = format!("{key} and again {key}");
        let out = redact_secrets(&text);
        assert!(!out.contains(key), "a repeated key survived: {out}");
    }

    #[test]
    fn contains_secret_agrees_with_redaction() {
        let key = GITHUB_TOKEN;
        assert!(contains_secret(key));
        assert!(!contains_secret("cargo build --release"));
        assert_ne!(redact_secrets(key), key);
        assert_eq!(redact_secrets("cargo build"), "cargo build");
    }

    /// Google's OAuth tokens, in the shapes Google's own documentation prints
    /// them, with `FAKE` bodies of the same length and alphabet. A CLI that
    /// talks to Google — `gcloud`, `firebase` — can echo one in an error or a
    /// debug line, and with no JSON key beside it nothing named it a
    /// credential.
    #[test]
    fn google_oauth_tokens_are_found_and_redacted() {
        let access = concat!(
            "ya",
            "29.FAKE6fakeT-okenNotReal0123_abcDEF_ghIJ01k85nHq39HE3C2LTrFAKE"
        );
        let downscoped = concat!("ya", "29.dr.FAKEfak-123456789abcdefghijKLMNOP");
        let refresh = concat!("1/", "/FAKEfakeRefreshTokenNotReal01k-259FAKEfake");
        for (token, name) in [
            (access, "google oauth access token"),
            (downscoped, "google oauth access token"),
            (refresh, "google oauth refresh token"),
        ] {
            for line in [
                token.to_string(),
                format!("Authorization: Bearer {token}"),
                format!("refresh={token}; next"),
                format!("token ({token})."),
            ] {
                assert_eq!(find_secret(&line).map(|m| m.name), Some(name), "{line}");
                let out = redact_secrets(&line);
                assert!(!out.contains(token), "{out}");
            }
        }
    }

    /// `1//` is a short prefix, and a path or URL contains it: the refresh
    /// token's body is letters, digits, `-` and `_`, so a run with a `/` or a
    /// `.` in it is not one, and neither is anything under the floor.
    #[test]
    fn a_double_slash_path_is_not_a_google_refresh_token() {
        for ordinary in [
            "curl http://127.0.0.1//api/v1/projects/scholarlm/backends/list?page=2",
            "gs://bucket-1//some/long/object/key/that/keeps/going/for/a/while",
            "x = n1//2 + 1//3",
            "print(total // 1//len(items_in_the_very_long_named_collection))",
            concat!("id 1/", "/0f8fad5b-d9cb-469f-a165-70867728950e"),
            "file:///Users/me/1//Library/Application Support/Something/Longer",
        ] {
            assert_eq!(find_secret(ordinary), None, "{ordinary}");
            assert_eq!(redact_secrets(ordinary), ordinary, "{ordinary}");
        }
    }

    /// Each context detector on the literal it exists for, and on the
    /// reference to a credential that must not be mistaken for one.
    #[test]
    fn context_detectors_find_literals_and_leave_references_alone() {
        for (line, name) in [
            (
                fixture(r#"password¦ = "Tr0ub4dor&3xample""#),
                "credential assigned to a named key",
            ),
            (
                fixture(r#"password¦ = "pässwörd""#),
                "credential assigned to a named key",
            ),
            (
                fixture("PGPASSWORD¦=xv9Lq2Rt7pW3 psql -h db"),
                "credential assigned to a named key",
            ),
            (
                fixture(r#"const ADMIN_PASSWORD: &str ¦= "Wint3r!sComing2026";"#),
                "credential assigned to a named key",
            ),
            (
                fixture(r#"val apiToken: String ¦= "a7Hk29LmQp3ZxW8vRt5N""#),
                "credential assigned to a named key",
            ),
            (
                fixture(r#"  "apiKey"¦: "AbC123dEf456GhI789jKl0","#),
                "credential assigned to a named key",
            ),
            (
                fixture("discord_token¦: MTIzNDU2Nzg5MDEy.GhIjKl.MnOpQrStUvWxYz012345"),
                "credential assigned to a named key",
            ),
            (
                fixture("DATABASE_URL=postgres:¦//app:s3cr3tPassw0rd@db:5432/app"),
                "password in a url",
            ),
            (
                fixture(r#"{"Authorization": "Bear¦er 9f8e7d6c5b4a39281706f5e4d3c2b1a0"}"#),
                "http authorization credential",
            ),
            (
                fixture(r#"auth = "Bas¦ic dXNlcjpwYXNzd29yZA==""#),
                "http authorization credential",
            ),
            (
                fixture("eyJhbGciOiJIUzI1NiJ9.ey¦JzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w"),
                "json web token",
            ),
        ] {
            assert_eq!(find_secret(line).map(|m| m.name), Some(name), "{line}");
            assert!(contains_secret(line), "{line}");
        }
        for line in [
            r#"api_key = os.environ["OPENAI_API_KEY"]"#,
            r#"token := os.Getenv("GITHUB_TOKEN")"#,
            "api_key: ${API_KEY:?missing}",
            "auth_method: oauth2_client_credentials",
            "auth = BearerAuth(token=settings.api_token)",
            r#"token_type = "Bearer""#,
            "password_reset_token_ttl = 3600",
            r#"secret_name = "prod/db/credentials""#,
            r#"token = "fake-token-for-tests""#,
            r#"  "tokenizer": "cl100k_base","#,
            "TOKENIZERS_PARALLELISM=false",
            r#"curl -H "Authorization: Bearer ${TOKEN}""#,
            "DATABASE_URL=postgres://${DB_USER}:${DB_PASS}@db:5432/app",
            "if password == stored_password:",
            "Basic auth is configured in settings.py",
            r#"pub const ALLOW_STUB_MARKER: &str = "allow-stub";"#,
            r#"пароль = "значение""#,
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
    }

    /// A password on a command line, in the spellings the clients accept: the
    /// attached `-p<pw>` of the MySQL family, `sshpass -p <pw>`, and
    /// `--password=<pw>` (which the named-key detector reads).
    #[test]
    fn command_line_passwords_are_found_and_prompts_are_not() {
        for line in [
            fixture("mys¦ql -u root -pS3cretRootPw appdb"),
            fixture("mysqld¦ump --user=app -pDumpP4ss2026 shop > shop.sql"),
            fixture("/usr/bin/mari¦adb -h db -pM4riaPassw0rd"),
            fixture("sshp¦ass -p Tr0ub4dor3x ssh deploy@host"),
            fixture("psql --password¦=xv9Lq2Rt7pW3 -h db"),
        ] {
            assert!(contains_secret(line), "{line}");
            let once = redact_secrets(line);
            assert_eq!(redact_secrets(&once), once, "not idempotent: {once}");
        }
        for line in [
            "mysql -u root -p appdb",
            "mysql -u root -p\"$MYSQL_PWD\" appdb",
            "mysql -u root -p${DB_PASS}",
            "grep -pattern file.txt",
            "mkdir -p build/output/dir",
            "cp -preserve a b",
            "sshpass -p \"$PASS\" ssh host",
            "sshpass -f ~/.pw ssh host",
        ] {
            assert!(!contains_secret(line), "{line}");
        }
    }

    /// A URL password is a secret at any length, unless it is a generic word
    /// or repeats the user name — a documented default such as RabbitMQ's
    /// `guest:guest`.
    ///
    /// Vendors' published example credentials are *not* excused, and that is
    /// deliberate: this repository's own gate tests plant AWS's
    /// documented example key ID (the one ending `EXAMPLE`) as the canonical
    /// way to prove the scanner fires
    /// without committing a real key (dc/dcverify/client_interop_test.go,
    /// devcouncil/stopgate/rigor_end_to_end_test.go). Judged by shape, they
    /// are what a credential looks like.
    #[test]
    fn default_logins_are_not_credentials_and_published_examples_are() {
        for line in [
            r#"rabbit = "amqp://guest:guest@localhost:5672/""#,
            "postgres://user:pass@localhost:5432/app",
            "redis://default:password@cache:6379",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
        for line in [
            concat!(r#"aws_access_key_id = "AKIA"#, r#"IOSFODNN7EXAMPLE""#),
            fixture(r#"aws_secret_access_key¦ = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY""#),
            concat!(
                r#"WEBHOOK = "https://hooks.slack.com/services/"#,
                r#"T00000000/B00000000/XXXXXXXXXXXXXXXXXXXXXXXX""#
            ),
            fixture("postgres:¦//app:hunter2@prod-db.internal:5432/app"),
            fixture("amqp:¦//app:z9@mq:5672/"),
        ] {
            assert!(find_secret(line).is_some(), "{line}");
        }
    }

    #[test]
    fn context_matches_redact_their_value_and_redaction_is_idempotent() {
        for (line, value) in [
            (
                fixture(r#"password¦ = "Tr0ub4dor&3xample""#),
                "Tr0ub4dor&3xample",
            ),
            (
                fixture("DB_PASSWORD¦=correcthorsebatterystaple"),
                "correcthorsebatterystaple",
            ),
            (
                fixture("redis:¦//:9xYzQ8wVu7tS6rQ5@cache:6379/0"),
                "9xYzQ8wVu7tS6rQ5",
            ),
            (
                fixture("Authorization: Tok¦en 9944b09199c62bcf9418ad846dd0e4bbdfc6ee4b"),
                "9944b09199c62bcf9418ad846dd0e4bbdfc6ee4b",
            ),
        ] {
            let once = redact_secrets(line);
            assert!(!once.contains(value), "{line} -> {once}");
            assert_eq!(redact_secrets(&once), once, "not idempotent: {once}");
            assert!(
                !contains_secret(&once),
                "redaction output reads as a secret: {once}"
            );
        }
    }

    /// Every detector slices by byte offset. A multi-byte character at any
    /// position of a line that reaches them must not land a slice inside it:
    /// a panic here is a crashed gate and a crashed ledger writer.
    #[test]
    fn no_character_at_any_position_panics_a_detector() {
        let lines = [
            fixture(r#"password¦ = "Tr0ub4dor&3xample""#),
            fixture("PGPASSWORD¦=xv9Lq2Rt7pW3 psql"),
            r#"const K: &str = "Wint3r!sComing2026";"#,
            fixture("redis:¦//:9xYzQ8wVu7tS6rQ5@cache:6379/0"),
            fixture("Authorization: Bas¦ic dXNlcjpwYXNzd29yZA=="),
            fixture("eyJhbGciOiJIUzI1NiJ9.ey¦JzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w"),
            "api_key: ${API_KEY:?missing}",
            concat!("-----BEGIN RSA PRIVATE", " KEY-----"),
            fixture("mys¦ql -u root -p\"S3cretRootPw\" db | sshp¦ass -p Tr0ub4dor3x ssh h"),
        ];
        for line in lines {
            let boundaries: Vec<usize> = line
                .char_indices()
                .map(|(i, _)| i)
                .chain([line.len()])
                .collect();
            for at in boundaries {
                for ch in ['ь', '…', '😀', '\u{a0}'] {
                    let mut probe = String::with_capacity(line.len() + 4);
                    probe.push_str(&line[..at]);
                    probe.push(ch);
                    probe.push_str(&line[at..]);
                    let _ = find_secret(&probe);
                    let _ = contains_secret(&probe);
                    let _ = redact_secrets(&probe);
                }
            }
        }
    }

    /// Every detector reads one line, and so does redaction. When
    /// `redact_secrets` read a whole multi-line text as one line, a `${` on an
    /// earlier line made a later `password = "…"` look like template syntax:
    /// `contains_secret` saw the password and the redacted text still held it.
    #[test]
    fn redaction_judges_each_line_on_its_own() {
        for text in [
            "echo \"${\"\npassword = \"Tr0ub4dor3xample\"\n",
            "{{ header }}\r\napi_key: Xk29LmQp3ZxW8vRt5N\r\n",
            fixture("run:\n  - echo ${\n  - PGPASSWORD¦=xv9Lq2Rt7pW3 psql"),
        ] {
            assert!(contains_secret(text), "{text:?}");
            let out = redact_secrets(text);
            assert!(!contains_secret(&out), "{text:?} -> {out:?}");
            assert_eq!(
                out.matches('\n').count(),
                text.matches('\n').count(),
                "line structure changed: {out:?}"
            );
        }
        let clean = "a: ${\nb: }\r\nc = 1\n";
        assert_eq!(redact_secrets(clean), clean);
    }

    /// One added line can be a minified bundle. The named-key detector once
    /// scanned back over the whole line at every `:` and `=`, so a 400 KB line
    /// took tens of seconds and stalled the gate. Linear work finishes this in
    /// milliseconds; the bound is generous so a slow machine cannot flake it.
    #[test]
    fn a_long_line_is_scanned_in_linear_time() {
        let line = "a:1,".repeat(100_000);
        let started = std::time::Instant::now();
        assert!(!contains_secret(&line));
        assert_eq!(redact_secrets(&line), line);
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "400 KB of separators took {elapsed:?}"
        );
    }

    /// A value is redacted whole. An unquoted value used to end at any comma,
    /// and `-p` took its value up to whitespace inside shell quotes, so the
    /// redaction left the tail of the secret visible.
    #[test]
    fn a_secret_value_is_redacted_whole() {
        for (line, hidden, kept) in [
            (
                fixture("api_key¦: Ab1234567890Xy,zzzz"),
                vec!["Ab12", "zzzz"],
                "",
            ),
            (
                fixture("{api_key¦: Ab1234567890Xy, next: 1}"),
                vec!["Ab1234567890Xy"],
                ", next: 1}",
            ),
            (
                fixture("mys¦ql -u root -pS3cr3t\"x y\" appdb"),
                vec!["S3cr3t", "x y"],
                " appdb",
            ),
        ] {
            assert!(contains_secret(line), "{line}");
            let out = redact_secrets(line);
            for h in hidden {
                assert!(!out.contains(h), "{line} -> {out}");
            }
            assert!(out.ends_with(kept), "{line} -> {out}");
        }
    }

    /// Settings and names that sit under a credential-ish key and are not
    /// credentials. Each of these blocked a commit: a kebab-case setting, an
    /// identifier with a number on the end, a qualified type name, and a key
    /// that only begins with `password`.
    ///
    /// The textbook bearer example, `abc123def456ghi789` after the scheme, in a comment is *not* here: the
    /// corpus labels credentials by shape, published examples included, and
    /// its held-out set labels `AbC123dEf456GhI789jKl0` a secret.
    #[test]
    fn names_settings_and_examples_under_credential_keys_are_not_secrets() {
        for line in [
            "fetch(url, { credentials: 'same-origin' })",
            r#"  "auth": "github-actions","#,
            "auth: oidc-provider",
            r#"token: "refresh-token""#,
            "secret: my-app-secret",
            "passwordless: webauthn-v2",
            "token: v1.Token",
            "password: hashedPassword1",
            "user.password = hashed_password_2024",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
        // The same keys with literal values still are.
        for line in [
            fixture("secret¦: Tr0ub4dor-x9q"),
            fixture("token¦: v1.Xk29LmQp3ZxW8vRt5N"),
            fixture("password¦: Summer2024!x"),
            fixture("auth¦: dXNlcjpwYXNzd29yZDEyMw=="),
            fixture("DB_PASSWORD¦=correcthorsebatterystaple"),
            fixture("// Bearer token format: Bear¦er abc123def456ghi789"),
        ] {
            assert!(find_secret(line).is_some(), "{line}");
        }
    }

    #[test]
    fn redaction_output_carries_no_secret_of_its_own() {
        let key = GITHUB_TOKEN;
        let once = redact_secrets(key);
        assert_eq!(redact_secrets(&once), once);
        assert!(!contains_secret(&once));
    }

    /// This file is pushed to GitHub, whose push protection refuses a commit
    /// that carries a vendor-issued token shape, a vendor's documented
    /// placeholder included: it blocked Slack's `T00000000/B00000000/XXXX…`
    /// example in the test above, and every repository that vendors this
    /// crate inherits the block. So a vendor-prefixed fixture is written split
    /// with `concat!`, and no single source line matches [`SECRET_PATTERNS`]:
    /// the value under test is still a token, the text of the file is not.
    ///
    /// The context patterns (a password assigned to a named key, a URL's
    /// inline password) are not held to this; push protection matches vendor
    /// formats, and those fixtures read best whole.
    ///
    /// Only line numbers are reported, never the line, so a failure cannot
    /// itself print a token.
    #[test]
    fn no_line_of_this_file_is_itself_a_vendor_token() {
        let offenders: Vec<usize> = include_str!("lib.rs")
            .lines()
            .enumerate()
            .filter(|(_, line)| {
                SECRET_PATTERNS
                    .iter()
                    .any(|p| p.spans(line, &|_| false).next().is_some())
            })
            .map(|(i, _)| i + 1)
            .collect();
        assert!(
            offenders.is_empty(),
            "rust/dc-redact/src/lib.rs lines {offenders:?} carry a vendor token as written; \
             split each fixture with concat! so the source line does not"
        );
    }

    /// No line of this crate's source is a credential by its own rules — not
    /// only no vendor token, which the test above holds, but no assignment,
    /// URL password, authorization header, JWT or command-line password
    /// either. GitPulse vendors `src/` and its pre-push scan runs
    /// [`find_secret`] on every line, so a fixture written as a literal made
    /// it refuse its own branch. Every `src/` file is read, so a new module is
    /// held to this too. Only line numbers are reported, never the line.
    #[test]
    fn no_line_of_src_is_flagged_by_find_secret() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read src") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        walk(&src, &mut files);
        assert!(!files.is_empty(), "no source files under {}", src.display());
        let mut offenders = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file).expect("read source file");
            for (i, line) in text.lines().enumerate() {
                if find_secret(line).is_some() {
                    offenders.push(format!(
                        "{}:{}",
                        file.strip_prefix(&src).unwrap_or(file).display(),
                        i + 1
                    ));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "{} line(s) of dc-redact/src are flagged by find_secret: {offenders:?}; \
             write each fixture through `fixture(...)` with a `¦` breaking its shape",
            offenders.len()
        );
    }

    /// A key ends where a key's characters end, not only at a space, a quote
    /// or a comma. The families whose body must be letters and digits — AWS,
    /// the legacy OpenAI key, Shopify — read `(AKIA…)`, `` `AKIA…` ``,
    /// `AKIA…;` and a key closing a sentence as one token with the punctuation
    /// in it, failed the body check, and passed the gate whole.
    #[test]
    fn a_prefixed_key_ends_at_punctuation_not_only_at_whitespace() {
        let keys = [
            concat!("AKIA", "Q3EGRTWQKYZXN7M2PD"),
            concat!("ASIA", "Q3EGRTWQKYZXN7M2PD"),
            concat!("sk-", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0U1v2W3x4"),
            concat!("shpat_", "4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b9c"),
            concat!("ghp_", "Fx7Qa9Lm2Rt8Vw3Yz6Bc1Dn4Ej5Hk0Pq7Su"),
        ];
        let wrappers = [
            "({k})",
            "`{k}`",
            "{k};",
            "[{k}]",
            "{{{k}}}",
            "<{k}>",
            "the key is {k}.",
            "id: {k}:",
            "{k}|tee",
            "f({k}, x)",
            "{k}@host",
        ];
        for key in keys {
            for wrapper in wrappers {
                let line = wrapper
                    .replace("{k}", key)
                    .replace("{{", "{")
                    .replace("}}", "}");
                let line = if wrapper == "{{{k}}}" {
                    format!("{{{key}}}")
                } else {
                    line
                };
                assert!(contains_secret(&line), "missed: {wrapper}");
                let out = redact_secrets(&line);
                assert!(!out.contains(&key[key.len() - 12..]), "{wrapper} -> {out}");
            }
        }
        // A long kebab-case identifier that starts like a key still fails the
        // length floor once `Body::Alphanumeric` stops at `-`.
        for line in [
            concat!("sk-", "this-is-a-very-long-kebab-case-identifier-name-here"),
            "fn npm_scan_package_manifest_handles_scoped_names()",
        ] {
            assert!(!contains_secret(line), "flagged: {line}");
        }
        // Alphanumeric keys followed by punctuation (`/`, `-`, `_`, `=`, `+`)
        // stop at that punctuation and are redacted without eating the suffix.
        for (line, suffix) in [
            (concat!("AKIA", "Q3EGRTWQKYZXN7M2PD-suffix"), "-suffix"),
            (concat!("AKIA", "Q3EGRTWQKYZXN7M2PD/path"), "/path"),
            (concat!("AKIA", "Q3EGRTWQKYZXN7M2PD_tag"), "_tag"),
            (concat!("AKIA", "Q3EGRTWQKYZXN7M2PD=val"), "=val"),
            (concat!("AKIA", "Q3EGRTWQKYZXN7M2PD+extra"), "+extra"),
        ] {
            assert!(contains_secret(line), "missed: {line}");
            let out = redact_secrets(line);
            assert!(!out.contains("Q3EGRTWQKYZXN7M2PD"), "{line} -> {out}");
            assert!(out.ends_with(suffix), "{line} -> {out}");
        }
    }

    /// A private-key header is RFC 7468's shape: `-----BEGIN `, a label of
    /// printable ASCII other than `-`, then `-----`. Any text up to the next
    /// dashes used to pass, so a redacted header — which keeps `-----BEGIN` —
    /// joined a later `… PRIVATE KEY-----` into a new match, and the redacted
    /// text was flagged again. A header glued to the word before it was not
    /// read at all, and that unread header was what the redaction left behind.
    #[test]
    fn a_private_key_header_is_the_rfc_7468_shape() {
        let header = concat!("-----BEGIN RSA PRIVATE", " KEY-----");
        for line in [
            format!("{header}abc{header}"),
            format!("key0{header}"),
            format!("x {header} y {header}"),
        ] {
            assert!(contains_secret(&line), "missed: {line}");
            let out = redact_secrets(&line);
            assert!(!contains_secret(&out), "{line} -> {out} is still flagged");
            assert_eq!(redact_secrets(&out), out, "not idempotent: {line}");
        }
        for line in [
            concat!("-----BEGIN… (31 chars) RSA PRIVATE", " KEY-----"),
            concat!("-----BEGIN ", "CERTIFICATE-----"),
            concat!("-----BEGIN PUBLIC KEY----- not a ", "private key -----"),
        ] {
            assert!(!contains_secret(line), "flagged: {line}");
        }
    }

    #[test]
    fn multiline_pem_private_key_blocks_redact_body_and_footer() {
        let cases = [
            (
                "rsa",
                concat!("-----BEGIN RSA PRIVATE", " KEY-----"),
                concat!("-----END RSA PRIVATE", " KEY-----"),
            ),
            (
                "ec",
                concat!("-----BEGIN EC PRIVATE", " KEY-----"),
                concat!("-----END EC PRIVATE", " KEY-----"),
            ),
            (
                "openssh",
                concat!("-----BEGIN OPENSSH PRIVATE", " KEY-----"),
                concat!("-----END OPENSSH PRIVATE", " KEY-----"),
            ),
            (
                "pkcs8",
                concat!("-----BEGIN PRIVATE", " KEY-----"),
                concat!("-----END PRIVATE", " KEY-----"),
            ),
            (
                "pgp",
                concat!("-----BEGIN PGP PRIVATE", " KEY BLOCK-----"),
                concat!("-----END PGP PRIVATE", " KEY BLOCK-----"),
            ),
        ];

        for (label, header, footer) in cases {
            let body1 = "MIIEowIBAAKCAQEA0Z3VS5JJcds3xfn/ygWyF8PbnGy0AHB7Mhg";
            let body2 = "+abc1234567890SECRETKEYMATERIALxyz987654321==";
            let input = format!("before\n{header}\n{body1}\n{body2}\n{footer}\nafter\n");

            assert!(contains_secret(&input), "{label}: contains_secret missed");
            assert_eq!(
                find_secret(header).map(|m| m.name),
                Some("private key block"),
                "{label}: find_secret missed header"
            );

            let report = redact_secrets_report(&input);
            assert_eq!(report.text, redact_secrets(&input), "{label}");
            assert_eq!(report.spans, 1, "{label}: {}", report.text);
            assert_eq!(report.kinds, vec!["private key block"], "{label}");
            assert!(
                !report.text.contains(body1),
                "{label}: leaked body1: {}",
                report.text
            );
            assert!(
                !report.text.contains(body2),
                "{label}: leaked body2: {}",
                report.text
            );
            assert!(
                !report.text.contains(footer),
                "{label}: leaked footer: {}",
                report.text
            );
            assert!(
                report.text.starts_with("before\n"),
                "{label}: {}",
                report.text
            );
            assert!(
                report.text.ends_with("\nafter\n"),
                "{label}: {}",
                report.text
            );
            assert!(!contains_secret(&report.text), "{label}: still flagged");
            assert_eq!(
                redact_secrets(&report.text),
                report.text,
                "{label}: not idempotent"
            );
        }
    }

    #[test]
    fn multiline_pem_preserves_crlf_and_handles_diff_prefixes_and_unclosed_blocks() {
        let rsa_head = concat!("-----BEGIN RSA PRIVATE", " KEY-----");
        let rsa_end = concat!("-----END RSA PRIVATE", " KEY-----");
        let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC";

        // CRLF line endings survive redaction.
        let crlf = format!("{rsa_head}\r\n{body}\r\n{rsa_end}\r\nafter\r\n");
        let crlf_out = redact_secrets(&crlf);
        assert!(!crlf_out.contains(body), "{crlf_out:?}");
        assert!(crlf_out.ends_with("\r\nafter\r\n"), "{crlf_out:?}");
        assert_eq!(crlf_out.matches("\r\n").count(), 4, "{crlf_out:?}");
        assert_eq!(redact_secrets(&crlf_out), crlf_out);

        // Unified diff prefixed (+, -, space) PEM blocks.
        for prefix in ["+", "-", " "] {
            let diff = format!(
                "@@ -1,3 +1,3 @@\n{prefix}{rsa_head}\n{prefix}{body}\n{prefix}{rsa_end}\n normal context\n"
            );
            let report = redact_secrets_report(&diff);
            assert_eq!(report.spans, 1, "prefix={prefix:?}: {}", report.text);
            assert_eq!(report.kinds, vec!["private key block"]);
            assert!(
                !report.text.contains(body),
                "prefix={prefix:?}: {}",
                report.text
            );
            assert!(
                !report.text.contains(rsa_end),
                "prefix={prefix:?}: {}",
                report.text
            );
            assert!(
                report.text.contains("\n normal context\n"),
                "prefix={prefix:?}: context line damaged: {}",
                report.text
            );
            assert!(
                report.text.lines().nth(2).unwrap().starts_with(prefix),
                "prefix={prefix:?}: diff marker lost: {}",
                report.text
            );
            assert!(!contains_secret(&report.text));
            assert_eq!(redact_secrets(&report.text), report.text);
        }

        // Unclosed PEM block (e.g. truncated diff) fails closed through EOF.
        let unclosed = format!("+{rsa_head}\n+{body}\n+more_base64_key_material_here");
        let unclosed_report = redact_secrets_report(&unclosed);
        assert_eq!(unclosed_report.spans, 1);
        assert_eq!(unclosed_report.kinds, vec!["private key block"]);
        assert!(!unclosed_report.text.contains(body));
        assert!(
            !unclosed_report
                .text
                .contains("more_base64_key_material_here")
        );
        assert!(!contains_secret(&unclosed_report.text));
        assert_eq!(redact_secrets(&unclosed_report.text), unclosed_report.text);

        // Non-private PEM blocks (certificates, public keys) remain untouched.
        let cert = concat!(
            "-----BEGIN ",
            "CERTIFICATE-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A\n-----END ",
            "CERTIFICATE-----\n"
        );
        assert!(!contains_secret(cert));
        assert_eq!(redact_secrets(cert), cert);

        // Trailing secret on the footer line is also redacted.
        let trailing = format!("{rsa_head}\n{body}\n{rsa_end} val={GITHUB_TOKEN}\nclean\n");
        let trailing_report = redact_secrets_report(&trailing);
        assert!(!trailing_report.text.contains(body));
        assert!(!trailing_report.text.contains(GITHUB_TOKEN));
        assert!(trailing_report.text.ends_with("\nclean\n"));
        assert_eq!(trailing_report.spans, 2);
        assert_eq!(
            trailing_report.kinds,
            vec!["github personal access token", "private key block"]
        );
    }

    #[test]
    fn single_line_json_escaped_truncated_and_inline_pem_keys_redact_without_leaks() {
        let ec_head = concat!("-----BEGIN EC PRIVATE", " KEY-----");
        let ec_end = concat!("-----END EC PRIVATE", " KEY-----");
        let rsa_head = concat!("-----BEGIN RSA PRIVATE", " KEY-----");
        let rsa_end = concat!("-----END RSA PRIVATE", " KEY-----");
        let pkcs8_head = concat!("-----BEGIN PRIVATE", " KEY-----");
        let pkcs8_end = concat!("-----END PRIVATE", " KEY-----");
        let body = "MHcCAQEEIExampleSecretKeyMaterial0123456789abcdef+/==";

        // 1. JSON-escaped EC private key preserves valid JSON and adjacent fields.
        let json_escaped = format!(
            r#"{{"type":"service_account","private_key":"{ec_head}\n{body}\n{ec_end}\n","client_email":"sa@example.iam.gserviceaccount.com"}}"#
        );
        assert!(contains_secret(&json_escaped));
        let json_out = redact_secrets(&json_escaped);
        assert!(!json_out.contains(body), "leaked body: {json_out}");
        assert!(!json_out.contains(ec_end), "leaked footer: {json_out}");
        assert!(
            json_out.contains(r#""client_email":"sa@example.iam.gserviceaccount.com""#),
            "adjacent JSON field damaged: {json_out}"
        );
        assert!(!contains_secret(&json_out), "still flagged: {json_out}");
        assert_eq!(redact_secrets(&json_out), json_out, "not idempotent");

        // 2. Single-line inline PEM key preserves surrounding text.
        let inline = format!("prefix {rsa_head} {body} {rsa_end} suffix");
        let inline_report = redact_secrets_report(&inline);
        assert_eq!(inline_report.spans, 1, "{}", inline_report.text);
        assert_eq!(inline_report.kinds, vec!["private key block"]);
        assert!(!inline_report.text.contains(body), "{}", inline_report.text);
        assert!(
            !inline_report.text.contains(rsa_end),
            "{}",
            inline_report.text
        );
        assert!(
            inline_report.text.starts_with("prefix ") && inline_report.text.ends_with(" suffix"),
            "surrounding text damaged: {}",
            inline_report.text
        );
        assert!(!contains_secret(&inline_report.text));
        assert_eq!(redact_secrets(&inline_report.text), inline_report.text);

        // 3. Truncated quoted PEM inside single-line and pretty-printed JSON stops at closing quote.
        let truncated_single =
            format!(r#"{{"private_key":"{pkcs8_head}\n{body}","client_email":"a@b.com"}}"#);
        let trunc_single_out = redact_secrets(&truncated_single);
        assert!(!trunc_single_out.contains(body), "{trunc_single_out}");
        assert!(
            trunc_single_out.ends_with(r#"","client_email":"a@b.com"}"#)
                || trunc_single_out.contains(r#""client_email":"a@b.com""#),
            "adjacent JSON field damaged: {trunc_single_out}"
        );
        assert!(!contains_secret(&trunc_single_out));
        assert_eq!(redact_secrets(&trunc_single_out), trunc_single_out);

        let truncated_pretty = format!(
            "{{\n  \"private_key\": \"{pkcs8_head}\\n{body}\",\n  \"client_email\": \"a@b.com\"\n}}\n"
        );
        let trunc_pretty_out = redact_secrets(&truncated_pretty);
        assert!(!trunc_pretty_out.contains(body), "{trunc_pretty_out}");
        assert!(
            trunc_pretty_out.contains("  \"client_email\": \"a@b.com\"\n}\n"),
            "subsequent JSON lines corrupted: {trunc_pretty_out}"
        );
        assert!(!contains_secret(&trunc_pretty_out));
        assert_eq!(redact_secrets(&trunc_pretty_out), trunc_pretty_out);

        // 4. Unquoted truncated PEM redacts through end of line.
        let truncated_unquoted = format!("key={rsa_head} {body}");
        let trunc_unquoted_out = redact_secrets(&truncated_unquoted);
        assert!(!trunc_unquoted_out.contains(body), "{trunc_unquoted_out}");
        assert!(trunc_unquoted_out.starts_with("key=-----BEGIN"));
        assert!(!contains_secret(&trunc_unquoted_out));
        assert_eq!(redact_secrets(&trunc_unquoted_out), trunc_unquoted_out);

        // 5. Multiline PEM with inline body bytes on line 1 redacts line 1 and subsequent lines.
        let body2 = "SECONDLINEBASE64KEYMATERIAL9876543210==";
        let multiline_inline = format!("before\n{rsa_head} {body}\n{body2}\n{rsa_end}\nafter\n");
        let ml_report = redact_secrets_report(&multiline_inline);
        assert_eq!(ml_report.spans, 1, "{}", ml_report.text);
        assert!(!ml_report.text.contains(body), "{}", ml_report.text);
        assert!(!ml_report.text.contains(body2), "{}", ml_report.text);
        assert!(!ml_report.text.contains(rsa_end), "{}", ml_report.text);
        assert!(ml_report.text.starts_with("before\n"));
        assert!(ml_report.text.ends_with("\nafter\n"));
        assert!(!contains_secret(&ml_report.text));
        assert_eq!(redact_secrets(&ml_report.text), ml_report.text);

        // 6. Orphaned private-key footer and partially rewritten PEM block are detected & redacted.
        assert!(contains_secret(pkcs8_end));
        let orphan_out = redact_secrets(pkcs8_end);
        assert!(!orphan_out.contains(pkcs8_end), "{orphan_out}");
        assert!(!contains_secret(&orphan_out));
        assert_eq!(redact_secrets(&orphan_out), orphan_out);

        let partial = format!(r#"{{"k":"-----BEGIN… (27 chars)\n{body}\n{pkcs8_end}","ok":true}}"#);
        assert!(contains_secret(&partial));
        let partial_out = redact_secrets(&partial);
        assert!(!partial_out.contains(body), "{partial_out}");
        assert!(!partial_out.contains(pkcs8_end), "{partial_out}");
        assert!(partial_out.contains(r#""ok":true"#), "{partial_out}");
        assert!(!contains_secret(&partial_out));
        assert_eq!(redact_secrets(&partial_out), partial_out);

        // 7. Non-private PEM footers remain untouched.
        for benign in [
            concat!("-----END ", "CERTIFICATE-----"),
            concat!("-----END ", "PUBLIC KEY-----"),
        ] {
            assert!(!contains_secret(benign), "flagged benign: {benign}");
            assert_eq!(redact_secrets(benign), benign);
        }
    }

    /// Every detector's worst line, at 400 KB, in linear time. The JWT
    /// detector rescanned to the end of a dotted run from every `eyJ` in it,
    /// so a line of `eyJ.` took seconds per hundred kilobytes and grew with
    /// its square — and this crate runs inside the secret gate and GitPulse's
    /// ledger writer, where a stalled scan is a stalled commit.
    #[test]
    fn every_detector_scans_its_worst_line_in_linear_time() {
        let shapes: [(&str, &str); 23] = [
            ("type annotation", "fn f(token: Duration) "),
            ("incoming email", "incoming+a-1-"),
            ("incoming email at", "incoming+a-1-b@"),
            ("slack legacy", "xoxo-1-"),
            ("slack cookie", "xoxd-%"),
            ("stripe", "sk_live_"),
            ("bedrock short", fixture("bedrock-api¦-key-")),
            ("bedrock long", "ABSK"),
            ("brace slots", "https://u:{a"),
            ("glued client", fixture("x=cu¦rl -u a:Xk29LmQp3Zw ")),
            ("prefix operator", "token=++latest "),
            ("jwt dots", "eyJ."),
            ("jwt dashes", "-eyJ"),
            ("url userinfo", "a://"),
            ("auth scheme", "Bearer "),
            ("pem header", "-----BEGIN "),
            ("nested prefix", "ghp_"),
            ("cli password", "mysql -px "),
            ("template", fixture("${password¦=Ab12345678 ")),
            ("quoted keys", "\"a\":\""),
            ("assignment", "token=\""),
            ("separators", "a:1,"),
            ("commas", fixture("api_key¦: Ab1234567890Xy,")),
        ];
        for (name, unit) in shapes {
            let line = unit.repeat(400_000 / unit.len());
            let started = std::time::Instant::now();
            let _ = contains_secret(&line);
            let _ = redact_secrets(&line);
            let elapsed = started.elapsed();
            assert!(
                elapsed < std::time::Duration::from_secs(2),
                "{name}: 400 KB took {elapsed:?}"
            );
        }
    }

    /// Redaction repeats until a pass finds nothing. Two JWTs joined by `-`
    /// are one dotted run in which only the second has exactly two dots after
    /// it; a single pass redacted that one and left the first, now a JWT on
    /// its own, in the clear.
    #[test]
    fn redaction_repeats_until_nothing_is_left() {
        let first = fixture("eyJhbGciOiJIUzI1NiJ9.ey¦JzdWIiOiIxMjM0In0.c2lnbmF0dXJlMQ");
        let second =
            fixture("eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.ey¦Jpc3MiOiJhY21lIn0.c2lnbmF0dXJlMg");
        // No credential-named key: an assignment detector would redact the
        // whole value in one pass and hide what this is about.
        let line = format!("seen {first}-{second} next");
        let out = redact_secrets(&line);
        assert!(!out.contains("c2lnbmF0dXJlMQ"), "{out}");
        assert!(!out.contains("c2lnbmF0dXJlMg"), "{out}");
        assert!(!contains_secret(&out), "{out}");
        assert_eq!(redact_secrets(&out), out);
        assert!(out.ends_with(" next"), "{out}");
    }

    /// A template opener hides the separators inside its template, not the
    /// rest of the line. An unclosed `${` or `{{` — in a string literal, an
    /// `echo` — was read as open to the end of the line, and every password
    /// assigned after it passed the gate.
    #[test]
    fn an_unclosed_template_opener_hides_nothing_after_it() {
        for line in [
            fixture(r#"const open = "{{"; const password¦ = "Xq9vB2mL7pZ4";"#),
            fixture(r#"echo "${" ; DB_PASSWORD¦=Xq9vB2mL7pZ4"#),
            fixture(r#"tpl = "${x"; api_key¦ = "Xq9vB2mL7pZ4""#),
        ] {
            assert!(contains_secret(line), "missed: {line}");
            assert!(!redact_secrets(line).contains("Xq9vB2mL7pZ4"), "{line}");
        }
        // A template that closes still hides its own separators.
        for line in [
            "api_key: ${API_KEY:?missing}",
            "token={{ .Values.token | default \"x\" }}",
        ] {
            assert!(!contains_secret(line), "flagged: {line}");
        }
    }

    /// A placeholder is a whole-value angle-bracket slot, `<your-token>`; a lone
    /// `<` or `>`, or an embedded `<ID>` inside a secret-like value, is redacted.
    #[test]
    fn only_an_angle_bracket_slot_is_a_placeholder() {
        for line in [
            fixture(r#"password¦ = "x>y2Zq81!mN""#),
            fixture(r#"password¦ = "Zq81!mN<y2x""#),
            fixture(r#"api_key¦ = "key-<ID>-9x7Qa2""#),
        ] {
            assert!(contains_secret(line), "missed: {line}");
        }
        for line in [
            r#"password = "<your-password>""#,
            r#"api_key = "<API_KEY>""#,
        ] {
            assert!(!contains_secret(line), "flagged: {line}");
        }
    }

    /// The linear JWT/JWE scan agrees with a straightforward quadratic
    /// reference over random combinations of valid headers, payloads,
    /// signatures, JWE segments, padding, dots, and separators.
    #[test]
    fn jwt_spans_agree_with_the_quadratic_reference() {
        fn reference(line: &str) -> Vec<std::ops::Range<usize>> {
            let is_b64 = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
            let is_b64_or_dot = |b: u8| is_b64(b) || b == b'.';
            let bytes = line.as_bytes();
            let mut spans = Vec::new();
            let mut run_start = 0;
            while run_start < bytes.len() {
                if !is_b64_or_dot(bytes[run_start]) {
                    run_start += 1;
                    continue;
                }
                let mut run_end = run_start;
                while run_end < bytes.len() {
                    if is_b64_or_dot(bytes[run_end]) {
                        run_end += 1;
                    } else if bytes[run_end] == b'=' {
                        let mut eq_end = run_end;
                        while eq_end < bytes.len() && bytes[eq_end] == b'=' {
                            eq_end += 1;
                        }
                        if eq_end - run_end <= 2 && !bytes.get(eq_end).copied().is_some_and(is_b64)
                        {
                            run_end = eq_end;
                        } else {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let mut segs = Vec::new();
                let mut s = run_start;
                for (offset, &b) in bytes[run_start..run_end].iter().enumerate() {
                    if b == b'.' {
                        let dot = run_start + offset;
                        segs.push((s, dot));
                        s = dot + 1;
                    }
                }
                segs.push((s, run_end));
                for i in 0..segs.len() {
                    if i + 2 >= segs.len() {
                        break;
                    }
                    let (s0, e0) = segs[i];
                    let seg1 = &line[segs[i + 1].0..segs[i + 1].1];
                    let seg2 = &line[segs[i + 2].0..segs[i + 2].1];
                    let jwt_tail = seg1.len() >= 10
                        && seg2.len() >= 10
                        && is_base64url_part(seg2)
                        && is_json_object_b64url(seg1);
                    let jwe_tail = if i + 4 < segs.len() {
                        let seg3 = &line[segs[i + 3].0..segs[i + 3].1];
                        let seg4 = &line[segs[i + 4].0..segs[i + 4].1];
                        (seg1.is_empty() || is_base64url_part(seg1))
                            && seg2.len() >= 10
                            && is_base64url_part(seg2)
                            && !seg3.is_empty()
                            && is_base64url_part(seg3)
                            && seg4.len() >= 10
                            && is_base64url_part(seg4)
                    } else {
                        false
                    };
                    if !jwt_tail && !jwe_tail {
                        continue;
                    }
                    let mut found = None;
                    for at in s0..e0 {
                        if e0 - at < 10 || !starts_a_token(line, at) {
                            continue;
                        }
                        if let Some(decoded) = decode_base64url(&line[at..e0])
                            && is_json_object(&decoded)
                        {
                            let has_enc =
                                std::str::from_utf8(&decoded).is_ok_and(|s| s.contains("\"enc\""));
                            found = Some((at, has_enc));
                            break;
                        }
                    }
                    if let Some((at, has_enc)) = found {
                        if jwe_tail && (!jwt_tail || has_enc) {
                            spans.push(at..segs[i + 4].1);
                        } else if jwt_tail {
                            spans.push(at..segs[i + 2].1);
                        }
                    }
                }
                run_start = run_end;
            }
            spans
        }
        // Whole segments, so valid tokens are common, and the single
        // characters that split, join or bound them.
        let hdr_std = fixture("eyJ¦hbGciOiJIUzI1NiJ9");
        let hdr_ws = fixture("eyA¦iYWxnIjogIkhTMjU2IiB9");
        let hdr_pad = fixture("eyJ¦hbGciOiJSUzI1NiIsImtpZCI6IjEifQ==");
        let pay_num = fixture(".eyI¦wIjoiYWRtaW4ifQ");
        let pay_std = fixture(".eyJ¦zdWIiOiIxMjM0In0");
        let sig = ".c2lnbmF0dXJlMQ";
        let pieces: &[&str] = &[
            hdr_std, hdr_ws, hdr_pad, pay_num, pay_std, sig, ".", "-", "_", "=", "a", " ", "\"",
            "json",
        ];
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut hits = 0usize;
        for _ in 0..100_000 {
            let mut line = String::new();
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            for _ in 0..(state % 10) {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                line.push_str(pieces[(state >> 32) as usize % pieces.len()]);
            }
            let mut got = jwt_spans(&line, &|_| false, ScanOptions::default());
            got.sort_by_key(|r| r.start);
            assert_eq!(got, reference(&line), "{line:?}");
            hits += usize::from(!got.is_empty());
        }
        // Agreement on lines with no JWT in them would prove nothing.
        assert!(hits >= 1_000, "only {hits} generated lines held a JWT");
    }

    #[test]
    fn jwt_and_jwe_blind_spots_are_redacted_on_pass_one() {
        let std_hdr = fixture("eyJ¦hbGciOiJIUzI1NiJ9");
        let ws_hdr = fixture("eyA¦iYWxnIjogIkhTMjU2IiB9");
        let nl_hdr = fixture("ewo¦gImFsZyI6IkhTMjU2Igp9");
        let pad_hdr = fixture("eyJ¦hbGciOiJSUzI1NiIsImtpZCI6IjEifQ==");
        let std_pay = fixture("eyJ¦zdWIiOiIxMjM0NTY3ODkwIn0");
        let num_pay = fixture("eyI¦wIjoiYWRtaW4ifQ");
        let sig = "SynthSig0123456789ab";
        let jwe_hdr = fixture("eyJ¦hbGciOiJSU0EtT0FFUCIsImVuYyI6IkEyNTZHQ00ifQ");
        let jwe_ek = "OKOawDo13gRp2ojaHV7LFpZcgV7T6DVZKTyKOMTYUmKoTCVJRgckCL9kiMT03JGe";
        let jwe_iv = "48V1_ALb6US04U3b";
        let jwe_ct = "5eym8TW_c8SuK0ltJ3rpYIzOeDQz7TALvtu6UG9oMo4vpzs9tX_EFShS8iB7j6ji";
        let jwe_tag = "XFBoMYUZodetZdvTiFvSkQ";

        let cases: &[(&str, String, &str, Option<&str>)] = &[
            (
                "trailing dot",
                format!("seen {std_hdr}.{std_pay}.{sig}."),
                sig,
                Some("."),
            ),
            (
                "trailing .json suffix",
                format!("path/{std_hdr}.{std_pay}.{sig}.json"),
                sig,
                Some(".json"),
            ),
            (
                "whitespace JSON header (eyA)",
                format!("auth={ws_hdr}.{std_pay}.{sig}"),
                sig,
                None,
            ),
            (
                "newline JSON header (ew)",
                format!("auth={nl_hdr}.{std_pay}.{sig}"),
                sig,
                None,
            ),
            (
                "numeric first payload key (eyI)",
                format!("auth={std_hdr}.{num_pay}.{sig}"),
                sig,
                None,
            ),
            (
                "base64url '='-padded header",
                format!("auth={pad_hdr}.{std_pay}.{sig}"),
                sig,
                None,
            ),
            (
                "base64url '='-padded signature",
                format!("auth={std_hdr}.{std_pay}.{sig}=="),
                sig,
                None,
            ),
            (
                "5-part JWE",
                format!("jwe={jwe_hdr}.{jwe_ek}.{jwe_iv}.{jwe_ct}.{jwe_tag}"),
                jwe_tag,
                None,
            ),
            (
                "5-part JWE with empty encrypted key (alg=dir)",
                format!("jwe={jwe_hdr}..{jwe_iv}.{jwe_ct}.{jwe_tag}"),
                jwe_tag,
                None,
            ),
            (
                "5-part JWE with trailing .json",
                format!("jwe={jwe_hdr}.{jwe_ek}.{jwe_iv}.{jwe_ct}.{jwe_tag}.json"),
                jwe_tag,
                Some(".json"),
            ),
            (
                "quoted string join at piece boundary",
                format!(r#"const t = "prefix" + "{std_hdr}.{std_pay}." + "{sig}";"#),
                sig,
                None,
            ),
        ];

        for (label, line, leaked_needle, keep_suffix) in cases {
            assert!(contains_secret(line), "{label}: missed {line}");
            let report = redact_secrets_report(line);
            assert!(
                !report.text.contains(leaked_needle),
                "{label}: leaked into {}",
                report.text
            );
            assert!(
                report.kinds.contains(&"json web token"),
                "{label}: kinds={:?}",
                report.kinds
            );
            assert_eq!(report.spans, 1, "{label}: expected 1 span: {report:?}");
            if let Some(suffix) = keep_suffix {
                assert!(
                    report.text.ends_with(suffix),
                    "{label}: expected suffix {suffix:?} in {:?}",
                    report.text
                );
            }
            assert!(!contains_secret(&report.text), "{label}: {}", report.text);
        }

        // Non-tokens must not trigger false positives.
        for clean in [
            "api.internal.example.com.production.service",
            "eyNotJsonHeader.eyNotJsonPayload.c2lnbmF0dXJlMTIzNDU",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.short",
            "eyJhbGciOiJIUzI1NiJ9.plain_segment.short_iv.cipher.short",
            "archive.2026.12.09.tar.gz",
        ] {
            assert!(!contains_secret(clean), "false positive on {clean:?}");
        }
    }

    #[test]
    fn jwt_detector_scans_long_dotted_runs_in_linear_time() {
        let valid_hdr = fixture("eyJ¦hbGciOiJIUzI1NiJ9");
        let valid_pay = fixture("eyJ¦zdWIiOiIxMjM0In0");
        let sig = "c2lnbmF0dXJlMTIzNDU";
        let shapes = [
            ("dotted valid segments", format!("{valid_hdr}.")),
            ("dotted padding", format!("{valid_hdr}==.")),
            ("repeated -ey prefix", "-ey".to_string()),
            ("repeated -eyJ prefix", "-eyJ".to_string()),
            ("repeated -ew prefix", "-ew".to_string()),
        ];
        for (name, unit) in shapes {
            let mut line = unit.repeat(200_000 / unit.len());
            line.push_str(&format!(".{valid_pay}.{sig}"));
            let started = std::time::Instant::now();
            let _ = contains_secret(&line);
            let _ = redact_secrets(&line);
            let elapsed = started.elapsed();
            assert!(
                elapsed < std::time::Duration::from_secs(2),
                "{name}: 200 KB took {elapsed:?}"
            );
        }
    }

    fn encode_base64url(input: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b0 = chunk[0];
            let b1 = *chunk.get(1).unwrap_or(&0);
            let b2 = *chunk.get(2).unwrap_or(&0);
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            if chunk.len() > 1 {
                out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
            }
            if chunk.len() > 2 {
                out.push(TABLE[(b2 & 0x3f) as usize] as char);
            }
        }
        out
    }

    #[test]
    fn jwt_trailing_equals_assignment_and_split_tokens_are_redacted() {
        let std_hdr = fixture("eyJ¦hbGciOiJIUzI1NiJ9");
        let pad_hdr = fixture("eyJ¦hbGciOiJSUzI1NiIsImtpZCI6IjEifQ==");
        let std_pay = fixture("eyJ¦zdWIiOiIxMjM0NTY3ODkwIn0");
        let pad_pay = fixture("eyJ¦zdWIiOiIxIn0=");
        let sig = "SynthSig0123456789ab";
        let jwe_hdr = fixture("eyJ¦hbGciOiJSU0EtT0FFUCIsImVuYyI6IkEyNTZHQ00ifQ");
        let jwe_ek = "OKOawDo13gRp2ojaHV7LFpZcgV7T6DVZKTyKOMTYUmKoTCVJRgckCL9kiMT03JGe";
        let jwe_iv = "48V1_ALb6US04U3b";
        let jwe_ct = "5eym8TW_c8SuK0ltJ3rpYIzOeDQz7TALvtu6UG9oMo4vpzs9tX_EFShS8iB7j6ji";
        let jwe_tag = "XFBoMYUZodetZdvTiFvSkQ";

        for (label, line, leaked, suffix) in [
            (
                "jwt=1",
                format!("{std_hdr}.{std_pay}.{sig}=1"),
                sig,
                Some("=1"),
            ),
            (
                "jwt=value",
                format!("seen {std_hdr}.{std_pay}.{sig}=value"),
                sig,
                Some("=value"),
            ),
            (
                "jwt==value",
                format!("seen {std_hdr}.{std_pay}.{sig}==value"),
                sig,
                Some("==value"),
            ),
            (
                "jwt===",
                format!("seen {std_hdr}.{std_pay}.{sig}==="),
                sig,
                Some("==="),
            ),
            (
                "jwe=1",
                format!("{jwe_hdr}.{jwe_ek}.{jwe_iv}.{jwe_ct}.{jwe_tag}=1"),
                jwe_tag,
                Some("=1"),
            ),
            (
                "padded jwt segments",
                format!("auth={pad_hdr}.{pad_pay}.{sig}=="),
                sig,
                None,
            ),
        ] {
            assert!(contains_secret(&line), "{label}: missed {line}");
            let report = redact_secrets_report(&line);
            assert!(
                !report.text.contains(leaked),
                "{label}: leaked into {}",
                report.text
            );
            assert_eq!(report.spans, 1, "{label}: {report:?}");
            if let Some(sfx) = suffix {
                assert!(
                    report.text.ends_with(sfx),
                    "{label}: expected suffix {sfx:?} in {:?}",
                    report.text
                );
            }
            assert!(!contains_secret(&report.text), "{label}: {}", report.text);
        }

        // Two JWTs separated by '=' split into two runs and redact on pass one.
        let sig2 = "SecondSig9876543210xy";
        let joined = format!("{std_hdr}.{std_pay}.{sig}={std_hdr}.{std_pay}.{sig2}");
        let report = redact_secrets_report(&joined);
        assert_eq!(report.spans, 2, "{report:?}");
        assert!(!report.text.contains(sig), "{}", report.text);
        assert!(!report.text.contains(sig2), "{}", report.text);
        assert!(report.text.contains('='), "{}", report.text);
        assert!(!contains_secret(&report.text), "{}", report.text);
    }

    #[test]
    fn jwt_and_jwe_with_oversized_jose_headers_are_redacted() {
        let std_pay = fixture("eyJ¦zdWIiOiIxMjM0NTY3ODkwIn0");
        let sig = "SynthSig0123456789ab";
        let jwe_ek = "OKOawDo13gRp2ojaHV7LFpZcgV7T6DVZKTyKOMTYUmKoTCVJRgckCL9kiMT03JGe";
        let jwe_iv = "48V1_ALb6US04U3b";
        let jwe_ct = "5eym8TW_c8SuK0ltJ3rpYIzOeDQz7TALvtu6UG9oMo4vpzs9tX_EFShS8iB7j6ji";
        let jwe_tag = "XFBoMYUZodetZdvTiFvSkQ";

        // > 4096 bytes but within the decode budget (~5 KB x5c header).
        let medium_jwt_hdr = encode_base64url(
            format!(r#"{{"alg":"RS256","x5c":["{}"]}}"#, "A".repeat(4000)).as_bytes(),
        );
        assert!(medium_jwt_hdr.len() > MAX_JWT_HEADER_LEN);
        assert!(medium_jwt_hdr.len() < MAX_JWT_HEADER_DECODE_BUDGET);

        let medium_jwe_hdr = encode_base64url(
            format!(
                r#"{{"alg":"RSA-OAEP","enc":"A256GCM","x5c":["{}"]}}"#,
                "B".repeat(4000)
            )
            .as_bytes(),
        );
        assert!(medium_jwe_hdr.len() > MAX_JWT_HEADER_LEN);

        // Exceeds the decode budget (> 64 KB) and must fail closed.
        let huge_jwt_hdr = encode_base64url(
            format!(r#"{{"alg":"RS256","x5c":["{}"]}}"#, "C".repeat(55_000)).as_bytes(),
        );
        assert!(huge_jwt_hdr.len() > MAX_JWT_HEADER_DECODE_BUDGET);

        let huge_jwe_hdr = encode_base64url(
            format!(
                r#"{{"alg":"RSA-OAEP","enc":"A256GCM","x5c":["{}"]}}"#,
                "D".repeat(55_000)
            )
            .as_bytes(),
        );
        assert!(huge_jwe_hdr.len() > MAX_JWT_HEADER_DECODE_BUDGET);

        for (label, line, leaked) in [
            (
                "5KB JWT header",
                format!("auth={medium_jwt_hdr}.{std_pay}.{sig}"),
                sig,
            ),
            (
                "5KB JWE header",
                format!("jwe={medium_jwe_hdr}.{jwe_ek}.{jwe_iv}.{jwe_ct}.{jwe_tag}"),
                jwe_tag,
            ),
            (
                "70KB fail-closed JWT header",
                format!("auth={huge_jwt_hdr}.{std_pay}.{sig}"),
                sig,
            ),
            (
                "70KB fail-closed JWE header",
                format!("jwe={huge_jwe_hdr}.{jwe_ek}.{jwe_iv}.{jwe_ct}.{jwe_tag}"),
                jwe_tag,
            ),
        ] {
            assert!(contains_secret(&line), "{label}: missed oversized token");
            let report = redact_secrets_report(&line);
            assert!(
                !report.text.contains(leaked),
                "{label}: leaked signature/tag"
            );
            assert!(
                report.kinds.contains(&"json web token"),
                "{label}: kinds={:?}",
                report.kinds
            );
            assert_eq!(report.spans, 1, "{label}: spans={}", report.spans);
            assert!(!contains_secret(&report.text), "{label}: still secret");
        }

        // An oversized non-header prefix with no boundary-aligned ey/ew JSON start
        // must not trigger a false positive.
        let clean = format!("{}.{std_pay}.{sig}", "a".repeat(5000));
        assert!(!contains_secret(&clean));

        // A normal-sized JWT glued after an oversized prefix still matches at the
        // JWT boundary rather than swallowing the prefix.
        let std_hdr = fixture("eyJ¦hbGciOiJIUzI1NiJ9");
        let prefix = "p".repeat(5000);
        let glued = format!("{prefix}-{std_hdr}.{std_pay}.{sig}");
        let report = redact_secrets_report(&glued);
        assert!(report.text.starts_with(&format!("{prefix}-")));
        assert!(!report.text.contains(sig));
        assert!(!contains_secret(&report.text));
    }

    /// `prefix` and `body` joined at run time, so no source line of this file
    /// is itself a vendor token.
    fn token(prefix: &[&str], body: &str) -> String {
        let mut t = prefix.concat();
        t.push_str(body);
        t
    }

    /// GitLab's own secret-detection rules give every classic token a
    /// 20-character body, so `gldt-`, `glft-` and `glrt-` tokens are 25
    /// characters long. The table's floor of 26 passed each of them whole.
    #[test]
    fn gitlab_tokens_with_a_twenty_character_body_are_found() {
        const BODY: &str = "Xk29LmQp3ZwR7tY1uV5n";
        for (prefix, name) in [
            (["gl", "dt-"], "gitlab deploy token"),
            (["gl", "ft-"], "gitlab feed token"),
            (["gl", "rt-"], "gitlab runner authentication token"),
            (["gl", "wt-"], "gitlab workspace token"),
            (["gl", "pat-"], "gitlab personal access token"),
        ] {
            let t = token(&prefix, BODY);
            assert_eq!(find_secret(&t).map(|m| m.name), Some(name), "{name}");
            let line = format!("export TOKEN={t}");
            assert!(!redact_secrets(&line).contains(BODY), "{name}");
            // One character short of GitLab's shortest body is not a token.
            assert_eq!(find_secret(&t[..t.len() - 1]), None, "{name}");
        }
        // The partitioned runner token carries `t1_`..`t3_` before its body.
        let t = token(&["gl", "rt-", "t3_"], BODY);
        assert_eq!(
            find_secret(&t).map(|m| m.name),
            Some("gitlab runner authentication token")
        );
    }

    /// Slack's token rotation issues refresh tokens `xoxe-1-…` and rotated
    /// access tokens `xoxe.xoxp-…`, `xoxe.xoxb-…` and `xoxe.xapp-…`. A refresh
    /// token passed whole; a rotated token was named by the `xoxp-` inside it.
    #[test]
    fn slack_rotation_tokens_are_found_and_named() {
        const BODY: &str = "1-A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0";
        for (prefix, name, shown) in [
            (["xo", "xe-"].as_slice(), "slack refresh token", "xoxe-"),
            (
                ["xo", "xe.xo", "xp-"].as_slice(),
                "slack rotated user token",
                "xoxe.xoxp-",
            ),
            (
                ["xo", "xe.xo", "xb-"].as_slice(),
                "slack rotated bot token",
                "xoxe.xoxb-",
            ),
            (
                ["xo", "xe.xa", "pp-"].as_slice(),
                "slack rotated app-level token",
                "xoxe.xapp-",
            ),
        ] {
            let t = token(prefix, BODY);
            let line = format!("refresh_token={t}");
            let found = find_secret(&line).expect(name);
            assert_eq!(found.name, name);
            assert!(found.redacted.starts_with(shown), "{name}");
            assert!(!redact_secrets(&line).contains(&BODY[10..]), "{name}");
        }
    }

    /// AWS's unique-ID prefixes for an STS service bearer token (`ABIA`) and
    /// a context-specific credential (`ACCA`), and the `A3T` key-id prefix
    /// secret scanners carry, beside `AKIA` and `ASIA`.
    #[test]
    fn aws_bearer_context_and_a3t_key_ids_are_found() {
        const BODY: &str = "Q3EGRTWQKYZXN7M2";
        for (prefix, name) in [
            (["AB", "IA"].as_slice(), "aws sts service bearer token id"),
            (
                ["AC", "CA"].as_slice(),
                "aws context-specific credential id",
            ),
            (["A3", "TX"].as_slice(), "aws access key id"),
            (["A3", "T7"].as_slice(), "aws access key id"),
        ] {
            let t = token(prefix, BODY);
            assert_eq!(t.len(), 20);
            assert_eq!(
                find_secret(&format!("id: {t}")).map(|m| m.name),
                Some(name),
                "{t}"
            );
        }
        // The body is upper-case letters and digits, as AWS writes every
        // key id: a mixed-case run that starts `A3T` is base64, not a key.
        for line in [
            token(&["A3", "T"], "xq9vB2mL7pZ4kR8sT1u"),
            token(&["AB", "IA"], "q3egrtwqkyzxn7m2"),
            token(&["ac", "ca"], BODY),
        ] {
            assert_eq!(find_secret(&line), None, "{line}");
        }
    }

    /// HuggingFace organisation tokens begin `api_org_`; `huggingface_hub`'s
    /// own login refuses a token with that prefix. The body is letters, so an
    /// identifier that starts the same way is not one.
    #[test]
    fn huggingface_organisation_tokens_are_found() {
        let t = token(&["api_", "org_"], "AbCdEfGhIjKlMnOpQrStUvWxYzAbCdEfGh");
        assert_eq!(
            find_secret(&format!("HF_TOKEN={t}")).map(|m| m.name),
            Some("huggingface organization token")
        );
        for line in [
            "fn api_org_settings_handler_for_the_tenant_admin_page() {",
            "let x = api_org_membership_lookup_table_v2.get(id);",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
    }

    /// `curl -u user:password` was already a detected shape, but only when
    /// the word was `curl` itself. A command recorded as `command=curl …`, a
    /// command substitution `$(curl …)`, or one inside a string literal hid
    /// the client's name, and the password after it passed.
    #[test]
    fn a_client_name_glued_to_punctuation_is_still_the_client() {
        for line in [
            fixture("command=cu¦rl --user alice:Xk29LmQp3Zw https://example.test"),
            fixture("out=$(cu¦rl -u alice:Xk29LmQp3Zw https://example.test)"),
            fixture(r#"run("cu¦rl -u alice:Xk29LmQp3Zw https://example.test")"#),
            fixture(r#"let cmd = "cu¦rl --user alice:Xk29LmQp3Zw";"#),
            fixture("`cu¦rl -u alice:Xk29LmQp3Zw https://example.test`"),
            fixture(r#"sh -c "mys¦ql -u root -pS3cretRootPw appdb""#),
            fixture("cmd=sshp¦ass -p Tr0ub4dor3x ssh deploy@host"),
        ] {
            assert_eq!(
                find_secret(line).map(|m| m.name),
                Some("password on a command line"),
                "{line}"
            );
            let out = redact_secrets(line);
            assert!(!out.contains("Xk29LmQp3Zw"), "{line} -> {out}");
            assert!(!out.contains("S3cretRootPw"), "{line} -> {out}");
            assert!(!out.contains("Tr0ub4dor3x"), "{line} -> {out}");
            assert_eq!(redact_secrets(&out), out, "not idempotent: {out}");
        }
        // The same rules as every other client: a reference, a prompt, a
        // value under the length floor and a placeholder are not passwords.
        for line in [
            r#"command=curl -u "$USER:$PASS" https://example.test"#,
            "command=curl -u alice https://example.test",
            "command=curl -u alice:opaque https://example.test",
            "out=$(curl -u alice:${TOKEN} https://example.test)",
            "command=curl -u alice:<your-password> https://example.test",
            "mode=curl-like retry -u 5",
            // This crate's own doc comment: the backtick ends the command.
            "///   - `curl -u user:password`, `--user user:password`, `-uuser:password`",
            "see `$(curl -u user:password)` and `mysql -ppassword`;",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
        // Shell punctuation inside a value is a character of the password:
        // a `.netrc` is not shell, and the rest is not the end of a command
        // until whitespace. Each is found and redacted whole.
        for (line, tail) in [
            (
                fixture("machine m login l pass¦word Ab1&2345678x"),
                "2345678x",
            ),
            (fixture("sshp¦ass -p Tr0ub4dor&3xample ssh host"), "3xample"),
            (fixture("mys¦ql -u root -pS3cr3t;Pw99 db"), "Pw99"),
            (fixture("dock¦er login -p Xk29Lm|Qp3Zw registry"), "Qp3Zw"),
            (fixture("psql --pass¦word Xk29Lm<Qp3Zw -h db"), "Qp3Zw"),
        ] {
            assert!(find_secret(line).is_some(), "{line}");
            assert!(!redact_secrets(line).contains(tail), "{line}");
        }
    }

    /// Real npm tokens are `npm_` and 36 letters and digits. With any key
    /// character admitted, a test function named `npm_…` was a token.
    #[test]
    fn an_npm_prefixed_identifier_is_not_an_npm_token() {
        for line in [
            "fn npm_scan_package_manifest_handles_scoped_names() {",
            "fn npm_scan_child_sees_no_tokens_and_a_pinned_config() {",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
        let t = token(&["np", "m_"], "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        assert_eq!(
            find_secret(&format!("//registry.npmjs.org/:_authToken={t}")).map(|m| m.name),
            Some("npm access token")
        );
    }

    /// A type annotation names a type, not a value: `MIN_TOKEN_INTERVAL:
    /// Duration =` read `Duration` as the literal assigned to a token.
    #[test]
    fn a_type_annotation_is_not_a_credential_value() {
        for line in [
            "const MIN_TOKEN_INTERVAL: Duration = Duration::from_millis(1);",
            "let token_ttl_floor: Duration = Duration::ZERO;",
            "fn wait(token_delay: Duration) {",
            "    password: Password,",
            "pub fn new(secret: Zeroizing, other: u8) -> Self {",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
        // A typed declaration with a literal still assigns one, a YAML value
        // that is a capitalised word is still a value, and so is a base64
        // value whose padding `=` is glued to it.
        for line in [
            fixture(r#"const ADMIN_PASSWORD: &str ¦= "Wint3r!sComing2026";"#),
            fixture(r#"let token: String ¦= "a7Hk29LmQp3ZxW8vRt5N".into();"#),
            fixture("password¦: Monkeyshines"),
            fixture("token¦: QWxhZGRpbjpvcGVuIHNlc2FtZQ="),
        ] {
            assert_eq!(
                find_secret(line).map(|m| m.name),
                Some("credential assigned to a named key"),
                "{line}"
            );
        }
    }

    /// A prefix operator applied to a name is an expression: `const token =
    /// ++latest;` assigns a counter, not a password.
    #[test]
    fn a_prefix_operator_on_a_name_is_an_expression() {
        for line in [
            "const token = ++latest;",
            "let token = --remaining;",
            "token = !isStale",
            "auth = &mutableConfig;",
            "secret = *borrowedSecret",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
        // Leading punctuation in a literal password is still a password, a
        // letters-only one included: only `++` and `--` make an expression.
        for line in [
            fixture("DB_PASSWORD¦=!Welcomeback"),
            fixture("sshp¦ass -p !Welcomeback ssh h"),
            fixture("token¦=+Correcthorse"),
            fixture("password¦=!Xk29LmQp3Z"),
            fixture("token¦ = -A1b2C3d4E5f6"),
            fixture("secret¦: +Zq81mNy2x7"),
        ] {
            assert!(find_secret(line).is_some(), "{line}");
        }
    }

    /// A single-brace template — Rust's and Python's `{}`, `{name}`,
    /// `{name:?}` — stands in for a value the program supplies, as `${…}` and
    /// `<…>` already did. In a URL's userinfo and after a credential-named key
    /// it was reported as the credential itself.
    #[test]
    fn a_brace_template_is_a_placeholder() {
        for line in [
            r#""leaked bearer token: {scrubbed}""#,
            r#"format!("password={password}")"#,
            r#"let url = format!("https://x:{token}@example.com/r");"#,
            r#"write!(f, "https://user:{}@host/path", self.user)"#,
            r#"f"https://{user}:{password}@db.internal:5432/app""#,
            r#"format!("https://user:{pw:?}@host")"#,
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
        // Braces that do not form a slot are characters of the literal.
        for line in [
            fixture("postgres:¦//app:s3cr}t{Passw0rd@db:5432/app"),
            fixture("postgres:¦//app:{s3cr3t-Passw0rd!}@db:5432/app"),
            fixture(r#"password¦ = "Xq9{vB2mL7pZ4""#),
        ] {
            assert!(find_secret(line).is_some(), "{line}");
        }
    }

    /// `unit` repeated to exactly `len` characters: a long plant body.
    fn body_of(unit: &str, len: usize) -> String {
        unit.chars().cycle().take(len).collect()
    }

    /// Amazon Bedrock API keys. A short-term key is `bedrock-api-key-` and the
    /// base64 of a presigned URL on `bedrock.amazonaws.com`, then `&Version=1`
    /// (AWS's aws-bedrock-token-generator README). A long-term key is `ABSK`
    /// and 109 to 269 base64 characters (Kingfisher's rule; AWS's user guide
    /// states no format).
    #[test]
    fn aws_bedrock_api_keys_are_found() {
        let host = "YmVkcm9jay5hbWF6b25hd3MuY29t";
        let short = token(
            &["bedrock-", "api-key-", host],
            "Lz9BY3Rpb249Q2FsbFdpdGhCZWFyZXJUb2tlbiZYLUFtei1",
        );
        let long = token(
            &["AB", "SK"],
            &body_of("QmVkcm9ja0FQSUtleS1+Xk29Lm/Qp3Zw", 120),
        );
        for (line, name, tail) in [
            (
                format!("export AWS_BEARER_TOKEN_BEDROCK={short}&Version=1"),
                "aws bedrock short-term api key",
                "ZYLUFtei1",
            ),
            (
                format!("key: {}", token(&["bedrock-", "api-key-"], host)),
                "aws bedrock short-term api key",
                "hd3MuY29t",
            ),
            (
                format!("bedrock_key = \"{long}\""),
                "aws bedrock long-term api key",
                "Qp3Zw",
            ),
        ] {
            assert_eq!(find_secret(&line).map(|m| m.name), Some(name), "{name}");
            assert!(!redact_secrets(&line).contains(tail), "{name}");
        }
        for line in [
            "fn rotate_bedrock_api_key_for_the_staging_account() {",
            "let prefix = \"bedrock-api-key-\";",
            "bedrock-api-key-rotation-handler-for-the-staging-account-and-more",
            "const ABSKIP_MASK: u32 = 0x1;",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
    }

    /// Gemini's `AQ.` auth key, `AQ.Ab8RN6` and 44 URL-safe characters. This
    /// is Kingfisher's rule: Google's API-key pages state no format.
    #[test]
    fn google_gemini_auth_keys_are_found() {
        let key = token(&["AQ.", "Ab8RN6"], &body_of("Xk29LmQp3Zw_R7tY-1uV5n", 44));
        assert_eq!(key.len(), 53);
        let line = format!("GEMINI_API_KEY={key}");
        assert_eq!(
            find_secret(&line).map(|m| m.name),
            Some("google gemini api key")
        );
        assert!(!redact_secrets(&line).contains("R7tY-1uV5n"));
        for line in [
            concat!("AQ.Ab8", "RN6 is the prefix"),
            concat!(
                "see AQ.Ab8",
                "RN6/docs/path/that/runs/well/past/the/length/floor/here"
            ),
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
    }

    /// All four `Body::UrlSafe` vendor rules stop at `/`, `.`, `+`, and `=`
    /// rather than absorbing them and failing `Body::UrlSafe.admits`.
    #[test]
    fn url_safe_secrets_followed_by_non_urlsafe_key_chars_are_found() {
        let gemini = token(&["AQ.", "Ab8RN6"], &body_of("Xk29LmQp3Zw_R7tY-1uV5n", 44));
        let refresh = token(&["1/", "/"], &body_of("xEoDL4iW3cxlI7yDbSRFYNG01k", 43));
        let runner = token(&["GR134", "8941"], "Xk29LmQp3Zw_R7tY-1uV");
        let session = token(
            &["_gitlab_", "session="],
            "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6",
        );

        for (secret, name, needle) in [
            (&gemini, "google gemini api key", "R7tY-1uV5n"),
            (&refresh, "google oauth refresh token", "SRFYNG01k"),
            (&runner, "gitlab runner registration token", "R7tY-1uV"),
            (&session, "gitlab session cookie", "c9d0e1f2a3b4c5d6"),
        ] {
            for suffix in ["/next/path", ".json", "+extra", "=1"] {
                let line = format!("v={secret}{suffix}");
                assert_eq!(
                    find_secret(&line).map(|m| m.name),
                    Some(name),
                    "{name} with suffix {suffix:?}"
                );
                let out = redact_secrets(&line);
                assert!(
                    !out.contains(needle),
                    "{name} with suffix {suffix:?} leaked into {out}"
                );
                assert!(
                    out.ends_with(suffix),
                    "{name} with suffix {suffix:?} lost suffix in {out}"
                );
            }
        }
    }

    /// GitLab's runner registration token (`GR1348941` and 20 characters, in
    /// GitLab's own secret-detection rules and Kingfisher's) and its session
    /// cookie (`_gitlab_session=` and 32 characters, Kingfisher's rule; the
    /// cell-routed form `cell-<n>-` and 64 hex is GitLab's).
    #[test]
    fn gitlab_registration_tokens_and_session_cookies_are_found() {
        let rrt = token(&["GR134", "8941"], "Xk29LmQp3Zw_R7tY-1uV");
        let cookie = token(
            &["_gitlab_", "session="],
            "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6",
        );
        let cell = token(
            &["_gitlab_", "session=", "cell-1-"],
            &body_of("0123456789abcdef", 64),
        );
        for (line, name, tail) in [
            (
                format!("REGISTRATION_TOKEN={rrt}"),
                "gitlab runner registration token",
                "R7tY-1uV",
            ),
            (
                format!("Cookie: {cookie}; path=/"),
                "gitlab session cookie",
                "c4d5e6a7b8",
            ),
            (
                format!("Cookie: {cell}"),
                "gitlab session cookie",
                "89abcdef0123",
            ),
        ] {
            assert_eq!(find_secret(&line).map(|m| m.name), Some(name), "{line}");
            assert!(!redact_secrets(&line).contains(tail), "{name}");
        }
        for line in [
            concat!("GR134", "8941 is the registration token prefix"),
            concat!("Cookie: _gitlab_", "session=${GITLAB_SESSION}"),
            concat!("x_gitlab_", "session=a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6"),
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
    }

    /// GitLab's incoming-email address carries a user's incoming-email token:
    /// `incoming+<project path>-<project id>-<token>-issue@…`, and the
    /// `-issue-<n>` and `-merge-request` forms (Kingfisher's rule).
    #[test]
    fn gitlab_incoming_email_address_tokens_are_found() {
        let tok = "a1b2c3d4e5f6g7h8i9j0k1l2m";
        for local in [
            format!("acme-web-42-{tok}-issue"),
            format!("42-{tok}-issue-7"),
            format!("acme.group-web-2024-42-{tok}-merge-request"),
        ] {
            let line = format!(
                "Reply-To: {}{local}@gitlab.example.com",
                ["incom", "ing+"].concat()
            );
            assert_eq!(
                find_secret(&line).map(|m| m.name),
                Some("gitlab incoming email token"),
                "{line}"
            );
            let out = redact_secrets(&line);
            assert!(!out.contains(tok), "{out}");
            assert!(out.ends_with("@gitlab.example.com"), "{out}");
        }
        for line in [
            "write to incoming+support@example.com for help",
            "incoming+acme-42-<your-token>-issue@gitlab.example.com",
            "incoming+acme-42-short-issue@gitlab.example.com",
            "the incoming+ address is shown in the project's issue list",
            "incoming+acme-web-42-a1b2c3d4e5f6g7h8i9j0-comment@example.com",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
    }

    /// Stripe's keys at any length Kingfisher's access-token rule admits:
    /// `sk_`/`rk_`, `test`/`live`/`prod`, and ten or more letters and digits.
    /// The floor of 24 passed a ten-character key, and `_prod_` had no entry.
    /// The body is base64's alphabet, so an `sk_test_…` identifier is not a
    /// key, and a key whose body has no digit still needs the old length.
    #[test]
    fn stripe_keys_of_any_admitted_length_are_found() {
        for (prefix, name) in [
            (["sk_", "test_"], "stripe test key"),
            (["sk_", "live_"], "stripe live key"),
            (["rk_", "test_"], "stripe restricted test key"),
            (["rk_", "live_"], "stripe restricted live key"),
            (["sk_", "prod_"], "stripe prod key"),
            (["rk_", "prod_"], "stripe restricted prod key"),
        ] {
            let line = format!("STRIPE_KEY={}", token(&prefix, "Xk29LmQp3Z"));
            assert_eq!(find_secret(&line).map(|m| m.name), Some(name), "{name}");
            assert!(!redact_secrets(&line).contains("LmQp3Z"), "{name}");
        }
        // A base64 body, as other vendors issue under `sk_live_`, still is one.
        let b64 = token(&["sk_", "live_"], &body_of("a2V5Xz+Xk29Lm/Qp3Zw=", 75));
        assert!(find_secret(&b64).is_some());
        for line in [
            "fn sk_test_helpers_module() {}",
            "let rk_live_dashboard_url = base();",
            "use crate::sk_prod_config::load;",
            "sk_test_fixture_loader_for_payments()",
            "sk_live_dashboardView",
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
    }

    /// Slack's legacy tokens (`xoxo-`/`xoxs-` with three numeric parts and a
    /// hex secret; `xoxa-`/`xoxr-` workspace tokens), the browser session
    /// token `xoxc-` and the session cookie `xoxd-`, which is URL-encoded and
    /// carries `%` and `\`. All from Kingfisher's rules; Slack's token page
    /// names none of them.
    #[test]
    fn slack_legacy_and_session_tokens_are_found() {
        let hex64 = body_of("0123456789abcdef", 64);
        let cookie = token(&["xo", "xd-"], &body_of("Xk29Lm%2FQp3Zw\\R7tY-1uV5n+", 140));
        for (line, name, tail) in [
            (
                token(&["xo", "xs-"], "12345-67890-13579-0a1b2c3d4e5f"),
                "slack legacy token",
                "0a1b2c3d4e5f",
            ),
            (
                token(&["xo", "xo-"], "1-2-3-abcdef"),
                "slack legacy token",
                "-abcdef",
            ),
            (
                token(&["xo", "xr-"], "2-AbCd1234Ef"),
                "slack legacy workspace token",
                "1234Ef",
            ),
            (
                token(&["xo", "xa-"], "AbCd1234Ef"),
                "slack workspace token",
                "1234Ef",
            ),
            (
                token(
                    &["xo", "xc-"],
                    &format!("123456789-234567890-345678901-{hex64}"),
                ),
                "slack session token",
                "89abcdef0123",
            ),
            (
                format!("d={cookie}; Path=/"),
                "slack session cookie",
                "R7tY-1uV5n+",
            ),
        ] {
            assert_eq!(find_secret(&line).map(|m| m.name), Some(name), "{line}");
            assert!(!redact_secrets(&line).contains(tail), "{name}: {line}");
        }
        for line in [
            concat!("xo", "xo-hugs-from-the-whole-team-at-the-office"),
            concat!("XO", "XO-gossip-girl-1-2-3-abcdef"),
            concat!("the xo", "xs- prefix was retired"),
            concat!("xo", "xr-abc"),
            concat!("xo", "xc-12-34-56-abcdef"),
            concat!("xo", "xd-short%2Fcookie"),
        ] {
            assert_eq!(find_secret(line), None, "{line}");
        }
    }

    /// [`detections_at`] with no gate: every row of both tables, on every line.
    fn ungated(
        line: &str,
        boundary: &dyn Fn(usize) -> bool,
        options: ScanOptions,
    ) -> Vec<(&'static str, std::ops::Range<usize>, usize)> {
        let prefixed = SECRET_PATTERNS.iter().flat_map(|p| {
            let spans = p.spans(line, boundary);
            spans.map(move |s| (p.name, s, p.prefix.len()))
        });
        let contextual = CONTEXT_PATTERNS.iter().flat_map(|p| {
            let spans = (p.spans)(line, boundary, options).into_iter();
            spans.map(move |s| (p.name, s, p.keep))
        });
        prefixed.chain(contextual).collect()
    }

    /// `line` with none of `words` left in it, in any case.
    fn without_words(line: &str, words: &[&[&str]]) -> String {
        let mut line = line.to_string();
        while let Some(at) = words.iter().copied().flatten().find_map(|word| {
            let held = |w: &[u8]| w.eq_ignore_ascii_case(word.as_bytes());
            let at = line.as_bytes().windows(word.len()).position(held)?;
            Some(at..at + word.len())
        }) {
            line.replace_range(at, "~");
        }
        line
    }

    /// The gate itself: what it lets through on a line, by name.
    fn admitted(line: &str) -> Vec<&'static str> {
        let bytes = ByteSet::of(line.as_bytes());
        let rows = PATTERN_GATE.rows(line, bytes);
        let pairs = BytePairs::of(line);
        let prefixed = SECRET_PATTERNS.iter().enumerate();
        let prefixed = prefixed
            .filter(|(row, p)| (rows >> row) & 1 == 1 && pairs.may_hold(p.prefix))
            .map(|(_, p)| p.name);
        let contextual = CONTEXT_PATTERNS
            .iter()
            .filter(|p| p.has_room(line, bytes) && p.may_hold_a_word(&pairs))
            .map(|p| p.name);
        prefixed.chain(contextual).collect()
    }

    /// Source lines without a credential's words cost no search for one.
    #[test]
    fn ordinary_lines_are_searched_for_next_to_nothing() {
        for line in [
            "    let mut found = std::collections::BTreeSet::new();",
            "        for (name, span) in rows.iter().zip(others) {",
            "import { readFileSync } from \"node:fs\";",
            "// The end of a line that says what the next one does.",
            "\tif err := walk(dir, func(path string) error { return nil }); err != nil {",
        ] {
            let admitted = admitted(line);
            let words = |name: &&str| {
                let row = CONTEXT_PATTERNS.iter().find(|p| p.name == *name);
                row.is_some_and(|p| !p.words.is_empty())
            };
            assert_eq!(
                admitted.iter().filter(|n| words(n)).count(),
                0,
                "{line}: {admitted:?}"
            );
            assert!(admitted.len() <= 4, "{line}: {admitted:?}");
        }
    }

    /// A word is found by its pairs wherever it stands and in either case.
    #[test]
    fn no_word_of_a_table_is_missed_by_its_pairs() {
        let words = CONTEXT_PATTERNS
            .iter()
            .flat_map(|p| p.words.iter().copied().flatten());
        for word in words
            .copied()
            .chain(SECRET_PATTERNS.iter().map(|p| p.prefix))
        {
            for written in [word.to_string(), word.to_ascii_uppercase()] {
                for line in [
                    written.clone(),
                    format!("é{written}é"),
                    format!("a {written}\t1"),
                ] {
                    assert!(BytePairs::of(&line).may_hold(word), "{word} in {line:?}");
                }
            }
        }
        for p in CONTEXT_PATTERNS {
            for word in p.words.iter().copied().flatten() {
                assert_eq!(*word, word.to_ascii_lowercase(), "{}", p.name);
            }
        }
    }

    /// Scans `line` in both profiles with the gate and without, and returns the
    /// rows that matched.
    fn assert_the_gate_skips_nothing(line: &str) -> std::collections::BTreeSet<&'static str> {
        let mut found = std::collections::BTreeSet::new();
        for mode in [RedactionMode::HighConfidence, RedactionMode::StrictEgress] {
            let options = ScanOptions::default().with_mode(mode);
            for everywhere in [false, true] {
                let boundary = |_: usize| everywhere;
                let gated: Vec<_> = detections_at(line, &boundary, options).collect();
                let all = ungated(line, &boundary, options);
                assert_eq!(gated, all, "{mode:?}: {line:?}");
                found.extend(gated.into_iter().map(|(name, ..)| name));
            }
            // What a row says it needs, it needs: without those bytes it
            // finds nothing, however much else of the line is there.
            for p in CONTEXT_PATTERNS {
                let needed = |c: char| {
                    let mut bytes = [0; 4];
                    ByteSet::of(c.encode_utf8(&mut bytes).as_bytes()).meets(p.needs)
                };
                let without = line.replace(needed, "x");
                let spans = (p.spans)(&without, &|_| true, options);
                assert!(spans.is_empty(), "{mode:?}, {}: {without:?}", p.name);
                for span in (p.spans)(line, &|_| true, options) {
                    assert!(span.len() >= p.min_len, "{}: {line:?}", p.name);
                }
                if !p.words.is_empty() {
                    let without = without_words(line, p.words);
                    let spans = (p.spans)(&without, &|_| true, options);
                    assert!(spans.is_empty(), "{mode:?}, {}: {without:?}", p.name);
                }
            }
        }
        let quotes = line.matches(['"', '\'']).count();
        assert!(quotes >= 4 || !has_quoted_join(line, &Dead::default()));
        found
    }

    /// The gate only skips rows that find nothing, on lines built to sit at the
    /// edge of every row: its prefix, bodies around its floor, one byte changed,
    /// and the contexts the second table reads. Under strict egress too, whose
    /// detectors excuse less and read whole headers.
    #[test]
    fn a_gated_scan_finds_exactly_what_an_ungated_one_does() {
        let frames = [
            ("", ""),
            ("x = '", "'"),
            ("password: ", ""),
            ("Authorization: Bearer ", ""),
            ("AUTHORIZATION\tDIGEST response=", ""),
            ("Cookie: session=", "; b=c"),
            ("Authorization: ", ""),
            ("authorization = token ", ""),
            ("authorization ", ""),
            ("{\"Authorization\": ", " }"),
            (r#"{\"authorization\": \""#, r#"\"}"#),
            ("Set-Cookie: a=", ""),
            (r"\r\nCookie: a=", r"\r\n"),
            ("cookie a=", ""),
            ("x-api-key=", ""),
            ("https://user:", "@host/p"),
            ("incoming+group-1-", "-issue-2@example.com"),
            ("mysql -p", " db"),
            ("sshpass\u{a0}-p\u{a0}", ""),
            ("curl\u{2003}-u\u{2003}me:", ""),
            ("password\u{b}", ""),
            ("123456789:", ""),
            ("bot12345678:AAH", ""),
            (
                fixture("-----be¦gin rsa private key-----"),
                fixture("-----e¦nd rsa private key-----"),
            ),
            ("é", "é"),
        ];
        const ALPHABET: &[u8] = b"Zq7fK2mB9xWc4LrT0vNa8eYd3HgJ5pSu6RiQ1oPt-_.abcdef0123456789";
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |below: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % below
        };
        let mut found = std::collections::BTreeSet::new();
        let mut check = |line: &str| {
            found.extend(assert_the_gate_skips_nothing(line));
        };
        let jwt = fixture("eyJhbGciOiJIUzI1NiJ9.ey¦JzdWIiOiIxMjM0In0.");
        let floors = SECRET_PATTERNS.iter().map(|p| (p.prefix, p.min_len));
        for (prefix, floor) in floors.chain([("", 35), (jwt, 60)]) {
            for frame in frames {
                for extra in [-1i32, 0, 1, 40] {
                    let body = (floor as i32 + extra - prefix.len() as i32).max(0) as usize;
                    let body: String = (0..body)
                        .map(|_| ALPHABET[next(ALPHABET.len())] as char)
                        .collect();
                    let line = format!("{}{prefix}{body}{}", frame.0, frame.1);
                    check(&line);
                    let at = next(line.len());
                    if line.is_char_boundary(at) && line.is_char_boundary(at + 1) {
                        check(&format!("{}{}", &line[..at], &line[at + 1..]));
                        check(&format!("{}{}{}", &line[..at], "K", &line[at + 1..]));
                    }
                }
            }
        }
        for line in include_str!("../tests/corpus_golden.tsv").lines() {
            check(line);
        }
        let last = concat!("abcdefghijklmnopqrst", "uvwxyz1");
        for line in [
            concat!(
                "-----BE",
                "GIN… (20 chars) MIIB -----E",
                "ND RSA PRIVATE KEY-----"
            )
            .to_string(),
            format!("MTIzNDU2Nzg5MDEyMzQ1Njc4.GaBcDe.{last}"),
        ] {
            check(&line);
        }
        for p in CONTEXT_PATTERNS {
            assert!(
                found.contains(p.name),
                "{} never matched: {found:?}",
                p.name
            );
        }
        assert!(
            found.len() > 60,
            "only {} rows ever matched: {found:?}",
            found.len()
        );
        for strict in ["http authorization header", "http cookie header"] {
            assert!(found.contains(strict), "{strict} never matched: {found:?}");
        }
    }

    /// The table's own invariant: a key is longer than its prefix, so the
    /// body check never slices a token shorter than the prefix it starts with.
    #[test]
    fn every_floor_is_longer_than_its_prefix() {
        for p in SECRET_PATTERNS {
            assert!(p.min_len > p.prefix.len(), "{}", p.name);
        }
    }

    /// Single-line JSON or quoted strings with an unclosed `${` or `{{` must
    /// not hide subsequent credential assignments just because a closing `}`
    /// appears later on the line.
    #[test]
    fn unclosed_template_in_json_or_quotes_does_not_hide_later_assignments() {
        for (line, secret) in [
            (
                fixture(r#"{"note":"${unclosed","api_key"¦:"Xk9mPq2Rs7Tv4Wz8"}"#),
                "Xk9mPq2Rs7Tv4Wz8",
            ),
            (
                fixture(r#"{"note":"{{unclosed","password"¦:"Tr0ub4dor9Xy2Zq"}"#),
                "Tr0ub4dor9Xy2Zq",
            ),
            (
                fixture(r#"{"note":"${a\"b","token"¦:"Qp7Lk3Mn9Rs2Vx5"}"#),
                "Qp7Lk3Mn9Rs2Vx5",
            ),
            (
                fixture(r#"foo = {{unclosed ; api_key¦ = "Xk9mPq2Rs7Tv4Wz8" }"#),
                "Xk9mPq2Rs7Tv4Wz8",
            ),
            (
                fixture(
                    r#"const s = "${open"; const password¦ = "Tr0ub4dor9Xy2Zq"; const t = "${ok}";"#,
                ),
                "Tr0ub4dor9Xy2Zq",
            ),
            (
                fixture(
                    r#"const s = "{{open"; const password¦ = "Tr0ub4dor9Xy2Zq"; const t = "{{ok}}";"#,
                ),
                "Tr0ub4dor9Xy2Zq",
            ),
        ] {
            assert!(contains_secret(line), "missed: {line}");
            let out = redact_secrets(line);
            assert!(!out.contains(secret), "{line} -> {out}");
        }
        // Genuine templates that close on the same line still hide their own
        // separators.
        for line in [
            r#"{"api_key":"${API_KEY:?missing}"}"#,
            r#"token={{ .Values.token | default "x" }}"#,
        ] {
            assert!(!contains_secret(line), "flagged: {line}");
        }
    }

    /// Backslash-escaped quotes inside a quoted credential value stay inside
    /// the span; an even number of backslashes before the closing quote still
    /// closes it.
    #[test]
    fn escaped_quotes_in_assigned_literals_are_redacted_whole() {
        for (line, leaked_fragments) in [
            (
                fixture(r#"password¦ = "a\"SuperSecret99Xz""#),
                &["SuperSecret99Xz"][..],
            ),
            (
                fixture(r#"password¦ = "SuperSecret1\"TailLeak99""#),
                &["SuperSecret1", "TailLeak99"][..],
            ),
            (
                fixture(r#"password¦ = "SuperSecret99\\""#),
                &["SuperSecret99"][..],
            ),
            (
                fixture(r#"password¦ = "SuperSecret99\\\"TailLeak77""#),
                &["SuperSecret99", "TailLeak77"][..],
            ),
            (
                fixture(r#"api_key¦ = 'x\'Xk9mPq2Rs7Tv4Wz8'"#),
                &["Xk9mPq2Rs7Tv4Wz8"][..],
            ),
        ] {
            assert!(contains_secret(line), "missed: {line}");
            let out = redact_secrets(line);
            for frag in leaked_fragments {
                assert!(!out.contains(frag), "{line} -> {out} leaked {frag}");
            }
        }
        // An even-backslash closing quote must not swallow text after it.
        let line = fixture(r#"password¦ = "SuperSecret99\\" ; ok = 1"#);
        let out = redact_secrets(line);
        assert!(!out.contains("SuperSecret99"), "{out}");
        assert!(out.ends_with(r#"" ; ok = 1"#), "{out}");
    }

    /// Alphanumeric and upper-alphanumeric vendor prefixes stop at punctuation
    /// (`/`, `-`, `_`, `=`, `+`), while `A3T` still rejects mixed-case bodies.
    #[test]
    fn alphanumeric_and_upper_alphanumeric_keys_stop_at_punctuation() {
        let akia = token(&["AK", "IA"], "Q3EGRTWQKYZXN7M2");
        let a3t_upper = token(&["A3", "T"], "1234567890ABCDEFG");
        let sk_key = token(
            &["s", "k-"],
            "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0U1v2W3x4",
        );
        let npm_key = token(&["np", "m_"], "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        for (line, tail) in [
            (
                format!("https://example.test/keys/{akia}/download"),
                "TWQKYZXN7M2",
            ),
            (format!("{akia}-prod"), "TWQKYZXN7M2"),
            (format!("{akia}_key"), "TWQKYZXN7M2"),
            (format!("{akia}=1"), "TWQKYZXN7M2"),
            (format!("{akia}+extra"), "TWQKYZXN7M2"),
            (format!("{a3t_upper}/resource"), "7890ABCDEFG"),
            (format!("{a3t_upper}-prod"), "7890ABCDEFG"),
            (format!("{sk_key}/v1"), "Q7r8S9t0U1v2W3x4"),
            (format!("sk-{sk_key}"), "Q7r8S9t0U1v2W3x4"),
            (format!("{npm_key}_suffix"), "K1l2M3n4O5p6Q7r8"),
        ] {
            assert!(contains_secret(&line), "missed: {line}");
            let out = redact_secrets(&line);
            assert!(!out.contains(tail), "{line} -> {out}");
        }
        // Mixed-case A3T is still rejected, even before punctuation.
        for line in [
            token(&["A3", "T"], "aBcDeFgHiJkLmNoPq"),
            format!("{}/path", token(&["A3", "T"], "aBcDeFgHiJkLmNoPq")),
            concat!("sk-", "this-is-a-very-long-kebab-case-identifier-name-here").to_string(),
            "fn npm_scan_package_manifest_handles_scoped_names()".to_string(),
        ] {
            assert!(!contains_secret(&line), "flagged: {line}");
        }
    }

    /// HTTP auth schemes accept horizontal tab separators as well as spaces.
    #[test]
    fn auth_schemes_accept_tab_separators() {
        for (line, secret) in [
            (
                fixture("Authorization: Bear¦er\tAb12Cd34Ef56Gh78Ij90"),
                "Ab12Cd34Ef56Gh78Ij90",
            ),
            (
                fixture("Authorization: Tok¦en\t\t  Xy98Zw76Vu54Ts32Rq10"),
                "Xy98Zw76Vu54Ts32Rq10",
            ),
            (
                fixture("Authorization: Bas¦ic\tdXNlcjpwYXNzd29yZA=="),
                "dXNlcjpwYXNzd29yZA==",
            ),
            (
                fixture("Authorization: Bear¦er \t Ab12Cd34Ef56Gh78Ij90"),
                "Ab12Cd34Ef56Gh78Ij90",
            ),
        ] {
            assert!(contains_secret(line), "missed: {line}");
            let out = redact_secrets(line);
            assert!(!out.contains(secret), "{line} -> {out}");
        }
        for line in [
            fixture("Authorization: Bear¦erAb12Cd34Ef56Gh78Ij90"),
            fixture("Authorization: Bear¦er\tshort1"),
            fixture("Authorization: Bas¦ic\tnot_base64"),
        ] {
            assert!(!contains_secret(line), "flagged: {line}");
        }
    }

    /// Unquoted `{{...}}` in Go composite literals and JSX object props, as
    /// well as `${` inside inline comments or unclosed `${` before an object
    /// literal, must be caught by default fail-closed scanning.
    #[test]
    fn double_brace_code_and_comment_openers_do_not_bypass_redaction() {
        for (line, secret) in [
            (
                fixture(r#"[]Cred{{Password¦: "SuperSecretPassword123!"}}"#),
                "SuperSecretPassword123!",
            ),
            (
                fixture(r#"<Client config={{ apiKey¦: "SuperSecretKey12345!" }} />"#),
                "SuperSecretKey12345!",
            ),
            (
                fixture(r#"/* ${env */ const cfg = { password¦: "SuperSecretPassword123!" };"#),
                "SuperSecretPassword123!",
            ),
            (
                fixture(
                    r#"/*/*/ /* ${env */ const cfg = { password¦: "SuperSecretPassword123!" };"#,
                ),
                "SuperSecretPassword123!",
            ),
            (
                fixture(r#"// ${env} password¦ = "SuperSecretPassword123!""#),
                "SuperSecretPassword123!",
            ),
            (
                fixture(r#"// password¦ = "SuperSecretPassword123!""#),
                "SuperSecretPassword123!",
            ),
            (
                fixture(r#"/* api_key¦: "SuperSecretKey12345!" */"#),
                "SuperSecretKey12345!",
            ),
            (
                fixture(
                    r#"const x = ${unclosed ; const cfg = { password¦: "SuperSecretPassword123!" };"#,
                ),
                "SuperSecretPassword123!",
            ),
        ] {
            assert!(contains_secret(line), "missed: {line}");
            let out = redact_secrets(line);
            assert!(!out.contains(secret), "{line} -> {out}");
        }
    }

    /// Balanced `${...}` expansions outside comments remain suppressed
    /// everywhere, while `{{...}}` interior suppression is opt-in via
    /// `TemplatePolicy::AllowDoubleBrace`.
    #[test]
    fn template_policy_controls_double_brace_suppression() {
        let tpl_opts = ScanOptions::new().with_templates(TemplatePolicy::AllowDoubleBrace);

        // Genuine `${...}` templates stay unflagged in both modes, including
        // after `https://` URLs.
        for line in [
            "api_key: ${API_KEY:?missing}",
            "url=https://example.test/?k=${API_KEY:?missing}",
            "api_key: ${API_KEY:?isn't_set1234}",
            "token: ${{ secrets.DEPLOY_KEY }}",
        ] {
            assert!(!contains_secret(line), "flagged default: {line}");
            assert!(
                !contains_secret_with_options(line, tpl_opts),
                "flagged template: {line}"
            );
        }

        // Closed `{{...}}` with interior `:`/`=` is suppressed only when
        // `AllowDoubleBrace` is enabled.
        let double_brace_expr = fixture(r#"{{ dict "api_key"¦: "SuperSecretKey12345!" }}"#);
        assert!(
            contains_secret(double_brace_expr),
            "default mode must catch: {double_brace_expr}"
        );
        assert!(
            !contains_secret_with_options(double_brace_expr, tpl_opts),
            "template mode must suppress: {double_brace_expr}"
        );

        // Even with `AllowDoubleBrace`, `{{` inside a comment or unclosed `{{`
        // must not hide later credentials.
        for line in [
            fixture(r#"/* {{ */ const password¦ = "SuperSecretPassword123!"; /* }} */"#),
            fixture(r#"{{ unclosed ; password¦ = "SuperSecretPassword123!""#),
            fixture(r#"{{ .Values.ok }} password¦ = "SuperSecretPassword123!""#),
        ] {
            assert!(
                contains_secret_with_options(line, tpl_opts),
                "template mode must still catch: {line}"
            );
        }
    }

    #[test]
    fn generic_cookie_and_set_cookie_headers_are_detected_and_redacted() {
        let cookie_line = fixture("Coo¦kie: session=a8f9c2e1b4d7093f; theme=dark");
        assert!(contains_secret(cookie_line), "missed: {cookie_line}");
        let found = find_secret(cookie_line).expect("cookie detected");
        assert_eq!(found.name, "http cookie credential");
        let redacted = redact_secrets(cookie_line);
        assert!(!redacted.contains("a8f9c2e1b4d7093f"), "{redacted}");
        assert!(redacted.contains("theme=dark"), "{redacted}");

        let set_cookie =
            fixture("Set-Coo¦kie: sid=Xy98Zw76Vu54Ts32; Path=/; HttpOnly; SameSite=Strict");
        assert!(contains_secret(set_cookie), "missed: {set_cookie}");
        let redacted_sc = redact_secrets(set_cookie);
        assert!(!redacted_sc.contains("Xy98Zw76Vu54Ts32"), "{redacted_sc}");
        assert!(redacted_sc.contains("HttpOnly"), "{redacted_sc}");

        // Benign / non-secret lines must not trigger high-confidence mode.
        for benign in [
            "cookie: string",
            "Cookie: theme=dark",
            "Set-Cookie: lang=en; Path=/; HttpOnly",
            "Cookie: <redacted>",
        ] {
            assert!(!contains_secret(benign), "false positive on: {benign}");
        }
    }

    #[test]
    fn single_line_pem_block_body_is_redacted() {
        let pem = format!(
            "{}MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSj{}",
            concat!("-----BEGIN RSA PRIVATE", " KEY-----"),
            concat!("-----END RSA PRIVATE", " KEY-----"),
        );
        assert!(contains_secret(&pem));
        let redacted = redact_secrets(&pem);
        assert!(!redacted.contains("MIIEvQIBADAN"), "{redacted}");
        assert!(!contains_secret(&redacted), "{redacted}");
    }

    #[test]
    fn extended_auth_schemes_and_key_names_are_detected() {
        let negotiate = fixture("Authorization: Nego¦tiate YIIF1QYGKwYBBQUCoIIFyTCCBcWg");
        assert!(contains_secret(negotiate));
        assert!(!redact_secrets(negotiate).contains("YIIF1QYGKwYBBQUCoIIFyTCCBcWg"));

        let aws4 = fixture(
            "Authorization: AWS4-HMAC-SHA¦256 Credential=x/2026/us-east-1/s3/aws4_request, Signature=0123456789abcdef0123456789abcdef",
        );
        assert!(contains_secret(aws4));
        assert!(!redact_secrets(aws4).contains("0123456789abcdef0123456789abcdef"));

        let master = fixture("master_¦key = \"K9mP4xQ7vL2nR8wT\"");
        assert!(contains_secret(master));
        let jwt_k = fixture("jwt_¦key = \"J8nR4xM2qW9pL5vT\"");
        assert!(contains_secret(jwt_k));
    }

    #[test]
    fn full_contextual_mode_handles_pem_headers_urls_and_cli_flags() {
        let pem = format!(
            "{}\nMIIEvQIBADANBgkqhkiG9w0\n{}",
            concat!("-----BEGIN PRIVATE", " KEY-----"),
            concat!("-----END PRIVATE", " KEY-----"),
        );
        assert_eq!(
            redact_secrets_with_mode(&pem, RedactionMode::Full),
            "<private key redacted>"
        );

        let auth = fixture("Author¦ization: Bearer shorttok");
        assert_eq!(
            redact_secrets_with_mode(auth, RedactionMode::Full),
            "Authorization: Bearer <redacted>"
        );
        assert!(find_secret_with_mode(auth, RedactionMode::HighConfidence).is_none());
        assert!(find_secret_with_mode(auth, RedactionMode::Full).is_some());

        let cookie = fixture("Coo¦kie: sid=abc");
        assert_eq!(
            redact_secrets_with_mode(cookie, RedactionMode::Full),
            "Cookie: <redacted>"
        );

        let url = fixture("https:/¦/alice:s3cret@example.com/repo.git");
        assert_eq!(
            redact_secrets_with_mode(url, RedactionMode::Full),
            "https://alice:<redacted>@example.com/repo.git"
        );
        assert_eq!(
            redact_contextual("https://registry.example.com:8443/@scope/pkg"),
            "https://registry.example.com:8443/@scope/pkg"
        );

        let cli = fixture("cu¦rl --tok¦en mytok -¦u alice¦:pw123 https://api.example.com");
        assert_eq!(
            redact_contextual(cli),
            "curl --token <redacted> -u <redacted> https://api.example.com"
        );

        // Non-ASCII bytes immediately preceding "cookie" must not panic on char boundaries.
        let rtl = "\u{202e}\\cookie=";
        assert!(!contains_secret(rtl));
        assert_eq!(redact_secrets(rtl), rtl);

        // Unicode simple case folding (Kelvin sign U+212A -> k, long s U+017F -> s).
        for folded in [
            "api_\u{212a}ey=opaque-value",
            "pa\u{17f}\u{17f}word=opaque-value",
            "\u{17f}ecret=opaque-value",
        ] {
            assert!(
                !redact_contextual(folded).contains("opaque-value"),
                "{folded:?}"
            );
        }
    }

    #[test]
    fn quoted_cookie_digest_escaped_quotes_and_json_brace_redaction() {
        // 1. Quoted cookie values in both high-confidence and contextual modes.
        let quoted_cookie = fixture("Coo¦kie: session=\"a8f9c2e1b4d7093f\"; theme=dark");
        assert!(contains_secret(quoted_cookie), "missed: {quoted_cookie}");
        let hc_cookie = redact_secrets(quoted_cookie);
        assert!(!hc_cookie.contains("a8f9c2e1b4d7093f"), "{hc_cookie}");
        assert!(hc_cookie.contains("theme=dark"), "{hc_cookie}");
        let full_cookie = redact_contextual(quoted_cookie);
        assert!(!full_cookie.contains("a8f9c2e1b4d7093f"), "{full_cookie}");
        assert_eq!(full_cookie, "Cookie: <redacted>");

        let quoted_set_cookie = fixture("Set-Coo¦kie: sid='Xy98Zw76Vu54Ts32'; Path=/; HttpOnly");
        assert!(contains_secret(quoted_set_cookie));
        assert!(!redact_secrets(quoted_set_cookie).contains("Xy98Zw76Vu54Ts32"));
        assert_eq!(
            redact_contextual(quoted_set_cookie),
            "Set-Cookie: <redacted>"
        );

        // 2. Digest Authorization header with quoted parameters before `response`.
        let digest = fixture(
            "Author¦ization: Digest username=\"alice\", realm=\"api\", nonce=\"abc\", response=\"deadbeef12345678\"",
        );
        let redacted_digest = redact_contextual(digest);
        assert!(
            !redacted_digest.contains("deadbeef12345678"),
            "{redacted_digest}"
        );
        assert_eq!(redacted_digest, "Authorization: Digest <redacted>");

        // Digest embedded inside single-quoted curl -H argument.
        let embedded_digest = fixture(
            "cu¦rl -H 'Author¦ization: Digest username=\"alice\", response=\"deadbeef12345678\"' https://example.com",
        );
        assert_eq!(
            redact_contextual(embedded_digest),
            "curl -H 'Authorization: Digest <redacted>' https://example.com"
        );

        // 3. Escaped quotes inside quoted credential values.
        let escaped_pw = fixture("{\"pass¦word\": \"abc\\\"def123secret\"}");
        let redacted_pw = redact_contextual(escaped_pw);
        assert!(!redacted_pw.contains("def123secret"), "{redacted_pw}");
        assert_eq!(redacted_pw, "{\"password\": \"<redacted>\"}");

        let escaped_single = fixture("pass¦word='abc\\'def123secret'");
        let redacted_single = redact_contextual(escaped_single);
        assert!(
            !redacted_single.contains("def123secret"),
            "{redacted_single}"
        );
        assert_eq!(redacted_single, "password='<redacted>'");

        // 4. Bare credential value inside JSON object preserves closing brace `}`.
        let bare_json = fixture("{\"pass¦word\":12345}");
        assert_eq!(redact_contextual(bare_json), "{\"password\":<redacted>}");
    }

    #[test]
    fn http_auth_headers_including_private_token_are_redacted() {
        for (line, secret) in [
            (
                fixture("PRIVATE-TOKE¦N: gl_secret_token_987654"),
                "gl_secret_token_987654",
            ),
            (
                fixture("private-toke¦n=abc123xyz789secret"),
                "abc123xyz789secret",
            ),
            (
                fixture("ERROR auth header x-api-ke¦y: secret_api_header_val_999 failed"),
                "secret_api_header_val_999",
            ),
            (fixture("X-Auth-Toke¦n: tok_9988776655"), "tok_9988776655"),
            (fixture("X-Access-Toke¦n: acc_1122334455"), "acc_1122334455"),
        ] {
            assert!(contains_secret(line), "missed: {line}");
            let out = redact_secrets(line);
            assert!(!out.contains(secret), "{line} -> {out}");
        }
        for line in [
            "PRIVATE-TOKEN: <your-token>",
            "PRIVATE-TOKEN: ${GITLAB_TOKEN}",
            "X-API-Key: REDACTED",
            "X-API-Key: {token}",
        ] {
            assert!(!contains_secret(line), "flagged: {line}");
        }
    }

    #[test]
    fn single_token_url_userinfo_is_redacted_without_flagging_plain_usernames() {
        for (line, secret) in [
            (
                fixture("https:¦//tok_single_987654321@gitlab.com/org/repo.git"),
                "tok_single_987654321",
            ),
            (
                fixture("https:¦//0123456789abcdef0123456789abcdef@github.com/org/repo.git"),
                "0123456789abcdef0123456789abcdef",
            ),
        ] {
            assert!(contains_secret(line), "missed: {line}");
            let out = redact_secrets(line);
            assert!(!out.contains(secret), "{line} -> {out}");
            assert!(out.contains('@'), "{line} -> {out}");
        }
        for line in [
            "ssh://git@github.com/org/repo.git",
            "https://alice@example.com/org/repo.git",
            "https://${TOKEN}@github.com/org/repo.git",
            "postgres://postgres@localhost:5432/app",
        ] {
            assert!(!contains_secret(line), "flagged: {line}");
        }
    }

    #[test]
    fn jwt_leading_whitespace_and_alg_none_are_redacted_in_both_modes() {
        let std_hdr = fixture("eyJ¦hbGciOiJIUzI1NiJ9");
        let space_hdr = fixture("IHs¦iYWxnIjoiSFMyNTYifQ");
        let nl_hdr = fixture("Cns¦iYWxnIjoiSFMyNTYifQ");
        let tab_hdr = fixture("CXs¦iYWxnIjoiSFMyNTYifQ");
        let cr_hdr = fixture("DXs¦iYWxnIjoiSFMyNTYifQ");
        let std_pay = fixture("eyJ¦zdWIiOiIxMjM0NTY3ODkwIn0");
        let space_pay = fixture("IHs¦ic3ViIjoiMTIzNDU2Nzg5MCJ9");
        let nl_pay = fixture("Cns¦ic3ViIjoiMTIzNDU2Nzg5MCJ9");
        let tab_pay = fixture("CXs¦ic3ViIjoiMTIzNDU2Nzg5MCJ9");
        let alg_none_hdr = fixture("eyJ¦hbGciOiJub25lIiwidHlwIjoiSldUIn0");
        let alg_none_ws_hdr = fixture("IHs¦iYWxnIiA6ICJub25lIn0");
        let sig = "SynthSig0123456789ab";

        let cases: &[(&str, String, &str)] = &[
            (
                "leading space in header",
                format!("tok={space_hdr}.{std_pay}.{sig}"),
                sig,
            ),
            (
                "leading newline in header",
                format!("tok={nl_hdr}.{std_pay}.{sig}"),
                sig,
            ),
            (
                "leading tab in header",
                format!("tok={tab_hdr}.{std_pay}.{sig}"),
                sig,
            ),
            (
                "leading cr in header",
                format!("tok={cr_hdr}.{std_pay}.{sig}"),
                sig,
            ),
            (
                "leading space in payload",
                format!("tok={std_hdr}.{space_pay}.{sig}"),
                sig,
            ),
            (
                "leading newline in payload",
                format!("tok={std_hdr}.{nl_pay}.{sig}"),
                sig,
            ),
            (
                "leading tab in payload",
                format!("tok={std_hdr}.{tab_pay}.{sig}"),
                sig,
            ),
            (
                "unsigned alg:none JWT",
                format!("tok={alg_none_hdr}.{std_pay}."),
                std_pay,
            ),
            (
                "unsigned alg:none JWT with leading space header",
                format!("tok={alg_none_ws_hdr}.{space_pay}."),
                space_pay,
            ),
        ];

        for (label, line, leaked_needle) in cases {
            assert!(contains_secret(line), "{label}: missed in HighConfidence");
            let hc = redact_secrets_with_mode(line, RedactionMode::HighConfidence);
            assert!(
                !hc.contains(leaked_needle),
                "{label}: leaked in HighConfidence"
            );
            assert_eq!(
                redact_secrets_with_mode(&hc, RedactionMode::HighConfidence),
                hc,
                "{label}: HighConfidence not idempotent"
            );

            let full = redact_secrets_with_mode(line, RedactionMode::Full);
            assert!(!full.contains(leaked_needle), "{label}: leaked in Full");
            assert_eq!(
                redact_secrets_with_mode(&full, RedactionMode::Full),
                full,
                "{label}: Full not idempotent"
            );
        }

        // Signed alg (HS256) with empty or short signature must stay unflagged.
        for clean in [
            format!("{std_hdr}.{std_pay}."),
            format!("{std_hdr}.{std_pay}.short"),
        ] {
            assert!(
                !contains_secret(&clean),
                "false positive on non-none empty/short sig"
            );
        }
    }

    #[test]
    fn unclosed_quoted_assignments_and_headers_are_redacted() {
        let trunc_pw = fixture(r#"pass¦word="SuperSecretValue123"#);
        assert!(
            contains_secret(trunc_pw),
            "unclosed quoted assignment missed in HighConfidence"
        );
        let hc_pw = redact_secrets_with_mode(trunc_pw, RedactionMode::HighConfidence);
        assert!(
            !hc_pw.contains("SuperSecretValue123"),
            "unclosed quoted assignment leaked in HighConfidence"
        );
        assert_eq!(
            redact_secrets_with_mode(&hc_pw, RedactionMode::HighConfidence),
            hc_pw,
            "unclosed quoted assignment HighConfidence not idempotent"
        );

        let full_pw = redact_secrets_with_mode(trunc_pw, RedactionMode::Full);
        assert!(
            !full_pw.contains("SuperSecretValue123"),
            "unclosed quoted assignment leaked in Full"
        );
        assert_eq!(
            redact_secrets_with_mode(&full_pw, RedactionMode::Full),
            full_pw,
            "unclosed quoted assignment Full not idempotent"
        );

        let unclosed_auth = fixture("Author¦ization: \"Bear¦er secret_token_123");
        let full_auth = redact_secrets_with_mode(unclosed_auth, RedactionMode::Full);
        assert!(
            !full_auth.contains("secret_token_123"),
            "unclosed Authorization header leaked in Full"
        );
        assert_eq!(
            redact_secrets_with_mode(&full_auth, RedactionMode::Full),
            full_auth,
            "unclosed Authorization header Full not idempotent"
        );

        let unclosed_cookie = fixture("Coo¦kie: \"session=secret_value_123");
        let full_cookie = redact_secrets_with_mode(unclosed_cookie, RedactionMode::Full);
        assert!(
            !full_cookie.contains("secret_value_123"),
            "unclosed Cookie header leaked in Full"
        );
        assert_eq!(
            redact_secrets_with_mode(&full_cookie, RedactionMode::Full),
            full_cookie,
            "unclosed Cookie header Full not idempotent"
        );

        // Unclosed quoted header stops at newline and does not swallow the next line.
        let multiline_auth = format!("{unclosed_auth}\nstatus: ok");
        let full_multi = redact_secrets_with_mode(&multiline_auth, RedactionMode::Full);
        assert!(
            !full_multi.contains("secret_token_123"),
            "multiline unclosed Authorization header leaked"
        );
        assert!(
            full_multi.ends_with("\nstatus: ok"),
            "multiline unclosed Authorization header swallowed next line"
        );
    }

    #[test]
    fn lowercase_and_mixed_case_pem_headers_are_redacted_in_high_confidence() {
        let lower_head = concat!("-----begin rsa private", " key-----");
        let lower_end = concat!("-----end rsa private", " key-----");
        let mixed_head = concat!("-----Begin EC Private", " Key-----");
        let body = "MIIEpAIBAAKCAQEA0Z3VS5JJcds3xfn/ygWyF8PbnGy0AHB7Mhg";

        assert!(
            contains_secret(lower_head),
            "lowercase PEM header missed in HighConfidence"
        );
        let out_head = redact_secrets(lower_head);
        assert!(!out_head.contains("rsa private"), "lowercase header leaked");
        assert!(!contains_secret(&out_head), "redacted header still flagged");
        assert_eq!(
            redact_secrets(&out_head),
            out_head,
            "lowercase PEM header not idempotent"
        );

        assert!(
            contains_secret(mixed_head),
            "mixed-case PEM header missed in HighConfidence"
        );
        let out_mixed = redact_secrets(mixed_head);
        assert!(!contains_secret(&out_mixed), "redacted mixed still flagged");

        let block = format!("{lower_head}\n{body}\n{lower_end}");
        let out_block = redact_secrets(&block);
        assert!(!out_block.contains(body), "lowercase PEM body leaked");
        assert!(!out_block.contains("rsa private"), "lowercase PEM leaked");
        assert!(!contains_secret(&out_block), "redacted block still flagged");
        assert_eq!(
            redact_secrets(&out_block),
            out_block,
            "lowercase PEM block not idempotent"
        );
    }

    #[test]
    fn placeholder_substrings_inside_real_passwords_are_redacted() {
        for (label, line, leaked_needle) in [
            (
                "contains sample",
                fixture(r#"pass¦word="my_sample_Prod99!Secret""#),
                "Prod99!Secret",
            ),
            (
                "contains fake",
                fixture(r#"pass¦word="my_fake_Prod99!Secret""#),
                "Prod99!Secret",
            ),
            (
                "contains double brace",
                fixture(r#"pass¦word="my_{{Prod99!Secret""#),
                "Prod99!Secret",
            ),
            (
                "contains closed double brace inside secret",
                fixture(r#"pass¦word="my_{{x}}Prod99!Secret""#),
                "Prod99!Secret",
            ),
            (
                "contains angle bracket pair",
                fixture(r#"pass¦word="my_<x>_Prod99!Secret""#),
                "Prod99!Secret",
            ),
        ] {
            assert!(contains_secret(line), "{label}: missed in HighConfidence");
            let hc = redact_secrets(line);
            assert!(
                !hc.contains(leaked_needle),
                "{label}: leaked in HighConfidence"
            );
            assert_eq!(redact_secrets(&hc), hc, "{label}: not idempotent");
        }

        // Pure whole-value placeholders and exact templates remain exempted.
        for clean in [
            r#"password = "<your-password>""#,
            r#"password = "REDACTED""#,
            r#"password = "changeme""#,
            r#"password = "placeholder""#,
            r#"password = "{{.Values.password}}""#,
            r#"token = "fake-token-for-tests""#,
        ] {
            assert!(!contains_secret(clean), "false positive on {clean:?}");
        }
    }

    const STRICT: RedactionMode = RedactionMode::StrictEgress;

    /// Strict redaction hides `needle`, every strict entry point agrees the
    /// input carried a secret, and the output is stable when redacted again.
    fn assert_strict_withholds(label: &str, input: &str, needle: &str) -> String {
        input.lines().for_each(|line| {
            assert_the_gate_skips_nothing(line);
        });
        let out = redact_secrets_with_mode(input, STRICT);
        assert!(!out.contains(needle), "{label}: leaked in {out:?}");
        assert!(
            contains_secret_with_mode(input, STRICT),
            "{label}: contains_secret_with_mode missed"
        );
        assert!(
            input
                .lines()
                .any(|line| find_secret_with_mode(line, STRICT).is_some()),
            "{label}: find_secret_with_mode missed"
        );
        assert_eq!(
            redact_secrets_with_mode(&out, STRICT),
            out,
            "{label}: not idempotent"
        );
        assert!(
            !contains_secret_with_mode(&out, STRICT),
            "{label}: output still reads as a secret: {out:?}"
        );
        let report = redact_secrets_report_with_mode(input, STRICT);
        assert_eq!(report.text, out, "{label}: report text differs");
        assert!(report.spans > 0, "{label}: report counted no span");
        out
    }

    #[test]
    fn strict_egress_redacts_placeholder_shaped_secrets() {
        let cases = [
            (
                "fake substring",
                fixture("pass¦word=\"fake-password-123\""),
                "fake-password-123",
            ),
            (
                "double-brace value",
                fixture("api_¦key=\"{{live_key_9f8e}}\""),
                "live_key_9f8e",
            ),
            (
                "unquoted double-brace value",
                fixture("api_¦key={{live_key_9f8e}}"),
                "live_key_9f8e",
            ),
            (
                "angle-bracket value",
                fixture("api_¦key=\"<prod-token-9f8e>\""),
                "prod-token-9f8e",
            ),
            (
                "dollar-led value",
                fixture("pass¦word=\"$ecretValue99\""),
                "ecretValue99",
            ),
            (
                "templated url password",
                fixture("post¦gres://app:{{db_pass_9f8e}}@db.internal/prod"),
                "db_pass_9f8e",
            ),
            (
                "dollar-led url password",
                fixture("post¦gres://app:$ecretValue99@db.internal/prod"),
                "ecretValue99",
            ),
            (
                "placeholder-shaped auth header",
                fixture("X-API-¦Key: <prod-token-9f8e>"),
                "prod-token-9f8e",
            ),
        ];
        for (label, input, needle) in cases {
            assert_strict_withholds(label, input, needle);
            // The default profile still reads each as a stand-in.
            assert_eq!(redact_secrets(input), input, "{label}: default changed");
        }
    }

    #[test]
    fn strict_egress_redacts_opaque_authorization_and_cookie_headers() {
        let cases = [
            (
                "opaque scheme",
                fixture("Authori¦zation: Opaque abcdef123456"),
                "abcdef123456",
            ),
            (
                "no scheme",
                fixture("Authori¦zation: abcdef123456"),
                "abcdef123456",
            ),
            (
                "templated bearer",
                fixture("Authori¦zation: Bea¦rer {{live_key_9f8e}}"),
                "live_key_9f8e",
            ),
            (
                "json header",
                fixture("{\"Authori¦zation\":\"Custom abc123\",\"next\":\"kept\"}"),
                "abc123",
            ),
            (
                "curl header",
                fixture("curl -H \"Authori¦zation: Custom abc123\" https://example.test/x"),
                "abc123",
            ),
            (
                "assigned with a scheme",
                fixture("AUTHORI¦ZATION=Bea¦rer abc123"),
                "abc123",
            ),
            ("short cookie", fixture("Coo¦kie: session=abc123"), "abc123"),
            (
                "set-cookie with attributes",
                fixture("Set-Coo¦kie: sid=abc; Path=/; HttpOnly"),
                "sid=abc",
            ),
            (
                "json cookie",
                fixture("{\"Coo¦kie\":\"sid=abc1\",\"next\":\"kept\"}"),
                "abc1",
            ),
        ];
        for (label, input, needle) in cases {
            let out = assert_strict_withholds(label, input, needle);
            for kept in ["\"next\":\"kept\"", "https://example.test/x"] {
                if input.contains(kept) {
                    assert!(out.contains(kept), "{label}: redacted too far: {out:?}");
                }
            }
        }
    }

    #[test]
    fn strict_egress_withholds_whole_headers_past_escapes_backslashes_and_inner_quotes() {
        let cases = [
            (
                "cookie after a literal CRLF",
                fixture("{\"raw\":\"GET / HTTP/1.1\\r\\nCoo¦kie: sid=abc123\"}"),
                "abc123",
            ),
            (
                "authorization after a literal CRLF",
                fixture("GET / HTTP/1.1\\r\\nAuthori¦zation: Opaque abcdef123456"),
                "abcdef123456",
            ),
            (
                "cookie holding JSON",
                fixture("Coo¦kie: prefs={\"theme\":\"dark\"}; sid=abc123"),
                "abc123",
            ),
            (
                "authorization holding a quote",
                fixture("Authori¦zation: Opaque abc'def456"),
                "def456",
            ),
            (
                "quote inside a header in the other quote",
                fixture("curl -H \"Authori¦zation: Opaque abc'def456\" https://example.test/x"),
                "def456",
            ),
            (
                "double quote inside a single-quoted header",
                fixture("curl -H 'Authori¦zation: Opaque abc\"def456' https://example.test/x"),
                "def456",
            ),
            (
                "backslash in an authorization value",
                fixture("Authori¦zation: Custom CORP\\alice:hunter2"),
                "hunter2",
            ),
            (
                "backslash in a cookie",
                fixture("Coo¦kie: a=x\\073sid=abc123"),
                "abc123",
            ),
        ];
        for (label, input, needle) in cases {
            let out = assert_strict_withholds(label, input, needle);
            if input.contains("https://example.test/x") {
                assert!(
                    out.ends_with(" https://example.test/x"),
                    "{label}: redacted too far: {out:?}"
                );
            }
        }
        // A type and a map entry that names a variable are code, not headers.
        for line in [
            fixture("fn check(authori¦zation: Option<String>, user: u64) -> bool {"),
            fixture("function f(authori¦zation: string, id: number) {"),
            fixture("fn f(authori¦zation: &str) { todo!() }"),
            fixture("headers = {\"Authori¦zation\": token }"),
        ] {
            assert_eq!(
                redact_secrets_with_mode(line, STRICT),
                line,
                "strict changed {line:?}"
            );
        }
    }

    #[test]
    fn strict_egress_redacts_unclosed_quoted_values_to_end_of_line() {
        let cases = [
            (
                "short unclosed password",
                fixture("pass¦word=\"abc\nkeep this"),
                "abc",
            ),
            (
                "unclosed password with a space",
                fixture("pass¦word='Secret Value456\nkeep this"),
                "Secret Value456",
            ),
            (
                "unclosed quoted Authorization header",
                fixture("Authori¦zation: \"Bea¦rer UnclosedAuthTok999\nkeep this"),
                "UnclosedAuthTok999",
            ),
            (
                "unclosed single-quoted Authorization header",
                fixture("Authori¦zation: 'Ba¦sic dXNlcjpwYXNz\nkeep this"),
                "dXNlcjpwYXNz",
            ),
            (
                "unclosed quoted Cookie header",
                fixture("Coo¦kie: \"session=UnclosedCookie999\nkeep this"),
                "UnclosedCookie999",
            ),
            (
                "unclosed quoted Set-Cookie header",
                fixture("Set-Coo¦kie: \"sid=UnclosedSetCookie888; HttpOnly\nkeep this"),
                "UnclosedSetCookie888",
            ),
        ];
        for (label, input, needle) in cases {
            let out = assert_strict_withholds(label, input, needle);
            assert!(
                out.ends_with("\nkeep this"),
                "{label}: redacted past the end of the line: {out:?}"
            );
        }
    }

    #[test]
    fn strict_egress_keeps_what_the_default_profile_already_redacts() {
        // Shapes main's detectors cover in every profile; strict must not lose
        // one by routing through its own options.
        let ws_hdr = "IHsiYWxnIjoiSFMyNTYiLCJ0eXAiOiJKV1QifQ";
        let ws_payload = "IHsic3ViIjoiMTIzNDU2Nzg5MCJ9";
        let sig = "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let alg_none_hdr = concat!("ey", "JhbGciOiJub25lIiwidHlwIjoiSldUIn0");
        let std_payload = concat!("ey", "JzdWIiOiIxMjM0NTY3ODkwIn0");
        let lower_head = concat!("-----begin private", " key-----");
        let lower_foot = concat!("-----end private", " key-----");
        let pem_body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC";
        let cases = [
            (
                "whitespace-led JWT",
                format!("seen {ws_hdr}.{ws_payload}.{sig}"),
                ws_payload,
            ),
            (
                "alg:none JWT",
                format!("seen {alg_none_hdr}.{std_payload}."),
                std_payload,
            ),
            (
                "lowercase PEM block",
                format!("{lower_head}\n{pem_body}\n{lower_foot}\nafter\n"),
                pem_body,
            ),
            (
                "unclosed quoted password",
                fixture("pass¦word=\"SecretValue123").to_string(),
                "SecretValue123",
            ),
            (
                "secret with a placeholder word in it",
                fixture("pass¦word=\"sample_prod_9f8e7d6c\"").to_string(),
                "sample_prod_9f8e7d6c",
            ),
        ];
        for (label, input, needle) in cases {
            assert!(
                !redact_secrets(&input).contains(needle),
                "{label}: the default profile no longer covers this"
            );
            assert_strict_withholds(label, &input, needle);
        }
    }

    #[test]
    fn strict_egress_leaves_references_and_its_own_markers_alone() {
        for line in [
            fixture("pass¦word = get_password()"),
            fixture("pass¦word = user_password"),
            fixture("pass¦word=$DB_PASSWORD"),
            fixture("PGPASS¦WORD=\"$DB_PASSWORD\" psql"),
            fixture("to¦ken: ${{ secrets.GH }}"),
            fixture("pass¦word: {{ .Values.password }}"),
            fixture("api_¦key=\"<your-api-key>\""),
            fixture("pass¦word=<redacted>"),
            fixture("Authori¦zation: Bea¦rer <redacted>"),
            fixture("Coo¦kie: <redacted>"),
            "let authorization = request.header();",
            "authorization = policy.check(user)",
            "- **Authorization:** required on every route",
            "cookie = jar.get(name)",
            "cookie: Cookie,",
            "see https://example.test/docs for the cookie policy",
        ] {
            assert_eq!(
                redact_secrets_with_mode(line, STRICT),
                line,
                "strict changed {line:?}"
            );
            assert!(
                !contains_secret_with_mode(line, STRICT),
                "strict flagged {line:?}"
            );
        }
        // A marker the default profile wrote is not redacted a second time,
        // including one that keeps a vendor prefix before the ellipsis.
        let token = fixture("gh¦p_A1b2C3d4A1b2C3d4A1b2C3d4A1b2C3d4abcd");
        for input in [
            format!("X-API-Key: {token}"),
            format!("Authorization: Bearer {token}"),
            format!("api_key={token}"),
            format!("api_key=\"{token}\""),
            format!("Cookie: session={token}"),
        ] {
            let once = redact_secrets(&input);
            assert!(!once.contains(token), "default missed {input:?}");
            let strict = redact_secrets_with_mode(&input, STRICT);
            assert!(!strict.contains(token), "strict missed {input:?}");
            assert_eq!(
                redact_secrets_with_mode(&once, STRICT),
                once,
                "strict rewrote a default marker for {input:?}"
            );
        }
    }

    #[test]
    fn strict_egress_reads_a_quote_that_closes_an_enclosing_string_as_the_default_does() {
        // The quote after the separator closes the string or code span the
        // key sits in. It opens no value, so nothing after it is withheld.
        for line in [
            fixture("Docs: the `to¦ken:` field is required for all calls"),
            fixture("if s.startswith(\"to¦ken=\") and x:"),
            fixture("strings.HasPrefix(s, \"to¦ken=\") && isReady(user)"),
            fixture("pattern = re.compile('pass¦word=')"),
            fixture("{\"message\": \"the `to¦ken:` field is required\", \"line\": 12}"),
            fixture("{\"message\": \"starts with 'pass¦word='\", \"line\": 12}"),
        ] {
            assert_eq!(
                redact_secrets_with_mode(line, STRICT),
                redact_secrets(line),
                "strict and default disagree on {line:?}"
            );
            assert_eq!(
                redact_secrets_with_mode(line, STRICT),
                line,
                "strict changed {line:?}"
            );
            assert!(
                !contains_secret_with_mode(line, STRICT),
                "strict flagged {line:?}"
            );
        }
        // A value quoted inside a double-quoted string ends where that string
        // does, so the JSON around it still parses.
        let input = fixture("{\"msg\": \"pass¦word='abc\", \"next\": \"keep\"}");
        let out = assert_strict_withholds("unclosed value in a JSON string", input, "abc");
        assert!(out.ends_with("\", \"next\": \"keep\"}"), "{out:?}");
        // Opening quotes are still withheld to the end of the line.
        for (input, needle) in [
            (fixture("pass¦word=\"abc"), "abc"),
            (fixture("pass¦word='Secret Value456"), "Secret Value456"),
            (fixture("\"pass¦word\": \"abc"), "abc"),
        ] {
            assert_strict_withholds("opening quote", input, needle);
        }
    }

    #[test]
    fn strict_egress_header_scanners_leave_document_structure_and_code_standing() {
        for line in [
            fixture("{\"authori¦zation\":null,\"next\":\"keep\"}"),
            fixture("{\"authori¦zation\": {\"type\":\"x\"}, \"next\": \"keep\"}"),
            fixture("{\"coo¦kie\":null,\"next\":\"a=b\"}"),
            fixture("headers = {'Authori¦zation': auth_header, 'X': y}"),
            fixture("headers = {\"Authori¦zation\": build_auth(user), \"X\": y}"),
            fixture("    authori¦zation: Option<String>,"),
            fixture("let authori¦zation: String = header.to_string();"),
            fixture("{\"coo¦kie\": jar.header, \"x\": \"a=b\"}"),
        ] {
            assert_eq!(
                redact_secrets_with_mode(line, STRICT),
                line,
                "strict changed {line:?}"
            );
            assert!(
                !contains_secret_with_mode(line, STRICT),
                "strict flagged {line:?}"
            );
        }
        let cases = [
            (
                "list of header values",
                fixture("{\"Authori¦zation\":[\"Opaque abc123\"],\"next\":\"keep\"}"),
                "abc123",
                "\"],\"next\":\"keep\"}",
            ),
            (
                "bare value of a quoted name",
                fixture("{\"Authori¦zation\": Opaque abc123, \"next\": \"keep\"}"),
                "abc123",
                ", \"next\": \"keep\"}",
            ),
            (
                "bare cookie of a quoted name",
                fixture("{\"Coo¦kie\": sid=abc123, \"next\": \"keep\"}"),
                "abc123",
                ", \"next\": \"keep\"}",
            ),
            (
                "escaped JSON authorization",
                fixture("{\"a\":\"{\\\"Authori¦zation\\\": \\\"Opaque abc123\\\"}\"}"),
                "abc123",
                "\\\"}\"}",
            ),
            (
                "escaped JSON cookie",
                fixture("{\"a\":\"{\\\"Coo¦kie\\\": \\\"sid=abc123\\\"}\"}"),
                "abc123",
                "\\\"}\"}",
            ),
        ];
        for (label, input, needle, tail) in cases {
            let out = assert_strict_withholds(label, input, needle);
            assert!(out.ends_with(tail), "{label}: lost its tail: {out:?}");
        }
    }

    #[test]
    fn strict_egress_marker_excuse_covers_one_marker_not_what_precedes_it() {
        let cases = [
            (
                "cookie pair before a redacted one",
                fixture("Coo¦kie: session=realsecret; x=y… (3 chars)"),
                "realsecret",
            ),
            (
                "authorization text before a marker",
                fixture("Authori¦zation: realsecret abc… (3 chars)"),
                "realsecret",
            ),
        ];
        for (label, input, needle) in cases {
            assert_strict_withholds(label, input, needle);
        }
        for line in [
            fixture("Set-Coo¦kie: sid=abcd… (20 chars); HttpOnly; Path=/; SameSite=Lax"),
            fixture("Coo¦kie: a=… (9 chars); b=xy… (12 chars)"),
            fixture("Authori¦zation: \"Bea¦rer ghp_… (40 chars)\""),
        ] {
            assert_eq!(
                redact_secrets_with_mode(line, STRICT),
                line,
                "strict rewrote a marker in {line:?}"
            );
        }
    }

    #[test]
    fn scan_options_carry_the_strict_mode_and_default_to_high_confidence() {
        assert_eq!(ScanOptions::new().mode, RedactionMode::HighConfidence);
        assert_eq!(ScanOptions::default(), ScanOptions::new());
        let strict = ScanOptions::new().with_mode(STRICT);
        let line = fixture("pass¦word=\"fake-password-123\"");
        assert!(!contains_secret(line));
        assert!(contains_secret_with_options(line, strict));
        assert_eq!(
            redact_secrets_with_options(line, strict),
            redact_secrets_with_mode(line, STRICT)
        );
        // The other modes answer exactly as their own entry points do.
        for text in [line, fixture("Authori¦zation: Opaque abcdef123456")] {
            assert_eq!(
                contains_secret_with_mode(text, RedactionMode::HighConfidence),
                contains_secret(text)
            );
            assert_eq!(
                redact_secrets_report_with_mode(text, RedactionMode::HighConfidence),
                redact_secrets_report(text)
            );
            let full = redact_secrets_report_with_mode(text, RedactionMode::Full);
            assert_eq!(
                full.text,
                redact_secrets_with_mode(text, RedactionMode::Full)
            );
            assert_eq!(
                contains_secret_with_mode(text, RedactionMode::Full),
                full.spans > 0
            );
        }
    }
}
