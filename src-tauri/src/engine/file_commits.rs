// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The commits that changed one file, newest first, followed across renames.
//!
//! One `git log --follow` read. Three things git does here were established by
//! experiment (git 2.43) and shape this module:
//!
//! - **`--skip` and `--max-count` cannot page a followed log.** `--follow`
//!   turns history pruning off, so `--skip` counts commits that never touched
//!   the file, and a skipped rename is never seen, which ends the history
//!   early. Paging therefore counts matching commits here, from the start of
//!   the walk, and stops git as soon as the page and one more are read.
//! - **`--diff-merges=first-parent` breaks the follow.** A merge that brings a
//!   renamed file in looks like the rename itself, so git moves to the old
//!   name before it reaches the branch's own commits. The combined form (`-c`)
//!   does not move the followed path.
//! - **A followed `-c` log prints every merge**, touched or not, some with line
//!   counts. Only a merge whose file differs from *all* its parents has a
//!   combined (`::`) record.
//!
//! - **A followed `-c` log loses a merge that renames the file against its first
//!   parent.** Git compares the second parent under the old name, so the merge
//!   has a rename's line count and no combined record, whether it changed the
//!   file or only carried it in. [`settle`] asks about those merges again,
//!   without `--follow` and with both names.
//!
//! So a merge is listed exactly when plain `git log -- <file>` lists it: when it
//! left the file unlike every parent (both sides changed it, or a conflict was
//! resolved by hand). A merge that only carried one side's version in is left
//! out, because that side's own commits are listed. A listed merge is described
//! against its first parent, as `cmd_get_commit_file_diff` renders it.
//!
//! Git follows one name at a time, in date order. A commit on a parallel branch
//! that changed the file under a name it does not have at that point of the walk
//! is not found.

use crate::engine::git_cli::{
    git_observed, git_text, resolve_git_common_dir, sandbox_join, validate_repo_git_safe,
};
use crate::engine::git_reader::head_is_unborn;
use crate::engine::git_writer::validate_oid_or_revision;
use crate::engine::process::{
    OutputStream, ProcessObserver, DEFAULT_TIMEOUT, MAX_DRAINED_OUTPUT_BYTES,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path};

/// Commits in a page when the caller names no limit.
pub const DEFAULT_LIMIT: u32 = 50;
/// The most commits one page may carry. A larger ask is answered with this many
/// and `has_more`.
pub const MAX_LIMIT: u32 = 200;

/// The last second of the year 9999. Past it neither editor can show a date.
const LAST_TIME: i64 = 253_402_300_799;

const LOG_FORMAT: &str = "--format=%x01%H%x00%aN%x00%at%x00%s%x00";

/// One commit that changed the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHistoryEntry {
    pub commit_id: String,
    pub author: String,
    /// Author time, seconds since the epoch. 0 when the commit has none that
    /// can be read or shown, which both editors call an unknown date.
    pub timestamp: i64,
    pub summary: String,
    /// The file's path in this commit.
    pub path: String,
    /// The path it was renamed or copied from in this commit.
    pub previous_path: Option<String>,
    /// `added`, `modified`, `deleted`, `renamed`, `copied` or `type_changed`.
    pub change: String,
    /// `None` for a binary file, where git counts no lines.
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
}

/// One page of a file's history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHistoryPage {
    pub entries: Vec<FileHistoryEntry>,
    pub has_more: bool,
    /// The commit the walk started at. Asking for the next page from it keeps
    /// the pages in step when the branch moves in between. Absent when the
    /// repository has no commits yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// True when this page reaches the end of a shallow clone's history without
    /// reaching the commit that added the file: older commits may exist that
    /// this repository does not have.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shallow: bool,
}

/// Reads one page of `file_path`'s history from `revision`, or from HEAD.
///
/// No commits yet, an untracked file and a path git has never held are all an
/// empty page. A file since deleted lists its deletion first. A folder, a
/// revision that names no commit and any read git did not finish are errors.
pub fn get_file_history(
    repo_path: &str,
    file_path: &str,
    revision: Option<&str>,
    limit: Option<u32>,
    skip: Option<u32>,
) -> Result<FileHistoryPage, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    // Lexical containment only: the path is looked up in commits, never on disk.
    sandbox_join(&repo, file_path)?;
    let path = tree_path(file_path)?;
    if let Some(revision) = revision {
        validate_oid_or_revision(revision)?;
    }
    let Some(start) = start_commit(&repo, revision)? else {
        return Ok(FileHistoryPage::default());
    };
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let pathspec = format!(":(literal){path}");
    let mut settled = HashMap::new();
    let log = loop {
        let mut log = LogReader::new(&path, skip.unwrap_or(0) as usize, limit);
        log.settled = settled;
        read_log(&repo, &["--follow", &start, "--", &pathspec], &mut log)?;
        if log.doubtful.is_empty() {
            break log;
        }
        let answers = settle(&repo, &log.doubtful)?;
        // Left out is how the walk already counted them.
        if answers.values().all(Option::is_none) {
            break log;
        }
        settled = std::mem::take(&mut log.settled);
        settled.extend(answers);
    };
    if log.matched == 0 && log.saw_folder {
        return Err(format!("File history unavailable: '{path}' is a folder").into());
    }
    let has_more = log.matched > log.skip + log.limit;
    let shallow = !has_more && cut_by_shallow_clone(&repo, log.last.as_ref())?;
    Ok(FileHistoryPage {
        entries: log.entries,
        has_more,
        revision: Some(start),
        shallow,
    })
}

/// Runs one `git log` into `log`: what to read is in `args`, how it is printed
/// is the same for every read here.
fn read_log(repo: &Path, args: &[&str], log: &mut LogReader) -> Result<(), CommandError> {
    let mut argv = vec![
        // A root commit's own diff is what says the file was added there.
        "-c",
        "log.showRoot=true",
        "log",
        "-M",
        "-c",
        "--combined-all-paths",
        "--raw",
        "--numstat",
        "-z",
        LOG_FORMAT,
    ];
    argv.extend(args);
    let run = git_observed(
        repo,
        &argv,
        DEFAULT_TIMEOUT,
        // Nothing but the page is kept of what git prints, and git prints every
        // merge on the way to the file's own commits, however many there are.
        // The time limit is what ends a walk that is too long.
        MAX_DRAINED_OUTPUT_BYTES,
        &mut *log,
    )?;
    // Stopped on purpose with the page in hand: how git ended says nothing.
    if !log.full() && log.failure.is_none() {
        if !run.success && !run.cancelled && run.incomplete.is_none() {
            let why = String::from_utf8_lossy(&run.stderr);
            return Err(format!("File history unavailable: {}", why.trim()).into());
        }
        if run.cancelled {
            return Err("File history unavailable: the read was stopped".into());
        }
        // `log` has been given all of stdout: see `drains_stdout`.
        run.require_complete("File history unavailable: git log")?;
        log.finish();
    }
    match &log.failure {
        Some(why) => Err(format!("File history unavailable: {why}").into()),
        None => Ok(()),
    }
}

/// A merge the followed log could not describe: it renames the file against its
/// first parent, and may or may not have changed it as well.
struct Doubtful {
    commit_id: String,
    path: String,
    old_path: String,
}

/// Merges asked about in one command, which bounds its length.
const SETTLE_AT_ONCE: usize = 100;

/// For each merge, its entry when it left the file unlike every parent, or
/// `None` when it only carried one parent's file in.
fn settle(
    repo: &Path,
    doubtful: &[Doubtful],
) -> Result<HashMap<String, Option<FileHistoryEntry>>, CommandError> {
    let mut by_path: BTreeMap<&str, Vec<&Doubtful>> = BTreeMap::new();
    for merge in doubtful {
        by_path.entry(&merge.path).or_default().push(merge);
    }
    let mut answers = HashMap::new();
    for (path, merges) in by_path {
        for merges in merges.chunks(SETTLE_AT_ONCE) {
            let names: BTreeSet<&str> =
                merges.iter().map(|merge| merge.old_path.as_str()).collect();
            let pathspecs: Vec<String> = std::iter::once(path)
                .chain(names)
                .map(|name| format!(":(literal){name}"))
                .collect();
            let mut args = vec!["--no-walk=unsorted"];
            args.extend(merges.iter().map(|merge| merge.commit_id.as_str()));
            args.push("--");
            args.extend(pathspecs.iter().map(String::as_str));
            let mut log = LogReader::new(path, 0, merges.len());
            read_log(repo, &args, &mut log)?;
            answers.extend(merges.iter().map(|merge| (merge.commit_id.clone(), None)));
            for entry in log.entries {
                answers.insert(entry.commit_id.clone(), Some(entry));
            }
        }
    }
    Ok(answers)
}

/// `file_path` as git spells it in a tree, so records compare equal to it.
fn tree_path(file_path: &str) -> Result<String, CommandError> {
    let parts: Vec<&str> = Path::new(file_path)
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        return Err("Invalid file path".into());
    }
    Ok(parts.join("/"))
}

/// The commit the walk starts at; `None` when HEAD has no commits yet.
fn start_commit(repo: &Path, revision: Option<&str>) -> Result<Option<String>, CommandError> {
    let spec = format!("{}^{{commit}}", revision.unwrap_or("HEAD"));
    match git_text(repo, &["rev-parse", "--verify", &spec]) {
        Ok(oid) => Ok(Some(oid.trim().to_string())),
        Err(error) if revision.is_none() && head_is_unborn(repo, error.message()) => Ok(None),
        Err(error) => Err(error.wrap(|why| {
            let name = revision.unwrap_or("HEAD");
            format!("File history unavailable: '{name}' could not be read as a commit ({why})")
        })),
    }
}

/// Whether a walk that ran out did so at a shallow clone's edge. The edge
/// commits have no parents here, so git shows every file in them as added.
fn cut_by_shallow_clone(
    repo: &Path,
    last: Option<&(String, String)>,
) -> Result<bool, CommandError> {
    let file = resolve_git_common_dir(repo)?.join("shallow");
    let edges = match std::fs::read_to_string(&file) {
        Ok(edges) => edges,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "File history unavailable: cannot tell whether this clone is shallow: {error}"
            )
            .into())
        }
    };
    let mut edges = edges.lines().map(str::trim).filter(|line| !line.is_empty());
    Ok(match last {
        Some((commit, change)) if change == "added" => edges.any(|edge| edge == commit),
        _ => edges.next().is_some(),
    })
}

/// What a raw record says happened to the followed file.
struct Change {
    letter: char,
    source: Option<String>,
    path: String,
    merge: bool,
}

/// A commit as it is being read.
struct Pending {
    commit_id: String,
    author: String,
    timestamp: i64,
    summary: String,
    change: Option<Change>,
    counts: Option<(Option<u64>, Option<u64>)>,
    /// The old name when the file's line count is that of a rename.
    count_source: Option<String>,
}

/// Which NUL-ended token comes next.
enum Expect {
    /// The next commit's marker, a raw record or a count.
    Record,
    /// The rest of a commit's header, after its id.
    Header(Vec<String>),
    /// The paths of a raw record. `wanted` of them, the last one the file's.
    RawPaths {
        letter: char,
        merge: bool,
        wanted: usize,
        paths: Vec<String>,
    },
    /// The old and new path of a renamed file's line count.
    CountPaths {
        counts: (Option<u64>, Option<u64>),
        old: Option<String>,
    },
}

/// Reads the log as it streams, keeping one page and stopping git after it.
struct LogReader {
    /// The file's path at this point of the walk, moved on as git moves it.
    path: String,
    skip: usize,
    limit: usize,
    entries: Vec<FileHistoryEntry>,
    matched: usize,
    /// The last commit counted, and its change.
    last: Option<(String, String)>,
    /// Merges the output did not describe, in the order they were met.
    doubtful: Vec<Doubtful>,
    /// What [`settle`] found out about such merges on an earlier walk.
    settled: HashMap<String, Option<FileHistoryEntry>>,
    saw_folder: bool,
    failure: Option<String>,
    expect: Expect,
    commit: Option<Pending>,
    buffer: Vec<u8>,
}

impl LogReader {
    fn new(path: &str, skip: usize, limit: usize) -> Self {
        Self {
            path: path.to_string(),
            skip,
            limit,
            entries: Vec::new(),
            matched: 0,
            last: None,
            doubtful: Vec::new(),
            settled: HashMap::new(),
            saw_folder: false,
            failure: None,
            expect: Expect::Record,
            commit: None,
            buffer: Vec::new(),
        }
    }

    /// One commit past the page has been read, which settles `has_more`.
    fn full(&self) -> bool {
        self.matched > self.skip + self.limit
    }

    fn fail(&mut self, why: String) {
        self.failure.get_or_insert(why);
    }

    fn token(&mut self, token: &[u8]) {
        match std::mem::replace(&mut self.expect, Expect::Record) {
            Expect::Record => self.record(token),
            Expect::Header(mut fields) => {
                fields.push(String::from_utf8_lossy(token).into_owned());
                if fields.len() < 4 {
                    self.expect = Expect::Header(fields);
                    return;
                }
                let mut fields = fields.into_iter();
                let mut next = || fields.next().unwrap_or_default();
                let (commit_id, author, time, summary) = (next(), next(), next(), next());
                // Git prints nothing for an author line it cannot read a date
                // in. One such commit must not cost the reader the others.
                let timestamp = time.parse().unwrap_or(0);
                self.commit = Some(Pending {
                    commit_id,
                    author,
                    timestamp: if (0..=LAST_TIME).contains(&timestamp) {
                        timestamp
                    } else {
                        0
                    },
                    summary,
                    change: None,
                    counts: None,
                    count_source: None,
                });
            }
            Expect::RawPaths {
                letter,
                merge,
                wanted,
                mut paths,
            } => {
                paths.push(String::from_utf8_lossy(token).into_owned());
                if paths.len() < wanted {
                    self.expect = Expect::RawPaths {
                        letter,
                        merge,
                        wanted,
                        paths,
                    };
                    return;
                }
                let path = paths.pop().unwrap_or_default();
                // The source is the first path: git's old name for a rename, the
                // first parent's name for a merge.
                let source = paths.into_iter().next().filter(|_| "RC".contains(letter));
                self.changed(Change {
                    letter,
                    source,
                    path,
                    merge,
                });
            }
            Expect::CountPaths { counts, old } => {
                let name = String::from_utf8_lossy(token).into_owned();
                if old.is_some() {
                    self.counted(counts, &name, old);
                } else {
                    self.expect = Expect::CountPaths {
                        counts,
                        old: Some(name),
                    };
                }
            }
        }
    }

    fn record(&mut self, token: &[u8]) {
        // Git puts a newline between a commit's header and its records, and an
        // extra NUL after a merge's.
        let token = token.strip_prefix(b"\n").unwrap_or(token);
        let text = String::from_utf8_lossy(token);
        if text.is_empty() {
            return;
        }
        if let Some(commit_id) = text.strip_prefix('\u{1}') {
            self.close_commit();
            self.expect = Expect::Header(vec![commit_id.to_string()]);
        } else if text.starts_with(':') {
            // `:<modes> <ids> <letters>`, one colon and one letter per parent.
            let parents = text.bytes().take_while(|&byte| byte == b':').count();
            let letter = text
                .rsplit(' ')
                .next()
                .and_then(|status| status.chars().next())
                .unwrap_or(' ');
            let wanted = match (parents, letter) {
                (1, 'R' | 'C') => 2,
                (1, _) => 1,
                // `--combined-all-paths`: one per parent, then the merge's own.
                (parents, _) => parents + 1,
            };
            self.expect = Expect::RawPaths {
                letter,
                merge: parents > 1,
                wanted,
                paths: Vec::new(),
            };
        } else {
            let mut fields = text.splitn(3, '\t');
            let (Some(added), Some(deleted), Some(path)) =
                (fields.next(), fields.next(), fields.next())
            else {
                self.fail(format!(
                    "git log wrote a record it does not document: {text:?}"
                ));
                return;
            };
            let counts = (added.parse().ok(), deleted.parse().ok());
            if path.is_empty() {
                self.expect = Expect::CountPaths { counts, old: None };
            } else {
                self.counted(counts, path, None);
            }
        }
    }

    fn changed(&mut self, change: Change) {
        if change.path == self.path {
            if let Some(commit) = &mut self.commit {
                commit.change = Some(change);
            }
        } else if change
            .path
            .strip_prefix(self.path.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
        {
            // The pathspec also matches a folder that has, or had, this name.
            self.saw_folder = true;
        }
    }

    fn counted(&mut self, counts: (Option<u64>, Option<u64>), path: &str, source: Option<String>) {
        if path == self.path {
            if let Some(commit) = &mut self.commit {
                commit.counts = Some(counts);
                commit.count_source = source;
            }
        }
    }

    fn close_commit(&mut self) {
        let Some(commit) = self.commit.take() else {
            return;
        };
        // A commit without a record of the file did not change it: a merge that
        // took one side's version, or a folder of the same name.
        let Some(change) = commit.change else {
            // Except one that renames it against its first parent: see `settle`.
            if let Some(old_path) = commit.count_source {
                match self.settled.get(&commit.commit_id) {
                    Some(Some(entry)) => self.list(entry.clone()),
                    Some(None) => {}
                    None => self.doubtful.push(Doubtful {
                        commit_id: commit.commit_id,
                        path: self.path.clone(),
                        old_path,
                    }),
                }
            }
            return;
        };
        let Change {
            letter,
            source: previous_path,
            path,
            merge,
        } = change;
        let change = match letter {
            'A' => "added",
            'M' => "modified",
            'D' => "deleted",
            'R' => "renamed",
            'C' => "copied",
            'T' => "type_changed",
            other => {
                self.fail(format!(
                    "commit {} has the unknown change '{other}'",
                    commit.commit_id
                ));
                return;
            }
        };
        // Git keeps following the current name through a merge that renames.
        if let Some(source) = previous_path.as_ref().filter(|_| !merge) {
            self.path.clone_from(source);
        }
        // Git leaves out a count when no line changed, as for a mode change.
        let (additions, deletions) = commit.counts.unwrap_or((Some(0), Some(0)));
        self.list(FileHistoryEntry {
            commit_id: commit.commit_id,
            author: commit.author,
            timestamp: commit.timestamp,
            summary: commit.summary,
            path,
            previous_path,
            change: change.to_string(),
            additions,
            deletions,
        });
    }

    /// Counts one commit, and keeps it when it is on this page.
    fn list(&mut self, entry: FileHistoryEntry) {
        let position = self.matched;
        self.matched += 1;
        self.last = Some((entry.commit_id.clone(), entry.change.clone()));
        if position >= self.skip && self.entries.len() < self.limit {
            self.entries.push(entry);
        }
    }

    fn finish(&mut self) {
        if !self.buffer.is_empty() || !matches!(self.expect, Expect::Record) {
            self.fail("git log ended in the middle of a record".to_string());
            return;
        }
        self.close_commit();
    }
}

impl ProcessObserver for LogReader {
    fn cancelled(&self) -> bool {
        self.full() || self.failure.is_some()
    }

    fn output(&mut self, stream: OutputStream, bytes: &[u8]) {
        if !matches!(stream, OutputStream::Stdout) {
            return;
        }
        let mut rest = bytes;
        while !self.cancelled() {
            let Some(end) = rest.iter().position(|&byte| byte == 0) else {
                self.buffer.extend_from_slice(rest);
                return;
            };
            let mut token = std::mem::take(&mut self.buffer);
            token.extend_from_slice(&rest[..end]);
            rest = &rest[end + 1..];
            self.token(&token);
        }
    }

    fn drains_stdout(&self) -> bool {
        true
    }
}

#[cfg(test)]
#[path = "file_commits_tests.rs"]
mod tests;
