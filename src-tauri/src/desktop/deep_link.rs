//! Offline-safe `waylode://` (and legacy `gitpulse://`) deep-link parser for Waylode Primary.
//!
//! Waylode Primary is 100% local-first and offline. This parser strictly
//! validates incoming `waylode://labs-grant?token=<jwt>` and
//! `waylode://referral?code=<code>` URIs without making any network calls,
//! rejects control characters, whitespace, duplicate parameters, and oversized
//! URIs, and guarantees that raw JWT grant tokens are never echoed in error
//! messages or logs.

use serde::{Deserialize, Serialize};
use std::fmt;
use url::Url;

/// Canonical deep-link scheme.
pub const CANONICAL_SCHEME: &str = "waylode";
/// Legacy scheme accepted read-only for backward compatibility.
pub const LEGACY_SCHEME: &str = "gitpulse";
/// Hard upper bound on a raw deep-link URI.
pub const MAX_DEEP_LINK_BYTES: usize = 4096;

/// Strongly-typed deep-link route target supported by Waylode Primary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLinkTarget {
    LabsGrant { token: String },
    Referral { code: String },
}

/// Validated deep link prior to user confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDeepLink {
    pub scheme: String,
    pub legacy_scheme: bool,
    pub target: DeepLinkTarget,
}

/// Failure modes for deep-link parsing. Never embeds raw grant token values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLinkError {
    TooLong { len: usize, max: usize },
    ControlCharacter,
    InvalidUrl(String),
    UnsupportedScheme(String),
    ForbiddenAuthority,
    UnknownRoute(String),
    MissingParameter(&'static str),
    PathTraversal(String),
    InvalidIdentifier { field: &'static str, detail: String },
}

impl fmt::Display for DeepLinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong { len, max } => {
                write!(f, "deep link is {len} bytes, over the {max} byte limit")
            }
            Self::ControlCharacter => {
                write!(f, "deep link contains NUL or forbidden control characters")
            }
            Self::InvalidUrl(err) => write!(f, "malformed deep-link URL: {err}"),
            Self::UnsupportedScheme(scheme) => {
                write!(f, "unsupported deep-link scheme '{scheme}'")
            }
            Self::ForbiddenAuthority => {
                write!(f, "deep link must not contain userinfo or a port")
            }
            Self::UnknownRoute(route) => write!(f, "unknown deep-link route '{route}'"),
            Self::MissingParameter(name) => {
                write!(f, "missing required deep-link parameter '{name}'")
            }
            Self::PathTraversal(raw) => {
                write!(f, "refusing path traversal in deep link: '{raw}'")
            }
            Self::InvalidIdentifier { field, detail } => {
                write!(f, "invalid deep-link {field}: {detail}")
            }
        }
    }
}

impl std::error::Error for DeepLinkError {}

/// Wire-safe summary of a parsed deep link for IPC / UI consumers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeepLinkRouteSummary {
    pub kind: String,
    pub scheme: String,
    pub legacy_scheme: bool,
    #[serde(default)]
    pub grant_token: Option<String>,
    #[serde(default)]
    pub referral_code: Option<String>,
    pub trusted: bool,
    pub trust_required: bool,
    pub trust_reason: Option<String>,
}

impl ParsedDeepLink {
    /// Converts this parsed deep link into a wire-safe summary requiring
    /// explicit user confirmation.
    pub fn to_summary(&self) -> DeepLinkRouteSummary {
        match &self.target {
            DeepLinkTarget::LabsGrant { token } => DeepLinkRouteSummary {
                kind: "labs_grant".to_string(),
                scheme: self.scheme.clone(),
                legacy_scheme: self.legacy_scheme,
                grant_token: Some(token.clone()),
                referral_code: None,
                trusted: false,
                trust_required: true,
                trust_reason: Some(
                    "Cohort grants require Waylode Labs; Waylode Primary remains offline."
                        .to_string(),
                ),
            },
            DeepLinkTarget::Referral { code } => DeepLinkRouteSummary {
                kind: "referral".to_string(),
                scheme: self.scheme.clone(),
                legacy_scheme: self.legacy_scheme,
                grant_token: None,
                referral_code: Some(code.clone()),
                trusted: false,
                trust_required: true,
                trust_reason: Some(
                    "Explicit user confirmation is required before saving a referral code locally."
                        .to_string(),
                ),
            },
        }
    }
}

fn contains_forbidden_control(s: &str) -> bool {
    s.chars().any(|c| {
        c == '\0'
            || c.is_control()
            || matches!(
                c,
                '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}'
            )
    })
}

fn has_traversal_segment(raw: &str) -> bool {
    let normalized = raw.replace('\\', "/");
    normalized.split('/').any(|seg| seg == "..")
}

/// Strips query parameters and fragments from a raw URI before placing it in
/// any error message so sensitive query values (such as JWT grant tokens) are
/// never logged or surfaced in UI error strings.
fn sanitize_uri_for_error(raw: &str) -> String {
    let prefix = raw.split(['?', '#']).next().unwrap_or("");
    if prefix.is_empty() {
        "[redacted]".to_string()
    } else {
        prefix.to_string()
    }
}

/// Validates a signed Labs cohort grant token (`header.payload.signature`) as a
/// three-part base64url JWT string without ever echoing the raw token in errors.
pub fn validate_labs_grant_token(value: &str) -> Result<String, DeepLinkError> {
    if value.is_empty() {
        return Err(DeepLinkError::MissingParameter("token"));
    }
    if value.len() > MAX_DEEP_LINK_BYTES {
        return Err(DeepLinkError::TooLong {
            len: value.len(),
            max: MAX_DEEP_LINK_BYTES,
        });
    }
    if contains_forbidden_control(value) {
        return Err(DeepLinkError::ControlCharacter);
    }
    if value.chars().any(char::is_whitespace) {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "grant token",
            detail: "must not contain whitespace".to_string(),
        });
    }
    let mut parts = value.split('.');
    let header = parts.next();
    let payload = parts.next();
    let signature = parts.next();
    if parts.next().is_some() {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "grant token",
            detail: "must be a three-part base64url JWT".to_string(),
        });
    }
    let (Some(header), Some(payload), Some(signature)) = (header, payload, signature) else {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "grant token",
            detail: "must be a three-part base64url JWT".to_string(),
        });
    };
    let is_base64url = |seg: &str| {
        !seg.is_empty()
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    if !is_base64url(header) || !is_base64url(payload) || !is_base64url(signature) {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "grant token",
            detail: "must contain three non-empty base64url segments".to_string(),
        });
    }
    Ok(value.to_string())
}

/// Validates an opaque referral code against `^[A-Za-z0-9_-]{6,32}$`
/// (matching `Portfolio-VBCR/src/lib/referral.js`).
pub fn validate_referral_code(value: &str) -> Result<String, DeepLinkError> {
    const MIN_REFERRAL_CODE_LEN: usize = 6;
    const MAX_REFERRAL_CODE_LEN: usize = 32;
    if value.is_empty() {
        return Err(DeepLinkError::MissingParameter("code"));
    }
    if contains_forbidden_control(value) {
        return Err(DeepLinkError::ControlCharacter);
    }
    if value.len() < MIN_REFERRAL_CODE_LEN || value.len() > MAX_REFERRAL_CODE_LEN {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "referral code",
            detail: format!(
                "must be between {MIN_REFERRAL_CODE_LEN} and {MAX_REFERRAL_CODE_LEN} characters"
            ),
        });
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "referral code",
            detail: "must contain only ASCII letters, digits, '-' or '_'".to_string(),
        });
    }
    Ok(value.to_string())
}

/// Strictly parses a `waylode://` or legacy `gitpulse://` deep link offline.
pub fn parse_deep_link(raw: &str) -> Result<ParsedDeepLink, DeepLinkError> {
    if raw.len() > MAX_DEEP_LINK_BYTES {
        return Err(DeepLinkError::TooLong {
            len: raw.len(),
            max: MAX_DEEP_LINK_BYTES,
        });
    }
    if contains_forbidden_control(raw) {
        return Err(DeepLinkError::ControlCharacter);
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("%00")
        || lower.contains("%0a")
        || lower.contains("%0d")
        || lower.contains("%7f")
    {
        return Err(DeepLinkError::ControlCharacter);
    }

    let raw_before_query = raw.split(['?', '#']).next().unwrap_or(raw);
    if has_traversal_segment(raw_before_query) || lower.contains("%2e%2e") {
        return Err(DeepLinkError::PathTraversal(sanitize_uri_for_error(raw)));
    }

    let url = Url::parse(raw).map_err(|e| DeepLinkError::InvalidUrl(e.to_string()))?;
    let scheme = url.scheme().to_ascii_lowercase();
    let legacy_scheme = match scheme.as_str() {
        CANONICAL_SCHEME => false,
        LEGACY_SCHEME => true,
        other => return Err(DeepLinkError::UnsupportedScheme(other.to_string())),
    };

    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return Err(DeepLinkError::ForbiddenAuthority);
    }

    if has_traversal_segment(url.path()) {
        return Err(DeepLinkError::PathTraversal(sanitize_uri_for_error(raw)));
    }

    let route = url
        .host_str()
        .ok_or_else(|| DeepLinkError::UnknownRoute(String::new()))?
        .to_ascii_lowercase();

    let segments: Vec<String> = url
        .path_segments()
        .map(|iter| {
            iter.filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let target = match route.as_str() {
        "labs-grant" => {
            if !segments.is_empty() {
                return Err(DeepLinkError::UnknownRoute(format!(
                    "labs-grant/{}",
                    segments.join("/")
                )));
            }
            let mut token: Option<String> = None;
            for (k, v) in url.query_pairs() {
                if contains_forbidden_control(&k) || contains_forbidden_control(&v) {
                    return Err(DeepLinkError::ControlCharacter);
                }
                if k == "token" {
                    if token.is_some() {
                        return Err(DeepLinkError::InvalidIdentifier {
                            field: "grant token",
                            detail: "duplicate 'token' parameter".to_string(),
                        });
                    }
                    token = Some(v.into_owned());
                }
            }
            let raw_token = token.ok_or(DeepLinkError::MissingParameter("token"))?;
            let validated_token = validate_labs_grant_token(&raw_token)?;
            DeepLinkTarget::LabsGrant {
                token: validated_token,
            }
        }
        "referral" => {
            if !segments.is_empty() {
                return Err(DeepLinkError::UnknownRoute(format!(
                    "referral/{}",
                    segments.join("/")
                )));
            }
            let mut code: Option<String> = None;
            for (k, v) in url.query_pairs() {
                if contains_forbidden_control(&k) || contains_forbidden_control(&v) {
                    return Err(DeepLinkError::ControlCharacter);
                }
                if k == "code" {
                    if code.is_some() {
                        return Err(DeepLinkError::InvalidIdentifier {
                            field: "referral code",
                            detail: "duplicate 'code' parameter".to_string(),
                        });
                    }
                    code = Some(v.into_owned());
                }
            }
            let raw_code = code.ok_or(DeepLinkError::MissingParameter("code"))?;
            let validated_code = validate_referral_code(&raw_code)?;
            DeepLinkTarget::Referral {
                code: validated_code,
            }
        }
        other => return Err(DeepLinkError::UnknownRoute(other.to_string())),
    };

    Ok(ParsedDeepLink {
        scheme,
        legacy_scheme,
        target,
    })
}

/// Parses a deep link offline and returns its wire-safe summary.
pub fn inspect_deep_link(raw: &str) -> Result<DeepLinkRouteSummary, DeepLinkError> {
    Ok(parse_deep_link(raw)?.to_summary())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_labs_grant_and_referral_links_offline() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1aWQtMTIifQ.sig1234567890";
        let grant = inspect_deep_link(&format!("waylode://labs-grant?token={jwt}"))
            .expect("valid labs-grant");
        assert_eq!(grant.kind, "labs_grant");
        assert_eq!(grant.scheme, "waylode");
        assert!(!grant.legacy_scheme);
        assert_eq!(grant.grant_token.as_deref(), Some(jwt));
        assert!(!grant.trusted);
        assert!(grant.trust_required);

        let referral =
            inspect_deep_link("waylode://referral?code=WLD-7K9P-2M4X").expect("valid referral");
        assert_eq!(referral.kind, "referral");
        assert_eq!(referral.referral_code.as_deref(), Some("WLD-7K9P-2M4X"));
        assert!(!referral.trusted);
        assert!(referral.trust_required);
    }

    #[test]
    fn rejects_malformed_links_without_leaking_raw_token() {
        let secret_marker = "SECRET_JWT_PAYLOAD_999";
        let valid_jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1aWQtMTIifQ.sig1234567890";
        let oversized = format!(
            "waylode://labs-grant?token={}.{}.{}",
            "a".repeat(2000),
            "b".repeat(2000),
            "c".repeat(200)
        );
        for bad in [
            "https://waylode.vbcr.dev/labs".to_string(),
            "waylode://unknown/route".to_string(),
            "waylode://user@labs-grant?token=a.b.c".to_string(),
            "waylode://labs-grant:8080?token=a.b.c".to_string(),
            "waylode://labs-grant".to_string(),
            "waylode://labs-grant?token=".to_string(),
            format!("waylode://labs-grant/extra?token={valid_jwt}"),
            format!("waylode://labs-grant?token={valid_jwt}&token={valid_jwt}"),
            format!("waylode://labs-grant?token=part1.{secret_marker}"),
            format!("waylode://labs-grant?token=part1.{secret_marker}%20space.part3"),
            format!("waylode://labs-grant?token=part1.{secret_marker}%00.part3"),
            format!("waylode://labs-grant?token=part1.{secret_marker}%2e%2e.part3"),
            oversized,
            "waylode://referral".to_string(),
            "waylode://referral?code=short".to_string(),
            "waylode://referral?code=WLD-7K9P-2M4X&code=WLD-1111-2222".to_string(),
            "waylode://referral?code=BAD.CODE.123".to_string(),
        ] {
            let err = parse_deep_link(&bad)
                .expect_err(&format!("expected deep link to be rejected: {bad:?}"));
            let msg = err.to_string();
            assert!(
                !msg.contains(secret_marker),
                "error message must never leak raw grant token: {msg}"
            );
            assert!(
                !msg.contains(valid_jwt),
                "error message must never leak valid grant token: {msg}"
            );
        }
    }
}
