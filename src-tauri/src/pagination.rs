//! Shared cursor-pagination metadata and header parsing primitives.
//!
//! Every paginated list across GitHub, GitLab, Bitbucket, Linear, Jira, local
//! tags, and local reflog shares [`PageMeta`] so the frontend renders one
//! consistent wire contract for true totals and incremental cursor fetches.

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};

/// Maximum accepted length of a pagination cursor passed from the frontend.
pub const MAX_PAGE_CURSOR_LEN: usize = 512;

/// Shared pagination metadata envelope attached to paged list responses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageMeta {
    /// Total matching items reported by the provider or local git repository,
    /// when known. `None` when the upstream API does not expose a total count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_count: Option<u64>,
    /// True when `total_count` is exact; false when it is approximate or absent.
    #[serde(default)]
    pub total_exact: bool,
    /// True when at least one more page is available after the current page.
    #[serde(default)]
    pub has_more: bool,
    /// Opaque provider cursor (GraphQL `endCursor`, REST page number, Jira
    /// `nextPageToken`, Bitbucket `next` URL, or local integer offset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

impl PageMeta {
    /// Builds metadata for a list where the exact total is known and all items
    /// fit on the current page.
    pub fn exact_complete(total: u64) -> Self {
        Self {
            total_count: Some(total),
            total_exact: true,
            has_more: false,
            next_cursor: None,
        }
    }

    /// Builds metadata from an exact total, current offset, and returned page length.
    pub fn from_offset(total: u64, offset: usize, page_len: usize) -> Self {
        let next_offset = offset.saturating_add(page_len);
        let has_more = (next_offset as u64) < total && page_len > 0;
        Self {
            total_count: Some(total),
            total_exact: true,
            has_more,
            next_cursor: has_more.then(|| next_offset.to_string()),
        }
    }

    /// Builds metadata from a 1-based page number, per-page size, returned count,
    /// and optional exact total count.
    pub fn from_page_number(
        page: u32,
        per_page: usize,
        returned: usize,
        total_count: Option<u64>,
    ) -> Self {
        let seen = (u64::from(page.saturating_sub(1)))
            .saturating_mul(per_page as u64)
            .saturating_add(returned as u64);
        let has_more = match total_count {
            Some(total) => returned > 0 && seen < total,
            None => returned >= per_page && per_page > 0,
        };
        Self {
            total_count,
            total_exact: total_count.is_some(),
            has_more,
            next_cursor: has_more.then(|| page.saturating_add(1).to_string()),
        }
    }
}

/// Validates an opaque pagination cursor before forwarding it to CLI args or URLs.
pub fn validate_page_cursor(raw: &str) -> Result<&str, CommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CommandError::plain("Pagination cursor must not be empty"));
    }
    if trimmed.len() > MAX_PAGE_CURSOR_LEN {
        return Err(CommandError::plain(format!(
            "Pagination cursor exceeds {MAX_PAGE_CURSOR_LEN} characters"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(CommandError::plain(
            "Pagination cursor must not start with '-'",
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(CommandError::plain(
            "Pagination cursor contains disallowed control characters",
        ));
    }
    Ok(trimmed)
}

/// Parses a positive 1-based page number cursor (defaulting to `1` when `None`).
pub fn parse_page_number_cursor(cursor: Option<&str>) -> Result<u32, CommandError> {
    let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(1);
    };
    let clean = validate_page_cursor(raw)?;
    let page: u32 = clean
        .parse()
        .map_err(|_| CommandError::plain("Invalid page number cursor"))?;
    if page == 0 {
        return Err(CommandError::plain("Page number cursor must be >= 1"));
    }
    Ok(page)
}

/// Extracts the URL for `rel="next"` from an RFC 5988 HTTP `Link` header.
///
/// Example:
/// `<https://api.github.com/repos/o/r/dependabot/alerts?after=abc>; rel="next", <...>; rel="last"`
pub fn parse_link_next_url(link_header: &str) -> Option<String> {
    for part in link_header.split(',') {
        let mut segments = part.split(';');
        let Some(url_seg) = segments.next() else {
            continue;
        };
        let is_next = segments.any(|param| {
            let trimmed = param.trim();
            trimmed.eq_ignore_ascii_case("rel=\"next\"") || trimmed.eq_ignore_ascii_case("rel=next")
        });
        if !is_next {
            continue;
        }
        let trimmed_url = url_seg.trim();
        if let Some(inner) = trimmed_url
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
        {
            let clean = inner.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

/// Extracts a specific query parameter value (e.g. `after` or `page`) from a URL string.
pub fn extract_url_query_param(raw_url: &str, key: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url).ok()?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_meta_from_offset_handles_exact_boundary_and_more() {
        let exact = PageMeta::from_offset(50, 0, 50);
        assert_eq!(exact.total_count, Some(50));
        assert!(exact.total_exact);
        assert!(!exact.has_more);
        assert_eq!(exact.next_cursor, None);

        let more = PageMeta::from_offset(612, 0, 400);
        assert_eq!(more.total_count, Some(612));
        assert!(more.total_exact);
        assert!(more.has_more);
        assert_eq!(more.next_cursor.as_deref(), Some("400"));

        let empty = PageMeta::from_offset(0, 0, 0);
        assert_eq!(empty.total_count, Some(0));
        assert!(!empty.has_more);
        assert_eq!(empty.next_cursor, None);
    }

    #[test]
    fn page_meta_from_page_number_handles_exact_boundary() {
        let exact = PageMeta::from_page_number(1, 50, 50, Some(50));
        assert!(!exact.has_more);
        assert_eq!(exact.next_cursor, None);

        let more = PageMeta::from_page_number(1, 50, 50, Some(184));
        assert!(more.has_more);
        assert_eq!(more.next_cursor.as_deref(), Some("2"));
    }

    #[test]
    fn validate_page_cursor_rejects_flags_and_controls() {
        assert!(validate_page_cursor("Y3Vyc29yOnYyOpHO").is_ok());
        assert!(validate_page_cursor("").is_err());
        assert!(validate_page_cursor("--repo=evil").is_err());
        assert!(validate_page_cursor("abc\ndef").is_err());
        assert!(validate_page_cursor(&"a".repeat(MAX_PAGE_CURSOR_LEN + 1)).is_err());
    }

    #[test]
    fn parse_link_next_url_extracts_next_and_query_param() {
        let header = r#"<https://api.github.com/repos/o/r/dependabot/alerts?state=open&per_page=50&after=Y3Vyc29yMg%3D%3D>; rel="next", <https://api.github.com/repos/o/r/dependabot/alerts?state=open&per_page=50&page=4>; rel="last""#;
        let next = parse_link_next_url(header).expect("next link");
        assert_eq!(
            extract_url_query_param(&next, "after").as_deref(),
            Some("Y3Vyc29yMg==")
        );
        assert_eq!(
            parse_link_next_url(r#"<https://api.github.com/x?page=1>; rel="prev""#),
            None
        );
    }
}
