//! `.gitattributes` `filter=lfs` evaluation and safe editing.
//!
//! Reads and updates tracked LFS patterns in `.gitattributes` without corrupting
//! unrelated attribute rules, comments, or line endings.

use crate::ipc_error::CommandError;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const LFS_ATTR_SUFFIX: &str = "filter=lfs diff=lfs merge=lfs -text";
static ATTR_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Validates a user-supplied `.gitattributes` pattern before writing.
pub fn validate_pattern(pattern: &str) -> Result<String, CommandError> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err("LFS tracking pattern cannot be empty".into());
    }
    if trimmed.len() > 256 {
        return Err("LFS tracking pattern is too long".into());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '\n' || c == '\r' || c == '\0')
    {
        return Err("LFS tracking pattern contains invalid control characters".into());
    }
    if trimmed.starts_with('#') {
        return Err("LFS tracking pattern cannot start with '#'".into());
    }
    if trimmed.contains("..") {
        return Err("LFS tracking pattern cannot contain '..'".into());
    }
    Ok(trimmed.to_string())
}

/// Splits a `.gitattributes` line into `(pattern, attributes_tokens)`.
/// Handles quoted patterns (e.g. `"my file.bin"`).
fn parse_attributes_line(line: &str) -> Option<(String, Vec<&str>)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let mut end_idx = None;
        let mut escaped = false;
        for (i, ch) in rest.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == '"' {
                end_idx = Some(i);
                break;
            }
        }
        let end = end_idx?;
        let pattern = rest[..end].replace("\\\"", "\"");
        let attrs: Vec<&str> = rest[end + 1..].split_whitespace().collect();
        Some((pattern, attrs))
    } else {
        let mut parts = trimmed.split_whitespace();
        let pattern = parts.next()?.to_string();
        let attrs: Vec<&str> = parts.collect();
        Some((pattern, attrs))
    }
}

/// Returns true if the attribute tokens enable `filter=lfs`.
fn has_filter_lfs(attrs: &[&str]) -> bool {
    attrs.iter().any(|token| *token == "filter=lfs")
}

/// Parses `.gitattributes` text and returns all unique patterns with `filter=lfs`.
pub fn parse_tracked_patterns(contents: &str) -> Vec<String> {
    let mut patterns = Vec::new();
    for line in contents.lines() {
        if let Some((pattern, attrs)) = parse_attributes_line(line) {
            if has_filter_lfs(&attrs) && !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
    }
    patterns
}

/// Reads `<repo>/.gitattributes` and returns all patterns configured with `filter=lfs`.
pub fn list_tracked_patterns(repo: &Path) -> Result<Vec<String>, CommandError> {
    let attr_path = repo.join(".gitattributes");
    match fs::read_to_string(&attr_path) {
        Ok(contents) => Ok(parse_tracked_patterns(&contents)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(format!("Could not read .gitattributes: {err}").into()),
    }
}

/// Formats a pattern for `.gitattributes` (quoting if it contains whitespace).
fn format_pattern_token(pattern: &str) -> String {
    if pattern.chars().any(char::is_whitespace) {
        format!("\"{}\"", pattern.replace('"', "\\\""))
    } else {
        pattern.to_string()
    }
}

/// Atomically writes `.gitattributes` content via a sibling temp file.
fn atomic_write_gitattributes(repo: &Path, content: &str) -> Result<(), CommandError> {
    let attr_path = repo.join(".gitattributes");
    let seq = ATTR_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = repo.join(format!(
        ".gitattributes.waylode-tmp-{}-{seq}",
        std::process::id()
    ));
    fs::write(&tmp_path, content.as_bytes())
        .map_err(|err| format!("Could not write temporary .gitattributes: {err}"))?;
    if let Err(err) = fs::rename(&tmp_path, &attr_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Could not update .gitattributes: {err}").into());
    }
    Ok(())
}

/// Safely adds `pattern filter=lfs diff=lfs merge=lfs -text` to `<repo>/.gitattributes`.
/// Returns `true` if the pattern was added, `false` if already tracked.
pub fn track_pattern(repo: &Path, raw_pattern: &str) -> Result<bool, CommandError> {
    let pattern = validate_pattern(raw_pattern)?;
    let attr_path = repo.join(".gitattributes");
    let existing = match fs::read_to_string(&attr_path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read .gitattributes: {err}").into()),
    };

    if parse_tracked_patterns(&existing)
        .iter()
        .any(|p| p == &pattern)
    {
        return Ok(false);
    }

    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&format!(
        "{} {LFS_ATTR_SUFFIX}\n",
        format_pattern_token(&pattern)
    ));
    atomic_write_gitattributes(repo, &next)?;
    Ok(true)
}

/// Safely removes `filter=lfs` tracking for `raw_pattern` from `<repo>/.gitattributes`,
/// preserving all unrelated lines and comments. Returns `true` if a rule was removed.
pub fn untrack_pattern(repo: &Path, raw_pattern: &str) -> Result<bool, CommandError> {
    let pattern = validate_pattern(raw_pattern)?;
    let attr_path = repo.join(".gitattributes");
    let existing = match fs::read_to_string(&attr_path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(format!("Could not read .gitattributes: {err}").into()),
    };

    let mut removed = false;
    let mut kept_lines: Vec<&str> = Vec::new();
    for line in existing.lines() {
        if let Some((line_pattern, attrs)) = parse_attributes_line(line) {
            if line_pattern == pattern && has_filter_lfs(&attrs) {
                removed = true;
                continue;
            }
        }
        kept_lines.push(line);
    }

    if !removed {
        return Ok(false);
    }

    let mut next = kept_lines.join("\n");
    if !next.is_empty() {
        next.push('\n');
    }
    atomic_write_gitattributes(repo, &next)?;
    Ok(true)
}

/// Evaluates whether a repository-relative path matches any tracked `.gitattributes` LFS pattern.
pub fn matches_any_pattern(rel_path: &str, patterns: &[String]) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let file_name = normalized.rsplit('/').next().unwrap_or(&normalized);
    patterns.iter().any(|pattern| {
        let pat = pattern.trim_start_matches('/');
        if pat.contains('/') {
            glob_match(pat, &normalized)
        } else {
            glob_match(pat, file_name) || glob_match(pat, &normalized)
        }
    })
}

/// Simple deterministic glob matcher supporting `*`, `?`, and `**`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_dp(&p, &t)
}

fn glob_match_dp(p: &[char], t: &[char]) -> bool {
    let (m, n) = (p.len(), t.len());
    let mut dp = vec![vec![false; n + 1]; m + 1];
    dp[0][0] = true;
    for i in 1..=m {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=m {
        for j in 1..=n {
            if p[i - 1] == '*' {
                let is_double_star = (i >= 2 && p[i - 2] == '*') || (i < m && p[i] == '*');
                if is_double_star {
                    dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
                } else {
                    dp[i][j] = dp[i - 1][j] || (t[j - 1] != '/' && dp[i][j - 1]);
                }
            } else if p[i - 1] == '?' {
                dp[i][j] = t[j - 1] != '/' && dp[i - 1][j - 1];
            } else {
                dp[i][j] = p[i - 1] == t[j - 1] && dp[i - 1][j - 1];
            }
        }
    }
    dp[m][n]
}
