// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the field above the file tree means: a name, a glob, a regular
//! expression, a fuzzy word, a status, a type, or a path on disk. Ported from
//! `src/lib/files/fileQuery.ts`.

use std::time::{Duration, Instant};

use fancy_regex::{Regex, RegexBuilder};

use super::line_search::has_unbounded_nesting;

const MAX_PATTERN_CHARS: usize = 200;
const MAX_PATH_CHARS: usize = 4096;
pub const DEFAULT_FILTER_MAX_MILLIS: u64 = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusScope {
    #[default]
    All,
    Staged,
    Unstaged,
    Untracked,
    Conflict,
    Modified,
}

#[derive(Clone, Debug, Default)]
pub enum Pattern {
    #[default]
    All,
    /// In lower case, like the fuzzy word.
    Substring(String),
    Fuzzy(String),
    Glob(Regex),
    Regex(Regex),
    /// Why it cannot be used. Nothing matches it.
    Refused(String),
}

#[derive(Clone, Debug, Default)]
pub struct FileQuery {
    pub pattern: Pattern,
    pub status: StatusScope,
    /// With its dot, in lower case.
    pub ext: Option<String>,
}

impl FileQuery {
    pub fn error(&self) -> Option<&str> {
        match &self.pattern {
            Pattern::Refused(why) => Some(why),
            _ => None,
        }
    }
}

/// A path someone typed or pasted instead of a filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathIntent {
    /// Inside the open root, relative to it; `None` for a path outside.
    pub relative: Option<String>,
    pub raw: String,
    pub folder: String,
    pub name: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

fn status_token(token: &str) -> Option<StatusScope> {
    Some(match token.to_lowercase().as_str() {
        "is:staged" => StatusScope::Staged,
        "is:unstaged" => StatusScope::Unstaged,
        "is:untracked" => StatusScope::Untracked,
        "is:conflict" | "is:conflicted" => StatusScope::Conflict,
        "is:modified" | "is:changed" => StatusScope::Modified,
        _ => return None,
    })
}

/// The body and flags of `/body/flags`.
fn regex_literal(input: &str) -> Option<(&str, &str)> {
    let rest = input.strip_prefix('/')?;
    let (mut escaped, mut in_class) = (false, false);
    for (at, ch) in rest.char_indices() {
        match ch {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            '/' if !in_class => {
                let flags = &rest[at + 1..];
                let known = flags.chars().all(|it| matches!(it, 'i' | 'm' | 's'));
                return known.then_some((&rest[..at], flags));
            }
            _ => {}
        }
    }
    None
}

type Place<'a> = (&'a str, Option<usize>, Option<usize>);

/// Splits `path:line` or `path:line:column`. `is:3` and `ext:3` are filters,
/// and `C:3` a drive, so those are left whole.
pub fn strip_location(input: &str, allow_bare_word: bool) -> Place<'_> {
    let whole = (input, None, None);
    let number = |text: &str| -> Option<usize> {
        let digits = !text.is_empty() && text.bytes().all(|it| it.is_ascii_digit());
        digits.then(|| text.parse().ok()).flatten()
    };
    let Some((before, last)) = input.rsplit_once(':') else {
        return whole;
    };
    let Some(last) = number(last) else {
        return whole;
    };
    let two = before
        .rsplit_once(':')
        .and_then(|(path, line)| Some((path, number(line)?)))
        .filter(|(path, _)| !path.is_empty());
    let (path, line, column) = match two {
        Some((path, line)) => (path, line, Some(last)),
        None => (before, last, None),
    };
    let drive = path.len() == 1 && path.as_bytes()[0].is_ascii_alphabetic();
    let word = path.to_lowercase();
    let filter = !allow_bare_word && (word == "is" || word == "ext");
    if path.is_empty()
        || path.ends_with(['/', '\\', ':'])
        || drive
        || filter
        || line == 0
        || column == Some(0)
    {
        return whole;
    }
    (path, Some(line), column)
}

/// Undoes `%20`; `None` when the text is not valid that way.
pub fn percent_decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut digit = || (bytes.next()? as char).to_digit(16);
            let (high, low) = (digit()?, digit()?);
            out.push((high * 16 + low) as u8);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

fn has_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() > 1 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_drive_path(path: &str) -> bool {
    has_drive(path) && matches!(path.as_bytes().get(2), Some(b'/' | b'\\'))
}

fn decode_file_uri(uri: &str) -> String {
    let after = &uri["file://".len()..];
    let mut path = percent_decode(after).unwrap_or_else(|| after.to_string());
    if path
        .get(..10)
        .is_some_and(|it| it.eq_ignore_ascii_case("localhost/"))
    {
        path.drain(..9);
    }
    let drive = |it: &str| has_drive(it) && matches!(it.as_bytes().get(2), None | Some(b'/'));
    if path.strip_prefix('/').is_some_and(drive) {
        path.remove(0);
    } else if !path.starts_with('/') && !drive(&path) {
        path.insert_str(0, "//");
    }
    path
}

struct Candidate {
    text: String,
    quoted: bool,
    uri: bool,
    line: Option<usize>,
    column: Option<usize>,
}

/// The text inside `"…"` or `'…'` at the start, and what follows it.
fn quoted(text: &str) -> Option<(&str, &str)> {
    let quote = text.chars().next().filter(|it| matches!(it, '"' | '\''))?;
    let end = text[1..].find(quote)? + 1;
    (end > 1).then(|| (&text[1..end], &text[end + 1..]))
}

fn unwrap_candidate(trimmed: &str) -> Candidate {
    let (mut text, mut line, mut column) = (trimmed.to_string(), None, None);
    let mut is_quoted = false;
    let wrapped = trimmed.len() >= 2
        && ['"', '\'']
            .iter()
            .any(|&q| trimmed.starts_with(q) && trimmed.ends_with(q));
    if wrapped {
        is_quoted = true;
        let (path, l, c) = strip_location(trimmed[1..trimmed.len() - 1].trim(), true);
        (text, line, column) = (path.to_string(), l, c);
    } else if let Some((inner, after)) = quoted(trimmed).filter(|(_, it)| it.starts_with(':')) {
        let at = format!("xx{after}");
        let (rest, l, c) = strip_location(&at, true);
        if rest == "xx" && !inner.trim().is_empty() {
            is_quoted = true;
            (text, line, column) = (inner.trim().to_string(), l, c);
        }
    } else if regex_literal(trimmed).is_none() {
        let (path, l, c) = strip_location(trimmed, false);
        (text, line, column) = (path.to_string(), l, c);
    }
    let uri = text
        .get(..7)
        .is_some_and(|it| it.eq_ignore_ascii_case("file://"));
    if uri {
        text = decode_file_uri(&text);
        if line.is_none() {
            let (path, l, c) = strip_location(&text, true);
            (text, line, column) = (path.to_string(), l, c);
        }
    }
    Candidate {
        text,
        quoted: is_quoted,
        uri,
        line,
        column,
    }
}

fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    let share = path.starts_with("//") && !path[2..].is_empty() && !path[2..].starts_with('/');
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        if ch != '/' || !out.ends_with('/') || (share && out == "/") {
            out.push(ch);
        }
    }
    if out == "~/" {
        return "~".into();
    }
    if out == "/" || (out.len() == 3 && is_drive_path(&out)) {
        return out;
    }
    out.trim_end_matches('/').to_string()
}

fn display_parts(path: &str) -> (String, String) {
    if matches!(path, "" | "/" | "~") || (path.len() == 3 && is_drive_path(path)) {
        return (path.into(), path.into());
    }
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let folder = match folder {
        "" if path.starts_with('/') => "/".into(),
        it if it.len() == 2 && has_drive(it) => format!("{it}/"),
        it => it.to_string(),
    };
    (folder, name.into())
}

fn strip_root(path: &str, root: Option<&str>) -> Option<String> {
    let root = normalize(root?.trim());
    if root.is_empty() {
        return None;
    }
    let fold = |it: &str| {
        if is_drive_path(it) {
            format!("{}{}", it[..1].to_lowercase(), &it[1..])
        } else {
            it.to_string()
        }
    };
    let (path, root) = (fold(path), fold(&root));
    if path == root {
        return Some(String::new());
    }
    let suffix = path
        .strip_prefix(root.trim_end_matches('/'))?
        .strip_prefix('/')?;
    let parts = segments(suffix);
    (!parts.contains(&"..")).then(|| parts.join("/"))
}

fn segments(path: &str) -> Vec<&str> {
    path.split('/')
        .filter(|it| !matches!(*it, "" | "."))
        .collect()
}

pub fn normalize_relative(raw: &str) -> String {
    let text = unwrap_candidate(raw.trim()).text.replace('\\', "/");
    segments(&text).join("/")
}

/// The path in the field, if what is typed is one and not a filter.
pub fn classify_path(raw: &str, root: Option<&str>) -> Option<PathIntent> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_PATH_CHARS {
        return None;
    }
    let it = unwrap_candidate(trimmed);
    let text = it.text.as_str();
    if text.is_empty() {
        return None;
    }
    let intent = |relative: Option<String>, raw: String, shown: &str| {
        let (folder, name) = display_parts(shown);
        Some(PathIntent {
            relative,
            raw,
            folder,
            name,
            line: it.line,
            column: it.column,
        })
    };
    let home = text.starts_with("~/") || text.starts_with("~\\");
    let up = text == ".." || text.starts_with("../") || text.starts_with("..\\");
    let share = ["\\\\", "//"].iter().any(|lead| {
        let rest = text.strip_prefix(lead);
        rest.is_some_and(|it| !it.is_empty() && !it.starts_with(['/', '\\']))
    });
    let absolute = text.starts_with('/')
        && (it.uri
            || (it.quoted && text.len() > 1)
            || (regex_literal(trimmed).is_none() && text[1..].contains('/')));
    if it.uri || home || up || share || absolute || is_drive_path(text) {
        let clean = normalize(text);
        let inside = if home || up {
            None
        } else {
            strip_root(&clean, root)
        };
        let shown = match &inside {
            Some(path) if !path.is_empty() => path.clone(),
            _ => clean.clone(),
        };
        return intent(inside, clean, &shown);
    }
    if !it.quoted {
        let filter =
            |token: &str| status_token(token).is_some() || token.to_lowercase().starts_with("ext:");
        if text.starts_with('/')
            || regex_literal(trimmed).is_some()
            || trimmed.starts_with('~')
            || trimmed.split_whitespace().any(filter)
            || text.contains(['*', '?'])
        {
            return None;
        }
    }
    if !it.quoted && it.line.is_none() && !text.contains(['/', '\\']) {
        return None;
    }
    let text = text.replace('\\', "/");
    let relative = segments(&text).join("/");
    if relative.is_empty() {
        if !matches!(text.as_str(), "." | "./") {
            return None;
        }
        let shown = root.map(normalize).unwrap_or_default();
        return intent(Some(String::new()), String::new(), &shown);
    }
    if relative == ".." || relative.starts_with("../") {
        return intent(None, relative.clone(), &relative);
    }
    intent(Some(relative.clone()), relative.clone(), &relative)
}

fn path_query(intent: PathIntent, status: StatusScope, ext: Option<String>) -> FileQuery {
    let needle = intent.relative.unwrap_or(intent.raw);
    FileQuery {
        pattern: if needle.is_empty() {
            Pattern::All
        } else {
            Pattern::Substring(needle.to_lowercase())
        },
        status,
        ext,
    }
}

pub fn parse(raw: &str, root: Option<&str>) -> FileQuery {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return FileQuery::default();
    }
    let too_long = |most| Pattern::Refused(format!("Filter is longer than {most} characters"));
    if trimmed.chars().count() > MAX_PATH_CHARS {
        return FileQuery {
            pattern: too_long(MAX_PATH_CHARS),
            ..Default::default()
        };
    }
    if let Some(intent) = classify_path(trimmed, root) {
        return path_query(intent, StatusScope::All, None);
    }
    let (mut status, mut ext, mut rest) = (StatusScope::All, None, Vec::new());
    for token in trimmed.split_whitespace() {
        let folded = token.to_lowercase();
        if let Some(scope) = status_token(token) {
            status = scope;
        } else if let Some(value) = folded.strip_prefix("ext:") {
            let value = value.strip_prefix('.').unwrap_or(value);
            if !value.is_empty() {
                ext = Some(format!(".{value}"));
            }
        } else {
            rest.push(token);
        }
    }
    let text = rest.join(" ");
    if !text.is_empty() {
        if let Some(intent) = classify_path(&text, root) {
            return path_query(intent, status, ext);
        }
    }
    let pattern = if text.is_empty() {
        Pattern::All
    } else if text.chars().count() > MAX_PATTERN_CHARS {
        too_long(MAX_PATTERN_CHARS)
    } else if let Some((body, flags)) = regex_literal(&text) {
        compile(body, flags).map_or_else(|why| Pattern::Refused(why.into()), Pattern::Regex)
    } else if let Some(word) = text.strip_prefix('~') {
        Pattern::Fuzzy(word.trim().to_lowercase())
    } else if text.contains(['*', '?']) {
        glob(&text).map_or_else(|why| Pattern::Refused(why.into()), Pattern::Glob)
    } else {
        Pattern::Substring(text.to_lowercase())
    };
    FileQuery {
        pattern,
        status,
        ext,
    }
}

fn compile(body: &str, flags: &str) -> Result<Regex, &'static str> {
    if body.is_empty() {
        return Err("Empty regular expression");
    }
    if has_unbounded_nesting(body) {
        return Err("Pattern can backtrack exponentially — remove the nested repeat");
    }
    RegexBuilder::new(body)
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .dot_matches_new_line(flags.contains('s'))
        .backtrack_limit(100_000)
        .build()
        .map_err(|_| "Invalid regular expression")
}

/// `*` stops at a folder, `**` does not, `?` is one character of a name.
pub fn glob(glob: &str) -> Result<Regex, &'static str> {
    if glob.is_empty() || glob.chars().count() > MAX_PATTERN_CHARS {
        return Err("Invalid glob");
    }
    let mut source = String::from("^");
    let mut chars = glob.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                chars.next_if_eq(&'/');
                source.push_str(".*");
            }
            '*' => source.push_str("[^/]*"),
            '?' => source.push_str("[^/]"),
            _ => source.push_str(&fancy_regex::escape(ch.encode_utf8(&mut [0; 4]))),
        }
    }
    source.push('$');
    RegexBuilder::new(&source)
        .case_insensitive(true)
        .build()
        .map_err(|_| "Invalid glob")
}

/// Whether the letters of `query` come in this order in `text`.
pub fn fuzzy_match(query: &str, text: &str) -> bool {
    let mut left = query.chars().peekable();
    for ch in text.chars() {
        left.next_if_eq(&ch);
    }
    left.peek().is_none()
}

pub fn matches(path: &str, query: &FileQuery) -> bool {
    let lower = path.to_lowercase();
    if query.ext.as_ref().is_some_and(|ext| !lower.ends_with(ext)) {
        return false;
    }
    let hit = |regex: &Regex, text: &str| regex.is_match(text).unwrap_or(false);
    match &query.pattern {
        Pattern::All => true,
        Pattern::Substring(needle) => lower.contains(needle),
        Pattern::Fuzzy(word) => lower.contains(word) || fuzzy_match(word, &lower),
        Pattern::Glob(glob) => hit(glob, path) || hit(glob, super::file_tree::name_of(path)),
        Pattern::Regex(regex) => hit(regex, path),
        Pattern::Refused(_) => false,
    }
}

/// The paths a query keeps, and whether time ran out before the last one.
pub fn filter(paths: &[String], query: &FileQuery, max_millis: u64) -> (Vec<String>, bool) {
    if matches!(query.pattern, Pattern::All) && query.ext.is_none() {
        return (paths.to_vec(), false);
    }
    let started = Instant::now();
    let limit = Duration::from_millis(max_millis.max(1));
    let mut kept = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        if i > 0 && i & 0xff == 0 && started.elapsed() > limit {
            return (kept, true);
        }
        if matches(path, query) {
            kept.push(path.clone());
        }
    }
    (kept, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/Users/someone/Code/devtools/GitPulse";

    fn paths() -> Vec<String> {
        [
            "src/lib/main.ts",
            "src/App.svelte",
            "README.md",
            "docs/guide.md",
        ]
        .map(String::from)
        .into()
    }

    fn kept(query: &str) -> Vec<String> {
        filter(&paths(), &parse(query, Some(ROOT)), 1_000).0
    }

    fn kind(query: &str) -> &'static str {
        match parse(query, Some(ROOT)).pattern {
            Pattern::All => "all",
            Pattern::Substring(_) => "substring",
            Pattern::Fuzzy(_) => "fuzzy",
            Pattern::Glob(_) => "glob",
            Pattern::Regex(_) => "regex",
            Pattern::Refused(_) => "refused",
        }
    }

    #[test]
    fn tells_the_forms_apart() {
        for (query, expected) in [
            ("", "all"),
            ("   ", "all"),
            ("Main", "substring"),
            ("*.ts", "glob"),
            ("src/**/*.md", "glob"),
            ("/App\\./", "regex"),
            ("~sml", "fuzzy"),
            ("/test/i", "regex"),
            ("/^src\\/lib\\/.+\\.ts$/i", "regex"),
            ("/foo/ms", "regex"),
            ("/[a/b]/i", "regex"),
            ("~", "fuzzy"),
            ("/etc/hosts", "substring"),
            ("~/Code/x/SHORTS.md", "substring"),
            (ROOT, "all"),
        ] {
            assert_eq!(kind(query), expected, "{query}");
        }
        let query = parse("is:staged ext:ts src/**", None);
        assert_eq!(
            (query.status, query.ext.as_deref()),
            (StatusScope::Staged, Some(".ts"))
        );
        assert!(matches!(query.pattern, Pattern::Glob(_)));
    }

    #[test]
    fn refuses_what_is_broken_too_long_or_could_hang() {
        let why = |query: &str| parse(query, None).error().unwrap_or_default().to_string();
        assert_eq!(why("/(unclosed/"), "Invalid regular expression");
        assert!(why(&format!("/{}/", "a".repeat(250))).contains("longer than 200"));
        assert!(kept("/(unclosed/").is_empty());
        for nested in ["/(a+)+$/", "/(\\w+)+$/", "/([a-z]+)*$/", "/(\\d{2,})*$/"] {
            assert!(why(nested).contains("backtrack"), "{nested}");
        }
        for fine in ["/App\\./", "/(foo|bar)+/", "/(\\d+)/"] {
            assert_eq!(why(fine), "", "{fine}");
        }
        assert_eq!(kept("/main\\.ts$/"), ["src/lib/main.ts"]);
        let absurd = format!("/Users/someone/{}file.ts", "a/".repeat(2100));
        assert_eq!(classify_path(&absurd, Some(ROOT)), None);
        assert!(why(&absurd).contains("longer than 4096"));
    }

    #[test]
    fn stops_at_its_budget_and_says_so() {
        let many: Vec<String> = (0..200_000)
            .map(|i| format!("src/lib/file{i}.ts"))
            .collect();
        let (found, cut) = filter(&many, &parse("~fl", None), 5);
        assert!(cut && found.len() < many.len());
        assert!(!filter(&paths(), &parse("~ts", None), 1_000).1);
        assert!(!filter(&many, &parse("", None), 1).1);
    }

    #[test]
    fn keeps_what_each_form_matches() {
        assert_eq!(kept("MAIN"), ["src/lib/main.ts"]);
        assert_eq!(kept("*.ts"), ["src/lib/main.ts"]);
        assert_eq!(kept("src/**/*.svelte"), ["src/App.svelte"]);
        assert_eq!(kept("ext:md"), ["README.md", "docs/guide.md"]);
        assert_eq!(kept("~sma"), ["src/lib/main.ts"]);
    }

    #[test]
    fn globs_escape_everything_else() {
        let hit = |pattern: &str, path: &str| glob(pattern).unwrap().is_match(path).unwrap();
        assert!(hit("[ab].ts", "[ab].ts") && !hit("[ab].ts", "a.ts"));
        assert!(hit("src/*.ts", "src/main.ts") && !hit("src/*.ts", "src/lib/main.ts"));
        assert!(hit("src/?.ts", "src/a.ts") && !hit("src/?.ts", "src/ab.ts"));
        assert!(!hit("src/?.ts", "src/.ts") && !hit("src?lib", "src/lib"));
        assert_eq!(glob(&"*".repeat(201)).unwrap_err(), "Invalid glob");
    }

    #[test]
    fn normalizes_a_relative_path() {
        for (raw, clean) in [
            ("./src/lib/files/q.ts", "src/lib/files/q.ts"),
            (".\\src\\lib\\files\\q.ts", "src/lib/files/q.ts"),
            ("src\\lib//./main.ts:42:10", "src/lib/main.ts"),
            ("\"./src/lib/main.ts\"", "src/lib/main.ts"),
            ("'src/lib/main.ts':9", "src/lib/main.ts"),
            ("./", ""),
        ] {
            assert_eq!(normalize_relative(raw), clean, "{raw}");
        }
    }

    #[test]
    fn leaves_filters_alone() {
        for filter in [
            "/test/i",
            "/foo/ms",
            "/[a/b]/i",
            "~",
            "~sml",
            "*.ts",
            "src/**/*.md",
            "is:staged ext:ts main",
            "main",
            "/App",
        ] {
            assert_eq!(classify_path(filter, Some(ROOT)), None, "{filter}");
        }
    }

    #[test]
    fn reads_paths_outside_the_root() {
        for (typed, raw, folder, name, line, column) in [
            ("/etc/hosts", "/etc/hosts", "/etc", "hosts", None, None),
            (
                "/Users/someone/Code/",
                "/Users/someone/Code",
                "/Users/someone",
                "Code",
                None,
                None,
            ),
            (
                "/tmp/notes.md:12:4",
                "/tmp/notes.md",
                "/tmp",
                "notes.md",
                Some(12),
                Some(4),
            ),
            ("~/Code/S.md", "~/Code/S.md", "~/Code", "S.md", None, None),
            (
                "~\\Code\\notes.md",
                "~/Code/notes.md",
                "~/Code",
                "notes.md",
                None,
                None,
            ),
            ("~/", "~", "~", "~", None, None),
            (
                "\"/U/My Shorts/S.md\":42:8",
                "/U/My Shorts/S.md",
                "/U/My Shorts",
                "S.md",
                Some(42),
                Some(8),
            ),
            (
                "file:///U/My%20Shorts/S.md:15",
                "/U/My Shorts/S.md",
                "/U/My Shorts",
                "S.md",
                Some(15),
                None,
            ),
            (
                "file:///C:/Users/me/doc.md",
                "C:/Users/me/doc.md",
                "C:/Users/me",
                "doc.md",
                None,
                None,
            ),
            (
                "C:\\Users\\me\\doc.md:7",
                "C:/Users/me/doc.md",
                "C:/Users/me",
                "doc.md",
                Some(7),
                None,
            ),
            (
                "\\\\server\\share\\dir\\f.ts",
                "//server/share/dir/f.ts",
                "//server/share/dir",
                "f.ts",
                None,
                None,
            ),
        ] {
            let expected = PathIntent {
                relative: None,
                raw: raw.into(),
                folder: folder.into(),
                name: name.into(),
                line,
                column,
            };
            assert_eq!(classify_path(typed, Some(ROOT)), Some(expected), "{typed}");
        }
    }

    #[test]
    fn reads_paths_inside_the_root_and_nothing_beside_it() {
        let typed = format!("{ROOT}/src/lib/main.ts:24:3");
        let intent = classify_path(&typed, Some(&format!("{ROOT}/"))).unwrap();
        assert_eq!(intent.relative.as_deref(), Some("src/lib/main.ts"));
        assert_eq!(
            (intent.folder.as_str(), intent.name.as_str()),
            ("src/lib", "main.ts")
        );
        assert_eq!((intent.line, intent.column), (Some(24), Some(3)));
        assert_eq!(kept(&typed), ["src/lib/main.ts"]);

        let relative = |typed: &str| classify_path(typed, Some(ROOT)).unwrap().relative;
        assert_eq!(relative(ROOT).as_deref(), Some(""));
        assert_eq!(relative(&format!("{ROOT}-extra/src/lib/main.ts")), None);
        assert_eq!(relative(&format!("{ROOT}/../other/README.md")), None);
        assert_eq!(relative("../other/README.md"), None);
        for typed in [
            "./src/lib/main.ts",
            ".\\src\\lib\\main.ts",
            "is:staged ./src/lib/main.ts",
        ] {
            assert_eq!(kept(typed), ["src/lib/main.ts"], "{typed}");
        }
        let windows = classify_path("c:\\work\\repo\\src\\a.ts", Some("C:\\work\\repo")).unwrap();
        assert_eq!(windows.relative.as_deref(), Some("src/a.ts"));

        let deep = format!("{}file.ts", "deep/".repeat(50));
        match parse(&format!("{ROOT}/{deep}"), Some(ROOT)).pattern {
            Pattern::Substring(needle) => assert_eq!(needle, deep),
            other => panic!("{other:?}"),
        }
    }
}
