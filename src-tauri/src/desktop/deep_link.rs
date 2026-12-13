//! Trust-gated `waylode://` (and legacy `gitpulse://`) deep-link parser and router.
//!
//! Deep links arrive from untrusted external surfaces (browsers, chat apps,
//! terminal hyperlinks, OS URL handlers). Every link is parsed against a
//! closed grammar, stripped of control characters and path traversal segments,
//! and any link targeting a repository path MUST clear Waylode's explicit
//! repository trust gate ([`crate::repository_trust::require`]) before the
//! workspace opens it.
//!
//! `waylode://referral?code=<opaque>` links never open a local repository or
//! perform network egress on their own; they surface an explicit opt-in
//! confirmation prompt to the user.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use url::Url;

/// Canonical deep-link scheme.
pub const CANONICAL_SCHEME: &str = "waylode";
/// Legacy scheme accepted read-only for backward compatibility.
pub const LEGACY_SCHEME: &str = "gitpulse";
/// Hard upper bound on a raw deep-link URI.
pub const MAX_DEEP_LINK_BYTES: usize = 4096;
/// Maximum identifier length for task/session/owner/repo tokens.
const MAX_IDENTIFIER_LEN: usize = 128;
/// Minimum length for an opaque referral code.
pub const MIN_REFERRAL_CODE_LEN: usize = 4;
/// Maximum length for an opaque referral code.
pub const MAX_REFERRAL_CODE_LEN: usize = 64;

/// Strongly-typed deep-link route target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLinkTarget {
    Repo {
        path: PathBuf,
        file: Option<String>,
        line: Option<u32>,
        column: Option<u32>,
    },
    Task {
        id: String,
    },
    Session {
        id: String,
    },
    PullRequest {
        owner: String,
        repo: String,
        number: u64,
    },
    Pair {
        sid: String,
    },
    SpaceJoin {
        code: String,
        admin_fp: String,
    },
    Referral {
        code: String,
    },
}

/// Validated deep link prior to trust authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDeepLink {
    pub scheme: String,
    pub legacy_scheme: bool,
    pub target: DeepLinkTarget,
}

/// Failure modes for deep-link parsing and routing.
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
    NonAbsoluteRepoPath(String),
    InvalidRelativeFile(String),
    InvalidPosition(String),
    InvalidIdentifier { field: &'static str, detail: String },
    UntrustedRepository { path: PathBuf, reason: String },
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
        }
    }
}

impl std::error::Error for DeepLinkError {}

/// Wire-safe summary of a parsed & trust-checked deep link for IPC / UI consumers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeepLinkRouteSummary {
    pub kind: String,
    pub scheme: String,
    pub legacy_scheme: bool,
    pub repo_path: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub pr_owner: Option<String>,
    pub pr_repo: Option<String>,
    pub pr_number: Option<u64>,
    pub invite_code: Option<String>,
    pub admin_fp: Option<String>,
    pub referral_code: Option<String>,
    pub trusted: bool,
    pub trust_required: bool,
    pub trust_reason: Option<String>,
}

impl ParsedDeepLink {
    /// Converts this parsed deep link into a wire-safe summary given its trust status.
    pub fn to_summary(
        &self,
        trusted: bool,
        trust_required: bool,
        trust_reason: Option<String>,
    ) -> DeepLinkRouteSummary {
        match &self.target {
            DeepLinkTarget::Repo {
                path,
                file,
                line,
                column,
            } => DeepLinkRouteSummary {
                kind: "repo".to_string(),
                scheme: self.scheme.clone(),
                legacy_scheme: self.legacy_scheme,
                repo_path: Some(path.to_string_lossy().into_owned()),
                file: file.clone(),
                line: *line,
                column: *column,
                task_id: None,
                session_id: None,
                pr_owner: None,
                pr_repo: None,
                pr_number: None,
                invite_code: None,
                admin_fp: None,
                referral_code: None,
                trusted,
                trust_required,
                trust_reason,
            },
            DeepLinkTarget::Task { id } => DeepLinkRouteSummary {
                kind: "task".to_string(),
                scheme: self.scheme.clone(),
                legacy_scheme: self.legacy_scheme,
                repo_path: None,
                file: None,
                line: None,
                column: None,
                task_id: Some(id.clone()),
                session_id: None,
                pr_owner: None,
                pr_repo: None,
                pr_number: None,
                invite_code: None,
                admin_fp: None,
                referral_code: None,
                trusted: true,
                trust_required: false,
                trust_reason: None,
            },
            DeepLinkTarget::Session { id } => DeepLinkRouteSummary {
                kind: "session".to_string(),
                scheme: self.scheme.clone(),
                legacy_scheme: self.legacy_scheme,
                repo_path: None,
                file: None,
                line: None,
                column: None,
                task_id: None,
                session_id: Some(id.clone()),
                pr_owner: None,
                pr_repo: None,
                pr_number: None,
                invite_code: None,
                admin_fp: None,
                referral_code: None,
                trusted: true,
                trust_required: false,
                trust_reason: None,
            },
            DeepLinkTarget::PullRequest {
                owner,
                repo,
                number,
            } => DeepLinkRouteSummary {
                kind: "pr".to_string(),
                scheme: self.scheme.clone(),
                legacy_scheme: self.legacy_scheme,
                repo_path: None,
                file: None,
                line: None,
                column: None,
                task_id: None,
                session_id: None,
                pr_owner: Some(owner.clone()),
                pr_repo: Some(repo.clone()),
                pr_number: Some(*number),
                invite_code: None,
                admin_fp: None,
                referral_code: None,
                trusted: true,
                trust_required: false,
                trust_reason: None,
            },
            DeepLinkTarget::Pair { sid } => DeepLinkRouteSummary {
                kind: "pair".to_string(),
                scheme: self.scheme.clone(),
                legacy_scheme: self.legacy_scheme,
                repo_path: None,
                file: None,
                line: None,
                column: None,
                task_id: None,
                session_id: Some(sid.clone()),
                pr_owner: None,
                pr_repo: None,
                pr_number: None,
                invite_code: None,
                admin_fp: None,
                referral_code: None,
                trusted: true,
                trust_required: false,
                trust_reason: None,
            },
            DeepLinkTarget::SpaceJoin { code, admin_fp } => DeepLinkRouteSummary {
                kind: "space_join".to_string(),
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
                invite_code: Some(code.clone()),
                admin_fp: Some(admin_fp.clone()),
                referral_code: None,
                trusted: false,
                trust_required: true,
                trust_reason: Some(
                    "Explicit user confirmation is required before joining a Team Space."
                        .to_string(),
                ),
            },
            DeepLinkTarget::Referral { code } => DeepLinkRouteSummary {
                kind: "referral".to_string(),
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
                referral_code: Some(code.clone()),
                trusted: false,
                trust_required: true,
                trust_reason: Some(
                    "Explicit user confirmation is required before submitting a referral claim."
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

/// Validates an opaque referral code from a deep link or manual entry.
///
/// Only ASCII letters, digits, `-`, and `_` are accepted, between
/// [`MIN_REFERRAL_CODE_LEN`] and [`MAX_REFERRAL_CODE_LEN`] bytes.
pub fn validate_referral_code(value: &str) -> Result<String, DeepLinkError> {
    if contains_forbidden_control(value) {
        return Err(DeepLinkError::ControlCharacter);
    }
    if value.contains("..") {
        return Err(DeepLinkError::PathTraversal(value.to_string()));
    }
    if value.len() < MIN_REFERRAL_CODE_LEN {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "referral code",
            detail: format!("must be at least {MIN_REFERRAL_CODE_LEN} characters"),
        });
    }
    if value.len() > MAX_REFERRAL_CODE_LEN {
        return Err(DeepLinkError::InvalidIdentifier {
            field: "referral code",
            detail: format!("exceeds {MAX_REFERRAL_CODE_LEN} characters"),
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

/// Strictly parses a `waylode://` or legacy `gitpulse://` deep link.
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
    // Reject encoded NUL (`%00`) or encoded control chars (`%01`..`%1f`, `%7f`) before parsing.
    let lower = raw.to_ascii_lowercase();
    if lower.contains("%00")
        || lower.contains("%0a")
        || lower.contains("%0d")
        || lower.contains("%7f")
    {
        return Err(DeepLinkError::ControlCharacter);
    }

    // Reject raw traversal tokens before `Url::parse` normalizes dot-segments
    // (e.g., `waylode://task/../../etc` would otherwise collapse to `/etc`).
    let raw_before_query = raw.split(['?', '#']).next().unwrap_or(raw);
    if has_traversal_segment(raw_before_query) || lower.contains("%2e%2e") {
        return Err(DeepLinkError::PathTraversal(raw.to_string()));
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
        return Err(DeepLinkError::PathTraversal(raw.to_string()));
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
            for (k, v) in url.query_pairs() {
                if contains_forbidden_control(&k) || contains_forbidden_control(&v) {
                    return Err(DeepLinkError::ControlCharacter);
                }
                match k.as_ref() {
                    "path" => repo_path = Some(v.into_owned()),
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
            for (k, v) in url.query_pairs() {
                if contains_forbidden_control(&k) || contains_forbidden_control(&v) {
                    return Err(DeepLinkError::ControlCharacter);
                }
                if k == "sid" {
                    sid = Some(v.into_owned());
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
            for (k, v) in url.query_pairs() {
                if contains_forbidden_control(&k) || contains_forbidden_control(&v) {
                    return Err(DeepLinkError::ControlCharacter);
                }
                match k.as_ref() {
                    "code" => {
                        if code.is_some() {
                            return Err(DeepLinkError::InvalidIdentifier {
                                field: "invite code",
                                detail: "duplicate 'code' parameter".to_string(),
                            });
                        }
                        code = Some(v.into_owned());
                    }
                    "admin_fp" => {
                        if admin_fp.is_some() {
                            return Err(DeepLinkError::InvalidIdentifier {
                                field: "admin_fp",
                                detail: "duplicate 'admin_fp' parameter".to_string(),
                            });
                        }
                        admin_fp = Some(v.into_owned());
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

/// Parses and trust-checks a deep link using an injected trust verifier.
///
/// Repo deep links fail closed with [`DeepLinkError::UntrustedRepository`] if
/// `check_trust` refuses the path.
pub fn route_deep_link_with_trust<F>(
    raw: &str,
    check_trust: F,
) -> Result<DeepLinkRouteSummary, DeepLinkError>
where
    F: Fn(&Path) -> Result<(), String>,
{
    let parsed = parse_deep_link(raw)?;
    match &parsed.target {
        DeepLinkTarget::Repo { path, .. } => match check_trust(path) {
            Ok(()) => Ok(parsed.to_summary(true, false, None)),
            Err(reason) => Err(DeepLinkError::UntrustedRepository {
                path: path.clone(),
                reason,
            }),
        },
        _ => Ok(parsed.to_summary(true, false, None)),
    }
}

/// Parses and evaluates trust status without throwing on an untrusted repo, so
/// the UI can present the explicit repository-trust prompt before opening.
pub fn inspect_deep_link_with_trust<F>(
    raw: &str,
    check_trust: F,
) -> Result<DeepLinkRouteSummary, DeepLinkError>
where
    F: Fn(&Path) -> Result<(), String>,
{
    let parsed = parse_deep_link(raw)?;
    match &parsed.target {
        DeepLinkTarget::Repo { path, .. } => match check_trust(path) {
            Ok(()) => Ok(parsed.to_summary(true, false, None)),
            Err(reason) => Ok(parsed.to_summary(false, true, Some(reason))),
        },
        _ => Ok(parsed.to_summary(true, false, None)),
    }
}

/// Production deep-link router enforcing [`crate::repository_trust::require`].
pub fn route_deep_link(raw: &str) -> Result<DeepLinkRouteSummary, DeepLinkError> {
    route_deep_link_with_trust(raw, |path| {
        crate::repository_trust::require(path).map_err(|e| e.message().to_string())
    })
}

/// Production deep-link inspector that surfaces `trust_required: true` for
/// untrusted repositories so the desktop can ask for human approval.
pub fn inspect_deep_link(raw: &str) -> Result<DeepLinkRouteSummary, DeepLinkError> {
    inspect_deep_link_with_trust(raw, |path| {
        crate::repository_trust::require(path).map_err(|e| e.message().to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_and_legacy_repo_task_session_pr_pair_and_referral_links() {
        let repo = parse_deep_link(
            "waylode://repo?path=%2FUsers%2Fdev%2Fproject&file=src%2Fmain.rs&line=42&col=7",
        )
        .expect("repo link");
        assert!(!repo.legacy_scheme);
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

        let referral = parse_deep_link("waylode://referral?code=ABC12345").expect("referral");
        assert!(!referral.legacy_scheme);
        assert_eq!(
            referral.target,
            DeepLinkTarget::Referral {
                code: "ABC12345".to_string(),
            }
        );
        let summary = referral.to_summary(true, false, None);
        assert_eq!(summary.kind, "referral");
        assert_eq!(summary.referral_code.as_deref(), Some("ABC12345"));
        assert!(!summary.trusted);
        assert!(summary.trust_required);
        assert!(summary.repo_path.is_none());

        let hyphenated =
            parse_deep_link("waylode://referral?code=WLD-9K4M-72QX").expect("hyphenated referral");
        assert_eq!(
            hyphenated.target,
            DeepLinkTarget::Referral {
                code: "WLD-9K4M-72QX".to_string(),
            }
        );
    }

    #[test]
    fn rejects_traversal_control_chars_bad_schemes_and_authority_smuggling() {
        for bad in [
            "https://repo?path=/tmp/x",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "waylode://user@repo?path=/tmp/x",
            "waylode://user:pass@referral?code=ABC12345",
            "waylode://repo:8080?path=/tmp/x",
            "waylode://referral:443?code=ABC12345",
            "waylode://repo?path=/tmp/../etc",
            "waylode://repo?path=/tmp/x&file=../secret",
            "waylode://task/../../etc/passwd",
            "waylode://referral/extra?code=ABC12345",
            "waylode://referral",
            "waylode://referral?code=",
            "waylode://referral?code=ab",
            "waylode://referral?code=ABC12345&code=DEF67890",
            "waylode://referral?code=abc/def",
            "waylode://referral?code=abc%00def",
            "waylode://referral?code=abc%0adef",
            "waylode://referral?code=abc%2e%2edef",
            "waylode://referral?code=hello%20world",
            "waylode://referral?code=user@example.com",
            "waylode://unknown/foo",
        ] {
            assert!(
                parse_deep_link(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn rejects_oversized_deep_links_and_oversized_referral_codes() {
        let huge = format!(
            "waylode://referral?code={}",
            "A".repeat(MAX_DEEP_LINK_BYTES)
        );
        assert!(matches!(
            parse_deep_link(&huge),
            Err(DeepLinkError::TooLong { .. })
        ));

        let long_code = format!(
            "waylode://referral?code={}",
            "A".repeat(MAX_REFERRAL_CODE_LEN + 1)
        );
        assert!(matches!(
            parse_deep_link(&long_code),
            Err(DeepLinkError::InvalidIdentifier {
                field: "referral code",
                ..
            })
        ));
    }

    #[test]
    fn enforces_repository_trust_gate_without_touching_referral() {
        let err = route_deep_link_with_trust("waylode://repo?path=/Users/dev/untrusted", |_| {
            Err("not trusted".to_string())
        });
        assert!(matches!(
            err,
            Err(DeepLinkError::UntrustedRepository { .. })
        ));

        let inspected =
            inspect_deep_link_with_trust("waylode://repo?path=/Users/dev/untrusted", |_| {
                Err("not trusted".to_string())
            })
            .expect("inspect succeeds");
        assert!(!inspected.trusted);
        assert!(inspected.trust_required);

        // Referral links never consult the repository trust gate or set repo_path.
        let referral = inspect_deep_link_with_trust("waylode://referral?code=ABC12345", |_| {
            panic!("referral link must never check repository trust")
        })
        .expect("referral inspects");
        assert_eq!(referral.kind, "referral");
        assert!(referral.repo_path.is_none());
        assert!(referral.trust_required);
    }
}
