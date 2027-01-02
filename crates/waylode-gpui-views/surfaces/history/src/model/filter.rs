// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The commit filter's language, as far as its controls need to read and write
//! it; the host runs it. Ported from `src/lib/filter/graphFilterTokens.ts` and
//! `normalizeGraphQuery`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    NoMerges,
    FirstParent,
    GrepRegex,
    GrepCase,
    InvertGrep,
}

impl Flag {
    pub fn word(self) -> &'static str {
        match self {
            Self::NoMerges => "no-merges",
            Self::FirstParent => "first-parent",
            Self::GrepRegex => "grep-regex",
            Self::GrepCase => "grep-case",
            Self::InvertGrep => "invert-grep",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pickaxe {
    /// `-S`: the count of a text changed.
    #[default]
    Text,
    /// `-G`: a changed line matches.
    Regex,
}

impl Pickaxe {
    fn prefix(self) -> &'static str {
        match self {
            Self::Text => "-S:",
            Self::Regex => "-G:",
        }
    }
    fn other(self) -> Self {
        match self {
            Self::Text => Self::Regex,
            Self::Regex => Self::Text,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub no_merges: bool,
    pub first_parent: bool,
    pub since: String,
    pub until: String,
    pub grep: String,
    pub grep_regex: bool,
    pub grep_case: bool,
    pub invert_grep: bool,
    pub pickaxe_text: String,
    pub pickaxe_regex: String,
}

struct Token<'a> {
    raw: &'a str,
    value: String,
}

fn tokens(query: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let mut letters = query.char_indices().peekable();
    while let Some((start, first)) = letters.peek().copied() {
        if first.is_whitespace() {
            letters.next();
            continue;
        }
        let mut value = String::new();
        let mut quote = None;
        let mut end = query.len();
        while let Some((at, letter)) = letters.peek().copied() {
            if quote.is_none() && letter.is_whitespace() {
                end = at;
                break;
            }
            letters.next();
            match quote {
                Some('"') if letter == '\\' => match letters.peek() {
                    Some((_, next @ ('"' | '\\'))) => {
                        value.push(*next);
                        letters.next();
                    }
                    _ => value.push(letter),
                },
                Some(open) if open == letter => quote = None,
                None if letter == '"' || letter == '\'' => quote = Some(letter),
                _ => value.push(letter),
            }
        }
        tokens.push(Token {
            raw: &query[start..end],
            value,
        });
    }
    tokens
}

fn joined<'a>(raw: impl Iterator<Item = &'a str>) -> String {
    raw.collect::<Vec<_>>().join(" ")
}

pub fn quoted(value: &str) -> String {
    if value.contains(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

pub fn parse(query: &str) -> Parsed {
    let mut parsed = Parsed::default();
    for Token { value, .. } in tokens(query) {
        match value.as_str() {
            "no-merges" => parsed.no_merges = true,
            "first-parent" => parsed.first_parent = true,
            "grep-regex" => parsed.grep_regex = true,
            "grep-case" => parsed.grep_case = true,
            "invert-grep" => parsed.invert_grep = true,
            value => {
                let Some((prefix, rest)) = value.split_once(':').filter(|(_, v)| !v.is_empty())
                else {
                    continue;
                };
                let field = match prefix {
                    "since" => &mut parsed.since,
                    "until" => &mut parsed.until,
                    "grep" => &mut parsed.grep,
                    "-S" | "S" => &mut parsed.pickaxe_text,
                    "-G" | "G" => &mut parsed.pickaxe_regex,
                    _ => continue,
                };
                *field = rest.to_string();
            }
        }
    }
    parsed
}

const GREP_MODES: [&str; 3] = ["grep-regex", "grep-case", "invert-grep"];
const COMMIT_TYPES: [&str; 9] = [
    "feat", "fix", "chore", "docs", "refactor", "perf", "test", "build", "ci",
];

/// Whether a word is matched against messages or authors, which is what the
/// grep modes change.
fn is_grep_target(value: &str) -> bool {
    if GREP_MODES.contains(&value) || value == "no-merges" || value == "first-parent" {
        return false;
    }
    if let Some((prefix, rest)) = value.split_once(':') {
        match prefix {
            "grep" | "author" => return !rest.is_empty(),
            "path" | "sha" | "type" | "date" | "since" | "until" | "-S" | "S" | "-G" | "G" => {
                return false
            }
            _ => {}
        }
    }
    if let Some(kind) = value.strip_suffix(':') {
        if COMMIT_TYPES.contains(&kind.to_lowercase().as_str()) {
            return false;
        }
    }
    !value.is_empty()
}

/// Takes the grep modes out of a query they could do nothing in, so a pressed
/// button alone never starts a search.
pub fn without_inert_modes(query: &str) -> String {
    let tokens = tokens(query);
    let used = tokens.iter().any(|token| is_grep_target(&token.value));
    joined(
        tokens
            .iter()
            .filter(|token| used || !GREP_MODES.contains(&token.value.as_str()))
            .map(|token| token.raw),
    )
}

/// The query with a flag on or off.
pub fn with_flag(query: &str, flag: Flag, on: bool) -> String {
    let tokens = tokens(query);
    let there = tokens.iter().any(|token| token.value == flag.word());
    let kept = tokens
        .iter()
        .filter(|token| on || token.value != flag.word())
        .map(|token| token.raw);
    joined(kept.chain((on && !there).then_some(flag.word())))
}

fn with_value(query: &str, prefix: &str, value: &str) -> String {
    let word = (!value.is_empty()).then(|| format!("{prefix}{}", quoted(value)));
    let mut placed = false;
    let mut out: Vec<&str> = Vec::new();
    let short = prefix.trim_start_matches('-');
    for token in tokens(query) {
        if token.value.starts_with(prefix) || token.value.starts_with(short) {
            if let (Some(word), false) = (&word, placed) {
                out.push(word);
                placed = true;
            }
        } else {
            out.push(token.raw);
        }
    }
    if let (Some(word), false) = (&word, placed) {
        out.push(word);
    }
    out.join(" ")
}

pub fn pickaxe(query: &str) -> (Pickaxe, String) {
    let parsed = parse(query);
    if parsed.pickaxe_regex.is_empty() {
        (Pickaxe::Text, parsed.pickaxe_text)
    } else {
        (Pickaxe::Regex, parsed.pickaxe_regex)
    }
}

/// The query with one diff search: Git takes `-S` or `-G`, not both.
pub fn with_pickaxe(query: &str, mode: Pickaxe, value: &str) -> String {
    let cleared = with_value(query, mode.other().prefix(), "");
    with_value(&cleared, mode.prefix(), value)
}

/// One space between words: two queries that differ in spaces are one request.
pub fn normalized(query: &str) -> String {
    joined(query.split_whitespace())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_quoted_values_and_flags() {
        let parsed = parse(
            r#"author:"Jane Doe" path:"src/auth/" grep:"auth token" grep-regex grep-case invert-grep since:2026-01-01 until:"2026-06-30" no-merges first-parent -S:"foo bar" freeword"#,
        );
        assert_eq!(
            parsed,
            Parsed {
                no_merges: true,
                first_parent: true,
                since: "2026-01-01".into(),
                until: "2026-06-30".into(),
                grep: "auth token".into(),
                grep_regex: true,
                grep_case: true,
                invert_grep: true,
                pickaxe_text: "foo bar".into(),
                pickaxe_regex: String::new(),
            }
        );
    }

    #[test]
    fn round_trips_spaces_and_quotes() {
        let query = with_value(r#"author:"Jane Doe" oauth"#, "grep:", r#"auth "v2" token"#);
        assert_eq!(query, r#"author:"Jane Doe" oauth grep:"auth \"v2\" token""#);
        assert_eq!(parse(&query).grep, r#"auth "v2" token"#);
        assert_eq!(quoted("simple"), "simple");
        assert_eq!(quoted("two words"), "\"two words\"");
    }

    #[test]
    fn a_flag_disturbs_nothing_else_and_ends_as_asked() {
        let base = r#"author:"Jane Doe" path:src/ grep:"auth token" oauth"#;
        let regex = with_flag(base, Flag::GrepRegex, true);
        assert_eq!(regex, format!("{base} grep-regex"));
        let all = with_flag(
            &with_flag(&regex, Flag::GrepCase, true),
            Flag::InvertGrep,
            true,
        );
        assert_eq!(
            with_flag(&all, Flag::GrepCase, false),
            format!("{base} grep-regex invert-grep")
        );
        let query = r#"author:"Jane Doe" no-merges  oauth"#;
        assert_eq!(
            with_flag(query, Flag::NoMerges, true),
            r#"author:"Jane Doe" no-merges oauth"#
        );
        for from in [query, "oauth", ""] {
            for on in [true, false] {
                assert_eq!(parse(&with_flag(from, Flag::NoMerges, on)).no_merges, on);
            }
        }
    }

    #[test]
    fn a_diff_search_is_one_or_the_other() {
        let base = r#"author:"Jane Doe" path:src/api/ oauth"#;
        let text = with_pickaxe(base, Pickaxe::Text, "MAGIC_TOKEN");
        assert_eq!(text, format!("{base} -S:MAGIC_TOKEN"));
        assert_eq!(pickaxe(&text), (Pickaxe::Text, "MAGIC_TOKEN".into()));
        let regex = with_pickaxe(&text, Pickaxe::Regex, "compute_[0-9]+");
        assert_eq!(regex, format!("{base} -G:compute_[0-9]+"));
        assert_eq!(pickaxe(&regex), (Pickaxe::Regex, "compute_[0-9]+".into()));
        let spaced = with_pickaxe(&regex, Pickaxe::Text, "foo bar");
        assert_eq!(spaced, format!("{base} -S:\"foo bar\""));
        assert_eq!(with_pickaxe(&spaced, Pickaxe::Text, ""), base);
        assert_eq!(
            with_pickaxe("author:alice S:old_needle", Pickaxe::Regex, "new_pat"),
            "author:alice -G:new_pat"
        );
    }

    #[test]
    fn drops_modes_with_nothing_to_search() {
        for query in [
            "",
            "   ",
            "grep-regex",
            "grep-case",
            "grep-regex grep-case invert-grep",
        ] {
            assert_eq!(without_inert_modes(query), "");
        }
        assert_eq!(
            without_inert_modes("no-merges grep-case path:src/ feat: -S:needle"),
            "no-merges path:src/ feat: -S:needle"
        );
        assert_eq!(
            without_inert_modes("grep: author: grep-regex"),
            "grep: author:"
        );
        for query in [
            "OAuth grep-case",
            "oauth grep-regex invert-grep",
            r#"grep:"auth token" grep-regex"#,
            "author:Alice grep-case",
        ] {
            assert_eq!(without_inert_modes(query), query);
        }
    }

    #[test]
    fn spaces_do_not_make_a_new_question() {
        assert_eq!(normalized("  a   b\tc \n"), "a b c");
        assert_eq!(normalized("author:ada"), "author:ada");
        assert_eq!(normalized("   "), "");
    }
}
