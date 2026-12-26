// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`ExplorerBackend`] over a Git repository, through `waylode_lib`.
//!
//! Saving goes through `engine::file_save::save_file`, the app's own guarded
//! save: it asks the write gate, records the change and refuses to replace
//! bytes the draft was not made from. The unguarded writers `waylode_lib` also
//! exports must not stand in for it.

use std::collections::HashMap;
use std::path::Path;

use waylode_explorer::formats::{self, FilePreview};
use waylode_explorer::margin::BlameLine;
use waylode_explorer::tree::FileStatus;
use waylode_lib::engine::agent_bus::{self, MessageOrigin};
use waylode_lib::engine::file_commits::get_file_history;
use waylode_lib::engine::file_save::save_file;
use waylode_lib::engine::git_cli::FileWriteError;
use waylode_lib::engine::git_reader::{self, FileBlob, GitReader};
use waylode_lib::repository_trust;

use super::backend::{
    AgentTarget, AtHead, ExplorerBackend, FileChange, FileChangeKind, FileContent, HighlightSpan,
    HistoryEntry, HistoryPage, PatchText, SaveError, Saved,
};
use super::text::decode_base64;

/// The name of the checked-out commit.
const HEAD: &str = "HEAD";

pub struct WaylodeExplorerBackend {
    repo: String,
}

impl WaylodeExplorerBackend {
    pub fn new(repo: impl Into<String>) -> Self {
        Self { repo: repo.into() }
    }

    fn patch(&self, path: &str, staged: bool) -> Result<PatchText, String> {
        let payload = GitReader::get_file_diff(&self.repo, path, staged, false)
            .map_err(|error| error.message().to_string())?;
        Ok(PatchText {
            truncated: payload.truncated.then(|| {
                payload
                    .truncation_reason
                    .unwrap_or_else(|| "the patch is too large".to_string())
            }),
            text: payload.text,
        })
    }

    /// Reads what HEAD has for a file. A file staged under a new name is there
    /// only under its old one. When the read fails, the file's history says
    /// whether HEAD has it at all; the error's wording is not looked at.
    fn at_head<T>(
        &self,
        path: &str,
        read: impl Fn(&str) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let failure = match read(path) {
            Ok(found) => return Ok(Some(found)),
            Err(failure) => failure,
        };
        let statuses = GitReader::get_status(&self.repo).unwrap_or_default();
        let renamed = statuses.into_iter().find(|file| file.path == path);
        if let Some(old) = renamed.and_then(|file| file.old_path) {
            return read(&old).map(Some);
        }
        match get_file_history(&self.repo, path, None, Some(1), None) {
            Ok(page) if page.entries.is_empty() && !page.shallow => Ok(None),
            Ok(page) if page.entries.first().is_some_and(|e| e.change == "deleted") => Ok(None),
            _ => Err(failure),
        }
    }

    fn blame(&self, path: &str, revision: &str) -> Result<Vec<BlameLine>, String> {
        let lines = GitReader::get_file_blame(&self.repo, path, Some(revision))
            .map_err(|error| error.message().to_string())?;
        Ok(lines
            .into_iter()
            .map(|line| BlameLine {
                commit: line.commit_id,
                author: line.author_name,
                timestamp: line.timestamp,
                content: line.content,
                previous: line.previous_commit.zip(line.previous_path),
            })
            .collect())
    }
}

/// A blob as the editor shows it.
fn content_of(blob: FileBlob) -> Result<FileContent, String> {
    if let Some(text) = blob.text {
        return Ok(FileContent::Text {
            text,
            base: blob.disk_base,
            read_only: (blob.invalid_utf8_bytes > 0).then(|| {
                format!(
                    "{} bytes are not valid UTF-8 and are shown as \u{fffd}.",
                    blob.invalid_utf8_bytes
                )
            }),
        });
    }
    let bytes = decode_base64(blob.base64.as_deref().unwrap_or_default())
        .ok_or("The file's content could not be decoded.")?;
    Ok(if blob.is_image {
        FileContent::Image {
            mime: blob.mime,
            bytes,
        }
    } else {
        FileContent::Binary {
            mime: blob.mime,
            size: bytes.len(),
        }
    })
}

/// Git's two status letters as the one state a tree row shows: the
/// working-tree letter if there is one, otherwise what is staged.
fn tree_status(file: &git_reader::FileStatus) -> Option<FileStatus> {
    if file.is_conflicted {
        return Some(FileStatus::Conflicted);
    }
    let code = file.status_code.trim();
    [code.chars().last(), code.chars().next()]
        .into_iter()
        .flatten()
        .find_map(|letter| match letter {
            '?' => Some(FileStatus::Untracked),
            '!' => Some(FileStatus::Ignored),
            'A' | 'C' => Some(FileStatus::Added),
            'R' => Some(FileStatus::Renamed),
            'M' | 'T' => Some(FileStatus::Modified),
            'D' => Some(FileStatus::Deleted),
            'U' => Some(FileStatus::Conflicted),
            _ => None,
        })
}

/// The name `waylode_lib::syntax` knows a file's language by.
fn language_key(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((_, extension)) => extension,
        None => name,
    }
}

impl ExplorerBackend for WaylodeExplorerBackend {
    fn name(&self) -> String {
        Path::new(&self.repo)
            .file_name()
            .map_or_else(|| self.repo.clone(), |n| n.to_string_lossy().into_owned())
    }

    fn list_files(&self) -> Result<Vec<String>, String> {
        GitReader::list_repo_files(&self.repo).map_err(|error| error.message().to_string())
    }

    fn statuses(&self) -> Result<HashMap<String, FileStatus>, String> {
        let files =
            GitReader::get_status(&self.repo).map_err(|error| error.message().to_string())?;
        Ok(files
            .into_iter()
            .filter_map(|file| Some((file.path.clone(), tree_status(&file)?)))
            .collect())
    }

    fn read(&self, path: &str) -> Result<FileContent, String> {
        let blob = GitReader::get_file_blob(&self.repo, path, None)
            .map_err(|error| error.message().to_string())?;
        content_of(blob)
    }

    fn save(
        &self,
        path: &str,
        text: &str,
        base: Option<&str>,
        overwrite: bool,
    ) -> Result<Saved, SaveError> {
        // Without a base the engine takes whatever is on disk. Only a person
        // who was shown a conflict may ask for that, and a conflict names one.
        let Some(base) = base else {
            return Err(SaveError::Refused(
                "This file was opened without a version to save against. Reload it first."
                    .to_string(),
            ));
        };
        match save_file(&self.repo, path, text, Some(base), overwrite) {
            Ok(done) => Ok(Saved {
                base: done.saved.disk_base,
                // Without a gate to ask, the save went ahead unchecked, and
                // must not look approved.
                note: (!done.policy.checked).then(|| {
                    let why = match done.policy.detail.trim_end_matches('.') {
                        "" => "no check was available",
                        detail => detail,
                    };
                    format!("Saved, but not checked against this project's rules: {why}.")
                }),
            }),
            Err(FileWriteError::ChangedOnDisk {
                message, actual, ..
            }) => Err(SaveError::ChangedOnDisk { message, actual }),
            Err(error) => Err(SaveError::Refused(error.message().to_string())),
        }
    }

    fn change_since_head(&self, path: &str) -> Result<FileChange, String> {
        Ok(FileChange {
            staged: self.patch(path, true)?,
            unstaged: self.patch(path, false)?,
        })
    }

    fn text_at_head(&self, path: &str) -> Result<AtHead<String>, String> {
        let blob = self.at_head(path, |path| {
            GitReader::get_file_blob_view(&self.repo, path, Some(HEAD))
                .map_err(|error| error.message().to_string())
        })?;
        Ok(match blob.map(|blob| blob.text) {
            None => AtHead::NotCommitted,
            Some(None) => AtHead::NotText,
            Some(Some(text)) => AtHead::Is(text),
        })
    }

    fn blame_at_head(&self, path: &str) -> Result<AtHead<Vec<BlameLine>>, String> {
        let lines = self.at_head(path, |path| self.blame(path, HEAD))?;
        Ok(lines.map_or(AtHead::NotCommitted, AtHead::Is))
    }

    fn blame_at(&self, path: &str, commit: &str) -> Result<Vec<BlameLine>, String> {
        self.blame(path, commit)
    }

    fn read_at(&self, path: &str, commit: &str) -> Result<FileContent, String> {
        let blob = GitReader::get_file_blob_view(&self.repo, path, Some(commit))
            .map_err(|error| error.message().to_string())?;
        content_of(blob)
    }

    fn history(
        &self,
        path: &str,
        revision: Option<&str>,
        skip: usize,
        limit: usize,
    ) -> Result<HistoryPage, String> {
        let (limit, skip) = (u32::try_from(limit), u32::try_from(skip));
        let skip = skip.map_err(|_| "This history is too long to read further.")?;
        let page = get_file_history(&self.repo, path, revision, limit.ok(), Some(skip))
            .map_err(|error| error.message().to_string())?;
        Ok(HistoryPage {
            entries: page
                .entries
                .into_iter()
                .map(|entry| HistoryEntry {
                    commit: entry.commit_id,
                    author: entry.author,
                    timestamp: entry.timestamp,
                    summary: entry.summary,
                    path: entry.path,
                    previous_path: entry.previous_path,
                    change: match entry.change.as_str() {
                        "added" => FileChangeKind::Added,
                        "deleted" => FileChangeKind::Deleted,
                        "renamed" => FileChangeKind::Renamed,
                        "copied" => FileChangeKind::Copied,
                        "type_changed" => FileChangeKind::TypeChanged,
                        _ => FileChangeKind::Modified,
                    },
                    counts: entry.additions.zip(entry.deletions),
                })
                .collect(),
            has_more: page.has_more,
            revision: page.revision,
            shallow: page.shallow,
        })
    }

    fn commit_summary(&self, commit: &str) -> Result<String, String> {
        GitReader::get_commit_details(&self.repo, commit)
            .map(|details| details.summary)
            .map_err(|error| error.message().to_string())
    }

    fn highlight(&self, path: &str, text: &str) -> Result<Vec<HighlightSpan>, String> {
        let spans = waylode_lib::syntax::highlight(language_key(path), text)?;
        Ok(spans
            .into_iter()
            .map(|span| HighlightSpan {
                start: span.start,
                end: span.end,
                kind: span.kind,
            })
            .collect())
    }

    fn preview(&self, path: &str) -> Result<FilePreview, String> {
        let blob = GitReader::get_file_blob_view(&self.repo, path, None)
            .map_err(|error| error.message().to_string())?;
        let bytes = match (blob.text, blob.base64) {
            (Some(text), _) => text.into_bytes(),
            (None, data) => decode_base64(&data.unwrap_or_default())
                .ok_or("The file's content could not be decoded.")?,
        };
        Ok(formats::preview(path, &bytes))
    }

    fn agents(&self) -> Result<Vec<AgentTarget>, String> {
        let peers = agent_bus::list_reconciled_peers(&self.repo)
            .map_err(|error| error.message().to_string())?;
        Ok(peers
            .into_iter()
            // An exited session never reads its messages.
            .filter(|peer| peer.liveness != "exited")
            .map(|peer| {
                let record = peer.record;
                let mut label = record.provider;
                if let Some(role) = record.role {
                    label.push_str(&format!(", {role}"));
                }
                if let Some(branch) = record.branch {
                    label.push_str(&format!(" on {branch}"));
                }
                if peer.liveness != "live" {
                    label.push_str(&format!(" ({})", peer.liveness));
                }
                AgentTarget {
                    id: record.peer_id,
                    label,
                }
            })
            .collect())
    }

    fn send_to_agent(&self, agent: &str, text: &str) -> Result<String, String> {
        repository_trust::require(Path::new(&self.repo))
            .map_err(|error| error.message().to_string())?;
        // The view sends only from a click on an agent's name, so this is a
        // person's message, as in the app's own send command.
        agent_bus::post_thread_message(
            &self.repo,
            MessageOrigin::Person,
            "developer",
            Some(agent),
            None,
            "note",
            text,
            None,
        )
        .map_err(|error| error.message().to_string())?;
        Ok("Sent. The agent reads it with its next messages.".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_shows_the_working_tree_state_first() {
        let status = |code: &str, conflicted| {
            tree_status(&git_reader::FileStatus {
                path: "a".to_string(),
                old_path: None,
                status_code: code.to_string(),
                is_staged: false,
                is_conflicted: conflicted,
                additions: 0,
                deletions: 0,
                staged_additions: None,
                staged_deletions: None,
                unstaged_additions: None,
                unstaged_deletions: None,
                warnings: Vec::new(),
            })
        };
        assert_eq!(status("??", false), Some(FileStatus::Untracked));
        assert_eq!(status("M ", false), Some(FileStatus::Modified));
        assert_eq!(status("AM", false), Some(FileStatus::Modified));
        assert_eq!(status("A ", false), Some(FileStatus::Added));
        assert_eq!(status("RD", false), Some(FileStatus::Deleted));
        assert_eq!(status("AA", true), Some(FileStatus::Conflicted));
        assert_eq!(status("", false), None);
    }

    #[test]
    fn a_language_is_named_by_extension_or_whole_name() {
        assert_eq!(language_key("src/a.test.ts"), "ts");
        assert_eq!(language_key("docker.d/Dockerfile"), "Dockerfile");
    }
}
