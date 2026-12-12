//! Paginated pull request files (`repos/{owner}/{repo}/pulls/{number}/files`)
//! and bounded on-demand per-file patch streaming (`gh pr diff`).

use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::pr_diff_leading_args;
use crate::github::{
    bounded_error, capture_gh_api, discover_github_remote, gh_api_error_message, gh_argv,
    gh_unavailable_reason, probe_gh_cli, GitHubRepoRef, MAX_GH_ERROR_BYTES,
};

/// Safe per-file patch memory ceiling returned to the WebView (4 MiB).
pub const MAX_PR_FILE_PATCH_BYTES: usize = 4 * 1024 * 1024;

/// Maximum files per page accepted by GitHub's `/pulls/{number}/files` REST endpoint.
pub const MAX_PR_FILES_PER_PAGE: u32 = 100;

/// Maximum total files GitHub's `/pulls/{number}/files` REST endpoint returns per PR.
pub const MAX_GITHUB_PR_FILES: usize = 3_000;

/// One changed file returned by GitHub's paginated `/pulls/{number}/files` endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFileEntry {
    pub filename: String,
    pub previous_filename: Option<String>,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub changes: u64,
    /// Inline hunk patch when GitHub included one; `None` when omitted for large/binary files.
    pub patch: Option<String>,
}

/// One page of changed files for a pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFilesPage {
    pub number: u64,
    pub page: u32,
    pub per_page: u32,
    pub files: Vec<PullRequestFileEntry>,
    pub has_next_page: bool,
}

/// On-demand unified patch payload for a single pull request file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestFilePatch {
    pub number: u64,
    pub filename: String,
    pub patch: String,
    pub truncated: bool,
    pub total_bytes: usize,
}

#[derive(Debug, Deserialize)]
struct GhPrFileWire {
    filename: String,
    #[serde(default)]
    previous_filename: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(default)]
    changes: u64,
    #[serde(default)]
    patch: Option<String>,
}

/// Builds the REST endpoint path for one page of pull request files.
pub fn pr_files_endpoint(remote: &GitHubRepoRef, number: u64, page: u32, per_page: u32) -> String {
    let page = page.max(1);
    let per_page = if per_page == 0 {
        MAX_PR_FILES_PER_PAGE
    } else {
        per_page.min(MAX_PR_FILES_PER_PAGE)
    };
    format!(
        "repos/{}/{}/pulls/{number}/files?per_page={per_page}&page={page}",
        remote.owner, remote.name
    )
}

/// Bounds a UTF-8 patch string to `max_bytes` on a newline boundary.
fn bound_patch_str(raw: &str, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (raw.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let line_cut = raw[..end].rfind('\n').filter(|pos| *pos > 0).unwrap_or(end);
    (raw[..line_cut].to_string(), true)
}

/// Parses one JSON page from `repos/{owner}/{repo}/pulls/{number}/files`.
pub fn parse_pr_files_page(
    number: u64,
    page: u32,
    per_page: u32,
    raw_json: &str,
) -> Result<PullRequestFilesPage, String> {
    let page = page.max(1);
    let per_page = if per_page == 0 {
        MAX_PR_FILES_PER_PAGE
    } else {
        per_page.min(MAX_PR_FILES_PER_PAGE)
    };
    let wire: Vec<GhPrFileWire> = serde_json::from_str(raw_json.trim())
        .map_err(|e| format!("Failed to parse pull request files page: {e}"))?;
    let files: Vec<PullRequestFileEntry> = wire
        .into_iter()
        .map(|item| {
            let patch = item.patch.filter(|p| p.len() <= MAX_PR_FILE_PATCH_BYTES);
            PullRequestFileEntry {
                filename: item.filename,
                previous_filename: item.previous_filename,
                status: if item.status.is_empty() {
                    "modified".to_string()
                } else {
                    item.status
                },
                additions: item.additions,
                deletions: item.deletions,
                changes: item.changes,
                patch,
            }
        })
        .collect();
    let seen_so_far = (page as usize).saturating_mul(per_page as usize);
    let has_next_page = files.len() >= per_page as usize && seen_so_far < MAX_GITHUB_PR_FILES;
    Ok(PullRequestFilesPage {
        number,
        page,
        per_page,
        files,
        has_next_page,
    })
}

/// Fetches one page of pull request file metadata and inline patches via GitHub REST API.
/// Read-only and ungated; uses `capture_gh_api` so GitHub Enterprise hosts work.
pub fn fetch_pull_request_files(
    repo_path: &str,
    number: u64,
    page: u32,
    per_page: u32,
) -> Result<PullRequestFilesPage, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let _repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let norm_page = page.max(1);
    let norm_per_page = if per_page == 0 {
        MAX_PR_FILES_PER_PAGE
    } else {
        per_page.min(MAX_PR_FILES_PER_PAGE)
    };
    let endpoint = pr_files_endpoint(&remote, number, norm_page, norm_per_page);
    let out = capture_gh_api(&remote, &endpoint, Duration::from_secs(45))?;
    if !out.success {
        return Err(gh_api_error_message(&out).into());
    }
    parse_pr_files_page(number, norm_page, norm_per_page, &out.stdout_text())
        .map_err(CommandError::from)
}

fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('"') || !trimmed.ends_with('"') || trimmed.len() < 2 {
        return trimmed.to_string();
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            if i + 3 < bytes.len()
                && bytes[i + 1..i + 4]
                    .iter()
                    .all(|b| (b'0'..=b'7').contains(b))
            {
                if let Ok(oct_str) = std::str::from_utf8(&bytes[i + 1..i + 4]) {
                    if let Ok(val) = u8::from_str_radix(oct_str, 8) {
                        out.push(val);
                        i += 4;
                        continue;
                    }
                }
            }
            let escaped = match bytes[i + 1] {
                b'"' => Some(b'"'),
                b'\\' => Some(b'\\'),
                b'a' => Some(7),
                b'b' => Some(8),
                b'f' => Some(12),
                b'n' => Some(b'\n'),
                b'r' => Some(b'\r'),
                b't' => Some(b'\t'),
                b'v' => Some(11),
                _ => None,
            };
            if let Some(ch) = escaped {
                out.push(ch);
                i += 2;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn strip_diff_prefix(raw: &str, prefix: &str) -> String {
    let clean = unquote_git_path(raw);
    if clean == "/dev/null" {
        return clean;
    }
    clean
        .strip_prefix(prefix)
        .map(ToString::to_string)
        .unwrap_or(clean)
}

fn parse_diff_git_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?.trim();
    if rest.is_empty() {
        return None;
    }
    if let Some(after_open) = rest.strip_prefix('"') {
        if let Some(first_end) = after_open.find("\" ") {
            let a_part = &rest[..first_end + 2];
            let b_part = rest[first_end + 3..].trim();
            return Some((
                strip_diff_prefix(a_part, "a/"),
                strip_diff_prefix(b_part, "b/"),
            ));
        }
    }
    if let Some(b_marker) = rest.find(" b/") {
        if b_marker > 0 {
            return Some((
                strip_diff_prefix(&rest[..b_marker], "a/"),
                strip_diff_prefix(&rest[b_marker + 1..], "b/"),
            ));
        }
    }
    let mut parts = rest.split_whitespace();
    let a = parts.next()?;
    let b = parts.next()?;
    Some((strip_diff_prefix(a, "a/"), strip_diff_prefix(b, "b/")))
}

/// Streams a unified diff reader and extracts only the section matching `file_path`.
///
/// Stops reading immediately once the matching file's section ends or once the
/// buffered section exceeds `max_bytes`, keeping memory bounded to `max_bytes`.
pub fn extract_file_patch_from_reader<R: BufRead>(
    mut reader: R,
    file_path: &str,
    max_bytes: usize,
) -> Result<Option<(String, bool, usize)>, std::io::Error> {
    let target = file_path.trim();
    let mut in_target = false;
    let mut matched = false;
    let mut truncated = false;
    let mut total_bytes: usize = 0;
    let mut buf = String::new();
    let mut line_bytes = Vec::new();

    loop {
        line_bytes.clear();
        let n = reader.read_until(b'\n', &mut line_bytes)?;
        if n == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&line_bytes);
        if line.starts_with("diff --git ") {
            if in_target {
                break;
            }
            if let Some((old_path, new_path)) = parse_diff_git_header(&line) {
                if new_path == target || old_path == target {
                    in_target = true;
                    matched = true;
                }
            }
        }
        if !in_target {
            continue;
        }
        total_bytes = total_bytes.saturating_add(line.len());
        if buf.len().saturating_add(line.len()) > max_bytes {
            truncated = true;
            if buf.is_empty() && max_bytes > 0 {
                let (bounded, _) = bound_patch_str(&line, max_bytes);
                buf.push_str(&bounded);
            }
            break;
        }
        buf.push_str(&line);
    }

    if !matched {
        return Ok(None);
    }
    Ok(Some((buf, truncated, total_bytes)))
}

/// Fetches a single pull request file's patch on demand by streaming `gh pr diff`
/// and extracting only that file's section up to [`MAX_PR_FILE_PATCH_BYTES`].
pub fn fetch_pull_request_file_patch(
    repo_path: &str,
    number: u64,
    file_path: &str,
) -> Result<PullRequestFilePatch, CommandError> {
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    let target = file_path.trim();
    if target.is_empty() {
        return Err("File path must not be empty".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    use crate::procguard::LockedSpawn as _;
    let num_str = number.to_string();
    let args = gh_argv(&remote, &pr_diff_leading_args(&num_str));
    let mut child = Command::new("gh")
        .args(&args)
        .current_dir(&repo)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .map_err(|e| CommandError::plain(format!("Failed to launch gh pr diff: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CommandError::plain("Failed to capture gh pr diff stdout"))?;
    let extracted =
        extract_file_patch_from_reader(BufReader::new(stdout), target, MAX_PR_FILE_PATCH_BYTES)
            .map_err(|e| CommandError::plain(format!("Failed reading gh pr diff stream: {e}")));

    match extracted {
        Ok(Some((patch, truncated, total_bytes))) => {
            let _ = child.kill();
            let _ = child.wait();
            Ok(PullRequestFilePatch {
                number,
                filename: target.to_string(),
                patch,
                truncated,
                total_bytes,
            })
        }
        Ok(None) => {
            let status = child
                .wait()
                .map_err(|e| CommandError::plain(format!("Failed waiting for gh pr diff: {e}")))?;
            if !status.success() {
                let mut stderr_buf = Vec::new();
                if let Some(stderr) = child.stderr.take() {
                    let _ = stderr
                        .take(MAX_GH_ERROR_BYTES as u64)
                        .read_to_end(&mut stderr_buf);
                }
                let msg = String::from_utf8_lossy(&stderr_buf).trim().to_string();
                return Err(bounded_error(if msg.is_empty() {
                    format!("gh pr diff exited with {status}")
                } else {
                    msg
                })
                .into());
            }
            Ok(PullRequestFilePatch {
                number,
                filename: target.to_string(),
                patch: String::new(),
                truncated: false,
                total_bytes: 0,
            })
        }
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::api_host_flags;
    use std::io::Cursor;

    #[test]
    fn parse_pr_files_page_parses_entries_and_pagination_flags() {
        let remote = GitHubRepoRef {
            host: "github.example.com".into(),
            owner: "acme".into(),
            name: "repo".into(),
        };
        assert_eq!(
            pr_files_endpoint(&remote, 42, 0, 250),
            "repos/acme/repo/pulls/42/files?per_page=100&page=1"
        );
        assert_eq!(
            api_host_flags(&remote),
            vec!["--hostname".to_string(), "github.example.com".to_string()]
        );

        let raw = r#"[
            {
                "filename": "src/new.rs",
                "previous_filename": "src/old.rs",
                "status": "renamed",
                "additions": 10,
                "deletions": 2,
                "changes": 12,
                "patch": "@@ -1,2 +1,3 @@\n-a\n+b\n"
            },
            {
                "filename": "assets/logo.png",
                "status": "added",
                "additions": 0,
                "deletions": 0,
                "changes": 0
            }
        ]"#;
        let page = parse_pr_files_page(42, 1, 2, raw).unwrap();
        assert_eq!(page.files.len(), 2);
        assert!(page.has_next_page);
        assert_eq!(
            page.files[0].previous_filename.as_deref(),
            Some("src/old.rs")
        );
        assert!(page.files[0].patch.is_some());
        assert!(page.files[1].patch.is_none());
    }

    #[test]
    fn extract_file_patch_stops_at_next_file_and_bounds_large_sections() {
        let diff = concat!(
            "diff --git a/a.rs b/a.rs\n",
            "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n",
            "diff --git a/b.rs b/b.rs\n",
            "--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-x\n+y\n"
        );
        let (patch, truncated, _) =
            extract_file_patch_from_reader(Cursor::new(diff.as_bytes()), "a.rs", 1024)
                .unwrap()
                .unwrap();
        assert!(!truncated);
        assert!(patch.contains("+new"));
        assert!(!patch.contains("b.rs"));

        let (_, capped, _) =
            extract_file_patch_from_reader(Cursor::new(diff.as_bytes()), "a.rs", 32)
                .unwrap()
                .unwrap();
        assert!(capped);
    }
}
