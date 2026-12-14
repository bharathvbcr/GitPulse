//! Canonical URL scheme classification shared by Rust HTML/site exports and
//! the native macOS editor via C FFI.
//!
//! Having one classifier prevents cross-runtime drift where the exporter
//! blocks a scheme that the editor forwards to `NSWorkspace`, or vice versa.

/// Maximum UTF-8 bytes accepted by [`classify_url`].
pub const MAX_URL_BYTES: usize = 8 * 1024;

/// Canonical classification of a URL or link destination.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlPolicyClass {
    /// Unapproved, malformed, oversized, or empty URL scheme.
    Disallowed = 0,
    /// `http:` or `https:` network URL.
    ExternalHttp = 1,
    /// `mailto:` or `tel:` external handler URL.
    ExternalAction = 2,
    /// Protocol-relative `//host/...` network URL.
    ProtocolRelative = 3,
    /// In-document `#fragment` anchor.
    Fragment = 4,
    /// Scheme-less local/relative document path.
    DocumentPath = 5,
    /// Local `file:` document URL (empty or `localhost` authority only).
    FileUrl = 6,
    /// Internal `markdev-wiki:` scheme.
    InternalWiki = 7,
    /// Internal `markdev-footnote:` scheme.
    InternalFootnote = 8,
}

impl UrlPolicyClass {
    /// Whether this class is permitted in an exported HTML `<a href>` or
    /// `<img src>` attribute given `allow_remote`.
    pub const fn allowed_in_html(self, allow_remote: bool) -> bool {
        match self {
            Self::ExternalHttp | Self::ProtocolRelative => allow_remote,
            Self::ExternalAction | Self::Fragment | Self::DocumentPath | Self::FileUrl => true,
            Self::InternalWiki | Self::InternalFootnote | Self::Disallowed => false,
        }
    }

    /// Whether this class is permitted in an inline HTML `<a>` anchor parsed
    /// by the native editor (`HTMLFlow`).
    pub const fn allowed_in_editor_anchor(self) -> bool {
        !matches!(self, Self::Disallowed)
    }
}

/// Classifies `destination` under the canonical MarkDev URL scheme policy.
///
/// Strips ASCII control characters and ASCII whitespace before reading the
/// scheme, matching browser URL parsing so obfuscations such as
/// `" \tjava\nscript:alert(1)"` are classified as [`UrlPolicyClass::Disallowed`].
pub fn classify_url(destination: &str) -> UrlPolicyClass {
    if destination.len() > MAX_URL_BYTES || destination.contains('\0') {
        return UrlPolicyClass::Disallowed;
    }

    let lower = compact_lower(destination);
    if lower.is_empty() {
        return UrlPolicyClass::Disallowed;
    }

    if lower.starts_with('#') {
        return UrlPolicyClass::Fragment;
    }

    if lower.starts_with("//") {
        return UrlPolicyClass::ProtocolRelative;
    }

    match scheme_of(&lower) {
        None => UrlPolicyClass::DocumentPath,
        Some("http" | "https") => UrlPolicyClass::ExternalHttp,
        Some("mailto" | "tel") => UrlPolicyClass::ExternalAction,
        Some("file") => {
            if has_local_file_authority(&lower) {
                UrlPolicyClass::FileUrl
            } else {
                UrlPolicyClass::Disallowed
            }
        }
        Some("markdev-wiki") => UrlPolicyClass::InternalWiki,
        Some("markdev-footnote") => UrlPolicyClass::InternalFootnote,
        Some(_) => UrlPolicyClass::Disallowed,
    }
}

/// `destination` lowercased, without the ASCII controls and whitespace a
/// browser drops from a URL before reading its scheme.
pub(crate) fn compact_lower(destination: &str) -> String {
    destination
        .chars()
        .filter(|character| !character.is_ascii_control() && !character.is_ascii_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// The scheme of a [`compact_lower`]ed destination: what precedes the first
/// `:`, when that comes before any `/`, `?` or `#`.
pub(crate) fn scheme_of(lower: &str) -> Option<&str> {
    lower.find(':').and_then(|colon| {
        let boundary = lower.find(['/', '?', '#']).unwrap_or(usize::MAX);
        (colon < boundary).then_some(&lower[..colon])
    })
}

/// Ensures a `file:` URL has either no authority, an empty authority
/// (`file:///path`), or `localhost` (`file://localhost/path`). Remote SMB/UNC
/// authorities such as `file://attacker.invalid/share` are rejected.
fn has_local_file_authority(lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix("file:") else {
        return false;
    };
    match rest.strip_prefix("//") {
        Some(authority_and_path) => {
            let host_end = authority_and_path
                .find(['/', '?', '#'])
                .unwrap_or(authority_and_path.len());
            let host = &authority_and_path[..host_end];
            host.is_empty() || host == "localhost"
        }
        None => !rest.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permits_allowlisted_schemes_and_document_paths() {
        assert_eq!(
            classify_url("https://example.com/a"),
            UrlPolicyClass::ExternalHttp
        );
        assert_eq!(
            classify_url("HTTP://EXAMPLE.COM"),
            UrlPolicyClass::ExternalHttp
        );
        assert_eq!(
            classify_url("mailto:user@example.com"),
            UrlPolicyClass::ExternalAction
        );
        assert_eq!(
            classify_url("tel:+1-555-0100"),
            UrlPolicyClass::ExternalAction
        );
        assert_eq!(
            classify_url("//example.com/path"),
            UrlPolicyClass::ProtocolRelative
        );
        assert_eq!(classify_url("#heading"), UrlPolicyClass::Fragment);
        assert_eq!(classify_url("./notes/a.md"), UrlPolicyClass::DocumentPath);
        assert_eq!(
            classify_url("Guide.md%23Heading"),
            UrlPolicyClass::DocumentPath
        );
        assert_eq!(
            classify_url("dir/file:with:colon.md"),
            UrlPolicyClass::DocumentPath
        );
        assert_eq!(
            classify_url("file:///tmp/vault/Note.md"),
            UrlPolicyClass::FileUrl
        );
        assert_eq!(
            classify_url("file://localhost/tmp/Note.md"),
            UrlPolicyClass::FileUrl
        );
        assert_eq!(
            classify_url("markdev-wiki://Note"),
            UrlPolicyClass::InternalWiki
        );
        assert_eq!(
            classify_url("markdev-footnote://ref"),
            UrlPolicyClass::InternalFootnote
        );
    }

    #[test]
    fn rejects_unapproved_and_obfuscated_schemes() {
        for bad in [
            "",
            "   ",
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            " \tjava\nscript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,<script>alert(1)</script>",
            "blob:https://example.com/id",
            "ssh://evil.example",
            "smb://evil.example/share",
            "ftp://example.com/file",
            "foo:bar",
            "file://evil.example/share/x.md",
            "https://example.com/\0bad",
        ] {
            assert_eq!(
                classify_url(bad),
                UrlPolicyClass::Disallowed,
                "input: {bad:?}"
            );
        }
    }

    #[test]
    fn rejects_oversized_url() {
        let huge = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert_eq!(classify_url(&huge), UrlPolicyClass::Disallowed);
    }
}
