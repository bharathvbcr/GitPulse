//! The dotenv subset the vault reads: `KEY=value` lines.
//!
//! Deliberately small. One variable per line; `#` starts a comment at the start
//! of a line (or after unquoted whitespace); `export ` is allowed before a
//! name; a value may be single-quoted (literal) or double-quoted (`\n`, `\r`,
//! `\t`, `\"`, `\\` escapes). No interpolation (`${OTHER}` stays literal text),
//! no multi-line values: a feature that expands text from other variables
//! would make what a launch injects depend on what else is set.
//!
//! A line that is not one of those makes the whole file refuse, naming its line
//! number and never its text: the text may be a secret.

use super::error::{Result, VaultError};
use zeroize::Zeroizing;

/// One parsed variable. The value is wiped when dropped.
pub struct Entry {
    pub name: String,
    pub value: Zeroizing<String>,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .finish()
    }
}

impl Entry {
    /// Whether the value is a 1Password reference.
    pub fn is_reference(&self) -> bool {
        self.value.starts_with("op://")
    }
}

/// Names GitPulse will not set in a session whatever a vault file says: ones
/// that change what runs (`PATH`, `LD_*`, `DYLD_*`, `BASH_ENV`...) or that name
/// GitPulse's own channels (`GITPULSE_*`, `GIT_*`). A file that defines one is
/// refused when it is added, so the person learns then and not at launch.
pub fn is_reserved(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    const EXACT: &[&str] = &[
        "PATH",
        "HOME",
        "SHELL",
        "PWD",
        "OLDPWD",
        "USER",
        "LOGNAME",
        "IFS",
        "ENV",
        "BASH_ENV",
        "ZDOTDIR",
        "PS4",
        "PROMPT_COMMAND",
        "CDPATH",
        "TMPDIR",
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "DEVCOUNCIL_ROOT",
    ];
    EXACT.contains(&upper.as_str())
        || [
            "LD_",
            "DYLD_",
            "GITPULSE_",
            "WAYLODE_",
            "GIT_",
            "BASH_FUNC_",
        ]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && name.len() <= 128
}

/// Parses `text`. Duplicate names keep the last, as a shell sourcing the file
/// would.
pub fn parse(text: &str) -> Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line_no = index + 1;
        let bad = |why: &str| VaultError::InvalidFile(format!("line {line_no}: {why}"));
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((name, rest)) = line.split_once('=') else {
            return Err(bad("expected NAME=value"));
        };
        let name = name.trim();
        if !valid_name(name) {
            return Err(bad("the variable name is not valid"));
        }
        if is_reserved(name) {
            return Err(VaultError::ReservedVariable(name.to_owned()));
        }
        let value = parse_value(rest.trim_start()).map_err(bad)?;
        let entry = Entry {
            name: name.to_owned(),
            value,
        };
        match entries.iter_mut().find(|e| e.name == entry.name) {
            Some(existing) => *existing = entry,
            None => entries.push(entry),
        }
    }
    Ok(entries)
}

fn parse_value(rest: &str) -> std::result::Result<Zeroizing<String>, &'static str> {
    let mut chars = rest.chars();
    match chars.next() {
        None => Ok(Zeroizing::new(String::new())),
        Some('\'') => {
            let body: &str = chars.as_str();
            let end = body.find('\'').ok_or("a quote is not closed")?;
            trailing_ok(&body[end + 1..])?;
            Ok(Zeroizing::new(body[..end].to_owned()))
        }
        Some('"') => {
            let mut out = Zeroizing::new(String::new());
            let mut escaped = false;
            let mut consumed = 1usize;
            let mut closed = false;
            for c in chars {
                consumed += c.len_utf8();
                if escaped {
                    out.push(match c {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        other => other,
                    });
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    closed = true;
                    break;
                } else {
                    out.push(c);
                }
            }
            if !closed {
                return Err("a quote is not closed");
            }
            trailing_ok(&rest[consumed..])?;
            Ok(out)
        }
        Some(_) => {
            // Unquoted: up to a ` #` comment, trimmed.
            let cut = rest
                .char_indices()
                .find(|(i, c)| *c == '#' && rest[..*i].ends_with(char::is_whitespace))
                .map_or(rest.len(), |(i, _)| i);
            Ok(Zeroizing::new(rest[..cut].trim_end().to_owned()))
        }
    }
}

/// After a closing quote only whitespace or a comment may follow.
fn trailing_ok(after: &str) -> std::result::Result<(), &'static str> {
    let after = after.trim();
    if after.is_empty() || after.starts_with('#') {
        Ok(())
    } else {
        Err("text follows a closing quote")
    }
}

/// Whether a file name is one the vault treats as dotenv by default.
pub fn looks_like_dotenv(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".env" || lower.starts_with(".env.") || lower.ends_with(".env")
}
