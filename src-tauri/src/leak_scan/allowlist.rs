//! Repository-tracked secret-scan allowlist (`.waylode-secrets-ignore`),
//! inline suppression pragmas (`waylode-secret-ignore`), and repository
//! override policy directives.
//!
//! Always read from the scanned git index or commit tree — never from the
//! unstaged working tree — and fail closed on malformed syntax or expired
//! entries so invalid configuration can never disable scanning.

use std::time::{SystemTime, UNIX_EPOCH};

/// Repo-relative path of the version-controlled allowlist and policy file.
pub const ALLOWLIST_FILE: &str = ".waylode-secrets-ignore";

/// Inline pragma marker recognized on a scanned line.
pub const INLINE_PRAGMA: &str = "waylode-secret-ignore";

/// Repository-level interactive override policy parsed from `.waylode-secrets-ignore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverridePolicy {
    /// Whether interactive human overrides are permitted at all.
    pub allow_override: bool,
    /// Whether an override must carry a non-empty human reason.
    pub require_reason: bool,
}

impl Default for OverridePolicy {
    fn default() -> Self {
        Self {
            allow_override: true,
            require_reason: false,
        }
    }
}

impl OverridePolicy {
    /// Combine two policies by taking the stricter setting for each field.
    pub fn strictest(self, other: Self) -> Self {
        Self {
            allow_override: self.allow_override && other.allow_override,
            require_reason: self.require_reason || other.require_reason,
        }
    }
}

/// A UTC calendar date (`YYYY-MM-DD`) used for allowlist entry expiry checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CalendarDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl CalendarDate {
    /// Parse a strict `YYYY-MM-DD` calendar date.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let parts: Vec<&str> = raw.split('-').collect();
        if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
            return Err(format!("invalid date '{raw}' (expected YYYY-MM-DD)"));
        }
        let year: i32 = parts[0]
            .parse()
            .map_err(|_| format!("invalid year in date '{raw}'"))?;
        let month: u8 = parts[1]
            .parse()
            .map_err(|_| format!("invalid month in date '{raw}'"))?;
        let day: u8 = parts[2]
            .parse()
            .map_err(|_| format!("invalid day in date '{raw}'"))?;
        if !(1..=12).contains(&month) {
            return Err(format!("invalid month in date '{raw}'"));
        }
        let max_day = days_in_month(year, month);
        if day < 1 || day > max_day {
            return Err(format!("invalid day in date '{raw}'"));
        }
        Ok(Self { year, month, day })
    }

    /// Current UTC calendar date derived from [`SystemTime::now`].
    pub fn today_utc() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let days = (secs / 86_400) as i64;
        civil_from_days(days)
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> CalendarDate {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    CalendarDate {
        year,
        month: m as u8,
        day: d as u8,
    }
}

/// Normalize a rule name so `github personal access token`,
/// `github-personal-access-token`, and `github_personal_access_token` match.
pub fn normalize_rule_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut last_space = true;
    for ch in name.trim().chars() {
        if ch.is_ascii_whitespace() || ch == '-' || ch == '_' {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            last_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// One parsed rule in `.waylode-secrets-ignore`.
pub struct AllowlistEntry {
    pattern: dc_glob::Pattern,
    pub raw_pattern: String,
    pub rule: Option<String>,
    pub expires: Option<CalendarDate>,
}

impl std::fmt::Debug for AllowlistEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AllowlistEntry")
            .field("raw_pattern", &self.raw_pattern)
            .field("rule", &self.rule)
            .field("expires", &self.expires)
            .finish()
    }
}

/// Parsed `.waylode-secrets-ignore` rules and repository override policy.
#[derive(Debug, Default)]
pub struct Allowlist {
    pub entries: Vec<AllowlistEntry>,
    pub policy: OverridePolicy,
}

impl Allowlist {
    /// Parse `.waylode-secrets-ignore` bytes. Fails closed on invalid UTF-8,
    /// malformed syntax, unknown directives/keys, invalid globs, or invalid
    /// expiry dates.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| format!("{ALLOWLIST_FILE} is not valid UTF-8"))?;
        let mut entries = Vec::new();
        let mut policy = OverridePolicy::default();

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(directive) = trimmed.strip_prefix("@policy") {
                parse_policy_directive(directive.trim(), &mut policy, line_no)?;
                continue;
            }
            if trimmed.starts_with('@') {
                return Err(format!(
                    "invalid {ALLOWLIST_FILE} at line {line_no}: unknown directive"
                ));
            }
            let tokens = tokenize_line(trimmed, line_no)?;
            if tokens.is_empty() {
                continue;
            }
            let mut path_glob: Option<String> = None;
            let mut rule: Option<String> = None;
            let mut expires: Option<CalendarDate> = None;

            for (pos, token) in tokens.into_iter().enumerate() {
                if let Some((key, value)) = token.split_once('=') {
                    if value.is_empty() {
                        return Err(format!(
                            "invalid {ALLOWLIST_FILE} at line {line_no}: empty value for '{key}'"
                        ));
                    }
                    match key {
                        "path" => {
                            if path_glob.is_some() {
                                return Err(format!(
                                    "invalid {ALLOWLIST_FILE} at line {line_no}: duplicate path"
                                ));
                            }
                            path_glob = Some(value.to_string());
                        }
                        "rule" => {
                            if rule.is_some() {
                                return Err(format!(
                                    "invalid {ALLOWLIST_FILE} at line {line_no}: duplicate rule"
                                ));
                            }
                            let normalized = normalize_rule_name(value);
                            if normalized.is_empty() {
                                return Err(format!(
                                    "invalid {ALLOWLIST_FILE} at line {line_no}: empty rule name"
                                ));
                            }
                            rule = Some(normalized);
                        }
                        "expires" => {
                            if expires.is_some() {
                                return Err(format!(
                                    "invalid {ALLOWLIST_FILE} at line {line_no}: duplicate expires"
                                ));
                            }
                            let date = CalendarDate::parse(value).map_err(|e| {
                                format!("invalid {ALLOWLIST_FILE} at line {line_no}: {e}")
                            })?;
                            expires = Some(date);
                        }
                        _ => {
                            return Err(format!(
                                "invalid {ALLOWLIST_FILE} at line {line_no}: unknown attribute '{key}'"
                            ));
                        }
                    }
                } else if pos == 0 {
                    path_glob = Some(token);
                } else {
                    return Err(format!(
                        "invalid {ALLOWLIST_FILE} at line {line_no}: unexpected token '{token}'"
                    ));
                }
            }

            let raw_pattern = path_glob.ok_or_else(|| {
                format!("invalid {ALLOWLIST_FILE} at line {line_no}: missing path glob")
            })?;
            if raw_pattern.trim().is_empty() {
                return Err(format!(
                    "invalid {ALLOWLIST_FILE} at line {line_no}: empty path glob"
                ));
            }
            let pattern = dc_glob::Pattern::compile(&raw_pattern).ok_or_else(|| {
                format!("invalid {ALLOWLIST_FILE} at line {line_no}: invalid glob pattern")
            })?;
            entries.push(AllowlistEntry {
                pattern,
                raw_pattern,
                rule,
                expires,
            });
        }

        Ok(Self { entries, policy })
    }

    /// True when an active (non-expired) allowlist entry suppresses `rule` at
    /// `repo_path` on `today`.
    pub fn is_allowed(&self, repo_path: &str, rule: &str, today: CalendarDate) -> bool {
        let Some(name) = dc_glob::Name::new(repo_path) else {
            return false;
        };
        let normalized_rule = normalize_rule_name(rule);
        for entry in &self.entries {
            if let Some(exp) = entry.expires {
                if exp < today {
                    // Expired entries fail closed and never suppress findings.
                    continue;
                }
            }
            if let Some(ref entry_rule) = entry.rule {
                if entry_rule != &normalized_rule {
                    continue;
                }
            }
            if entry.pattern.try_matches(&name) == Some(true) {
                return true;
            }
        }
        false
    }
}

fn parse_policy_directive(
    rest: &str,
    policy: &mut OverridePolicy,
    line_no: usize,
) -> Result<(), String> {
    if rest.is_empty() {
        return Err(format!(
            "invalid {ALLOWLIST_FILE} at line {line_no}: empty @policy directive"
        ));
    }
    let tokens = tokenize_line(rest, line_no)?;
    for token in tokens {
        match token.as_str() {
            "disallow-override" | "allow-override=false" | "override=deny" => {
                policy.allow_override = false;
            }
            "allow-override" | "allow-override=true" | "override=allow" => {
                policy.allow_override = true;
            }
            "require-reason" | "require-reason=true" => {
                policy.require_reason = true;
            }
            "require-reason=false" => {
                policy.require_reason = false;
            }
            other => {
                return Err(format!(
                    "invalid {ALLOWLIST_FILE} at line {line_no}: unknown @policy option '{other}'"
                ));
            }
        }
    }
    Ok(())
}

/// Split a non-comment line into tokens, supporting double-quoted strings
/// (for rule names containing spaces, e.g. `rule="aws access key id"`) and
/// stopping at an unquoted `#` comment.
fn tokenize_line(line: &str, line_no: usize) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '"' => in_quotes = false,
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    } else {
                        return Err(format!(
                            "invalid {ALLOWLIST_FILE} at line {line_no}: trailing backslash in quoted value"
                        ));
                    }
                }
                _ => current.push(ch),
            }
        } else {
            match ch {
                '"' => in_quotes = true,
                '#' => break,
                c if c.is_ascii_whitespace() => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(ch),
            }
        }
    }

    if in_quotes {
        return Err(format!(
            "invalid {ALLOWLIST_FILE} at line {line_no}: unterminated quote"
        ));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Check whether `line` carries an inline `waylode-secret-ignore` pragma that
/// suppresses `rule`.
///
/// Supported forms:
/// - `... waylode-secret-ignore` (bare pragma; suppresses any rule on that line)
/// - `... waylode-secret-ignore: <rule>` (suppresses only the named rule)
///
/// Trailing comment delimiters (`*/`, `-->`) are stripped from the rule name.
/// An explicit `:` with an empty rule name fails closed (does not suppress).
pub fn inline_pragma_allows(line: &str, rule: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let mut search_from = 0usize;
    let normalized_rule = normalize_rule_name(rule);

    while let Some(rel) = lower[search_from..].find(INLINE_PRAGMA) {
        let start = search_from + rel;
        let end = start + INLINE_PRAGMA.len();
        search_from = end;

        // Require a non-identifier character before the pragma.
        if start > 0 {
            let prev = lower.as_bytes()[start - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'-' {
                continue;
            }
        }

        let after = &line[end..];
        let after_bytes = after.as_bytes();
        // If immediately followed by identifier chars (e.g. `waylode-secret-ignore-foo`), skip.
        if let Some(&next) = after_bytes.first() {
            if next.is_ascii_alphanumeric() || next == b'_' || next == b'-' {
                continue;
            }
        }

        let trimmed = after.trim_start();
        if let Some(spec) = trimmed.strip_prefix(':') {
            // Rule-scoped pragma: extract up to comment closer (`*/`, `-->`) or `#` / `--`.
            let mut spec = spec.trim();
            for stopper in ["*/", "-->", "#", "//"] {
                if let Some(pos) = spec.find(stopper) {
                    spec = spec[..pos].trim();
                }
            }
            if spec.is_empty() {
                // Fail closed on empty rule after colon.
                continue;
            }
            if normalize_rule_name(spec) == normalized_rule {
                return true;
            }
        } else {
            // Bare `waylode-secret-ignore` suppresses any rule on this line.
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_globs_rules_expiry_and_policy() {
        let src = br#"
# Comment
@policy disallow-override require-reason
tests/fixtures/**
tests/fixtures/*.env rule="aws access key id" expires=2099-12-31
src/fake.rs rule=github-personal-access-token expires=2020-01-01
"#;
        let allowlist = Allowlist::parse(src).expect("valid allowlist");
        assert!(!allowlist.policy.allow_override);
        assert!(allowlist.policy.require_reason);
        assert_eq!(allowlist.entries.len(), 3);

        let today = CalendarDate::parse("2026-12-10").unwrap();
        assert!(allowlist.is_allowed(
            "tests/fixtures/a/b.txt",
            "github personal access token",
            today
        ));
        assert!(allowlist.is_allowed("tests/fixtures/dev.env", "aws access key id", today));
        assert!(!allowlist.is_allowed("src/fake.rs", "github personal access token", today));
        assert!(allowlist.is_allowed(
            "src/fake.rs",
            "github personal access token",
            CalendarDate::parse("2019-12-31").unwrap()
        ));
    }

    #[test]
    fn fails_closed_on_malformed_allowlist() {
        assert!(Allowlist::parse(b"foo.txt unknown=1\n").is_err());
        assert!(Allowlist::parse(b"foo.txt expires=2026-02-30\n").is_err());
        assert!(Allowlist::parse(b"foo.txt rule=\"unterminated\n").is_err());
        assert!(Allowlist::parse(b"@policy bogus\n").is_err());
        assert!(Allowlist::parse(b"@unknown\n").is_err());
    }

    #[test]
    fn inline_pragma_matches_bare_and_rule_scoped() {
        assert!(inline_pragma_allows(
            "const k = 'x'; // waylode-secret-ignore",
            "github personal access token"
        ));
        assert!(inline_pragma_allows(
            "const k = 'x'; // waylode-secret-ignore: github-personal-access-token",
            "github personal access token"
        ));
        assert!(inline_pragma_allows(
            "/* waylode-secret-ignore: aws access key id */",
            "aws access key id"
        ));
        assert!(!inline_pragma_allows(
            "const k = 'x'; // waylode-secret-ignore: aws-access-key-id",
            "github personal access token"
        ));
        assert!(!inline_pragma_allows(
            "const k = 'x'; // waylode-secret-ignore:",
            "github personal access token"
        ));
        assert!(!inline_pragma_allows(
            "const waylode-secret-ignore-flag = true;",
            "github personal access token"
        ));
    }
}
