// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Discarding the changes of several files at once, with a way back.
//!
//! [`plan`] lists what a discard would take from one checkout, and
//! [`discard_with`] takes exactly what the person was shown: each file as it
//! was listed, or nothing at all.
//!
//! The files are not deleted. One `git stash push -u` takes them, so changed
//! files go back to the index, new files leave the folder, and all of it is one
//! entry of the stash list that Apply brings back.
//!
//! That entry is only exact while the index holds nothing of a file's own, so a
//! file with staged changes is named and left. So are a repository of its own
//! and a tracked file that an ignore rule matches, which `git stash push` cannot
//! take. While the index holds a conflict or a file only marked to be added,
//! `git stash push` saves nothing at all, so the whole discard is refused.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_text, sandbox_join, validate_repo,
};
use crate::engine::git_reader::{parse_status_records, RawStatusRecord};
use crate::engine::git_writer::{
    worktree_mutation_lock, GitWriter, StashSaveOptions, MAX_INDEX_ARGV_BYTES,
};
use crate::engine::process::plain_path_text;
use crate::engine::restore_loss::content_id;
use crate::engine::stash::{self, file_in_place_of_folder, Made, PushError};
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;

/// The most files one discard takes. Each is judged on its own.
pub const MAX_DISCARD_FILES: usize = 200;

/// Files named in a refusal; the rest are counted.
const NAMED: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscardKind {
    Modified,
    Deleted,
    /// Not in Git: discarding removes the file from the folder.
    New,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscardFile {
    pub path: String,
    pub kind: DiscardKind,
    /// The kind and content of the file as listed.
    pub token: String,
}

/// A changed file that a discard does not take, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeftFile {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscardPlan {
    /// The folder of the checkout the files are in.
    pub checkout: String,
    pub files: Vec<DiscardFile>,
    pub left: Vec<LeftFile>,
}

/// One file of a plan, as the person confirmed it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ShownFile {
    pub path: String,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Discarded {
    pub discarded: usize,
    pub new_files: usize,
    /// The stash entry that holds what was taken.
    pub stash_message: String,
    /// `None` when more than one new entry could be this one.
    pub stash_oid: Option<String>,
    /// Other files had staged changes, which the entry holds too.
    pub holds_staged: bool,
    /// Files Git still reports as changed afterwards; `None` when that could
    /// not be asked.
    pub remaining: Option<Vec<String>>,
}

/// What a discard of this checkout would take: every unstaged change, or with
/// `new_only` only the files that are not in Git.
pub fn plan(repo_path: &str, new_only: bool) -> Result<DiscardPlan, CommandError> {
    let repo = validate_repo(repo_path)?;
    let Look {
        mut changed,
        mut left,
        ..
    } = look(&repo)?;
    if new_only {
        changed.retain(|file| file.kind == DiscardKind::New);
        left.clear();
    }
    // Before any file is read.
    within_limits(changed.iter().map(|file| file.path.as_str()))?;
    let files = changed
        .iter()
        .map(|file| listed(&repo, file))
        .collect::<Result<_, _>>()?;
    Ok(DiscardPlan {
        checkout: plain_path_text(&repo.to_string_lossy()),
        files,
        left,
    })
}

/// What a discard of one path would take: the file, or every changed file of a
/// folder. What cannot go to a stash entry is in `left` with the reason; with
/// nothing in `files`, discarding the path has no way back.
pub fn plan_path(repo_path: &str, path: &str) -> Result<DiscardPlan, CommandError> {
    let repo = validate_repo(repo_path)?;
    sandbox_join(&repo, path)?;
    let folder = path.trim_end_matches('/');
    let inside = |path: &str| path.trim_end_matches('/') == folder || is_under(path, folder);
    let mut plan = DiscardPlan {
        checkout: plain_path_text(&repo.to_string_lossy()),
        files: Vec::new(),
        left: Vec::new(),
    };
    let records = status_records(&repo)?;
    if !records
        .iter()
        .any(|record| record.work_status != ' ' && inside(&record.path))
    {
        return Ok(plan);
    }
    if let Err(why) = can_stash(&repo, &records, path) {
        plan.left.push(LeftFile {
            path: path.to_string(),
            reason: why.into_message(),
        });
        return Ok(plan);
    }
    let Look {
        mut changed,
        mut left,
        ..
    } = sorted_out(&repo, &records)?;
    changed.retain(|file| inside(&file.path));
    left.retain(|file| inside(&file.path));
    within_limits(changed.iter().map(|file| file.path.as_str()))?;
    plan.files = changed
        .iter()
        .map(|file| listed(&repo, file))
        .collect::<Result<_, _>>()?;
    plan.left = left;
    Ok(plan)
}

/// Whether `git stash push` would take `path` now, as far as can be told
/// without writing.
fn can_stash(repo: &Path, records: &[RawStatusRecord], path: &str) -> Result<(), CommandError> {
    GitWriter::refuse_if_parked(repo, "stash")?;
    refuse_blocked_index(records)?;
    if !git_captured(repo, &["rev-parse", "-q", "--verify", "HEAD"])?.success {
        return Err("This repository has no commit yet, and Git cannot stash without one.".into());
    }
    stash::refuse_push(repo, &[path.to_string()], true)
}

/// Whether `path` names a folder, which is discarded file by file.
pub fn is_folder(repo_path: &str, path: &str) -> Result<bool, CommandError> {
    let repo = validate_repo(repo_path)?;
    let on_disk = sandbox_join(&repo, path)?;
    Ok(std::fs::symlink_metadata(on_disk).is_ok_and(|meta| meta.is_dir()))
}

/// The files that discarding `folder` would take, for [`discard_with`]. All of
/// the folder's changes or none: one file it cannot take refuses the folder.
pub fn in_folder(repo_path: &str, folder: &str) -> Result<Vec<ShownFile>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let folder = folder.trim_end_matches('/');
    let inside = |path: &str| path == folder || is_under(path, folder);
    let Look {
        mut changed, left, ..
    } = look(&repo)?;
    if let Some(left) = left.iter().find(|file| inside(&file.path)) {
        return Err(format!(
            "Nothing was discarded: {folder} holds {}, and {}.",
            left.path, left.reason
        )
        .into());
    }
    changed.retain(|file| inside(&file.path));
    within_limits(changed.iter().map(|file| file.path.as_str()))?;
    let files = changed
        .iter()
        .map(|file| {
            listed(&repo, file).map(|file| ShownFile {
                path: file.path,
                token: file.token,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if files.is_empty() {
        return Err(format!("Nothing to discard in {folder}").into());
    }
    Ok(files)
}

/// Stashes exactly `shown`, or nothing. `judge_file` is asked about every file
/// with `delete` for a new one and `modify` for the others, and `judge_line`
/// about the command, all before anything is written.
pub fn discard_with<J, G, V>(
    repo_path: &str,
    shown: &[ShownFile],
    mut judge_file: J,
    judge_line: G,
) -> Result<(Vec<V>, Discarded), CommandError>
where
    J: FnMut(&str, &'static str) -> Result<V, CommandError>,
    G: FnOnce(&GateArgv<'_>) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let mut seen = HashSet::new();
    let shown: Vec<&ShownFile> = shown
        .iter()
        .filter(|file| seen.insert(file.path.as_str()))
        .collect();
    if shown.is_empty() {
        return Err("No files were selected".into());
    }
    within_limits(shown.iter().map(|file| file.path.as_str()))?;

    let lock = worktree_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    GitWriter::refuse_if_parked(&repo, "discard")?;

    let Look {
        changed: now,
        staged: holds_staged,
        ..
    } = look(&repo)?;
    let mut kinds = Vec::with_capacity(shown.len());
    let mut changed = Vec::new();
    for file in &shown {
        // Only the files that were shown are read.
        let current = match now.iter().find(|current| current.path == file.path) {
            Some(current) => Some(listed(&repo, current)?),
            None => None,
        };
        match current {
            Some(current) if current.token == file.token => kinds.push(current.kind),
            _ => changed.push(file.path.as_str()),
        }
    }
    if !changed.is_empty() {
        return Err(format!(
            "Nothing was discarded: {} changed after the list was shown. Look again, then discard.",
            named(&changed)
        )
        .into());
    }

    let mut verdicts = Vec::with_capacity(shown.len() + 1);
    for (file, kind) in shown.iter().zip(&kinds) {
        let op = if *kind == DiscardKind::New {
            "delete"
        } else {
            "modify"
        };
        verdicts.push(judge_file(&file.path, op).map_err(|error| {
            error.wrap(|why| format!("Nothing was discarded. {}: {why}", file.path))
        })?);
    }

    let message = format!(
        "Waylode discard: {} from {}",
        counted(shown.len()),
        plain_path_text(&repo.to_string_lossy())
    );
    let options = StashSaveOptions {
        include_untracked: true,
        keep_index: false,
        paths: shown.iter().map(|file| file.path.clone()).collect(),
        staged_only: false,
    };
    let argv = options.argv(Some(&message));
    verdicts.push(judge_line(&argv.line())?);

    let words: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let stash_oid = match stash::push(&repo, &words, &options.paths, Some(&message)) {
        Ok((_, Made::One(oid))) => Some(oid),
        Ok((_, Made::Unsure)) => None,
        Ok((_, Made::Nothing)) => {
            return Err(
                "No new stash entry from this discard was found. Check the files and \
                        the Stash list before going on."
                    .into(),
            )
        }
        Err(PushError::Refused(error) | PushError::NothingSaved(error)) => {
            return Err(error.wrap(|why| format!("Nothing was discarded: {why}")))
        }
        Err(PushError::Saved(error)) => return Err(error),
    };

    // The discard has happened: a status that cannot be read is not its failure.
    let remaining = look(&repo).ok().map(|after| {
        shown
            .iter()
            .filter(|file| after.changed.iter().any(|left| left.path == file.path))
            .map(|file| file.path.clone())
            .collect()
    });
    Ok((
        verdicts,
        Discarded {
            discarded: shown.len(),
            new_files: kinds
                .iter()
                .filter(|kind| **kind == DiscardKind::New)
                .count(),
            stash_message: message,
            stash_oid,
            holds_staged,
            remaining,
        },
    ))
}

fn counted(files: usize) -> String {
    format!("{files} {}", if files == 1 { "file" } else { "files" })
}

fn named(paths: &[&str]) -> String {
    let mut text = paths[..paths.len().min(NAMED)].join(", ");
    if paths.len() > NAMED {
        text.push_str(&format!(" and {} more", paths.len() - NAMED));
    }
    text
}

/// One discard is one `git stash push`, so it takes a bounded number of files
/// whose names fit one command line.
fn within_limits<'a>(paths: impl Iterator<Item = &'a str>) -> Result<(), CommandError> {
    let (mut files, mut bytes) = (0usize, 0usize);
    for path in paths {
        files += 1;
        bytes += ":(literal)".len() + path.len() + 1;
    }
    if files > MAX_DISCARD_FILES {
        return Err(format!(
            "Nothing was discarded: {files} files were selected, and one discard takes at most \
             {MAX_DISCARD_FILES}."
        )
        .into());
    }
    if bytes > MAX_INDEX_ARGV_BYTES {
        return Err(format!(
            "Nothing was discarded: the names of the {files} selected files take {bytes} bytes, \
             and one discard takes at most {MAX_INDEX_ARGV_BYTES}."
        )
        .into());
    }
    Ok(())
}

/// One file a discard can take, before its content is read.
struct Changed {
    path: String,
    kind: DiscardKind,
}

struct Look {
    /// What a discard takes, sorted by path.
    changed: Vec<Changed>,
    left: Vec<LeftFile>,
    /// The index differs from `HEAD`. Every stash entry records the whole index.
    staged: bool,
}

/// Every unstaged change of the checkout, sorted into what a discard takes and
/// what it leaves. Reads no file's content.
fn look(repo: &Path) -> Result<Look, CommandError> {
    let records = status_records(repo)?;
    refuse_blocked_index(&records)
        .map_err(|error| error.wrap(|why| format!("Nothing was discarded: {why}")))?;
    sorted_out(repo, &records)
}

fn status_records(repo: &Path) -> Result<Vec<RawStatusRecord>, CommandError> {
    let status = git_text(
        repo,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
    )?;
    Ok(parse_status_records(status.as_bytes()))
}

/// [`look`], for a status already read.
fn sorted_out(repo: &Path, records: &[RawStatusRecord]) -> Result<Look, CommandError> {
    let deleted: Vec<&str> = records
        .iter()
        .filter(|record| record.work_status == 'D')
        .map(|record| record.path.as_str())
        .collect();
    let ignored = tracked_but_ignored(repo, records)?;

    let mut changed = Vec::new();
    let mut left = Vec::new();
    for record in records {
        let (index, work) = (record.index_status, record.work_status);
        // Staged only: nothing of it is unstaged, so a discard does not touch it.
        if work == ' ' {
            continue;
        }
        let path = record.path.as_str();
        let new = index == '?';
        let reason = if path.contains('\u{FFFD}') {
            Some("its name is not valid text")
        } else if path.ends_with('/') {
            Some("it is a repository of its own")
        } else if !new && index != ' ' {
            Some("it has staged changes as well")
        } else if work == 'D' && file_in_place_of_folder(repo, Path::new(path)).is_some() {
            Some("a file now stands where its folder was")
        } else if ignored.contains(path) {
            Some("an ignore rule matches it although Git tracks it, so Git cannot stash it")
        } else if new && deleted.iter().any(|file| is_under(path, file)) {
            Some("a file that was removed stood where its folder is")
        } else if new && deleted.iter().any(|file| is_under(file, path)) {
            Some("it stands where a tracked folder was")
        } else {
            None
        };
        let kind = match reason {
            Some(reason) => Err(reason),
            None => kind_on_disk(repo, path, new, work)?,
        };
        match kind {
            Ok(kind) => changed.push(Changed {
                path: record.path.clone(),
                kind,
            }),
            Err(reason) => left.push(LeftFile {
                path: record.path.clone(),
                reason: reason.to_string(),
            }),
        }
    }
    changed.sort_by(|a, b| a.path.cmp(&b.path));
    let staged = records
        .iter()
        .any(|record| !matches!(record.index_status, ' ' | '?'));
    Ok(Look {
        changed,
        left,
        staged,
    })
}

/// `git stash push` saves nothing while the index holds a conflict or a file
/// only marked to be added, whichever files it was asked for.
fn refuse_blocked_index(records: &[RawStatusRecord]) -> Result<(), CommandError> {
    for record in records {
        let (index, work) = (record.index_status, record.work_status);
        let why = if index == 'U' || work == 'U' || matches!((index, work), ('A', 'A') | ('D', 'D'))
        {
            "has a merge conflict. Resolve it"
        } else if (index, work) == (' ', 'A') {
            "is only marked to be added (git add -N). Stage or unstage it"
        } else {
            continue;
        };
        return Err(format!(
            "{} {why} first; until then Git cannot stash any file.",
            record.path
        )
        .into());
    }
    Ok(())
}

fn is_under(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// What is at a changed path, or why a discard leaves it.
fn kind_on_disk(
    repo: &Path,
    path: &str,
    new: bool,
    work: char,
) -> Result<Result<DiscardKind, &'static str>, CommandError> {
    Ok(match std::fs::symlink_metadata(sandbox_join(repo, path)?) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && work == 'D' => {
            Ok(DiscardKind::Deleted)
        }
        Err(e) => return Err(format!("Couldn't look at {path}: {e}").into()),
        Ok(meta) if meta.is_dir() => Err("there is a folder or a repository of its own there"),
        Ok(meta) if !meta.is_file() && !meta.file_type().is_symlink() => {
            Err("it is not an ordinary file")
        }
        Ok(_) if new => Ok(DiscardKind::New),
        Ok(_) => Ok(DiscardKind::Modified),
    })
}

/// The listed entry of a file, naming its content as it is now.
fn listed(repo: &Path, file: &Changed) -> Result<DiscardFile, CommandError> {
    let path = file.path.as_str();
    let token = if file.kind == DiscardKind::Deleted {
        "deleted".to_string()
    } else {
        let meta = std::fs::symlink_metadata(sandbox_join(repo, path)?)
            .map_err(|e| format!("Couldn't look at {path}: {e}"))?;
        let content = content_id(repo, path, meta.file_type().is_symlink())?;
        format!("{} {content}", mode(&meta))
    };
    Ok(DiscardFile {
        path: file.path.clone(),
        kind: file.kind,
        token,
    })
}

#[cfg(unix)]
fn mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode()
}

#[cfg(not(unix))]
fn mode(meta: &std::fs::Metadata) -> u32 {
    u32::from(meta.file_type().is_symlink())
}

/// Tracked files with an unstaged change that an ignore rule matches.
fn tracked_but_ignored(
    repo: &Path,
    records: &[RawStatusRecord],
) -> Result<HashSet<String>, CommandError> {
    let mut asked = Vec::new();
    for record in records {
        if record.index_status != '?' && record.work_status != ' ' {
            asked.extend_from_slice(record.path.as_bytes());
            asked.push(0);
        }
    }
    if asked.is_empty() {
        return Ok(HashSet::new());
    }
    let run = git_captured_with_stdin(
        repo,
        &["check-ignore", "--no-index", "-z", "--stdin"],
        &asked,
    )?;
    // 1 means that none of them is.
    if !matches!(run.status_code, 0 | 1) || run.incomplete.is_some() {
        return Err(format!(
            "Git couldn't say which files are ignored: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&run.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
#[path = "discard_tests.rs"]
mod tests;
