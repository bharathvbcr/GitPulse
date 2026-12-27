// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the native explorer needs from its host, and an in-memory host.
//!
//! Every method may block: the view calls them from background tasks only.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use waylode_explorer::formats::{self, FilePreview};
use waylode_explorer::margin::BlameLine;
use waylode_explorer::tree::FileStatus;

/// One file as read for the editor.
#[derive(Clone, Debug, PartialEq)]
pub enum FileContent {
    Text {
        text: String,
        /// Names the version these bytes are; a save hands it back. `None`
        /// when the text is not a file on disk.
        base: Option<String>,
        /// Why this file must not be edited, when it must not.
        read_only: Option<String>,
    },
    Image {
        mime: String,
        bytes: Vec<u8>,
    },
    Binary {
        mime: String,
        size: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveError {
    /// The file no longer has the bytes the draft was made from. Nothing was
    /// written; `actual` names what is there now.
    ChangedOnDisk { message: String, actual: String },
    /// The write gate or the file system said no.
    Refused(String),
}

/// A save that happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    /// The version the file now is.
    pub base: String,
    /// Something the person should know about how it was saved.
    pub note: Option<String>,
}

/// What HEAD has for a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AtHead<T> {
    /// No commit holds this file yet.
    NotCommitted,
    /// It is there but is not text.
    NotText,
    Is(T),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
}

/// One commit that changed a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub commit: String,
    pub author: String,
    /// Author time in seconds; 0 or less when unknown.
    pub timestamp: i64,
    pub summary: String,
    /// The file's path in this commit.
    pub path: String,
    /// The path it was renamed or copied from in this commit.
    pub previous_path: Option<String>,
    pub change: FileChangeKind,
    /// Lines added and deleted; `None` for a binary file.
    pub counts: Option<(u64, u64)>,
}

/// Part of a file's history, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryPage {
    pub entries: Vec<HistoryEntry>,
    pub has_more: bool,
    /// The commit the walk began at. Later pages ask from it, so that they
    /// still fit when the branch moves in between.
    pub revision: Option<String>,
    /// The clone is shallow: older commits may exist that it does not have.
    pub shallow: bool,
}

/// One patch, and why it is incomplete if it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatchText {
    pub text: String,
    pub truncated: Option<String>,
}

/// A file's change since HEAD. Git has two patches when both sides changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileChange {
    pub staged: PatchText,
    pub unstaged: PatchText,
}

/// A coloured range in UTF-16 units of the text that was sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    pub start: u32,
    pub end: u32,
    pub kind: String,
}

/// An agent session that can be sent text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTarget {
    pub id: String,
    pub label: String,
}

pub trait ExplorerBackend: Send + Sync + 'static {
    /// Shown above the tree.
    fn name(&self) -> String;

    /// Repo-relative paths with `/` separators.
    fn list_files(&self) -> Result<Vec<String>, String>;

    fn statuses(&self) -> Result<HashMap<String, FileStatus>, String>;

    fn read(&self, path: &str) -> Result<FileContent, String>;

    /// Why nothing can be saved through this host, if nothing can. Files then
    /// open read-only, so no draft is made that could not be kept.
    fn save_unavailable(&self) -> Option<String> {
        None
    }

    /// Writes `text` if the file still is version `base`, and names the new
    /// version. `overwrite` is the person's answer to a conflict: `base` then
    /// names the version they agreed to replace.
    fn save(
        &self,
        path: &str,
        text: &str,
        base: Option<&str>,
        overwrite: bool,
    ) -> Result<Saved, SaveError>;

    fn change_since_head(&self, path: &str) -> Result<FileChange, String>;

    /// The text HEAD has for this file, under its old name if the new one is
    /// not committed yet.
    fn text_at_head(&self, path: &str) -> Result<AtHead<String>, String>;

    /// Who last changed each line of what HEAD has for this file.
    fn blame_at_head(&self, path: &str) -> Result<AtHead<Vec<BlameLine>>, String>;

    /// Who last changed each line of the file as `commit` has it.
    fn blame_at(&self, path: &str, commit: &str) -> Result<Vec<BlameLine>, String>;

    /// The file as `commit` has it. `commit` may end in `^` for its parent.
    fn read_at(&self, path: &str, commit: &str) -> Result<FileContent, String>;

    /// Up to `limit` commits that changed the file, after the first `skip`,
    /// walking back from `revision` or from HEAD.
    fn history(
        &self,
        path: &str,
        revision: Option<&str>,
        skip: usize,
        limit: usize,
    ) -> Result<HistoryPage, String>;

    /// The first line of a commit's message.
    fn commit_summary(&self, commit: &str) -> Result<String, String>;

    fn highlight(&self, path: &str, text: &str) -> Result<Vec<HighlightSpan>, String>;

    /// Asked only for names [`formats::has_preview`] accepts.
    fn preview(&self, path: &str) -> Result<FilePreview, String>;

    fn agents(&self) -> Result<Vec<AgentTarget>, String>;

    /// Hands `text` to an agent and returns what to tell the person.
    fn send_to_agent(&self, agent: &str, text: &str) -> Result<String, String>;
}

#[derive(Default)]
struct Memory {
    files: BTreeMap<String, Vec<u8>>,
    statuses: HashMap<String, FileStatus>,
    changes: HashMap<String, FileChange>,
    agents: Vec<AgentTarget>,
    sent: Vec<(String, String)>,
    calls: HashMap<&'static str, usize>,
    save_unavailable: Option<String>,
    save_note: Option<String>,
    fail_list: Option<String>,
    /// Oldest first.
    commits: Vec<Commit>,
    fail_reads_of_history: Option<String>,
}

/// One made-up commit: each path it changed, and what it made of it.
struct Commit {
    id: String,
    author: String,
    timestamp: i64,
    summary: String,
    files: BTreeMap<String, CommittedFile>,
}

struct CommittedFile {
    /// `None` when the commit deleted the file.
    text: Option<String>,
    renamed_from: Option<String>,
}

impl Memory {
    /// Commits up to `revision`, oldest first; all of them for `None`.
    fn commits_at(&self, revision: Option<&str>) -> Result<&[Commit], String> {
        let Some(revision) = revision else {
            return Ok(&self.commits);
        };
        let (id, back) = match revision.strip_suffix('^') {
            Some(id) => (id, 0),
            None => (revision, 1),
        };
        let at = self.commits.iter().position(|commit| commit.id == id);
        let at = at.ok_or_else(|| format!("'{revision}' does not name a commit"))?;
        Ok(&self.commits[..at + back])
    }

    /// The commits that changed `path`, newest first, followed across renames.
    /// Each comes with the text it left and the text it found.
    fn versions<'a>(&self, commits: &'a [Commit], path: &str) -> Vec<Version<'a>> {
        let mut versions = Vec::new();
        let mut path = path.to_string();
        for (at, commit) in commits.iter().enumerate().rev() {
            let Some(file) = commit.files.get(&path) else {
                continue;
            };
            let before = file.renamed_from.clone().unwrap_or_else(|| path.clone());
            let found = commits[..at]
                .iter()
                .rev()
                .find_map(|commit| commit.files.get(&before))
                .and_then(|file| file.text.as_deref());
            versions.push(Version {
                commit,
                path: std::mem::replace(&mut path, before.clone()),
                before,
                text: file.text.as_deref(),
                found,
            });
        }
        versions
    }

    fn blame(&self, commits: &[Commit], path: &str) -> Option<Vec<BlameLine>> {
        let versions = self.versions(commits, path);
        let mut lines: Vec<BlameLine> = Vec::new();
        for (at, version) in versions.iter().enumerate().rev() {
            let text: Vec<&str> = version.text.unwrap_or_default().lines().collect();
            let known: Vec<String> = lines.iter().map(|line| line.content.clone()).collect();
            let diff = waylode_explorer::margin::diff_lines(&known, &text)?;
            let previous = version
                .found
                .and(versions.get(at + 1))
                .map(|older| (older.commit.id.clone(), version.before.clone()));
            for hunk in diff.hunks.into_iter().rev() {
                let new = text[hunk.lines].iter().map(|content| BlameLine {
                    commit: version.commit.id.clone(),
                    author: version.commit.author.clone(),
                    timestamp: version.commit.timestamp,
                    content: (*content).to_string(),
                    previous: previous.clone(),
                });
                lines.splice(hunk.base, new);
            }
        }
        versions.first()?.text?;
        Some(lines)
    }
}

struct Version<'a> {
    commit: &'a Commit,
    path: String,
    /// Its path before this commit.
    before: String,
    text: Option<&'a str>,
    found: Option<&'a str>,
}

/// Deterministic host for tests, benchmarks and `--headless-explorer`.
#[derive(Clone, Default)]
pub struct InMemoryExplorerBackend {
    memory: Arc<Mutex<Memory>>,
}

impl InMemoryExplorerBackend {
    pub fn new<P: Into<String>, B: Into<Vec<u8>>>(files: impl IntoIterator<Item = (P, B)>) -> Self {
        let backend = Self::default();
        backend.lock().files = files
            .into_iter()
            .map(|(path, bytes)| (path.into(), bytes.into()))
            .collect();
        backend
    }

    fn lock(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn called(&self, method: &'static str) -> MutexGuard<'_, Memory> {
        let mut memory = self.lock();
        *memory.calls.entry(method).or_default() += 1;
        memory
    }

    /// How often `method` was asked, by trait method name.
    pub fn calls(&self, method: &str) -> usize {
        self.lock().calls.get(method).copied().unwrap_or(0)
    }

    /// Changes a file behind the editor's back.
    pub fn write(&self, path: &str, bytes: impl Into<Vec<u8>>) {
        self.lock().files.insert(path.to_string(), bytes.into());
    }

    pub fn file(&self, path: &str) -> Option<String> {
        let memory = self.lock();
        let bytes = memory.files.get(path)?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    pub fn set_status(&self, path: &str, status: FileStatus) {
        self.lock().statuses.insert(path.to_string(), status);
    }

    pub fn set_change(&self, path: &str, change: FileChange) {
        self.lock().changes.insert(path.to_string(), change);
    }

    pub fn add_agent(&self, id: &str, label: &str) {
        self.lock().agents.push(AgentTarget {
            id: id.to_string(),
            label: label.to_string(),
        });
    }

    /// `(agent, text)` for every message sent.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.lock().sent.clone()
    }

    pub fn refuse_saves(&self, reason: &str) {
        self.lock().save_unavailable = Some(reason.to_string());
    }

    /// Says this with every save.
    pub fn note_saves(&self, note: &str) {
        self.lock().save_note = Some(note.to_string());
    }

    /// Adds a commit: each path and the text it now has, `None` to delete it.
    /// The files on disk are left alone.
    pub fn commit(&self, id: &str, timestamp: i64, files: &[(&str, Option<&str>)]) {
        let files = files.iter().map(|(path, text)| {
            let file = CommittedFile {
                text: text.map(str::to_string),
                renamed_from: None,
            };
            ((*path).to_string(), file)
        });
        self.lock().commits.push(Commit {
            id: id.to_string(),
            author: format!("Author of {id}"),
            timestamp,
            summary: format!("Commit {id}"),
            files: files.collect(),
        });
    }

    /// Adds a commit that renames a file and gives it this text.
    pub fn commit_rename(&self, id: &str, timestamp: i64, from: &str, to: &str, text: &str) {
        self.commit(id, timestamp, &[(from, None), (to, Some(text))]);
        let mut memory = self.lock();
        let commit = memory.commits.last_mut();
        if let Some(file) = commit.and_then(|commit| commit.files.get_mut(to)) {
            file.renamed_from = Some(from.to_string());
        }
    }

    /// Fails every read of a committed version until called with `None`.
    pub fn fail_history(&self, message: Option<&str>) {
        self.lock().fail_reads_of_history = message.map(str::to_string);
    }

    fn history_call(&self, method: &'static str) -> Result<MutexGuard<'_, Memory>, String> {
        let memory = self.called(method);
        match &memory.fail_reads_of_history {
            Some(message) => Err(message.clone()),
            None => Ok(memory),
        }
    }

    pub fn fail_next_list(&self, message: &str) {
        self.lock().fail_list = Some(message.to_string());
    }
}

/// Names a version by its bytes, as a content digest does.
fn version_of(bytes: Option<&Vec<u8>>) -> String {
    use std::hash::{Hash, Hasher};
    let Some(bytes) = bytes else {
        return "absent".to_string();
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

const KEYWORDS: &[&str] = &[
    "fn", "let", "pub", "struct", "use", "return", "const", "impl",
];

/// Enough colouring to exercise the spans: keywords, numbers and comments.
fn toy_highlight(text: &str) -> Vec<HighlightSpan> {
    let mut spans = Vec::new();
    let mut unit = 0u32;
    let mut word = String::new();
    let mut word_start = 0u32;
    let mut comment_start = None;
    let mut previous = '\n';
    for c in text.chars().chain(['\n']) {
        let kind = if KEYWORDS.contains(&word.as_str()) {
            "keyword"
        } else if word.starts_with(|c: char| c.is_ascii_digit()) {
            "number"
        } else {
            ""
        };
        if comment_start.is_none() && c.is_alphanumeric() {
            if word.is_empty() {
                word_start = unit;
            }
            word.push(c);
        } else {
            if !kind.is_empty() {
                spans.push((word_start, unit, kind));
            }
            word.clear();
        }
        if c == '/' && previous == '/' && comment_start.is_none() {
            comment_start = Some(unit - 1);
        }
        if c == '\n' {
            if let Some(start) = comment_start.take() {
                spans.push((start, unit, "comment"));
            }
        }
        previous = c;
        unit += c.len_utf16() as u32;
    }
    spans
        .into_iter()
        .map(|(start, end, kind)| HighlightSpan {
            start,
            end,
            kind: kind.to_string(),
        })
        .collect()
}

impl ExplorerBackend for InMemoryExplorerBackend {
    fn name(&self) -> String {
        "In-memory project".to_string()
    }

    fn list_files(&self) -> Result<Vec<String>, String> {
        let mut memory = self.called("list_files");
        match memory.fail_list.take() {
            Some(message) => Err(message),
            None => Ok(memory.files.keys().cloned().collect()),
        }
    }

    fn statuses(&self) -> Result<HashMap<String, FileStatus>, String> {
        Ok(self.called("statuses").statuses.clone())
    }

    fn read(&self, path: &str) -> Result<FileContent, String> {
        let memory = self.called("read");
        let bytes = memory
            .files
            .get(path)
            .ok_or_else(|| format!("'{path}' does not exist"))?;
        if bytes.starts_with(b"\x89PNG") {
            return Ok(FileContent::Image {
                mime: "image/png".to_string(),
                bytes: bytes.clone(),
            });
        }
        Ok(match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => FileContent::Text {
                text: text.to_string(),
                base: Some(version_of(Some(bytes))),
                read_only: None,
            },
            _ => FileContent::Binary {
                mime: "application/octet-stream".to_string(),
                size: bytes.len(),
            },
        })
    }

    fn save_unavailable(&self) -> Option<String> {
        self.lock().save_unavailable.clone()
    }

    fn save(
        &self,
        path: &str,
        text: &str,
        base: Option<&str>,
        _overwrite: bool,
    ) -> Result<Saved, SaveError> {
        let mut memory = self.called("save");
        if let Some(reason) = &memory.save_unavailable {
            return Err(SaveError::Refused(reason.clone()));
        }
        let actual = version_of(memory.files.get(path));
        if base.is_some_and(|base| base != actual) {
            return Err(SaveError::ChangedOnDisk {
                message: format!(
                    "'{path}' changed on disk since it was opened. Nothing was written."
                ),
                actual,
            });
        }
        let bytes = text.as_bytes().to_vec();
        let base = version_of(Some(&bytes));
        memory.files.insert(path.to_string(), bytes);
        Ok(Saved {
            base,
            note: memory.save_note.clone(),
        })
    }

    fn change_since_head(&self, path: &str) -> Result<FileChange, String> {
        let memory = self.called("change_since_head");
        Ok(memory.changes.get(path).cloned().unwrap_or_default())
    }

    fn text_at_head(&self, path: &str) -> Result<AtHead<String>, String> {
        let memory = self.history_call("text_at_head")?;
        let versions = memory.versions(&memory.commits, path);
        let text = versions.first().and_then(|version| version.text);
        Ok(match text {
            Some(text) => AtHead::Is(text.to_string()),
            None => AtHead::NotCommitted,
        })
    }

    fn blame_at_head(&self, path: &str) -> Result<AtHead<Vec<BlameLine>>, String> {
        let memory = self.history_call("blame_at_head")?;
        Ok(match memory.blame(&memory.commits, path) {
            Some(lines) => AtHead::Is(lines),
            None => AtHead::NotCommitted,
        })
    }

    fn blame_at(&self, path: &str, commit: &str) -> Result<Vec<BlameLine>, String> {
        let memory = self.history_call("blame_at")?;
        let commits = memory.commits_at(Some(commit))?;
        memory
            .blame(commits, path)
            .ok_or_else(|| format!("'{path}' is not in {commit}"))
    }

    fn read_at(&self, path: &str, commit: &str) -> Result<FileContent, String> {
        let memory = self.history_call("read_at")?;
        let versions = memory.versions(memory.commits_at(Some(commit))?, path);
        let text = versions.first().and_then(|version| version.text);
        let text = text.ok_or_else(|| format!("'{path}' is not in {commit}"))?;
        Ok(FileContent::Text {
            text: text.to_string(),
            base: None,
            read_only: None,
        })
    }

    fn history(
        &self,
        path: &str,
        revision: Option<&str>,
        skip: usize,
        limit: usize,
    ) -> Result<HistoryPage, String> {
        let memory = self.history_call("history")?;
        let commits = memory.commits_at(revision)?;
        let versions = memory.versions(commits, path);
        let has_more = versions.len() > skip + limit;
        let count = |text: Option<&str>| text.unwrap_or_default().lines().count() as u64;
        let entries = versions.into_iter().skip(skip).take(limit).map(|version| {
            let renamed = version.before != version.path;
            HistoryEntry {
                commit: version.commit.id.clone(),
                author: version.commit.author.clone(),
                timestamp: version.commit.timestamp,
                summary: version.commit.summary.clone(),
                change: match (version.found, version.text) {
                    (_, None) => FileChangeKind::Deleted,
                    (None, _) => FileChangeKind::Added,
                    _ if renamed => FileChangeKind::Renamed,
                    _ => FileChangeKind::Modified,
                },
                counts: Some((count(version.text), count(version.found))),
                previous_path: renamed.then_some(version.before),
                path: version.path,
            }
        });
        Ok(HistoryPage {
            entries: entries.collect(),
            has_more,
            revision: commits.last().map(|commit| commit.id.clone()),
            shallow: false,
        })
    }

    fn commit_summary(&self, commit: &str) -> Result<String, String> {
        let memory = self.history_call("commit_summary")?;
        let commits = memory.commits_at(Some(commit))?;
        Ok(commits
            .last()
            .map(|commit| commit.summary.clone())
            .unwrap_or_default())
    }

    fn highlight(&self, _path: &str, text: &str) -> Result<Vec<HighlightSpan>, String> {
        drop(self.called("highlight"));
        Ok(toy_highlight(text))
    }

    fn preview(&self, path: &str) -> Result<FilePreview, String> {
        let memory = self.called("preview");
        let bytes = memory
            .files
            .get(path)
            .ok_or_else(|| format!("'{path}' does not exist"))?;
        Ok(formats::preview(path, bytes))
    }

    fn agents(&self) -> Result<Vec<AgentTarget>, String> {
        Ok(self.called("agents").agents.clone())
    }

    fn send_to_agent(&self, agent: &str, text: &str) -> Result<String, String> {
        let mut memory = self.called("send_to_agent");
        memory.sent.push((agent.to_string(), text.to_string()));
        Ok(format!("Sent to {agent}."))
    }
}
