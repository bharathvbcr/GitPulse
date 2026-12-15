//! On-demand per-file pull request diff and hunk context-slice service.
//!
//! Replaces monolithic 512 KiB `gh pr diff` truncation for PR reviews. When the
//! pull request's commits exist in the local git object store, Waylode reads
//! file indices, per-file patches, and expanded context slices directly from
//! local git objects (`git cat-file`, `git diff`, `git show`) before falling
//! back to paginated `gh api` endpoints.

use super::{
    api_host_flags, bounded_error, capture_gh_args, discover_github_remote, gh_api_error_message,
    gh_unavailable_reason, probe_gh_cli, GitHubRepoRef,
};
use crate::engine::git_cli::{git_text, validate_repo};
use crate::ipc_error::CommandError;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

const GH_API_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum lines returned in a single context-slice expansion click.
const MAX_CONTEXT_SLICE_LINES: u32 = 400;

/// Metadata for one changed file in a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrChangedFile {
    pub path: String,
    pub old_path: Option<String>,
    /// `"added"` | `"deleted"` | `"renamed"` | `"modified"` | `"binary"`
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
    pub patch_available: bool,
}

/// Complete file index for a pull request (never truncated at 512 KiB).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrFileList {
    pub number: u64,
    pub files: Vec<PrChangedFile>,
    pub total_additions: u64,
    pub total_deletions: u64,
    /// `"local_git"` | `"github_api"`
    pub source: String,
}

/// On-demand unified diff patch for a single pull request file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrFilePatch {
    pub path: String,
    pub patch: String,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
    /// `"local_git"` | `"github_api"`
    pub source: String,
}

/// On-demand context line slice around a hunk for a single pull request file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrFileContextSlice {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub lines: Vec<String>,
    pub total_lines: u32,
    /// `"local_git"` | `"github_api"`
    pub source: String,
}

fn is_valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

fn validate_pr_file_path(path: &str) -> Result<(), CommandError> {
    if path.is_empty()
        || path.len() > 4096
        || path.contains('\0')
        || path.starts_with('/')
        || path.split('/').any(|seg| seg == "..")
    {
        return Err(CommandError::plain("Invalid pull request file path"));
    }
    Ok(())
}

fn local_commit_exists(repo: &Path, oid: &str) -> bool {
    if !is_valid_oid(oid) {
        return false;
    }
    let spec = format!("{oid}^{{commit}}");
    git_text(repo, &["cat-file", "-e", &spec]).is_ok()
}

fn parse_local_git_file_list(numstat: &str, name_status: &str) -> Vec<PrChangedFile> {
    let mut status_by_path: HashMap<String, (String, Option<String>)> = HashMap::new();
    for line in name_status.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 2 {
            continue;
        }
        let code = parts[0];
        if (code.starts_with('R') || code.starts_with('C')) && parts.len() >= 3 {
            status_by_path.insert(
                parts[2].to_string(),
                ("renamed".to_string(), Some(parts[1].to_string())),
            );
        } else {
            let status = match code.chars().next() {
                Some('A') => "added",
                Some('D') => "deleted",
                _ => "modified",
            };
            status_by_path.insert(parts[1].to_string(), (status.to_string(), None));
        }
    }

    let mut files = Vec::new();
    for line in numstat.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let binary = parts[0] == "-" && parts[1] == "-";
        let additions = parts[0].parse::<u64>().unwrap_or(0);
        let deletions = parts[1].parse::<u64>().unwrap_or(0);
        // For renames in `--numstat`, git may emit `old => new` or two tabs when `-z` is not used;
        // prefer the exact path from `--name-status` when available.
        let raw_path = parts[2..].join("\t");
        let (path, (status, old_path)) = if let Some(entry) = status_by_path.remove(&raw_path) {
            (raw_path, entry)
        } else if let Some((matched_path, entry)) = status_by_path
            .iter()
            .find(|(p, (_, old))| {
                old.as_deref()
                    .is_some_and(|o| raw_path.contains(o) && raw_path.contains(p.as_str()))
            })
            .map(|(k, v)| (k.clone(), v.clone()))
        {
            status_by_path.remove(&matched_path);
            (matched_path, entry)
        } else {
            (raw_path, ("modified".to_string(), None))
        };

        files.push(PrChangedFile {
            path,
            old_path,
            status: if binary { "binary".to_string() } else { status },
            additions,
            deletions,
            binary,
            patch_available: !binary,
        });
    }

    // Include any pure mode/empty-file entries that appeared in name-status but not numstat.
    for (path, (status, old_path)) in status_by_path {
        files.push(PrChangedFile {
            path,
            old_path,
            status,
            additions: 0,
            deletions: 0,
            binary: false,
            patch_available: true,
        });
    }

    files
}

fn parse_paginated_json_array(stdout: &str) -> Result<Vec<Value>, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    // `gh api --paginate` concatenates JSON arrays like `[...][...]` or newline-separated arrays.
    let mut items = Vec::new();
    let mut de = serde_json::Deserializer::from_str(trimmed).into_iter::<Value>();
    for chunk in &mut de {
        let val = chunk.map_err(|e| format!("Could not parse GitHub PR files JSON: {e}"))?;
        match val {
            Value::Array(arr) => items.extend(arr),
            other => items.push(other),
        }
    }
    Ok(items)
}

fn parse_gh_pr_files(raw: &str) -> Result<Vec<(PrChangedFile, Option<String>)>, String> {
    let items = parse_paginated_json_array(raw)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(filename) = item.get("filename").and_then(Value::as_str) else {
            continue;
        };
        let old_path = item
            .get("previous_filename")
            .and_then(Value::as_str)
            .map(str::to_string);
        let gh_status = item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("modified");
        let additions = item.get("additions").and_then(Value::as_u64).unwrap_or(0);
        let deletions = item.get("deletions").and_then(Value::as_u64).unwrap_or(0);
        let patch = item
            .get("patch")
            .and_then(Value::as_str)
            .map(str::to_string);
        let binary = patch.is_none() && additions == 0 && deletions == 0;
        let status = match gh_status {
            "added" => "added",
            "removed" => "deleted",
            "renamed" => "renamed",
            _ if binary => "binary",
            _ => "modified",
        }
        .to_string();

        out.push((
            PrChangedFile {
                path: filename.to_string(),
                old_path,
                status,
                additions,
                deletions,
                binary,
                patch_available: patch.is_some() || !binary,
            },
            patch,
        ));
    }
    Ok(out)
}

fn fetch_gh_pr_files_raw(remote: &GitHubRepoRef, number: u64) -> Result<String, CommandError> {
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let endpoint = format!(
        "repos/{}/{}/pulls/{number}/files?per_page=100",
        remote.owner, remote.name
    );
    let mut args = vec!["api".to_string(), "--paginate".to_string(), endpoint];
    args.extend(api_host_flags(remote));
    let out = capture_gh_args(&args, GH_API_TIMEOUT)?;
    if !out.success {
        return Err(CommandError::plain(bounded_error(gh_api_error_message(
            &out,
        ))));
    }
    Ok(out.stdout_text())
}

/// Lists every changed file in a pull request without a 512 KiB cap.
pub fn list_pull_request_files(
    repo_path: &str,
    number: u64,
    base_oid: &str,
    head_oid: &str,
) -> Result<PrFileList, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull request number"));
    }
    let repo = validate_repo(repo_path)?;
    if local_commit_exists(&repo, base_oid) && local_commit_exists(&repo, head_oid) {
        let range = format!("{base_oid}...{head_oid}");
        let numstat = git_text(
            &repo,
            &[
                "-c",
                "core.quotepath=off",
                "diff",
                "--numstat",
                "-M",
                &range,
            ],
        )?;
        let name_status = git_text(
            &repo,
            &[
                "-c",
                "core.quotepath=off",
                "diff",
                "--name-status",
                "-M",
                &range,
            ],
        )?;
        let files = parse_local_git_file_list(&numstat, &name_status);
        let total_additions = files.iter().map(|f| f.additions).sum();
        let total_deletions = files.iter().map(|f| f.deletions).sum();
        return Ok(PrFileList {
            number,
            files,
            total_additions,
            total_deletions,
            source: "local_git".to_string(),
        });
    }

    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::plain("No GitHub remote configured"))?;
    let raw = fetch_gh_pr_files_raw(&remote, number)?;
    let parsed = parse_gh_pr_files(&raw).map_err(CommandError::plain)?;
    let files: Vec<PrChangedFile> = parsed.into_iter().map(|(f, _)| f).collect();
    let total_additions = files.iter().map(|f| f.additions).sum();
    let total_deletions = files.iter().map(|f| f.deletions).sum();
    Ok(PrFileList {
        number,
        files,
        total_additions,
        total_deletions,
        source: "github_api".to_string(),
    })
}

fn wrap_gh_patch(file: &PrChangedFile, body_patch: &str) -> String {
    let from = file.old_path.as_deref().unwrap_or(&file.path);
    let mut header = format!("diff --git a/{from} b/{}\n", file.path);
    if file.status == "added" {
        header.push_str("new file mode 100644\n--- /dev/null\n");
        header.push_str(&format!("+++ b/{}\n", file.path));
    } else if file.status == "deleted" {
        header.push_str("deleted file mode 100644\n");
        header.push_str(&format!("--- a/{from}\n+++ /dev/null\n"));
    } else {
        if let Some(old) = &file.old_path {
            if old != &file.path {
                header.push_str(&format!("rename from {old}\nrename to {}\n", file.path));
            }
        }
        header.push_str(&format!("--- a/{from}\n+++ b/{}\n", file.path));
    }
    header.push_str(body_patch);
    header
}

/// Fetches the unified diff patch for a single file in a pull request.
pub fn fetch_pull_request_file_patch(
    repo_path: &str,
    number: u64,
    file_path: &str,
    old_path: Option<&str>,
    base_oid: &str,
    head_oid: &str,
) -> Result<PrFilePatch, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull request number"));
    }
    validate_pr_file_path(file_path)?;
    if let Some(old) = old_path {
        validate_pr_file_path(old)?;
    }
    let repo = validate_repo(repo_path)?;

    if local_commit_exists(&repo, base_oid) && local_commit_exists(&repo, head_oid) {
        let range = format!("{base_oid}...{head_oid}");
        let mut args = vec![
            "-c",
            "core.quotepath=off",
            "diff",
            "-U3",
            "--no-color",
            "-M",
            &range,
            "--",
            file_path,
        ];
        if let Some(old) = old_path {
            if old != file_path {
                args.push(old);
            }
        }
        let patch = git_text(&repo, &args)?;
        let binary = patch.contains("Binary files ") || patch.contains("GIT binary patch");
        let mut additions = 0u64;
        let mut deletions = 0u64;
        for line in patch.lines() {
            if line.starts_with('+') && !line.starts_with("+++ ") {
                additions += 1;
            } else if line.starts_with('-') && !line.starts_with("--- ") {
                deletions += 1;
            }
        }
        return Ok(PrFilePatch {
            path: file_path.to_string(),
            patch,
            additions,
            deletions,
            binary,
            source: "local_git".to_string(),
        });
    }

    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::plain("No GitHub remote configured"))?;
    let raw = fetch_gh_pr_files_raw(&remote, number)?;
    let parsed = parse_gh_pr_files(&raw).map_err(CommandError::plain)?;
    let (file, patch_opt) = parsed
        .into_iter()
        .find(|(f, _)| f.path == file_path)
        .ok_or_else(|| {
            CommandError::plain(format!(
                "File `{file_path}` was not found in pull request #{number}"
            ))
        })?;

    let patch = match patch_opt {
        Some(p) => wrap_gh_patch(&file, &p),
        None if file.binary => format!(
            "diff --git a/{0} b/{0}\nBinary files a/{0} and b/{0} differ\n",
            file.path
        ),
        None => {
            // GitHub omits `patch` on very large single-file diffs; fetch the
            // head blob so the reviewer can still inspect its contents.
            let text = fetch_gh_blob_text(&remote, file_path, head_oid)?;
            let line_count = text.lines().count();
            let mut synth = format!(
                "diff --git a/{0} b/{0}\n--- a/{0}\n+++ b/{0}\n@@ -0,0 +1,{line_count} @@\n",
                file.path
            );
            for line in text.lines() {
                synth.push('+');
                synth.push_str(line);
                synth.push('\n');
            }
            synth
        }
    };

    Ok(PrFilePatch {
        path: file.path,
        patch,
        additions: file.additions,
        deletions: file.deletions,
        binary: file.binary,
        source: "github_api".to_string(),
    })
}

fn encode_github_content_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            let mut out = String::with_capacity(seg.len());
            for byte in seg.bytes() {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                    out.push(byte as char);
                } else {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn fetch_gh_blob_text(
    remote: &GitHubRepoRef,
    file_path: &str,
    commit_oid: &str,
) -> Result<String, CommandError> {
    if !is_valid_oid(commit_oid) {
        return Err(CommandError::plain("Invalid commit OID for blob fetch"));
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let encoded_path = encode_github_content_path(file_path);
    let endpoint = format!(
        "repos/{}/{}/contents/{encoded_path}?ref={commit_oid}",
        remote.owner, remote.name
    );
    let mut args = vec!["api".to_string(), endpoint];
    args.extend(api_host_flags(remote));
    let out = capture_gh_args(&args, GH_API_TIMEOUT)?;
    if !out.success {
        return Err(CommandError::plain(bounded_error(gh_api_error_message(
            &out,
        ))));
    }
    parse_gh_content_blob(&out.stdout_text()).map_err(CommandError::plain)
}

fn parse_gh_content_blob(raw: &str) -> Result<String, String> {
    let val: Value = serde_json::from_str(raw.trim())
        .map_err(|e| format!("Could not parse GitHub file contents response: {e}"))?;
    let encoding = val
        .get("encoding")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let content = val
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "GitHub file contents response had no `content` field".to_string())?;
    if encoding == "base64" {
        let compact: String = content.chars().filter(|c| !c.is_whitespace()).collect();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(compact.as_bytes())
            .map_err(|e| format!("Could not decode base64 blob from GitHub: {e}"))?;
        Ok(String::from_utf8_lossy(&decoded).into_owned())
    } else {
        Ok(content.to_string())
    }
}

fn slice_lines(
    path: &str,
    text: &str,
    start_line: u32,
    end_line: u32,
    source: &str,
) -> PrFileContextSlice {
    let all_lines: Vec<&str> = text.lines().collect();
    let total_lines = all_lines.len() as u32;
    if total_lines == 0 {
        return PrFileContextSlice {
            path: path.to_string(),
            start_line: 1,
            end_line: 0,
            lines: Vec::new(),
            total_lines: 0,
            source: source.to_string(),
        };
    }
    let start = start_line.max(1).min(total_lines);
    let capped_end = end_line
        .max(start)
        .min(start.saturating_add(MAX_CONTEXT_SLICE_LINES - 1))
        .min(total_lines);
    let slice = all_lines[(start - 1) as usize..capped_end as usize]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    PrFileContextSlice {
        path: path.to_string(),
        start_line: start,
        end_line: capped_end,
        lines: slice,
        total_lines,
        source: source.to_string(),
    }
}

/// Fetches a 1-indexed inclusive slice of context lines for a PR file, reading
/// from local git objects when the commit is present locally and falling back
/// to `gh api` blob reads otherwise.
pub fn fetch_pull_request_file_context(
    repo_path: &str,
    _number: u64,
    file_path: &str,
    commit_oid: &str,
    start_line: u32,
    end_line: u32,
) -> Result<PrFileContextSlice, CommandError> {
    validate_pr_file_path(file_path)?;
    if !is_valid_oid(commit_oid) {
        return Err(CommandError::plain("Invalid commit OID for context slice"));
    }
    let repo = validate_repo(repo_path)?;
    if local_commit_exists(&repo, commit_oid) {
        let spec = format!("{commit_oid}:{file_path}");
        if let Ok(text) = git_text(&repo, &["show", &spec]) {
            return Ok(slice_lines(
                file_path,
                &text,
                start_line,
                end_line,
                "local_git",
            ));
        }
    }

    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| CommandError::plain("No GitHub remote configured"))?;
    let text = fetch_gh_blob_text(&remote, file_path, commit_oid)?;
    Ok(slice_lines(
        file_path,
        &text,
        start_line,
        end_line,
        "github_api",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_text;

    fn init_temp_repo_with_two_commits() -> (tempfile::TempDir, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap();
        assert!(status.success(), "git init failed");
        git_text(root, &["config", "user.email", "test@example.com"]).unwrap();
        git_text(root, &["config", "user.name", "Tester"]).unwrap();

        let base_lines: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        std::fs::write(root.join("big.txt"), &base_lines).unwrap();
        git_text(root, &["add", "big.txt"]).unwrap();
        git_text(root, &["commit", "-q", "-m", "base"]).unwrap();
        let base_oid = git_text(root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let head_lines = base_lines.replace("line 15\n", "line 15 edited\n");
        std::fs::write(root.join("big.txt"), &head_lines).unwrap();
        std::fs::write(root.join("added.rs"), "pub fn hi() {}\n").unwrap();
        git_text(root, &["add", "big.txt", "added.rs"]).unwrap();
        git_text(root, &["commit", "-q", "-m", "head"]).unwrap();
        let head_oid = git_text(root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        (dir, base_oid, head_oid)
    }

    #[test]
    fn local_git_lists_files_fetches_per_file_patch_and_slices_context() {
        let (dir, base_oid, head_oid) = init_temp_repo_with_two_commits();
        let repo_str = dir.path().to_string_lossy().into_owned();
        let preview = crate::repository_trust::inspect(&repo_str).unwrap();
        crate::repository_trust::grant(&repo_str, &preview.identity, false).unwrap();

        let list = list_pull_request_files(&repo_str, 7, &base_oid, &head_oid).unwrap();
        assert_eq!(list.source, "local_git");
        assert_eq!(list.files.len(), 2);
        assert!(list
            .files
            .iter()
            .any(|f| f.path == "big.txt" && f.status == "modified"));
        assert!(list
            .files
            .iter()
            .any(|f| f.path == "added.rs" && f.status == "added"));

        let patch =
            fetch_pull_request_file_patch(&repo_str, 7, "big.txt", None, &base_oid, &head_oid)
                .unwrap();
        assert_eq!(patch.source, "local_git");
        assert!(patch.patch.contains("+line 15 edited"));
        assert_eq!(patch.additions, 1);
        assert_eq!(patch.deletions, 1);

        let ctx =
            fetch_pull_request_file_context(&repo_str, 7, "big.txt", &head_oid, 1, 5).unwrap();
        assert_eq!(ctx.source, "local_git");
        assert_eq!(ctx.start_line, 1);
        assert_eq!(ctx.end_line, 5);
        assert_eq!(ctx.total_lines, 30);
        assert_eq!(
            ctx.lines,
            vec!["line 1", "line 2", "line 3", "line 4", "line 5"]
        );
    }

    #[test]
    fn parses_paginated_gh_pr_files_and_base64_blob() {
        let paginated = r#"[{"filename":"a.ts","status":"modified","additions":2,"deletions":1,"patch":"@@ -1 +1,2 @@\n-old\n+new\n+more"}][{"filename":"b.ts","status":"added","additions":1,"deletions":0,"patch":"@@ -0,0 +1 @@\n+hello"}]"#;
        let parsed = parse_gh_pr_files(paginated).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0.path, "a.ts");
        assert_eq!(parsed[1].0.path, "b.ts");
        assert_eq!(parsed[1].0.status, "added");

        let encoded = base64::engine::general_purpose::STANDARD.encode("alpha\nbeta\ngamma\n");
        let blob_json = format!(r#"{{"encoding":"base64","content":"{encoded}\n"}}"#);
        let decoded = parse_gh_content_blob(&blob_json).unwrap();
        let sliced = slice_lines("a.ts", &decoded, 2, 3, "github_api");
        assert_eq!(sliced.lines, vec!["beta", "gamma"]);
        assert_eq!(sliced.total_lines, 3);
    }

    #[test]
    fn rejects_path_traversal_in_pr_file_requests() {
        let err = validate_pr_file_path("../secret.txt").unwrap_err();
        assert!(err.message().contains("Invalid pull request file path"));
    }
}
