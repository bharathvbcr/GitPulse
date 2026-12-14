//! Closed-grammar deep-link and Universal Link parser shared across Waylode editions.
//!
//! Deep links arrive from untrusted external surfaces (browsers, chat apps,
//! terminal hyperlinks, OS URL handlers, and Apple Associated Domains). Every
//! URI is parsed against a closed grammar without external URL crate
//! dependencies so `waylode-protocol` remains mobile-safe.
//!
//! Security invariants:
//! - Accepts only `waylode://`, legacy `gitpulse://`, and HTTPS Universal Links
//!   rooted at `https://waylode.vbcr.dev/open/<route>`.
//! - Rejects control characters, bidirectional overrides, encoded control
//!   bytes, userinfo/port authority smuggling, and `..` path traversal.
//! - On HTTPS Universal Links, `labs-grant` tokens MUST arrive in the URL
//!   fragment (`#token=...`) rather than the query string so web server logs
//!   and referrer headers never capture signed JWTs.
//! - Error messages and `Debug` representations never echo raw grant tokens.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// Canonical custom deep-link scheme.
pub const CANONICAL_SCHEME: &str = "waylode";
/// Legacy custom scheme accepted read-only for backward compatibility.
pub const LEGACY_SCHEME: &str = "gitpulse";
/// Scheme used by Apple Universal Links / web fallback handoffs.
pub const UNIVERSAL_LINK_SCHEME: &str = "https";
/// Canonical host allowed for HTTPS Universal Links.
pub const UNIVERSAL_LINK_HOST: &str = "waylode.vbcr.dev";
/// Required path prefix for HTTPS Universal Links.
pub const UNIVERSAL_LINK_PATH_PREFIX: &str = "/open/";
/// Hard upper bound on a raw deep-link URI in bytes.
pub const MAX_DEEP_LINK_BYTES: usize = 4096;
/// Maximum identifier length for task/session/owner/repo/invite tokens.
const MAX_IDENTIFIER_LEN: usize = 128;
/// Maximum length for a signed Labs grant JWT.
const MAX_GRANT_TOKEN_BYTES: usize = 2048;
/// Minimum length for a Waylode referral code (matches `Portfolio-VBCR/src/lib/referral.js`).
const MIN_REFERRAL_CODE_LEN: usize = 6;
/// Maximum length for a Waylode referral code (matches `Portfolio-VBCR/src/lib/referral.js`).
const MAX_REFERRAL_CODE_LEN: usize = 32;

/// Strongly-typed deep-link route target.
#[derive(Clone, PartialEq, Eq)]
pub enum DeepLinkTarget {
    /// Open a local Git repository (and optionally a file/line/column within it).
    Repo {
        /// Absolute filesystem path to the repository.
        path: PathBuf,
        /// Optional repository-relative file path.
        file: Option<String>,
        /// Optional 1-based line number (requires `file`).
        line: Option<u32>,
        /// Optional 1-based column number (requires `line`).
        column: Option<u32>,
    },
    /// Focus a task by identifier.
    Task {
        /// Validated task identifier.
        id: String,
    },
    /// Focus a terminal or agent session by identifier.
    Session {
        /// Validated session identifier.
        id: String,
    },
    /// Open a pull request view.
    PullRequest {
        /// Repository owner slug.
        owner: String,
        /// Repository name slug.
        repo: String,
        /// Positive pull request number.
        number: u64,
    },
    /// Open mobile pairing flow for a pairing session ID.
    Pair {
        /// Validated pairing session identifier.
        sid: String,
    },
    /// Join a Team Space after explicit user confirmation.
    SpaceJoin {
        /// Space invite code.
        code: String,
        /// Lowercase 64-hex SHA-256 admin fingerprint.
        admin_fp: String,
    },
    /// Apply a signed Waylode Labs grant token after explicit user confirmation.
    LabsGrant {
        /// Compact 3-segment signed JWT (`header.payload.signature`).
        token: String,
    },
    /// Claim a Waylode referral code after explicit user confirmation.
    Referral {
        /// Validated opaque referral code (`^[A-Za-z0-9_-]{6,32}$`).
        code: String,
    },
}

impl fmt::Debug for DeepLinkTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Repo {
                path,
                file,
                line,
                column,
            } => f
                .debug_struct("Repo")
                .field("path", path)
                .field("file", file)
                .field("line", line)
                .field("column", column)
                .finish(),
            Self::Task { id } => f.debug_struct("Task").field("id", id).finish(),
            Self::Session { id } => f.debug_struct("Session").field("id", id).finish(),
            Self::PullRequest {
                owner,
                repo,
                number,
            } => f
                .debug_struct("PullRequest")
                .field("owner", owner)
                .field("repo", repo)
                .field("number", number)
                .finish(),
            Self::Pair { sid } => f.debug_struct("Pair").field("sid", sid).finish(),
            Self::SpaceJoin { code, admin_fp } => f
                .debug_struct("SpaceJoin")
                .field("code", code)
                .field("admin_fp", admin_fp)
                .finish(),
            Self::LabsGrant { .. } => f
                .debug_struct("LabsGrant")
                .field("token", &"<redacted>")
                .finish(),
            Self::Referral { code } => f.debug_struct("Referral").field("code", code).finish(),
        }
    }
}

/// Validated deep link prior to trust or edition authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDeepLink {
    /// Lowercased URI scheme (`"waylode"`, `"gitpulse"`, or `"https"`).
    pub scheme: String,
    /// True when the link arrived via the legacy `gitpulse://` scheme.
    pub legacy_scheme: bool,
    /// True when the link arrived via an HTTPS Universal Link.
    pub universal_link: bool,
    /// Parsed route target.
    pub target: DeepLinkTarget,
}

/// Failure modes for deep-link parsing, validation, and routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLinkError {
    /// Raw URI exceeded [`MAX_DEEP_LINK_BYTES`].
    TooLong {
        /// Actual byte length.
        len: usize,
        /// Configured byte limit.
        max: usize,
    },
    /// URI contained NUL, ASCII control characters, or bidi override code points.
    ControlCharacter,
    /// URI syntax or percent-encoding was malformed.
    InvalidUrl(String),
    /// Scheme is not `waylode`, `gitpulse`, or `https` (Universal Link).
    UnsupportedScheme(String),
    /// HTTPS Universal Link host or path prefix did not match `https://waylode.vbcr.dev/open/*`.
    UnsupportedUniversalLinkHost(String),
    /// URI authority contained userinfo (`@`) or a port (`:port`).
    ForbiddenAuthority,
    /// Route name or sub-path is not in the closed grammar allowlist.
    UnknownRoute(String),
    /// Required parameter was omitted.
    MissingParameter(&'static str),
    /// Grant token was supplied in an HTTPS query string instead of the URL fragment.
    SensitiveQueryToken,
    /// URI contained a `..` traversal segment.
    PathTraversal(String),
    /// Repository path was not an absolute filesystem path.
    NonAbsoluteRepoPath(String),
    /// Repository-relative file path was empty or absolute.
    InvalidRelativeFile(String),
    /// Line or column parameter was invalid or missing its prerequisite.
    InvalidPosition(String),
    /// Identifier or token failed grammar validation.
    InvalidIdentifier {
        /// Parameter name.
        field: &'static str,
        /// Safe validation reason (never echoes secrets).
        detail: String,
    },
    /// Repository has not been explicitly trusted by the user.
    UntrustedRepository {
        /// Repository path requiring trust.
        path: PathBuf,
        /// Trust-gate rejection reason.
        reason: String,
    },
    /// Route is disallowed by the current edition's security boundary (e.g. `labs-grant` in offline Primary).
    OfflineEditionBoundary {
        /// Route kind that was blocked.
        route: &'static str,
        /// Human-readable guidance.
        reason: String,
    },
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
            Self::UnsupportedUniversalLinkHost(detail) => {
                write!(f, "unsupported Universal Link target: {detail}")
            }
            Self::ForbiddenAuthority => {
                write!(f, "deep link must not contain userinfo or a port")
            }
            Self::UnknownRoute(route) => write!(f, "unknown deep-link route '{route}'"),
            Self::MissingParameter(name) => {
                write!(f, "missing required deep-link parameter '{name}'")
            }
            Self::SensitiveQueryToken => write!(
                f,
                "grant token must be passed in the URL fragment (#token=...), not the query string"
            ),
            Self::PathTraversal(raw) => {
                write!(f, "refusing path traversal in deep link: '{raw}'")
            }
            Self::NonAbsoluteRepoPath(raw) => {
                write!(f, "repository deep link requires an absolute path: '{raw}'")
            }
            Self::InvalidRelativeFile(raw) => {
                write!(
                    f,
                    "invalid repository-relative file path in deep link: '{raw}'"
                )
            }
            Self::InvalidPosition(detail) => write!(f, "invalid line/column position: {detail}"),
            Self::InvalidIdentifier { field, detail } => {
                write!(f, "invalid deep-link {field}: {detail}")
            }
            Self::UntrustedRepository { path, reason } => {
                write!(
                    f,
                    "repository '{}' requires explicit trust before opening via deep link: {reason}",
                    path.display()
                )
            }
            Self::OfflineEditionBoundary { route, reason } => {
                write!(f, "deep-link route '{route}' is unavailable: {reason}")
            }
        }
    }
}

impl std::error::Error for DeepLinkError {}

/// Wire-safe summary of a parsed and trust-checked deep link for IPC and UI consumers.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeepLinkRouteSummary {
    /// Route kind discriminator (`repo`, `task`, `session`, `pr`, `pair`, `space_join`, `labs_grant`, `referral`).
    pub kind: String,
    /// Lowercased URI scheme (`waylode`, `gitpulse`, or `https`).
    pub scheme: String,
    /// True when the link used the legacy `gitpulse://` scheme.
    pub legacy_scheme: bool,
    /// Repository path for `repo` links.
    pub repo_path: Option<String>,
    /// Repository-relative file path for `repo` links.
    pub file: Option<String>,
    /// 1-based line number for `repo` links.
    pub line: Option<u32>,
    /// 1-based column number for `repo` links.
    pub column: Option<u32>,
    /// Task identifier for `task` links.
    pub task_id: Option<String>,
    /// Session or pairing identifier for `session` / `pair` links.
    pub session_id: Option<String>,
    /// Repository owner for `pr` links.
    pub pr_owner: Option<String>,
    /// Repository name for `pr` links.
    pub pr_repo: Option<String>,
    /// Pull request number for `pr` links.
    pub pr_number: Option<u64>,
    /// Space invite code for `space_join` links.
    pub invite_code: Option<String>,
    /// Admin SHA-256 fingerprint for `space_join` links.
    pub admin_fp: Option<String>,
    /// Referral code for `referral` links.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referral_code: Option<String>,
    /// Signed grant token for `labs_grant` links (never logged; redacts in `Debug`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_token: Option<String>,
    /// True when no further confirmation/trust prompt is needed.
    pub trusted: bool,
    /// True when the desktop UI MUST present an explicit confirmation prompt before acting.
    pub trust_required: bool,
    /// Human-readable reason explaining why confirmation/trust is required.
    pub trust_reason: Option<String>,
}

impl fmt::Debug for DeepLinkRouteSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepLinkRouteSummary")
            .field("kind", &self.kind)
            .field("scheme", &self.scheme)
            .field("legacy_scheme", &self.legacy_scheme)
            .field("repo_path", &self.repo_path)
            .field("file", &self.file)
            .field("line", &self.line)
            .field("column", &self.column)
            .field("task_id", &self.task_id)
            .field("session_id", &self.session_id)
            .field("pr_owner", &self.pr_owner)
            .field("pr_repo", &self.pr_repo)
            .field("pr_number", &self.pr_number)
            .field("invite_code", &self.invite_code)
            .field("admin_fp", &self.admin_fp)
            .field("referral_code", &self.referral_code)
            .field(
                "grant_token",
                &self.grant_token.as_ref().map(|_| "<redacted>"),
            )
            .field("trusted", &self.trusted)
            .field("trust_required", &self.trust_required)
            .field("trust_reason", &self.trust_reason)
            .finish()
    }
}

impl ParsedDeepLink {
    /// Converts this parsed deep link into a wire-safe summary given its trust status.
    pub fn to_summary(
        &self,
        trusted: bool,
        trust_required: bool,
        trust_reason: Option<String>,
    ) -> DeepLinkRouteSummary {
        let mut base = DeepLinkRouteSummary {
            kind: String::new(),
            scheme: self.scheme.clone(),
            legacy_scheme: self.legacy_scheme,
            repo_path: None,
            file: None,
            line: None,
            column: None,
            task_id: None,
            session_id: None,
            pr_owner: None,
            pr_repo: None,
            pr_number: None,
            invite_code: None,
            admin_fp: None,
            referral_code: None,
            grant_token: None,
            trusted: true,
            trust_required: false,
            trust_reason: None,
        };
        match &self.target {
            DeepLinkTarget::Repo {
                path,
                file,
                line,
                column,
            } => {
                base.kind = "repo".to_string();
                base.repo_path = Some(path.to_string_lossy().into_owned());
                base.file = file.clone();
                base.line = *line;
                base.column = *column;
                base.trusted = trusted;
                base.trust_required = trust_required;
                base.trust_reason = trust_reason;
            }
            DeepLinkTarget::Task { id } => {
                base.kind = "task".to_string();
                base.task_id = Some(id.clone());
            }
            DeepLinkTarget::Session { id } => {
                base.kind = "session".to_string();
                base.session_id = Some(id.clone());
            }
            DeepLinkTarget::PullRequest {
                owner,
                repo,
                number,
            } => {
                base.kind = "pr".to_string();
                base.pr_owner = Some(owner.clone());
                base.pr_repo = Some(repo.clone());
                base.pr_number = Some(*number);
            }
            DeepLinkTarget::Pair { sid } => {
                base.kind = "pair".to_string();
                base.session_id = Some(sid.clone());
            }
            DeepLinkTarget::SpaceJoin { code, admin_fp } => {
                base.kind = "space_join".to_string();
                base.invite_code = Some(code.clone());
                base.admin_fp = Some(admin_fp.clone());
                base.trusted = false;
                base.trust_required = true;
                base.trust_reason = Some(
                    "Explicit user confirmation is required before joining a Team Space."
                        .to_string(),
                );
            }
            DeepLinkTarget::LabsGrant { token } => {
                base.kind = "labs_grant".to_string();
                base.grant_token = Some(token.clone());
                base.trusted = false;
                base.trust_required = true;
                base.trust_reason = Some(
                    "Explicit user confirmation is required before applying a Waylode Labs grant token."
                        .to_string(),
                );
            }
            DeepLinkTarget::Referral { code } => {
                base.kind = "referral".to_string();
                base.referral_code = Some(code.clone());
                base.trusted = false;
                base.trust_required = true;
                base.trust_reason = Some(
                    "Explicit user confirmation is required before claiming a Waylode referral code."
                        .to_string(),
                );
            }
        }
        base
    }
}

/// Returns true when `raw` begins with a supported custom deep-link scheme
/// (`waylode://`, `gitpulse://`) or a Waylode Universal Link
/// (`https://waylode.vbcr.dev/open/...`), matched ASCII case-insensitively on
/// scheme and host.
pub fn is_supported_deep_link_uri(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() >= 10 && trimmed[..10].eq_ignore_ascii_case("waylode://") {
        return true;
    }
    if trimmed.len() >= 11 && trimmed[..11].eq_ignore_ascii_case("gitpulse://") {
        return true;
    }
    if let Some(after_https) = strip_prefix_ignore_ascii_case(trimmed, "https://") {
        if let Some(after_host) = strip_prefix_ignore_ascii_case(after_https, UNIVERSAL_LINK_HOST) {
            if after_host.len() >= UNIVERSAL_LINK_PATH_PREFIX.len()
                && after_host[..UNIVERSAL_LINK_PATH_PREFIX.len()]
                    .eq_ignore_ascii_case(UNIVERSAL_LINK_PATH_PREFIX)
            {
                return true;
            }
        }
    }
    false
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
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

fn is_absolute_path_text(raw: &str) -> bool {
    if raw.starts_with('/') {
        return true;
    }
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str, plus_as_space: bool) -> Result<String, DeepLinkError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(DeepLinkError::InvalidUrl(
                        "truncated percent-encoding".to_string(),
                    ));
                }
                let hi = hex_val(bytes[i + 1]).ok_or_else(|| {
                    DeepLinkError::InvalidUrl("invalid percent-encoding hex digit".to_string())
                })?;
                let lo = hex_val(bytes[i + 2]).ok_or_else(|| {
                    DeepLinkError::InvalidUrl("invalid percent-encoding hex digit".to_string())
                })?;
                let decoded = (hi << 4) | lo;
                if decoded <= 0x1f || decoded == 0x7f {
                    return Err(DeepLinkError::ControlCharacter);
                }
                out.push(decoded);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out)
        .map_err(|_| DeepLinkError::InvalidUrl("non-UTF-8 percent-encoded sequence".to_string()))
}

fn parse_kv_pairs(raw: &str) -> Result<Vec<(String, String)>, DeepLinkError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    for part in raw.split('&') {
        if part.is_empty() {
            continue;
        }
        let (k_raw, v_raw) = match part.split_once('=') {
            Some((k, v)) => (k, v),
            None => (part, ""),
        };
        let k = percent_decode(k_raw, true)?;
        let v = percent_decode(v_raw, true)?;
        if contains_forbidden_control(&k) || contains_forbidden_control(&v) {
            return Err(DeepLinkError::ControlCharacter);
        }
        pairs.push((k, v));
    }
    Ok(pairs)
}

/// Strips query and fragment so sensitive tokens are never echoed in error strings.
fn redact_for_error(raw: &str) -> String {
    raw.split(['?', '#']).next().unwrap_or(raw).to_string()
}

fn validate_repo_path(raw: &str) -> Result<PathBuf, DeepLinkError> {
    if raw.is_empty() {
        return Err(DeepLinkError::MissingParameter("path"));
    }
    if contains_forbidden_control(raw) {
        return Err(DeepLinkError::ControlCharacter);
    }
    if has_traversal_segment(raw) {
        return Err(DeepLinkError::PathTraversal(raw.to_string()));
    }
    if !is_absolute_path_text(raw) {
        return Err(DeepLinkError::NonAbsoluteRepoPath(raw.to_string()));
    }
    Ok(PathBuf::from(raw))
}

fn validate_relative_file(raw: &str) -> Result<String, DeepLinkError> {
    if raw.is_empty() {
        return Err(DeepLinkError::InvalidRelativeFile(raw.to_string()));
    }
    if contains_forbidden_control(raw) {
        return Err(DeepLinkError::ControlCharacter);
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || is_absolute_path_text(&normalized) {
        return Err(DeepLinkError::InvalidRelativeFile(raw.to_string()));
    }
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(DeepLinkError::PathTraversal(raw.to_string()));
        }
    }
    Ok(normalized)
}

fn validate_identifier(
    value: &str,
    field: &'static str,
    allow_colon: bool,
) -> Result<String, DeepLinkError> {
    if value.is_empty() {
        return Err(DeepLinkError::InvalidIdentifier {
            field,
            detail: "must not be empty".to_string(),
        });
    }
    if value.len() > MAX_IDENTIFIER_LEN {
        return Err(DeepLinkError::InvalidIdentifier {
            field,
            detail: format!("exceeds {MAX_IDENTIFIER_LEN} characters"),
        });
    }
    if contains_forbidden_control(value) {
        return Err(DeepLinkError::ControlCharacter);
    }
    if value == "." || value == ".." || value.contains("..") {
        return Err(DeepLinkError::PathTraversal(value.to_string()));
    }
    if !value.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') || (allow_colon && c == ':')
    }) {
        return Err(DeepLinkError::InvalidIdentifier {
            field,
            detail: "contains disallowed characters".to_string(),
        });
    }
    Ok(value.to_string())
}

fn validate_invite_code(value: &str) -> Result<String, DeepLinkError> {
    const MIN_INVITE_CODE_LEN: usize = 4;
    if value.len() < MIN_INVITE_CODE_LEN {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "invite code",
            detail: format!("must be at least {MIN_INVITE_CODE_LEN} characters"),
        });
    }
    if value.len() > MAX_IDENTIFIER_LEN {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "invite code",
            detail: format!("exceeds {MAX_IDENTIFIER_LEN} characters"),
        });
    }
    if contains_forbidden_control(value) {
        return Err(DeepLinkError::ControlCharacter);
    }
    if value.contains("..") {
        return Err(DeepLinkError::PathTraversal(value.to_string()));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "invite code",
            detail: "must contain only ASCII letters, digits, '-' or '_'".to_string(),
        });
    }
    Ok(value.to_string())
}

fn validate_referral_code(value: &str) -> Result<String, DeepLinkError> {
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
    if value.contains("..") {
        return Err(DeepLinkError::PathTraversal(value.to_string()));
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

/// Validates a compact 3-segment signed JWT (`header.payload.signature`).
/// Never echoes the raw token in any error detail.
fn validate_grant_token(value: &str) -> Result<String, DeepLinkError> {
    if value.is_empty() {
        return Err(DeepLinkError::MissingParameter("token"));
    }
    if value.len() > MAX_GRANT_TOKEN_BYTES {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "grant token",
            detail: format!("exceeds {MAX_GRANT_TOKEN_BYTES} bytes"),
        });
    }
    if contains_forbidden_control(value) {
        return Err(DeepLinkError::ControlCharacter);
    }
    let mut parts = value.split('.');
    let header = parts.next().unwrap_or("");
    let payload = parts.next().unwrap_or("");
    let signature = parts.next().unwrap_or("");
    if parts.next().is_some() || header.is_empty() || payload.is_empty() || signature.is_empty() {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "grant token",
            detail: "must be a 3-segment compact JWT".to_string(),
        });
    }
    let is_base64url = |seg: &str| {
        seg.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    if !is_base64url(header) || !is_base64url(payload) || !is_base64url(signature) {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "grant token",
            detail: "contains disallowed JWT characters".to_string(),
        });
    }
    Ok(value.to_string())
}

fn validate_admin_fingerprint(value: &str) -> Result<String, DeepLinkError> {
    if contains_forbidden_control(value) {
        return Err(DeepLinkError::ControlCharacter);
    }
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "admin_fp",
            detail: "must be a 64-character hex SHA-256 fingerprint".to_string(),
        });
    }
    Ok(value.to_ascii_lowercase())
}

fn parse_positive_u32(raw: &str, label: &str) -> Result<u32, DeepLinkError> {
    let val = raw.parse::<u32>().map_err(|_| {
        DeepLinkError::InvalidPosition(format!("{label} must be a positive integer"))
    })?;
    if val == 0 {
        return Err(DeepLinkError::InvalidPosition(format!(
            "{label} numbers start at 1"
        )));
    }
    Ok(val)
}

/// Strictly parses a `waylode://`, legacy `gitpulse://`, or
/// `https://waylode.vbcr.dev/open/*` Universal Link against the closed grammar.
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

    // Reject raw traversal tokens in scheme/authority/path before normalization.
    let raw_before_query = raw.split(['?', '#']).next().unwrap_or(raw);
    if has_traversal_segment(raw_before_query) || lower.contains("%2e%2e") {
        return Err(DeepLinkError::PathTraversal(redact_for_error(raw)));
    }

    let (scheme_raw, after_colon) = raw
        .split_once(':')
        .ok_or_else(|| DeepLinkError::InvalidUrl("missing URI scheme".to_string()))?;
    if scheme_raw.is_empty()
        || !scheme_raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Err(DeepLinkError::InvalidUrl("invalid URI scheme".to_string()));
    }
    let scheme = scheme_raw.to_ascii_lowercase();
    let (legacy_scheme, universal_link) = match scheme.as_str() {
        CANONICAL_SCHEME => (false, false),
        LEGACY_SCHEME => (true, false),
        UNIVERSAL_LINK_SCHEME => (false, true),
        other => return Err(DeepLinkError::UnsupportedScheme(other.to_string())),
    };

    let after_slashes = after_colon
        .strip_prefix("//")
        .ok_or_else(|| DeepLinkError::InvalidUrl("expected '//' after scheme".to_string()))?;

    // Split into authority+path, query, and fragment.
    let (before_fragment, fragment_raw) = match after_slashes.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (after_slashes, None),
    };
    let (authority_and_path, query_raw) = match before_fragment.split_once('?') {
        Some((before, query)) => (before, Some(query)),
        None => (before_fragment, None),
    };
    let (authority, path_raw) = match authority_and_path.split_once('/') {
        Some((auth, rest)) => (auth, format!("/{rest}")),
        None => (authority_and_path, String::new()),
    };

    if authority.is_empty() {
        return Err(DeepLinkError::UnknownRoute(String::new()));
    }
    if authority.contains('@') || authority.contains(':') {
        return Err(DeepLinkError::ForbiddenAuthority);
    }
    let host = authority.to_ascii_lowercase();

    if has_traversal_segment(&path_raw) {
        return Err(DeepLinkError::PathTraversal(redact_for_error(raw)));
    }

    let mut path_segments: Vec<String> = Vec::new();
    for seg in path_raw.split('/') {
        if seg.is_empty() {
            continue;
        }
        let decoded = percent_decode(seg, false)?;
        if contains_forbidden_control(&decoded) {
            return Err(DeepLinkError::ControlCharacter);
        }
        if decoded == "." || decoded == ".." {
            return Err(DeepLinkError::PathTraversal(redact_for_error(raw)));
        }
        path_segments.push(decoded);
    }

    let (route, segments) = if universal_link {
        if host != UNIVERSAL_LINK_HOST {
            return Err(DeepLinkError::UnsupportedUniversalLinkHost(host));
        }
        if path_segments.first().map(String::as_str) != Some("open") || path_segments.len() < 2 {
            return Err(DeepLinkError::UnsupportedUniversalLinkHost(
                "expected https://waylode.vbcr.dev/open/<route>".to_string(),
            ));
        }
        let route_name = path_segments[1].to_ascii_lowercase();
        let rest = path_segments[2..].to_vec();
        (route_name, rest)
    } else {
        (host, path_segments)
    };

    let query_pairs = match query_raw {
        Some(q) => parse_kv_pairs(q)?,
        None => Vec::new(),
    };
    let fragment_pairs = match fragment_raw {
        Some(frag) => parse_kv_pairs(frag)?,
        None => Vec::new(),
    };

    let target = match route.as_str() {
        "repo" => {
            if !segments.is_empty() {
                return Err(DeepLinkError::UnknownRoute(format!(
                    "repo/{}",
                    segments.join("/")
                )));
            }
            let mut repo_path: Option<String> = None;
            let mut file: Option<String> = None;
            let mut line: Option<u32> = None;
            let mut column: Option<u32> = None;
            for (k, v) in query_pairs {
                match k.as_str() {
                    "path" => repo_path = Some(v),
                    "file" => file = Some(validate_relative_file(&v)?),
                    "line" => line = Some(parse_positive_u32(&v, "line")?),
                    "col" | "column" => column = Some(parse_positive_u32(&v, "column")?),
                    _ => {}
                }
            }
            if column.is_some() && line.is_none() {
                return Err(DeepLinkError::InvalidPosition(
                    "column requires a line".to_string(),
                ));
            }
            if line.is_some() && file.is_none() {
                return Err(DeepLinkError::InvalidPosition(
                    "line requires a file".to_string(),
                ));
            }
            let raw_path = repo_path.ok_or(DeepLinkError::MissingParameter("path"))?;
            let path = validate_repo_path(&raw_path)?;
            DeepLinkTarget::Repo {
                path,
                file,
                line,
                column,
            }
        }
        "task" => {
            if segments.len() != 1 {
                return Err(DeepLinkError::InvalidIdentifier {
                    field: "task id",
                    detail: "expected waylode://task/<id>".to_string(),
                });
            }
            let id = validate_identifier(&segments[0], "task id", false)?;
            DeepLinkTarget::Task { id }
        }
        "session" => {
            if segments.len() != 1 {
                return Err(DeepLinkError::InvalidIdentifier {
                    field: "session id",
                    detail: "expected waylode://session/<id>".to_string(),
                });
            }
            let id = validate_identifier(&segments[0], "session id", true)?;
            DeepLinkTarget::Session { id }
        }
        "pr" => {
            if segments.len() != 3 {
                return Err(DeepLinkError::InvalidIdentifier {
                    field: "pull request",
                    detail: "expected waylode://pr/<owner>/<repo>/<num>".to_string(),
                });
            }
            let owner = validate_identifier(&segments[0], "pr owner", false)?;
            let repo = validate_identifier(&segments[1], "pr repo", false)?;
            if !segments[2].bytes().all(|b| b.is_ascii_digit()) {
                return Err(DeepLinkError::InvalidIdentifier {
                    field: "pr number",
                    detail: "must be a positive integer".to_string(),
                });
            }
            let number =
                segments[2]
                    .parse::<u64>()
                    .map_err(|_| DeepLinkError::InvalidIdentifier {
                        field: "pr number",
                        detail: "must be a positive integer".to_string(),
                    })?;
            if number == 0 {
                return Err(DeepLinkError::InvalidIdentifier {
                    field: "pr number",
                    detail: "must be >= 1".to_string(),
                });
            }
            DeepLinkTarget::PullRequest {
                owner,
                repo,
                number,
            }
        }
        "pair" => {
            if !segments.is_empty() {
                return Err(DeepLinkError::UnknownRoute(format!(
                    "pair/{}",
                    segments.join("/")
                )));
            }
            let mut sid: Option<String> = None;
            for (k, v) in query_pairs {
                if k == "sid" {
                    sid = Some(v);
                }
            }
            let raw_sid = sid.ok_or(DeepLinkError::MissingParameter("sid"))?;
            let validated = validate_identifier(&raw_sid, "sid", false)?;
            DeepLinkTarget::Pair { sid: validated }
        }
        "space" => {
            if segments.len() != 1 || segments[0] != "join" {
                return Err(DeepLinkError::UnknownRoute(format!(
                    "space/{}",
                    segments.join("/")
                )));
            }
            let mut code: Option<String> = None;
            let mut admin_fp: Option<String> = None;
            for (k, v) in query_pairs {
                match k.as_str() {
                    "code" => {
                        if code.is_some() {
                            return Err(DeepLinkError::InvalidIdentifier {
                                field: "invite code",
                                detail: "duplicate 'code' parameter".to_string(),
                            });
                        }
                        code = Some(v);
                    }
                    "admin_fp" => {
                        if admin_fp.is_some() {
                            return Err(DeepLinkError::InvalidIdentifier {
                                field: "admin_fp",
                                detail: "duplicate 'admin_fp' parameter".to_string(),
                            });
                        }
                        admin_fp = Some(v);
                    }
                    _ => {}
                }
            }
            let raw_code = code.ok_or(DeepLinkError::MissingParameter("code"))?;
            let raw_fp = admin_fp.ok_or(DeepLinkError::MissingParameter("admin_fp"))?;
            let validated_code = validate_invite_code(&raw_code)?;
            let validated_fp = validate_admin_fingerprint(&raw_fp)?;
            DeepLinkTarget::SpaceJoin {
                code: validated_code,
                admin_fp: validated_fp,
            }
        }
        "labs-grant" => {
            if !segments.is_empty() {
                return Err(DeepLinkError::UnknownRoute(format!(
                    "labs-grant/{}",
                    segments.join("/")
                )));
            }
            // On HTTPS Universal Links, grant tokens MUST NOT travel in query strings.
            if universal_link && query_pairs.iter().any(|(k, _)| k == "token") {
                return Err(DeepLinkError::SensitiveQueryToken);
            }
            let mut token: Option<String> = None;
            for (k, v) in fragment_pairs {
                if k == "token" {
                    if token.is_some() {
                        return Err(DeepLinkError::InvalidIdentifier {
                            field: "grant token",
                            detail: "duplicate 'token' parameter".to_string(),
                        });
                    }
                    token = Some(v);
                }
            }
            if !universal_link {
                for (k, v) in query_pairs {
                    if k == "token" {
                        if token.is_some() {
                            return Err(DeepLinkError::InvalidIdentifier {
                                field: "grant token",
                                detail: "duplicate 'token' parameter".to_string(),
                            });
                        }
                        token = Some(v);
                    }
                }
            }
            let raw_token = token.ok_or(DeepLinkError::MissingParameter("token"))?;
            let validated = validate_grant_token(&raw_token)?;
            DeepLinkTarget::LabsGrant { token: validated }
        }
        "referral" => {
            if !segments.is_empty() {
                return Err(DeepLinkError::UnknownRoute(format!(
                    "referral/{}",
                    segments.join("/")
                )));
            }
            let mut code: Option<String> = None;
            for (k, v) in query_pairs.into_iter().chain(fragment_pairs) {
                if k == "code" {
                    if code.is_some() {
                        return Err(DeepLinkError::InvalidIdentifier {
                            field: "referral code",
                            detail: "duplicate 'code' parameter".to_string(),
                        });
                    }
                    code = Some(v);
                }
            }
            let raw_code = code.ok_or(DeepLinkError::MissingParameter("code"))?;
            let validated = validate_referral_code(&raw_code)?;
            DeepLinkTarget::Referral { code: validated }
        }
        other => return Err(DeepLinkError::UnknownRoute(other.to_string())),
    };

    Ok(ParsedDeepLink {
        scheme,
        legacy_scheme,
        universal_link,
        target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_JWT: &str =
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1aWQtMTIiLCJzY29wZXMiOlsibWFudmk6YmVkcm9jayJdfQ.sig1234567890";

    #[test]
    fn parses_canonical_and_legacy_repo_task_session_pr_pair_and_space_links() {
        let repo = parse_deep_link(
            "waylode://repo?path=%2FUsers%2Fdev%2Fproject&file=src%2Fmain.rs&line=42&col=7",
        )
        .expect("repo link");
        assert!(!repo.legacy_scheme);
        assert!(!repo.universal_link);
        assert_eq!(
            repo.target,
            DeepLinkTarget::Repo {
                path: PathBuf::from("/Users/dev/project"),
                file: Some("src/main.rs".to_string()),
                line: Some(42),
                column: Some(7),
            }
        );

        let legacy = parse_deep_link("gitpulse://task/TASK-42_alpha").expect("legacy task");
        assert!(legacy.legacy_scheme);
        assert!(!legacy.universal_link);
        assert_eq!(legacy.scheme, "gitpulse");
        assert_eq!(
            legacy.target,
            DeepLinkTarget::Task {
                id: "TASK-42_alpha".to_string()
            }
        );

        let session = parse_deep_link("waylode://session/pty:abc-123").expect("session");
        assert_eq!(
            session.target,
            DeepLinkTarget::Session {
                id: "pty:abc-123".to_string()
            }
        );

        let pr = parse_deep_link("waylode://pr/bharathvbcr/GitPulse/18").expect("pr");
        assert_eq!(
            pr.target,
            DeepLinkTarget::PullRequest {
                owner: "bharathvbcr".to_string(),
                repo: "GitPulse".to_string(),
                number: 18,
            }
        );

        let pair = parse_deep_link("waylode://pair?sid=ps_0123456789abcdef").expect("pair");
        assert_eq!(
            pair.target,
            DeepLinkTarget::Pair {
                sid: "ps_0123456789abcdef".to_string(),
            }
        );

        let fp_upper = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
        let space = parse_deep_link(&format!(
            "waylode://space/join?code=inv_Ab12-Cd34&admin_fp={fp_upper}"
        ))
        .expect("space join");
        assert_eq!(
            space.target,
            DeepLinkTarget::SpaceJoin {
                code: "inv_Ab12-Cd34".to_string(),
                admin_fp: fp_upper.to_ascii_lowercase(),
            }
        );
    }

    #[test]
    fn parses_referral_custom_scheme_and_universal_links() {
        let custom = parse_deep_link("waylode://referral?code=WLD-7K9P-2M4X").expect("custom");
        assert_eq!(custom.scheme, "waylode");
        assert!(!custom.universal_link);
        assert_eq!(
            custom.target,
            DeepLinkTarget::Referral {
                code: "WLD-7K9P-2M4X".to_string()
            }
        );
        let summary = custom.to_summary(true, false, None);
        assert_eq!(summary.kind, "referral");
        assert_eq!(summary.referral_code.as_deref(), Some("WLD-7K9P-2M4X"));
        assert!(!summary.trusted);
        assert!(summary.trust_required);

        let universal =
            parse_deep_link("https://waylode.vbcr.dev/open/referral?code=WLD-7K9P-2M4X")
                .expect("universal referral");
        assert_eq!(universal.scheme, "https");
        assert!(universal.universal_link);
        assert!(!universal.legacy_scheme);
        assert_eq!(
            universal.target,
            DeepLinkTarget::Referral {
                code: "WLD-7K9P-2M4X".to_string()
            }
        );
    }

    #[test]
    fn parses_labs_grant_fragment_universal_link_and_custom_scheme() {
        let universal = parse_deep_link(&format!(
            "https://waylode.vbcr.dev/open/labs-grant#token={SAMPLE_JWT}"
        ))
        .expect("universal labs-grant");
        assert_eq!(universal.scheme, "https");
        assert!(universal.universal_link);
        assert_eq!(
            universal.target,
            DeepLinkTarget::LabsGrant {
                token: SAMPLE_JWT.to_string()
            }
        );
        let summary = universal.to_summary(true, false, None);
        assert_eq!(summary.kind, "labs_grant");
        assert_eq!(summary.grant_token.as_deref(), Some(SAMPLE_JWT));
        assert!(!summary.trusted);
        assert!(summary.trust_required);
        // Debug output must redact the grant token.
        let debug_str = format!("{summary:?} {:?}", universal.target);
        assert!(!debug_str.contains(SAMPLE_JWT));
        assert!(debug_str.contains("<redacted>"));

        let custom_query = parse_deep_link(&format!("waylode://labs-grant?token={SAMPLE_JWT}"))
            .expect("custom query labs-grant");
        assert_eq!(
            custom_query.target,
            DeepLinkTarget::LabsGrant {
                token: SAMPLE_JWT.to_string()
            }
        );

        let custom_frag = parse_deep_link(&format!("waylode://labs-grant#token={SAMPLE_JWT}"))
            .expect("custom fragment labs-grant");
        assert_eq!(
            custom_frag.target,
            DeepLinkTarget::LabsGrant {
                token: SAMPLE_JWT.to_string()
            }
        );
    }

    #[test]
    fn rejects_https_query_grant_token_and_never_leaks_secret_in_errors() {
        let query_uri = format!("https://waylode.vbcr.dev/open/labs-grant?token={SAMPLE_JWT}");
        let err = parse_deep_link(&query_uri).expect_err("query token on https must be rejected");
        assert_eq!(err, DeepLinkError::SensitiveQueryToken);
        assert!(!err.to_string().contains(SAMPLE_JWT));

        let bad_jwt = "super_secret_raw_token_value_12345";
        let bad_uri = format!("https://waylode.vbcr.dev/open/labs-grant#token={bad_jwt}");
        let err = parse_deep_link(&bad_uri).expect_err("malformed jwt must be rejected");
        assert!(!err.to_string().contains(bad_jwt));
        assert!(!format!("{err:?}").contains(bad_jwt));
    }

    #[test]
    fn rejects_traversal_control_chars_bad_schemes_and_authority_smuggling() {
        for bad in [
            "https://repo?path=/tmp/x",
            "https://evil.example/open/referral?code=WLD-7K9P-2M4X",
            "https://waylode.vbcr.dev/referral?code=WLD-7K9P-2M4X",
            "https://user@waylode.vbcr.dev/open/referral?code=WLD-7K9P-2M4X",
            "https://waylode.vbcr.dev:443/open/referral?code=WLD-7K9P-2M4X",
            "http://waylode.vbcr.dev/open/referral?code=WLD-7K9P-2M4X",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "waylode://user@repo?path=/tmp/x",
            "waylode://repo:8080?path=/tmp/x",
            "waylode://repo?path=/tmp/../etc",
            "waylode://repo?path=%2Ftmp%2F..%2Fetc",
            "waylode://repo?path=/tmp/a&file=../secret",
            "waylode://repo?path=/tmp/a&file=/etc/passwd",
            "waylode://repo?path=relative/repo",
            "waylode://repo?path=/tmp/a%00b",
            "waylode://repo?path=/tmp/a\n",
            "waylode://task/../../etc",
            "waylode://task/a/b",
            "waylode://session/",
            "waylode://pr/owner/repo/0",
            "waylode://pr/owner/repo/abc",
            "waylode://unknown/foo",
            "waylode://repo?path=/tmp/a&line=0&file=a.rs",
            "waylode://repo?path=/tmp/a&col=3&file=a.rs",
            "waylode://repo?path=/tmp/a&line=10",
            "waylode://pair",
            "waylode://pair/extra?sid=ps_123",
            "waylode://pair?sid=../bad",
            "waylode://pair?sid=ps%00bad",
            "waylode://referral",
            "waylode://referral?code=short",
            "waylode://referral?code=bad!code",
            "waylode://referral?code=WLD-1111&code=WLD-2222",
            "waylode://labs-grant",
            "waylode://labs-grant/extra#token=a.b.c",
            "waylode://labs-grant#token=not-a-jwt",
            "waylode://labs-grant#token=a.b",
            "waylode://labs-grant#token=a.b.c.d",
        ] {
            assert!(
                parse_deep_link(bad).is_err(),
                "expected deep link to be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn recognizes_supported_deep_link_uris() {
        assert!(is_supported_deep_link_uri(
            "waylode://referral?code=WLD-7K9P-2M4X"
        ));
        assert!(is_supported_deep_link_uri("GITPULSE://task/TASK-1"));
        assert!(is_supported_deep_link_uri(
            "https://waylode.vbcr.dev/open/referral?code=WLD-7K9P-2M4X"
        ));
        assert!(is_supported_deep_link_uri(
            "HTTPS://WAYLODE.VBCR.DEV/open/labs-grant#token=a.b.c"
        ));
        assert!(!is_supported_deep_link_uri("https://waylode.vbcr.dev/labs"));
        assert!(!is_supported_deep_link_uri(
            "https://evil.example/open/referral"
        ));
        assert!(!is_supported_deep_link_uri("/Users/dev/repo"));
    }
}
