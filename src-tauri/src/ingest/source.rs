// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Transcript sources: the agents whose session logs the ledger replays.
//!
//! The pass reads files; what makes a file a Claude Code transcript or a Codex
//! rollout is a source's. A source says where its files live ([`roots`]), what
//! one of its lines holds ([`RecordParser`], one per file, since a Codex line
//! cannot be read without the `session_meta` line before it) and who the rows
//! are attributed to ([`actor_id`]). Everything after a line is parsed is
//! shared: [`ToolCall`] is the one record, and which worktree owns it is
//! [`transcript::attribution_root`] / [`transcript::departed_root`] for every
//! source, because a call's path or `cwd` says that whichever agent made it.
//!
//! [`roots`]: TranscriptSource::roots
//! [`actor_id`]: TranscriptSource::actor_id
//! [`ToolCall`]: super::transcript::ToolCall
//! [`transcript::attribution_root`]: super::transcript::attribution_root
//! [`transcript::departed_root`]: super::transcript::departed_root

use std::path::{Path, PathBuf};

use crate::workbench::conversation::ClaudeConfigDirs;

use super::transcript::{self, LineOutcome, ToolCall};

/// Where a source's files live, and whether the person said so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SourceRoot {
    pub path: PathBuf,
    /// Named by an environment override, rather than the agent's usual place
    /// under the home directory. A default that is absent is a machine that
    /// never ran the agent; an override that is absent is a mistake.
    pub explicit: bool,
}

/// Every place a source looks, and what could not be listed of them.
#[derive(Debug, Default)]
pub(super) struct SourceRoots {
    pub list: Vec<SourceRoot>,
    /// Set when the list is not every place the agent may have written: a
    /// listing that failed or was cut at its bound. The pass reports it and
    /// does not call the walk complete.
    pub gap: Option<String>,
}

impl SourceRoots {
    pub(super) fn one(root: Option<SourceRoot>) -> Self {
        SourceRoots {
            list: root.into_iter().collect(),
            gap: None,
        }
    }
}

/// What one line of a transcript turned out to hold.
#[derive(Debug, Default)]
pub(super) struct Parsed {
    /// The mutating tool calls the line holds.
    pub calls: Vec<ToolCall>,
    /// Things on the line this build could not read, counted into
    /// `CatchUp::skipped_lines`: a line that is not the format, or a call whose
    /// command or target could not be recovered. A line can hold readable calls
    /// and still skip one.
    pub skipped: i64,
}

impl Parsed {
    pub fn nothing() -> Self {
        Parsed::default()
    }

    pub fn skipped() -> Self {
        Parsed {
            calls: Vec::new(),
            skipped: 1,
        }
    }
}

/// Reads the lines of one transcript file, in order.
pub(super) trait RecordParser {
    fn parse(&mut self, line: &str) -> Parsed;

    /// The byte offset and content digest of the line [`RecordParser::parse`]
    /// is about to be given. A parser that writes a call on a later line than
    /// the one that holds it needs them to name the line it came from.
    fn locate(&mut self, _offset: u64, _digest: u64) {}

    /// The earliest line a call the parser is still holding came from. The pass
    /// leaves its cursor there, so the call is read again, with its result, by
    /// the next pass if this one ends first. `None` holds nothing.
    fn held_from(&self) -> Option<u64> {
        None
    }

    /// The file has been read to its end. With `give_up`, nothing more is
    /// expected for what is held (the file has been still for long enough), so
    /// it is written as it stands; without, it stays held.
    fn finish(&mut self, _give_up: bool) -> Parsed {
        Parsed::nothing()
    }

    /// The pass skipped a line it would not keep (longer than the reader's cap),
    /// so this parser never saw what it said.
    fn missed_line(&mut self) {}

    /// What a parser opened at `at`, the offset the cursor is about to be left
    /// at, needs to go on from there: stored with the cursor and given back to
    /// [`TranscriptSource::open`]. `None` when nothing is needed, or what is
    /// needed is not known for that offset.
    fn state(&self, _at: u64) -> Option<String> {
        None
    }
}

/// One agent's transcripts.
pub(super) trait TranscriptSource: Sync {
    /// For messages: which source a note is about.
    fn name(&self) -> &'static str;

    /// The `actor_id` of every row this source produces.
    fn actor_id(&self) -> &'static str;

    /// Where the files are; empty when there is nowhere to look (no home
    /// directory and no override).
    fn roots(&self) -> SourceRoots;

    /// Whether the files this source lists are covered by the legacy baseline
    /// floor: the line the per-worktree watermark drew before offsets existed,
    /// which only ever described Claude transcripts. A source that was never
    /// read that way must not be held to it, or its history before the newest
    /// Claude row would be dropped on its first pass.
    fn legacy_floor(&self) -> bool;

    /// Whether a root that cannot be walked is an error to report. Every source
    /// reports an override that points nowhere; a source that adopted this
    /// after shipping without it (Claude) keeps the silence it had for an
    /// override. A root found by looking, rather than named, is reported
    /// whatever this says: nobody asked for it, so nobody would know.
    fn reports_unwalkable_root(&self) -> bool;

    /// Whether the agent may simply not be installed: its default directory
    /// being absent is then the ordinary case, and says nothing about the
    /// cursors it once wrote. For every other source an absent root stops the
    /// pass forgetting any cursor, as it always did for Claude's, because the
    /// cursors are keyed by a hash of the path and cannot be told apart by
    /// source: a cursor is forgotten only when every source that might own it
    /// was walked whole.
    fn optional(&self) -> bool;

    /// Whether the file at `path` is certainly this source's, by its first line.
    /// Asked only of a file two sources both list (their roots overlap), which
    /// has exactly one owner: the source that recognises it, else the one with
    /// the deeper root, else the first listed. A source with no such mark says no.
    fn recognises(&self, path: &Path) -> bool;

    /// A parser for the file at `path`, to be fed the lines from byte `start`.
    ///
    /// `saved` is what [`RecordParser::state`] gave for the cursor being
    /// resumed. A parser that can go on from it replays nothing. Otherwise one
    /// that must replay the file's start to read what follows spends
    /// `budget`, the bytes this pass may still replay across all its files.
    /// `None` defers the file: its start cannot be replayed within what is left,
    /// so the pass reads none of it, moves no cursor, and counts it; the next
    /// pass has a full budget.
    fn open(
        &self,
        path: &Path,
        start: u64,
        saved: Option<&str>,
        budget: &mut u64,
    ) -> Option<Box<dyn RecordParser>>;
}

/// Claude config directories whose transcripts one pass reads. Each root has
/// its own file cap and entry budget in the walk, so this bounds the pass at
/// that many walks; past it the roots left out are reported, not read.
pub(super) const MAX_CLAUDE_ROOTS: usize = 16;

/// Bytes of rollout start one pass may replay, across every file it resumes.
pub(super) const RESUME_PASS_BYTES: u64 = 256 << 20;

/// Claude Code: `<config dir>/projects/**/*.jsonl` for every configuration
/// directory the account runs sessions under (`~/.claude`, `~/.claude-*`,
/// `CLAUDE_CONFIG_DIR`, `GITPULSE_CLAUDE_CONFIG_DIRS`, seat mappings): the one
/// resolver, [`conversation::claude_config_dirs`], that live-session
/// observation uses.
///
/// [`conversation::claude_config_dirs`]: crate::workbench::conversation::claude_config_dirs
///
/// Known limit: a configuration directory that held transcripts and then
/// vanishes (an unmounted volume) is not remembered. Cursors are keyed by a
/// hash of the file path, so nothing says which cursors lay under it, and the
/// next complete pass forgets them; when the directory returns each file is
/// read again once and every row is refused as a duplicate, none recorded
/// twice. Codex's roots are remembered (`pass::track_roots`) because its marker
/// cursor was added with it; adding one for Claude changes the cursor count
/// that existing readers and tests expect, so it needs a ledger field instead.
pub(super) struct ClaudeSource;

struct ClaudeParser(transcript::Reader);

impl RecordParser for ClaudeParser {
    fn parse(&mut self, line: &str) -> Parsed {
        match self.0.read(line) {
            LineOutcome::NoCalls => Parsed::nothing(),
            LineOutcome::Unreadable => Parsed::skipped(),
            LineOutcome::Calls(calls) => Parsed { calls, skipped: 0 },
        }
    }

    fn locate(&mut self, offset: u64, digest: u64) {
        self.0.locate(offset, digest);
    }

    fn held_from(&self) -> Option<u64> {
        self.0.held_from()
    }

    fn finish(&mut self, give_up: bool) -> Parsed {
        Parsed {
            calls: self.0.finish(give_up),
            skipped: 0,
        }
    }
}

impl TranscriptSource for ClaudeSource {
    fn name(&self) -> &'static str {
        "Claude"
    }

    fn actor_id(&self) -> &'static str {
        "claude-code"
    }

    fn roots(&self) -> SourceRoots {
        #[cfg(test)]
        if let Some(path) = super::test_transcript_root::get() {
            return SourceRoots::one(Some(SourceRoot {
                path,
                explicit: true,
            }));
        }
        if let Some(path) =
            crate::env_compat::var_os_compat("WAYLODE_TRANSCRIPT_ROOT", "GITPULSE_TRANSCRIPT_ROOT")
        {
            return SourceRoots::one(Some(SourceRoot {
                path: PathBuf::from(path),
                explicit: true,
            }));
        }
        claude_roots(super::claude_config_dirs())
    }

    fn legacy_floor(&self) -> bool {
        true
    }

    fn reports_unwalkable_root(&self) -> bool {
        false
    }

    fn optional(&self) -> bool {
        false
    }

    fn recognises(&self, _path: &Path) -> bool {
        false
    }

    fn open(
        &self,
        path: &Path,
        _start: u64,
        _saved: Option<&str>,
        _budget: &mut u64,
    ) -> Option<Box<dyn RecordParser>> {
        Some(Box::new(ClaudeParser(transcript::Reader::for_path(path))))
    }
}

/// The `projects` directory of each configuration directory that has one,
/// each real directory once however many spellings reach it. A candidate with
/// no `projects` is a seat that never ran Claude, which says nothing; but when
/// none has one the first is kept, so a machine whose transcripts have gone is
/// still told so rather than treated as one that never had any.
fn claude_roots(configs: ClaudeConfigDirs) -> SourceRoots {
    let mut gap = configs.error;
    let mut list: Vec<SourceRoot> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut skipped = 0usize;
    let first = configs.dirs.first().map(|dir| dir.join("projects"));
    for dir in &configs.dirs {
        let path = dir.join("projects");
        // Absent, and nothing there: a seat that never ran Claude. A link to
        // nowhere is something there: it stays, and the pass reports it.
        if matches!(std::fs::metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            && std::fs::symlink_metadata(&path).is_err()
        {
            continue;
        }
        let identity = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.contains(&identity) {
            continue;
        }
        if list.len() == MAX_CLAUDE_ROOTS {
            skipped += 1;
            continue;
        }
        seen.push(identity);
        list.push(SourceRoot {
            path,
            explicit: false,
        });
    }
    if list.is_empty() {
        list.extend(first.map(|path| SourceRoot {
            path,
            explicit: false,
        }));
    }
    if skipped > 0 {
        let note = format!(
            "{skipped} more Claude config directories than the {MAX_CLAUDE_ROOTS} read per pass; their transcripts were not read"
        );
        gap = Some(match gap {
            Some(earlier) => format!("{earlier}; {note}"),
            None => note,
        });
    }
    SourceRoots { list, gap }
}

/// Every source the pass reads, Claude first.
pub(super) fn sources() -> [&'static dyn TranscriptSource; 2] {
    [&ClaudeSource, &super::codex::CodexSource]
}
