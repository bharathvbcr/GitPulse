// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What restoring one file from history would destroy in the working tree.
//!
//! `git restore --source` replaces whatever stands at the path without a word:
//! an ignored file, a whole folder, a file hidden behind assume-unchanged, one
//! that differs only in case on a disk that ignores it. A status listing shows
//! none of these, so the path itself is looked at, with `lstat` and a listing
//! of its folder. Waylode never opens the file: closing a live SQLite database
//! would drop this process's locks on it. Git, a process of its own, reads it.

use std::ffi::OsStr;
use std::fs::Metadata;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::engine::git_cli::{git_captured, git_captured_with_stdin_timeout, git_text};
use crate::ipc_error::CommandError;

/// Long enough for a file of several gigabytes; past it the restore is refused.
const HASH_TIMEOUT: Duration = Duration::from_secs(30);

/// What a restore would overwrite, for a person to confirm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestoreLoss {
    /// The file as it is called on disk, which may differ in case.
    pub path: String,
    /// The index or `HEAD` holds this very content.
    pub saved: bool,
    pub tracked: bool,
    pub ignored: bool,
    /// Names the kind, content and name of what is there. The restore runs
    /// only with the token of what it finds.
    pub token: String,
}

/// `None` when nothing is lost: no entry at the path, or content Git has under
/// that name. `Err` when the restore must not run at all: a folder or special
/// file is there, or the check could not finish.
pub(crate) fn check(repo: &Path, file_path: &str) -> Result<Option<RestoreLoss>, CommandError> {
    look(repo, file_path).map_err(|e| e.wrap(|why| format!("Nothing was restored: {why}")))
}

/// Refuses unless `commit` (or its first parent) holds a file at `file_path`.
/// `git restore` takes a tracked file its source does not have for one to
/// delete, and reports success.
pub(crate) fn require_source(
    repo: &Path,
    commit: &str,
    parent: bool,
    file_path: &str,
) -> Result<(), CommandError> {
    let source = format!("{commit}{}", if parent { "^" } else { "" });
    // The plumbing command matches the path as it stands, never as a pattern.
    let listed = git_text(repo, &["ls-tree", "-z", &source, "--", file_path])?;
    let is_file = |entry: &str| {
        entry.split_once('\t').is_some_and(|(facts, path)| {
            path == file_path && facts.split(' ').nth(1) == Some("blob")
        })
    };
    if listed.split('\0').any(is_file) {
        return Ok(());
    }
    let short = &commit[..commit.len().min(8)];
    Err(if parent {
        format!(
            "Nothing was changed: {file_path} did not exist before commit {short}, so there is \
             no earlier version"
        )
    } else {
        format!("Nothing was changed: commit {short} has no file {file_path}")
    }
    .into())
}

fn look(repo: &Path, file_path: &str) -> Result<Option<RestoreLoss>, CommandError> {
    let names: Vec<&OsStr> = Path::new(file_path)
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    let Some((name, folders)) = names.split_last() else {
        return Err("the path names no file".into());
    };
    let mut folder = PathBuf::new();
    for part in folders {
        folder.push(part);
        match entry_at(&repo.join(&folder))? {
            None => return Ok(None),
            Some(meta) if meta.is_dir() => {}
            Some(_) => {
                return Err(format!(
                    "{} is not a folder. Move or rename it first",
                    folder.display()
                )
                .into())
            }
        }
    }
    let Some(meta) = entry_at(&repo.join(&folder).join(name))? else {
        return Ok(None);
    };
    if meta.is_dir() {
        return Err(format!("there is a folder at {file_path}. Move or rename it first").into());
    }
    let link = meta.file_type().is_symlink();
    if !link && !meta.is_file() {
        return Err(format!("{file_path} is not an ordinary file. Move or rename it first").into());
    }

    let real_name = name_on_disk(&repo.join(&folder), name, &meta)?;
    let on_disk = folder.join(&real_name);
    let path = on_disk
        .components()
        .filter_map(|part| part.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/");
    let content = content_id(repo, &path, link)?;

    let in_index = git_text(
        repo,
        &["ls-files", "-s", "-z", "--", &format!(":(literal){path}")],
    )?;
    let in_head = git_captured(repo, &["ls-tree", "-z", "HEAD", "--", &path])?;
    if in_head.incomplete.is_some() {
        return Err("git ls-tree was cut short".into());
    }
    // Without a first commit there is no HEAD, so no entry either.
    let in_head = String::from_utf8_lossy(&in_head.stdout);
    let entries: Vec<&str> = in_index
        .split('\0')
        .chain(in_head.split('\0'))
        .filter_map(|line| line.split_once('\t'))
        .filter(|(_, entry)| *entry == path)
        .map(|(facts, _)| facts)
        .collect();
    let mode = if link { "120000 " } else { "100" };
    let saved = entries
        .iter()
        .any(|facts| facts.starts_with(mode) && facts.split(' ').any(|fact| fact == content));
    if saved && real_name.as_os_str() == *name {
        return Ok(None);
    }
    let ignored = git_captured(repo, &["check-ignore", "-q", "--", &path])?;
    Ok(Some(RestoreLoss {
        saved,
        tracked: !entries.is_empty(),
        ignored: ignored.success,
        token: format!("{} {content} {path}", if link { "link" } else { "file" }),
        path,
    }))
}

fn entry_at(path: &Path) -> Result<Option<Metadata>, CommandError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot look at {}: {e}", path.display()).into()),
    }
}

/// How the folder itself spells the entry that `name` found.
fn name_on_disk(
    folder: &Path,
    name: &OsStr,
    found: &Metadata,
) -> Result<std::ffi::OsString, CommandError> {
    let unreadable = |e| CommandError::from(format!("cannot list {}: {e}", folder.display()));
    let mut other = None;
    for entry in std::fs::read_dir(folder).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let listed = entry.file_name();
        if listed == *name {
            return Ok(listed);
        }
        if is_entry(&entry, name, found) {
            other = Some(listed);
        }
    }
    other.ok_or_else(|| format!("{} changed while it was read", folder.display()).into())
}

#[cfg(unix)]
fn is_entry(entry: &std::fs::DirEntry, _name: &OsStr, found: &Metadata) -> bool {
    use std::os::unix::fs::{DirEntryExt, MetadataExt};
    entry.ino() == found.ino()
}

#[cfg(not(unix))]
fn is_entry(entry: &std::fs::DirEntry, name: &OsStr, _found: &Metadata) -> bool {
    entry.file_name().to_string_lossy().to_lowercase() == name.to_string_lossy().to_lowercase()
}

/// The object id Git would give what is at `path`, without storing it.
pub(crate) fn content_id(repo: &Path, path: &str, link: bool) -> Result<String, CommandError> {
    let (args, stdin) = if link {
        // Git hashes a link's target text; given the path it would follow it.
        let target = std::fs::read_link(repo.join(path))
            .map_err(|e| format!("cannot read the link {path}: {e}"))?;
        (
            vec!["hash-object", "--stdin"],
            target.as_os_str().as_encoded_bytes().to_vec(),
        )
    } else {
        (vec!["hash-object", "--", path], Vec::new())
    };
    let run = git_captured_with_stdin_timeout(repo, &args, &stdin, HASH_TIMEOUT)?;
    let id = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if !run.success || run.incomplete.is_some() || id.is_empty() {
        return Err(format!(
            "Git could not read {path} in time or at all. {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(id)
}

#[cfg(test)]
#[path = "restore_loss_tests.rs"]
mod tests;
