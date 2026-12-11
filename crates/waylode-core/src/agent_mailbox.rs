//! Pure mailbox validation constants and helpers shared by `engine::agent_bus` and `src-tauri`.

use std::borrow::Cow;
use std::time::Duration;

pub const PENDING_TTL: Duration = Duration::from_secs(2 * 60 * 60);
pub const MAX_CONTINUATIONS: u32 = 3;
pub const MAX_SESSION_KEY_BYTES: usize = 128;
pub const MAX_REQUEST_ID: usize = 64;
pub const INLINE_PREVIEW_BYTES: usize = 6 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailboxError {
    Invalid(String),
}

impl std::fmt::Display for MailboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MailboxError::Invalid(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for MailboxError {}

pub fn normalize_crlf(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

pub fn is_canonical_uuid(id: &str) -> bool {
    if id.len() != 36 {
        return false;
    }
    let bytes = id.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

pub fn is_valid_session_key(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_SESSION_KEY_BYTES
        && !raw.starts_with('.')
        && !raw.contains("..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn session_key(raw: &str) -> Result<String, MailboxError> {
    if is_canonical_uuid(raw) || is_valid_session_key(raw) {
        Ok(raw.to_ascii_lowercase())
    } else {
        Err(MailboxError::Invalid(
            "a mailbox session id must be 1..=128 characters of [A-Za-z0-9._-] without '..' or leading '.'".into(),
        ))
    }
}

pub fn has_disallowed_control(text: &str) -> bool {
    text.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}

pub fn valid_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_REQUEST_ID
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
