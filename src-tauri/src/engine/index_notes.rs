// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Work in a worktree that `git status` does not show, for whoever is about to
//! delete the worktree: files marked so that Git does not compare them, and
//! commits that only the worktree's own submodules hold.

use crate::engine::git_cli::{git, git_captured_with_stdin};
use crate::harness::policy::shell_quote;
use crate::ipc_error::CommandError;
use std::collections::BTreeSet;
use std::path::Path;

/// How many files an error names itself.
const NAMED_FILES: usize = 10;

pub(crate) fn stderr_of(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .trim()
        .chars()
        .take(500)
        .collect()
}

pub(crate) fn named(files: &[&str]) -> String {
    let shown = files
        .iter()
        .take(NAMED_FILES)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    match files.len().saturating_sub(NAMED_FILES) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// Whether the record holds repositories of submodules. Their commits are
/// nowhere else for sure, and go with the record.
pub(crate) fn has_submodule_repositories(record: &Path) -> Result<bool, String> {
    match std::fs::read_dir(record.join("modules")) {
        Ok(mut entries) => Ok(entries.next().is_some()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("its submodules could not be looked at: {e}")),
    }
}

/// Whether commits may exist only in the submodules of `worktree`, whose record
/// is `record`: in their repositories, which go with the record, or in one that
/// is still in its own folder.
pub(crate) fn submodules_may_hold_work(worktree: &Path, record: &Path) -> Result<bool, String> {
    if has_submodule_repositories(record)? {
        return Ok(true);
    }
    for path in &index_notes(worktree)?.submodules {
        match std::fs::read_dir(worktree.join(path)) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Ok(true);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(e) => return Err(format!("its submodule {path} could not be looked at: {e}")),
        }
    }
    Ok(false)
}

/// How to keep the commits of a worktree's submodules and then remove it, with
/// all that the removal takes. A submodule is normally not on a branch, so a
/// plain `git push` in it fails.
pub(crate) fn submodule_advice(worktree_text: &str) -> String {
    format!(
        "Push them from inside each submodule, for example with \
         `git push origin HEAD:refs/heads/<name>`, or copy them. Then remove the worktree yourself \
         with `git worktree remove --force {}`. This also deletes all uncommitted, untracked and \
         ignored files in this worktree; copy or commit them first.",
        shell_quote(worktree_text)
    )
}

/// What the index alone knows and `git status` does not show.
#[derive(Default)]
pub(crate) struct IndexNotes {
    /// Paths of submodules.
    pub submodules: BTreeSet<String>,
    /// Entries Git was told not to compare, and that differ on the disk.
    pub hidden: Vec<String>,
    /// Entries marked assume-unchanged and not skip-worktree.
    pub assumed: BTreeSet<String>,
}

/// Reads the index for submodules, which a setting can hide from `git status`,
/// and for entries marked assume-unchanged or skip-worktree, which it never
/// compares. One that is skipped and not on the disk is an ordinary sparse
/// checkout and no change.
pub(crate) fn index_notes(worktree: &Path) -> Result<IndexNotes, String> {
    let listed =
        git(worktree, &["ls-files", "-s", "-v", "-z"]).map_err(CommandError::into_message)?;
    let mut notes = IndexNotes::default();
    let mut compare: Vec<(String, String)> = Vec::new();
    for line in listed.split(|byte| *byte == 0).filter(|l| !l.is_empty()) {
        let unreadable = || "its index lists something Waylode cannot read".to_string();
        let tab = line
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(unreadable)?;
        let about = std::str::from_utf8(&line[..tab]).map_err(|_| unreadable())?;
        let fields: Vec<&str> = about.split(' ').collect();
        let [tag, mode, oid, _stage] = fields.as_slice() else {
            return Err(unreadable());
        };
        let assumed = tag.starts_with(|c: char| c.is_ascii_lowercase());
        let skipped = tag.eq_ignore_ascii_case("s");
        let submodule = *mode == "160000";
        if !(assumed || skipped || submodule) {
            continue;
        }
        let path = std::str::from_utf8(&line[tab + 1..])
            .map_err(|_| "it has a marked file whose name is not text".to_string())?
            .to_string();
        if submodule {
            notes.submodules.insert(path);
            continue;
        }
        if assumed && !skipped {
            notes.assumed.insert(path.clone());
        }
        let meta = match std::fs::symlink_metadata(worktree.join(&path)) {
            Ok(meta) => meta,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                if !skipped {
                    notes.hidden.push(path);
                }
                continue;
            }
            Err(e) => return Err(format!("{path} cannot be read: {e}")),
        };
        // The list of names below has one per line, and a quote starts a quoted
        // one. Those, and anything that is not a plain file, count as changed.
        if !meta.is_file()
            || path.contains('\n')
            || path.starts_with('"')
            || is_executable(&meta).is_some_and(|on| on != (*mode == "100755"))
        {
            notes.hidden.push(path);
        } else {
            compare.push((path, (*oid).to_string()));
        }
    }
    if compare.is_empty() {
        return Ok(notes);
    }
    let names: String = compare
        .iter()
        .map(|(path, _)| format!("{path}\n"))
        .collect();
    let run = git_captured_with_stdin(
        worktree,
        &["hash-object", "--stdin-paths"],
        names.as_bytes(),
    )
    .map_err(CommandError::into_message)?;
    let hashed = String::from_utf8_lossy(&run.stdout);
    let on_disk: Vec<&str> = hashed.lines().collect();
    if !run.success || on_disk.len() != compare.len() {
        return Err(format!(
            "files marked unchanged could not be compared: {}",
            stderr_of(&run.stderr)
        ));
    }
    for ((path, oid), now) in compare.into_iter().zip(on_disk) {
        if oid != now {
            notes.hidden.push(path);
        }
    }
    Ok(notes)
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> Option<bool> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode() & 0o100 != 0)
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> Option<bool> {
    None
}
