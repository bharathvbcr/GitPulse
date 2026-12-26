// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cycle-, depth-, and size-capped `~/.ssh/config` parser with OpenSSH
//! `Include` directive support.
//!
//! Used for the host suggestions of a new Mavi thread (`mavi::ssh::list_hosts`).
//!
//! Replaces the previous `Include`-blind scanner in `mavi/ssh.rs` while
//! preserving deterministic ordering, wildcard skipping (`*`, `?`, `!`), and
//! strict destination validation.

use super::valid_ssh_destination;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// Maximum concrete `Host` aliases collected across a config graph.
pub const MAX_HOSTS: usize = 200;

/// Maximum `Include` recursion depth (root config is depth 0).
pub const MAX_INCLUDE_DEPTH: usize = 8;

/// Maximum bytes read from any single config file (512 KiB).
pub const MAX_CONFIG_FILE_BYTES: u64 = 512 * 1024;

/// Maximum cumulative bytes read across all included files (2 MiB).
pub const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum total files opened across a config parse (guards glob explosions).
pub const MAX_INCLUDE_FILES: usize = 64;

/// Summary metadata for a concrete `Host` alias found in SSH config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshHostEntry {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub proxy_jump: Option<String>,
    pub source_file: Option<PathBuf>,
}

/// Complete result of parsing an SSH config file and its `Include` tree.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedSshConfig {
    /// Concrete, validated, deduplicated host aliases in discovery order.
    pub hosts: Vec<String>,
    /// Per-host parsed directives.
    pub entries: Vec<SshHostEntry>,
    /// Number of files successfully opened and parsed.
    pub files_read: usize,
    /// Cumulative bytes read across all opened files.
    pub bytes_read: u64,
    /// True if any cap (hosts, depth, file count, or bytes) truncated traversal.
    pub truncated: bool,
    /// Number of `Include` cycles detected and skipped.
    pub skipped_cycles: usize,
}

/// Parses concrete `Host` aliases from in-memory SSH config text (no filesystem
/// `Include` traversal). Patterns (`*`, `?`, `!`) and invalid hosts are skipped.
pub fn parse_config_text(text: &str) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some((key, rest)) = split_directive(line) else {
            continue;
        };
        if !key.eq_ignore_ascii_case("host") {
            continue;
        }
        for alias in tokenize_values(rest) {
            if alias.contains(['*', '?', '!']) || !valid_ssh_destination(&alias) {
                continue;
            }
            if !hosts.iter().any(|h| h == &alias) {
                hosts.push(alias);
            }
            if hosts.len() >= MAX_HOSTS {
                return hosts;
            }
        }
    }
    hosts
}

/// Lists concrete `Host` aliases from `<home>/.ssh/config`, following
/// `Include` directives under cycle/depth/size caps.
pub fn list_user_ssh_hosts(home_dir: Option<&Path>) -> Vec<String> {
    let owned_home;
    let home = match home_dir {
        Some(h) => h,
        None => {
            let Some(env_home) =
                std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
            else {
                return Vec::new();
            };
            owned_home = PathBuf::from(env_home);
            &owned_home
        }
    };
    let config_path = home.join(".ssh").join("config");
    parse_config_file(&config_path, Some(home)).hosts
}

/// Parses `root_config` and recursively follows OpenSSH `Include` directives
/// with cycle, depth, file-count, and byte-size caps.
pub fn parse_config_file(root_config: &Path, home_dir: Option<&Path>) -> ParsedSshConfig {
    let base_ssh_dir = root_config
        .parent()
        .map(Path::to_path_buf)
        .or_else(|| home_dir.map(|h| h.join(".ssh")))
        .unwrap_or_else(|| PathBuf::from("."));

    let mut state = ParseState {
        result: ParsedSshConfig::default(),
        active_stack: HashSet::new(),
        visited_files: HashSet::new(),
        base_ssh_dir,
        home_dir: home_dir.map(Path::to_path_buf),
    };
    state.visit_file(root_config, 0);
    state.result
}

struct ParseState {
    result: ParsedSshConfig,
    /// Canonical paths currently on the recursion stack (detects cycles).
    active_stack: HashSet<PathBuf>,
    /// Canonical paths already fully parsed (avoids duplicate work on diamond includes).
    visited_files: HashSet<PathBuf>,
    /// OpenSSH resolves relative `Include` paths against `~/.ssh` (the root config's dir).
    base_ssh_dir: PathBuf,
    home_dir: Option<PathBuf>,
}

impl ParseState {
    fn visit_file(&mut self, path: &Path, depth: usize) {
        if depth > MAX_INCLUDE_DEPTH {
            self.result.truncated = true;
            return;
        }
        if self.result.files_read >= MAX_INCLUDE_FILES || self.result.hosts.len() >= MAX_HOSTS {
            self.result.truncated = true;
            return;
        }
        if self.result.bytes_read >= MAX_TOTAL_BYTES {
            self.result.truncated = true;
            return;
        }
        let Ok(canonical) = std::fs::canonicalize(path) else {
            return;
        };
        if self.active_stack.contains(&canonical) {
            self.result.skipped_cycles += 1;
            return;
        }
        if self.visited_files.contains(&canonical) {
            return;
        }
        let Ok(file) = std::fs::File::open(&canonical) else {
            return;
        };
        let remaining_total = MAX_TOTAL_BYTES.saturating_sub(self.result.bytes_read);
        let read_cap = MAX_CONFIG_FILE_BYTES.min(remaining_total);
        if read_cap == 0 {
            self.result.truncated = true;
            return;
        }
        let mut buf = Vec::new();
        // Read up to `read_cap + 1` so we know honestly whether the file was truncated.
        if file.take(read_cap + 1).read_to_end(&mut buf).is_err() {
            return;
        }
        if (buf.len() as u64) > read_cap {
            buf.truncate(read_cap as usize);
            self.result.truncated = true;
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        self.result.files_read += 1;
        self.result.bytes_read = self.result.bytes_read.saturating_add(buf.len() as u64);

        self.active_stack.insert(canonical.clone());
        self.parse_text(&text, &canonical, depth);
        self.active_stack.remove(&canonical);
        self.visited_files.insert(canonical);
    }

    fn parse_text(&mut self, text: &str, source: &Path, depth: usize) {
        let mut active_entry_indices: Vec<usize> = Vec::new();

        for line in text.lines() {
            let Some((key, rest)) = split_directive(line) else {
                continue;
            };
            if key.eq_ignore_ascii_case("include") {
                for pattern in tokenize_values(rest) {
                    let expanded = self.expand_include_pattern(&pattern);
                    for inc_path in expanded {
                        self.visit_file(&inc_path, depth + 1);
                        if self.result.hosts.len() >= MAX_HOSTS
                            || self.result.files_read >= MAX_INCLUDE_FILES
                            || self.result.bytes_read >= MAX_TOTAL_BYTES
                        {
                            self.result.truncated = true;
                            return;
                        }
                    }
                }
                continue;
            }
            if key.eq_ignore_ascii_case("match") {
                active_entry_indices.clear();
                continue;
            }
            if key.eq_ignore_ascii_case("host") {
                active_entry_indices.clear();
                for alias in tokenize_values(rest) {
                    if alias.contains(['*', '?', '!']) || !valid_ssh_destination(&alias) {
                        continue;
                    }
                    if let Some(pos) = self.result.entries.iter().position(|e| e.alias == alias) {
                        active_entry_indices.push(pos);
                    } else {
                        if self.result.hosts.len() >= MAX_HOSTS {
                            self.result.truncated = true;
                            return;
                        }
                        self.result.hosts.push(alias.clone());
                        let idx = self.result.entries.len();
                        self.result.entries.push(SshHostEntry {
                            alias,
                            hostname: None,
                            user: None,
                            port: None,
                            proxy_jump: None,
                            source_file: Some(source.to_path_buf()),
                        });
                        active_entry_indices.push(idx);
                    }
                }
                continue;
            }
            if active_entry_indices.is_empty() {
                continue;
            }
            let Some(val) = tokenize_values(rest).into_iter().next() else {
                continue;
            };
            for &idx in &active_entry_indices {
                let entry = &mut self.result.entries[idx];
                if key.eq_ignore_ascii_case("hostname") && entry.hostname.is_none() {
                    entry.hostname = Some(val.clone());
                } else if key.eq_ignore_ascii_case("user") && entry.user.is_none() {
                    entry.user = Some(val.clone());
                } else if key.eq_ignore_ascii_case("port") && entry.port.is_none() {
                    if let Ok(p) = val.parse::<u16>() {
                        entry.port = Some(p);
                    }
                } else if key.eq_ignore_ascii_case("proxyjump") && entry.proxy_jump.is_none() {
                    entry.proxy_jump = Some(val.clone());
                }
            }
        }
    }

    fn expand_include_pattern(&self, raw_pattern: &str) -> Vec<PathBuf> {
        let pattern_path = if let Some(tail) = raw_pattern.strip_prefix("~/") {
            match &self.home_dir {
                Some(home) => home.join(tail),
                None => return Vec::new(),
            }
        } else {
            let p = PathBuf::from(raw_pattern);
            if p.is_absolute() {
                p
            } else {
                self.base_ssh_dir.join(p)
            }
        };

        let pattern_str = pattern_path.to_string_lossy();
        if !pattern_str.contains(['*', '?']) {
            return if pattern_path.is_file() {
                vec![pattern_path]
            } else {
                Vec::new()
            };
        }

        // Single-level glob expansion on the filename segment (e.g. `config.d/*.conf`),
        // sorted lexicographically to match OpenSSH's deterministic glob order.
        let Some(parent) = pattern_path.parent() else {
            return Vec::new();
        };
        let Some(file_glob) = pattern_path.file_name().and_then(|n| n.to_str()) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(parent) else {
            return Vec::new();
        };
        let mut matches: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let name_str = name.to_str()?;
                if wildcard_match(file_glob, name_str) {
                    let path = entry.path();
                    path.is_file().then_some(path)
                } else {
                    None
                }
            })
            .collect();
        matches.sort();
        matches
    }
}

/// Splits a config line into `(keyword, remainder)` after stripping comments.
fn split_directive(raw_line: &str) -> Option<(&str, &str)> {
    let trimmed = strip_comment(raw_line).trim();
    if trimmed.is_empty() {
        return None;
    }
    let sep = trimmed.find(|c: char| c.is_whitespace() || c == '=');
    let idx = sep?;
    let key = &trimmed[..idx];
    let rest = trimmed[idx..].trim_start_matches(|c: char| c.is_whitespace() || c == '=');
    if key.is_empty() || rest.is_empty() {
        return None;
    }
    Some((key, rest))
}

/// Strips `#` comments outside double quotes.
fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Tokenizes whitespace-separated SSH config values, honoring double quotes.
fn tokenize_values(rest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in rest.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Linear-time wildcard matcher for `*` and `?` (no catastrophic backtracking).
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_include_directives_with_globs_and_home_expansion() {
        let home = tempfile::tempdir().unwrap();
        let ssh_dir = home.path().join(".ssh");
        let conf_d = ssh_dir.join("config.d");
        std::fs::create_dir_all(&conf_d).unwrap();

        std::fs::write(
            ssh_dir.join("config"),
            "Include config.d/*.conf\nInclude ~/.ssh/extra.conf\nHost primary\n  HostName 10.0.0.1\n  User dev\n  Port 2222\n",
        )
        .unwrap();
        std::fs::write(
            conf_d.join("01-work.conf"),
            "Host build-box gpu-1 *.wildcard !negated\n  User builder\n",
        )
        .unwrap();
        std::fs::write(
            conf_d.join("02-tail.conf"),
            "Host ts-mini\n  HostName 100.64.0.9\n  ProxyJump bastion\n",
        )
        .unwrap();
        std::fs::write(ssh_dir.join("extra.conf"), "Host extra-host\nHost -evil\n").unwrap();

        let parsed = parse_config_file(&ssh_dir.join("config"), Some(home.path()));
        assert_eq!(
            parsed.hosts,
            vec!["build-box", "gpu-1", "ts-mini", "extra-host", "primary"]
        );
        assert_eq!(parsed.files_read, 4);
        assert_eq!(parsed.skipped_cycles, 0);
        assert!(!parsed.truncated);

        let primary = parsed
            .entries
            .iter()
            .find(|e| e.alias == "primary")
            .unwrap();
        assert_eq!(primary.hostname.as_deref(), Some("10.0.0.1"));
        assert_eq!(primary.user.as_deref(), Some("dev"));
        assert_eq!(primary.port, Some(2222));

        let ts = parsed
            .entries
            .iter()
            .find(|e| e.alias == "ts-mini")
            .unwrap();
        assert_eq!(ts.proxy_jump.as_deref(), Some("bastion"));

        // `list_user_ssh_hosts` delegates cleanly.
        assert_eq!(list_user_ssh_hosts(Some(home.path())), parsed.hosts);
    }

    #[test]
    fn detects_and_breaks_include_cycles() {
        let home = tempfile::tempdir().unwrap();
        let ssh_dir = home.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();

        std::fs::write(ssh_dir.join("config"), "Host a\nInclude b.conf\n").unwrap();
        std::fs::write(ssh_dir.join("b.conf"), "Host b\nInclude config\n").unwrap();

        let parsed = parse_config_file(&ssh_dir.join("config"), Some(home.path()));
        assert_eq!(parsed.hosts, vec!["a", "b"]);
        assert_eq!(parsed.skipped_cycles, 1);
    }

    #[test]
    fn enforces_max_include_depth() {
        let home = tempfile::tempdir().unwrap();
        let ssh_dir = home.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();

        for i in 0..=(MAX_INCLUDE_DEPTH + 3) {
            let name = if i == 0 {
                "config".to_string()
            } else {
                format!("level-{i}.conf")
            };
            let next = format!("level-{}.conf", i + 1);
            std::fs::write(ssh_dir.join(name), format!("Host h{i}\nInclude {next}\n")).unwrap();
        }

        let parsed = parse_config_file(&ssh_dir.join("config"), Some(home.path()));
        assert!(parsed.truncated);
        assert_eq!(parsed.hosts.len(), MAX_INCLUDE_DEPTH + 1);
        assert!(!parsed
            .hosts
            .contains(&format!("h{}", MAX_INCLUDE_DEPTH + 1)));
    }

    #[test]
    fn enforces_per_file_size_cap() {
        let home = tempfile::tempdir().unwrap();
        let ssh_dir = home.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();

        let mut big = String::from("Host early\n");
        while (big.len() as u64) < MAX_CONFIG_FILE_BYTES + 4096 {
            big.push_str("# padding line to exceed per-file cap\n");
        }
        big.push_str("Host past-cap\n");
        std::fs::write(ssh_dir.join("config"), big).unwrap();

        let parsed = parse_config_file(&ssh_dir.join("config"), Some(home.path()));
        assert!(parsed.truncated);
        assert_eq!(parsed.hosts, vec!["early"]);
    }

    #[test]
    fn parse_config_text_skips_wildcards_comments_and_duplicates() {
        let text = "Host *\n  User me\nHost devbox gpu-1 *.lan !bad\nhost=devbox\n  HostName 1.2.3.4\nHost build # comment\nMatch host x\nHost -evil\n";
        assert_eq!(parse_config_text(text), vec!["devbox", "gpu-1", "build"]);
    }
}
