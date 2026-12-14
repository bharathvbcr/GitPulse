//! Bounded context-line slicing for diff hunk expansion ("Show 20 more lines" /
//! "Expand all").
//!
//! Reads a repository file (working tree, Git index, or commit) through
//! `GitReader::get_file_content_from_source` and slices a 1-based inclusive
//! line range so the diff viewer can expand hidden lines between hunks without
//! shipping a multi-megabyte file across IPC when only a slice is needed.

use crate::engine::git_reader::{FileBlobSource, GitReader};
use crate::ipc_error::CommandError;
use serde::Serialize;

/// Maximum number of lines returned in a single context-expansion call.
pub const MAX_CONTEXT_EXPAND_LINES: usize = 500;

/// One 1-based source line returned by context expansion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextLine {
    pub line_number: usize,
    pub text: String,
}

/// Bounded slice of lines from a repository file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextLinesSlice {
    pub file_path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub lines: Vec<ContextLine>,
    pub truncated: bool,
}

/// Pure line-range slicer over full file text (1-based inclusive bounds).
pub fn slice_file_lines(
    file_path: &str,
    content: &str,
    start_line: usize,
    end_line: usize,
    max_lines: usize,
) -> ContextLinesSlice {
    let all_lines: Vec<&str> = if content.is_empty() {
        Vec::new()
    } else {
        // Drop a single trailing empty element produced by a final newline so
        // line counts match git diff numbering.
        let mut split: Vec<&str> = content.split('\n').collect();
        if split.last() == Some(&"") {
            split.pop();
        }
        split
    };
    let total_lines = all_lines.len();
    if total_lines == 0 || start_line == 0 || end_line < start_line || start_line > total_lines {
        return ContextLinesSlice {
            file_path: file_path.to_string(),
            start_line,
            end_line: 0,
            total_lines,
            lines: Vec::new(),
            truncated: false,
        };
    }

    let capped_max = max_lines.clamp(1, MAX_CONTEXT_EXPAND_LINES);
    let clamped_end = end_line.min(total_lines);
    let requested = clamped_end - start_line + 1;
    let truncated = requested > capped_max;
    let effective_end = if truncated {
        start_line + capped_max - 1
    } else {
        clamped_end
    };

    let lines = (start_line..=effective_end)
        .map(|ln| ContextLine {
            line_number: ln,
            text: all_lines[ln - 1].trim_end_matches('\r').to_string(),
        })
        .collect();

    ContextLinesSlice {
        file_path: file_path.to_string(),
        start_line,
        end_line: effective_end,
        total_lines,
        lines,
        truncated,
    }
}

/// Reads lines `[start_line, end_line]` (1-based inclusive) of `file_path` in
/// `repo_path` from a commit, the staged index, or the working tree.
pub fn read_context_lines(
    repo_path: &str,
    file_path: &str,
    commit_id: Option<&str>,
    staged: bool,
    start_line: usize,
    end_line: usize,
) -> Result<ContextLinesSlice, CommandError> {
    if start_line == 0 {
        return Err("start_line must be at least 1".into());
    }
    if end_line < start_line {
        return Err("end_line must be greater than or equal to start_line".into());
    }
    let source = match commit_id {
        Some(id) => FileBlobSource::Commit(id),
        None if staged => FileBlobSource::Index,
        None => FileBlobSource::WorkingTree,
    };
    let content = GitReader::get_file_content_from_source(repo_path, file_path, source)?;
    Ok(slice_file_lines(
        file_path,
        &content,
        start_line,
        end_line,
        MAX_CONTEXT_EXPAND_LINES,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git command should spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn slices_inclusive_1_based_range_and_strips_crlf() {
        let content = "alpha\r\nbeta\r\ngamma\r\ndelta\r\n";
        let slice = slice_file_lines("src/a.rs", content, 2, 3, 20);
        assert_eq!(slice.total_lines, 4);
        assert_eq!(slice.start_line, 2);
        assert_eq!(slice.end_line, 3);
        assert!(!slice.truncated);
        assert_eq!(
            slice.lines,
            vec![
                ContextLine {
                    line_number: 2,
                    text: "beta".into()
                },
                ContextLine {
                    line_number: 3,
                    text: "gamma".into()
                },
            ]
        );
    }

    #[test]
    fn clamps_end_line_and_caps_oversized_requests() {
        let content = (1..=30)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let capped = slice_file_lines("big.ts", &content, 5, 30, 10);
        assert!(capped.truncated);
        assert_eq!(capped.lines.len(), 10);
        assert_eq!(capped.start_line, 5);
        assert_eq!(capped.end_line, 14);
        assert_eq!(capped.lines[0].text, "line 5");
        assert_eq!(capped.lines[9].text, "line 14");

        let clamped = slice_file_lines("big.ts", &content, 28, 99, 20);
        assert!(!clamped.truncated);
        assert_eq!(clamped.lines.len(), 3);
        assert_eq!(clamped.end_line, 30);
    }

    #[test]
    fn handles_empty_or_out_of_range_safely() {
        let empty = slice_file_lines("empty.txt", "", 1, 5, 20);
        assert_eq!(empty.total_lines, 0);
        assert!(empty.lines.is_empty());

        let past = slice_file_lines("short.txt", "one\ntwo\n", 10, 20, 20);
        assert_eq!(past.total_lines, 2);
        assert!(past.lines.is_empty());
    }

    #[test]
    fn reads_staged_index_blob_independently_of_working_tree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        run_git(root, &["init", "-b", "main"]);
        run_git(root, &["config", "user.name", "Test User"]);
        run_git(root, &["config", "user.email", "test@example.com"]);

        std::fs::write(root.join("sample.txt"), "one\ntwo\nthree\n").unwrap();
        run_git(root, &["add", "sample.txt"]);
        run_git(root, &["commit", "-m", "initial"]);

        // Stage one version, then overwrite the working tree with a different one.
        std::fs::write(root.join("sample.txt"), "staged-1\nstaged-2\nstaged-3\n").unwrap();
        run_git(root, &["add", "sample.txt"]);
        std::fs::write(root.join("sample.txt"), "wt-1\nwt-2\nwt-3\n").unwrap();

        let repo_str = root.to_str().unwrap();
        let staged = read_context_lines(repo_str, "sample.txt", None, true, 1, 3).unwrap();
        assert_eq!(staged.lines[0].text, "staged-1");
        assert_eq!(staged.lines[1].text, "staged-2");
        assert_eq!(staged.lines[2].text, "staged-3");

        let wt = read_context_lines(repo_str, "sample.txt", None, false, 1, 3).unwrap();
        assert_eq!(wt.lines[0].text, "wt-1");
        assert_eq!(wt.lines[1].text, "wt-2");
        assert_eq!(wt.lines[2].text, "wt-3");

        let head = read_context_lines(repo_str, "sample.txt", Some("HEAD"), false, 1, 3).unwrap();
        assert_eq!(head.lines[0].text, "one");
        assert_eq!(head.lines[2].text, "three");

        // Colon-shaped revisions are still rejected.
        let err = read_context_lines(repo_str, "sample.txt", Some(":0"), false, 1, 3)
            .expect_err("colon revision must be rejected");
        assert!(err.message().contains("Invalid revision"));
    }
}
