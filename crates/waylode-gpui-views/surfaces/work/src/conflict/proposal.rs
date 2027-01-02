// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How each file of a proposal is resolved. Nothing here touches a file on
//! disk: the edits live in memory until they land as Git objects.

use std::collections::{BTreeMap, HashMap};

use super::model::{chunks, has_markers, unresolved, with_choices, Choice};
use crate::text::count;
use crate::wire::*;

pub const MAX_CHUNKS: usize = 2000;
pub const MAX_CUSTOM: usize = 4 * 1024 * 1024;
pub const MAX_CONTENT: usize = 16 * 1024 * 1024;
const MAX_HISTORY: usize = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Nobody resolved it and its text can be shown: opening it must not pick.
    #[default]
    Undecided,
    Accept,
    Chunks,
    Content,
    Ours,
    Theirs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Ours,
    Theirs,
    Proposed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    pub mode: Mode,
    pub choices: Vec<Choice>,
    /// The custom text of a conflict, kept while another choice is used.
    pub custom: BTreeMap<usize, String>,
    pub text: String,
    /// Real file text has been in the box. Until then an empty box means "never
    /// shown", not "empty this file".
    pub text_seen: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileEdit {
    pub now: Edit,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// When somebody last typed, for edits that follow close on each other.
    typed_at: u64,
}

impl FileEdit {
    pub fn is_edited(&self) -> bool {
        !self.undo.is_empty() || !self.redo.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn change(&mut self, change: impl FnOnce(&mut Edit)) {
        let before = self.now.clone();
        self.typed_at = 0;
        change(&mut self.now);
        if self.now != before {
            self.undo.push(before);
            let over = self.undo.len().saturating_sub(MAX_HISTORY);
            self.undo.drain(..over);
            self.redo.clear();
        }
    }

    /// Like `change`, where a run of typing undoes as one: each step can hold
    /// the text of the whole file.
    pub fn type_in(&mut self, now_ms: u64, change: impl FnOnce(&mut Edit)) {
        let goes_on = self.typed_at > 0 && now_ms.saturating_sub(self.typed_at) < 750;
        if goes_on && self.redo.is_empty() && !self.undo.is_empty() {
            change(&mut self.now);
        } else {
            self.change(change);
        }
        self.typed_at = now_ms;
    }

    pub fn undo(&mut self) -> bool {
        self.typed_at = 0;
        travel(&mut self.now, &mut self.undo, &mut self.redo)
    }

    pub fn redo(&mut self) -> bool {
        self.typed_at = 0;
        travel(&mut self.now, &mut self.redo, &mut self.undo)
    }
}

fn travel(now: &mut Edit, from: &mut Vec<Edit>, to: &mut Vec<Edit>) -> bool {
    let Some(next) = from.pop() else {
        return false;
    };
    to.push(std::mem::replace(now, next));
    let over = to.len().saturating_sub(MAX_HISTORY);
    to.drain(..over);
    true
}

fn is_regular(mode: &str) -> bool {
    matches!(mode, "100644" | "100755")
}

fn stage(file: &ProposalSessionFile, number: u8) -> Option<&ConflictStage> {
    file.snapshot
        .stages
        .iter()
        .find(|stage| stage.stage == number)
}

/// Text can only replace a regular file, not a submodule or a symbolic link.
pub fn text_editable(file: &ProposalSessionFile) -> bool {
    let stages = file.snapshot.stages.iter();
    is_regular(&file.snapshot.worktree_mode)
        && stages
            .filter(|stage| stage.stage != 1)
            .all(|stage| is_regular(&stage.mode))
}

/// The text a "Load" button puts in the box.
pub fn seed_text(file: &ProposalSessionFile, from: Source) -> Option<&str> {
    if !text_editable(file) {
        return None;
    }
    match from {
        Source::Proposed => file.proposed_text.as_deref(),
        Source::Ours => stage(file, 2)?.text.as_deref(),
        Source::Theirs => stage(file, 3)?.text.as_deref(),
    }
}

pub fn seed_unavailable(file: &ProposalSessionFile, from: Source) -> &'static str {
    let gone = match from {
        Source::Proposed => false,
        Source::Ours => stage(file, 2).is_none(),
        Source::Theirs => stage(file, 3).is_none(),
    };
    if gone {
        "This side deleted the file, so there is no text to load"
    } else {
        "This version cannot be shown as text here"
    }
}

/// One that is not shown can be accepted, but only by the person's own click.
pub fn can_accept(file: &ProposalSessionFile) -> bool {
    !matches!(
        file.proposed_state,
        ProposedFileState::HasMarkers | ProposedFileState::Absent
    )
}

/// What accepting the proposed version means.
pub fn describe(file: &ProposalSessionFile) -> String {
    match file.proposed_state {
        ProposedFileState::Resolved => "The proposal resolved this file without conflict markers. You can inspect the result on the right, or switch to another choice above.".into(),
        ProposedFileState::LeftByGit => {
            let kept = match file.proposed_oid.as_deref() {
                Some(oid) if oid == file.key.ours_oid => " It is the current (ours) version, so accepting it drops the incoming change.",
                Some(oid) if oid == file.key.theirs_oid => " It is the incoming (theirs) version, so accepting it drops the current change.",
                _ => "",
            };
            format!("Nobody resolved this file: Git could not merge it and left this version in place.{kept}")
        }
        ProposedFileState::NotShown => "This proposed version is binary, a link, or too large to show here, so check it another way before accepting it.".into(),
        ProposedFileState::HasMarkers => "The proposed file still contains conflict markers.".into(),
        ProposedFileState::Absent => "The proposal has no version of this file.".into(),
    }
}

/// The line endings that an editor with plain newlines loses. Lines that did
/// not change, at the start and the end, keep theirs; the edited ones between
/// take the one beside them.
pub fn restore_line_endings(previous: &str, edited: &str, fallback_crlf: bool) -> String {
    if !previous.contains('\r') && (previous.contains('\n') || !fallback_crlf) {
        return edited.into();
    }
    let (old_lines, old_ends) = split_ends(previous);
    let lines: Vec<&str> = edited.split('\n').collect();
    let ends = lines.len() - 1;
    let most = old_ends.len().min(ends);
    let head = (0..most).take_while(|&i| old_lines[i] == lines[i]).count();
    let same_from_end =
        |i: &usize| old_lines[old_lines.len() - 1 - i] == lines[lines.len() - 1 - i];
    let tail = (0..most - head).take_while(same_from_end).count();
    let beside = head
        .checked_sub(1)
        .and_then(|i| old_ends.get(i))
        .or(old_ends.get(head))
        .copied();
    let beside = beside.unwrap_or(if fallback_crlf { "\r\n" } else { "\n" });
    let mut out = String::with_capacity(edited.len() + ends);
    for (i, line) in lines.iter().enumerate() {
        out.push_str(line);
        if i < ends {
            out.push_str(if i < head {
                old_ends[i]
            } else if i >= ends - tail {
                old_ends[old_ends.len() - (ends - i)]
            } else {
                beside
            });
        }
    }
    out
}

fn split_ends(text: &str) -> (Vec<&str>, Vec<&str>) {
    let (mut lines, mut ends, mut rest) = (Vec::new(), Vec::new(), text);
    while let Some(at) = rest.find(['\r', '\n']) {
        let width = if rest[at..].starts_with("\r\n") { 2 } else { 1 };
        lines.push(&rest[..at]);
        ends.push(&rest[at..at + width]);
        rest = &rest[at + width..];
    }
    lines.push(rest);
    (lines, ends)
}

pub fn uses_crlf(file: &ProposalSessionFile) -> bool {
    if let Some(document) = &file.snapshot.document {
        return document.crlf;
    }
    let stages = file.snapshot.stages.iter().map(|stage| &stage.text);
    let mut texts = stages.chain([&file.proposed_text]).flatten();
    texts.any(|text| text.contains("\r\n"))
}

/// A file starts as accepted only when somebody resolved it and the text can be
/// read; everything else waits for a choice.
pub fn open_file(file: &ProposalSessionFile) -> FileEdit {
    let document = file.snapshot.document.as_ref();
    let blocks = document.map_or(0, |document| chunks(document).count());
    let can_edit = document.is_some_and(|d| d.diagnostics.is_empty() && d.total_conflicts > 0);
    let text = seed_text(file, Source::Proposed);
    let mode = match file.proposed_state {
        ProposedFileState::Resolved => Mode::Accept,
        _ if can_edit => Mode::Chunks,
        ProposedFileState::LeftByGit if text.is_some() => Mode::Undecided,
        _ => Mode::Content,
    };
    FileEdit {
        now: Edit {
            mode,
            choices: vec![Choice::Unresolved; blocks],
            custom: BTreeMap::new(),
            text: text.unwrap_or_default().into(),
            text_seen: text.is_some(),
        },
        ..Default::default()
    }
}

pub fn materialize(file: &ProposalSessionFile, edit: &Edit) -> Option<ConflictDocument> {
    Some(with_choices(
        file.snapshot.document.as_ref()?,
        &edit.choices,
    ))
}

/// A badge for the list, and either what to send or what is missing.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub badge: String,
    pub answer: Result<ProposalResolutionChoice, String>,
}

impl Status {
    fn done(badge: impl Into<String>, choice: ProposalResolutionChoice) -> Self {
        Self {
            badge: badge.into(),
            answer: Ok(choice),
        }
    }

    fn open(badge: impl Into<String>, why: impl Into<String>) -> Self {
        Self {
            badge: badge.into(),
            answer: Err(why.into()),
        }
    }

    pub fn is_resolved(&self) -> bool {
        self.answer.is_ok()
    }
}

pub fn evaluate(file: &ProposalSessionFile, edit: &Edit) -> Status {
    let choose = ProposalResolutionChoice::SessionChoice;
    match edit.mode {
        Mode::Undecided => Status::open("Choose a version", "Git could not merge this file and nobody resolved it; choose Accept proposal, Custom text, Ours, or Theirs"),
        Mode::Accept if file.proposed_state == ProposedFileState::Absent => {
            Status::open("Not in proposal", "The proposal has no version of this file")
        }
        Mode::Accept if !can_accept(file) => {
            Status::open("Contains markers", "Proposed file still contains conflict markers")
        }
        Mode::Accept => Status::done("Accept proposal", ProposalResolutionChoice::AcceptProposal),
        Mode::Ours => Status::done("Ours", choose(ConflictFileChoice::Ours)),
        Mode::Theirs => Status::done("Theirs", choose(ConflictFileChoice::Theirs)),
        Mode::Content => evaluate_content(file, edit),
        Mode::Chunks => evaluate_chunks(file, edit),
    }
}

fn marker_size(file: &ProposalSessionFile) -> usize {
    file.snapshot
        .document
        .as_ref()
        .map_or(7, |document| document.marker_size)
}

fn evaluate_content(file: &ProposalSessionFile, edit: &Edit) -> Status {
    if !text_editable(file) {
        return Status::open(
            "Choose a side",
            "A submodule or symbolic link cannot be replaced with text; choose Ours or Theirs",
        );
    }
    // No text of this file was ever in the box, so an empty box is something
    // nobody chose: landing it would erase a file the person never saw.
    if !edit.text_seen && edit.text.is_empty() {
        return Status::open("Choose a side", "This file is binary or too large to show here; choose Ours or Theirs, or enter its full text");
    }
    if edit.text.len() > MAX_CONTENT {
        return Status::open(
            "Too large",
            "Custom content exceeds the 16 MiB resolution limit",
        );
    }
    if has_markers(&edit.text, marker_size(file)) {
        return Status::open(
            "Custom \u{b7} markers",
            "Custom text still contains conflict markers",
        );
    }
    let choice = ConflictFileChoice::Content(edit.text.clone());
    Status::done(
        "Custom text",
        ProposalResolutionChoice::SessionChoice(choice),
    )
}

fn evaluate_chunks(file: &ProposalSessionFile, edit: &Edit) -> Status {
    let document = file.snapshot.document.as_ref();
    let Some(document) = document.filter(|d| d.diagnostics.is_empty() && d.total_conflicts > 0)
    else {
        let problems = document.map_or(String::new(), |d| d.diagnostics.join(" \u{b7} "));
        return if problems.is_empty() {
            Status::open("Manual needed", "Hunk editing is unavailable for this file; choose Custom full-file text, Ours, or Theirs")
        } else {
            Status::open("Malformed", problems)
        };
    };
    let (choices, total) = (&edit.choices, document.total_conflicts);
    if choices.len() > MAX_CHUNKS {
        return Status::open(
            "Limit exceeded",
            format!("File exceeds the {MAX_CHUNKS} conflict block limit"),
        );
    }
    if choices.len() != total {
        return Status::open(
            "Unresolved",
            "Resolution choices do not match conflict blocks",
        );
    }
    let custom = choices.iter().filter_map(|choice| match choice {
        Choice::Custom(text) => Some(text),
        _ => None,
    });
    if custom
        .clone()
        .any(|text| has_markers(text, document.marker_size))
    {
        return Status::open(
            "Markers remain",
            "Custom hunk text still contains conflict markers",
        );
    }
    if custom.map(String::len).sum::<usize>() > MAX_CUSTOM {
        return Status::open(
            "Limit exceeded",
            "Custom hunk text exceeds the 4 MiB editor limit",
        );
    }
    let left = unresolved(choices);
    let badge = format!("{}/{total}", total - left);
    if left > 0 {
        return Status::open(
            badge,
            format!("{} remaining", count(left, "unresolved hunk")),
        );
    }
    let choice = ConflictFileChoice::Chunks(choices.clone());
    Status::done(badge, ProposalResolutionChoice::SessionChoice(choice))
}

/// What to send, only when every file is resolved.
pub fn payload(
    snapshot: &ProposalSessionSnapshot,
    edits: &HashMap<String, FileEdit>,
) -> Option<Vec<ProposalFileResolutionInput>> {
    if snapshot.files.is_empty() {
        return None;
    }
    let one = |file: &ProposalSessionFile| {
        let choice = evaluate(file, &edits.get(&file.file_path)?.now)
            .answer
            .ok()?;
        Some(ProposalFileResolutionInput {
            file_path: file.file_path.clone(),
            revision: Some(file.snapshot.revision.clone()),
            choice,
        })
    };
    snapshot.files.iter().map(one).collect()
}

/// A proposal with edits, held while its view is closed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Workspace {
    pub snapshot: ProposalSessionSnapshot,
    pub edits: HashMap<String, FileEdit>,
    pub target: String,
    pub selected: Option<String>,
}

impl Workspace {
    pub fn open(snapshot: ProposalSessionSnapshot) -> Self {
        let files = snapshot.files.iter();
        let edits: HashMap<_, _> = files.map(|f| (f.file_path.clone(), open_file(f))).collect();
        let mut space = Self {
            target: snapshot.target_branch.clone().unwrap_or_default(),
            snapshot,
            edits,
            selected: None,
        };
        let files = &space.snapshot.files;
        let open = files.iter().find(|file| !space.status(file).is_resolved());
        space.selected = open.or(files.first()).map(|file| file.file_path.clone());
        space
    }

    pub fn file(&self) -> Option<&ProposalSessionFile> {
        let files = &self.snapshot.files;
        files
            .iter()
            .find(|file| Some(&file.file_path) == self.selected.as_ref())
    }

    pub fn status(&self, file: &ProposalSessionFile) -> Status {
        match self.edits.get(&file.file_path) {
            Some(edit) => evaluate(file, &edit.now),
            None => Status::open("Unresolved", "No resolution selected"),
        }
    }

    pub fn edited(&self) -> Vec<String> {
        let edited = self.edits.iter().filter(|(_, edit)| edit.is_edited());
        let mut paths: Vec<_> = edited.map(|(path, _)| path.clone()).collect();
        paths.sort();
        paths
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::model::tests::document;
    use super::*;

    fn stage(number: u8, text: Option<&str>, mode: &str) -> ConflictStage {
        ConflictStage {
            stage: number,
            mode: mode.into(),
            oid: format!("o{number}"),
            size: 1,
            text: text.map(str::to_string),
        }
    }

    /// A file with one open conflict.
    pub fn file(path: &str) -> ProposalSessionFile {
        ProposalSessionFile {
            file_path: path.into(),
            key: ConflictFileKey {
                path: path.into(),
                ours_oid: "ours-oid".into(),
                theirs_oid: "theirs-oid".into(),
                ..Default::default()
            },
            snapshot: ConflictSnapshot {
                file_path: path.into(),
                revision: format!("rev-{path}"),
                document: Some(document(path, &[("ours", "theirs")])),
                stages: vec![
                    stage(2, Some("ours\n"), "100644"),
                    stage(3, Some("theirs\n"), "100644"),
                ],
                worktree_mode: "100644".into(),
                ..Default::default()
            },
            proposed_text: Some("<<<<<<< a\nours\n=======\ntheirs\n>>>>>>> b\n".into()),
            proposed_state: ProposedFileState::HasMarkers,
            ..Default::default()
        }
    }

    fn unshown(path: &str, state: ProposedFileState, text: Option<&str>) -> ProposalSessionFile {
        let mut file = file(path);
        file.proposed_state = state;
        file.proposed_text = text.map(str::to_string);
        file.snapshot.document = None;
        file
    }

    pub fn snapshot(files: Vec<ProposalSessionFile>) -> ProposalSessionSnapshot {
        ProposalSessionSnapshot {
            proposal_ref: "refs/x/1".into(),
            proposal_commit_oid: "commit".into(),
            tip_oid: "tip0000000".into(),
            target_branch: Some("main".into()),
            files,
            ..Default::default()
        }
    }

    fn with_mode(file: &ProposalSessionFile, mode: Mode, text: Option<&str>) -> Edit {
        let mut edit = open_file(file).now;
        edit.mode = mode;
        if let Some(text) = text {
            edit.text = text.into();
        }
        edit
    }

    fn sends(file: &ProposalSessionFile, edit: &Edit) -> ProposalResolutionChoice {
        evaluate(file, edit).answer.unwrap()
    }

    #[test]
    fn only_a_resolved_file_starts_as_accepted() {
        let clean = unshown("a", ProposedFileState::Resolved, Some("{}\n"));
        let opened = open_file(&clean).now;
        assert_eq!(opened.mode, Mode::Accept);
        assert_eq!(
            sends(&clean, &opened),
            ProposalResolutionChoice::AcceptProposal
        );

        let marked = file("b");
        let opened = open_file(&marked).now;
        assert_eq!((opened.mode, opened.choices.len()), (Mode::Chunks, 1));
        assert_eq!(evaluate(&marked, &opened).badge, "0/1");

        let mut broken = file("c");
        broken.proposed_text = Some("<<<<<<< HEAD\nunclosed\n".into());
        let document = ConflictDocument {
            diagnostics: vec!["Unclosed".into()],
            marker_size: 7,
            ..Default::default()
        };
        broken.snapshot.document = Some(document);
        let opened = open_file(&broken).now;
        assert_eq!(opened.mode, Mode::Content);
        assert_eq!(evaluate(&broken, &opened).badge, "Custom \u{b7} markers");
    }

    #[test]
    fn a_file_nobody_saw_is_never_emptied() {
        let large = unshown("large", ProposedFileState::NotShown, None);
        let opened = open_file(&large).now;
        let status = evaluate(&large, &opened);
        assert!(status.answer.unwrap_err().contains("choose Ours or Theirs"));
        let content = |text: &str| {
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Content(text.into()))
        };
        assert_eq!(
            sends(&large, &with_mode(&large, Mode::Content, Some("typed\n"))),
            content("typed\n")
        );
        assert!(evaluate(&large, &with_mode(&large, Mode::Theirs, None)).is_resolved());
        // Emptying a file whose text was shown stays a choice.
        let shown = file("shown");
        assert_eq!(
            sends(&shown, &with_mode(&shown, Mode::Content, Some(""))),
            content("")
        );
    }

    #[test]
    fn what_was_not_resolved_waits_for_a_click() {
        let mut link = unshown("link", ProposedFileState::NotShown, None);
        link.snapshot.worktree_mode = "120000".into();
        for file in [
            unshown("kept", ProposedFileState::LeftByGit, Some("kept\n")),
            unshown("logo", ProposedFileState::LeftByGit, None),
            unshown("big", ProposedFileState::NotShown, None),
            link,
        ] {
            assert!(
                !evaluate(&file, &open_file(&file).now).is_resolved(),
                "{}",
                file.file_path
            );
            let accepted = with_mode(&file, Mode::Accept, None);
            assert_eq!(
                sends(&file, &accepted),
                ProposalResolutionChoice::AcceptProposal
            );
            assert!(!describe(&file).contains("resolved this file without"));
        }
        let absent = unshown("gone", ProposedFileState::Absent, None);
        assert!(!evaluate(&absent, &with_mode(&absent, Mode::Accept, None)).is_resolved());
    }

    #[test]
    fn it_says_which_side_git_kept() {
        let mut file = unshown("logo", ProposedFileState::LeftByGit, None);
        file.proposed_oid = Some("ours-oid".into());
        assert!(describe(&file).contains("drops the incoming change"));
        file.proposed_oid = Some("theirs-oid".into());
        assert!(describe(&file).contains("drops the current change"));
    }

    #[test]
    fn a_side_without_text_offers_none() {
        let mut one = file("a");
        one.snapshot.stages = vec![stage(1, Some("base"), "100644"), stage(3, None, "100644")];
        assert_eq!(seed_text(&one, Source::Ours), None);
        assert!(seed_unavailable(&one, Source::Ours).contains("deleted"));
        assert_eq!(seed_text(&one, Source::Theirs), None);
        assert!(seed_unavailable(&one, Source::Theirs).contains("cannot be shown"));
        one.snapshot.stages = vec![stage(2, Some(""), "100644")];
        assert_eq!(seed_text(&one, Source::Ours), Some(""));
        for mode in ["160000", "120000"] {
            one.snapshot.stages = vec![
                stage(2, Some("target"), mode),
                stage(3, Some("t"), "100644"),
            ];
            assert_eq!(seed_text(&one, Source::Ours), None);
            assert!(!evaluate(&one, &with_mode(&one, Mode::Content, Some("typed"))).is_resolved());
        }
    }

    #[test]
    fn line_endings_come_back_after_an_edit() {
        let edit = restore_line_endings;
        assert_eq!(edit("a\r\nb\r\n", "a\nx\nb\n", false), "a\r\nx\r\nb\r\n");
        assert_eq!(edit("a\r\nb", "a\nb\nc", false), "a\r\nb\r\nc");
        assert_eq!(
            edit("a\nb\r\nc\nd\r\n", "a\nb\nC\nd\n", false),
            "a\nb\r\nC\nd\r\n"
        );
        assert_eq!(edit("a\nb\n", "a\nz\nb\n", true), "a\nz\nb\n");
        assert_eq!(edit("a\r\n", "", false), "");
        assert_eq!(edit(&edit("", "a", true), "a\n", true), "a\r\n");
        assert_eq!(edit("", "a\nb", false), "a\nb");
        assert_eq!(edit("a\r\na\r\na\r\n", "a\na\n", false), "a\r\na\r\n");
    }

    #[test]
    fn nothing_is_sent_until_every_file_is_resolved() {
        let files = vec![
            unshown("a", ProposedFileState::Resolved, Some("{}")),
            file("b"),
            file("c"),
            file("d"),
            file("e"),
        ];
        let mut space = Workspace::open(snapshot(files));
        assert_eq!(space.selected.as_deref(), Some("b"));
        let set = |space: &mut Workspace, path: &str, change: &dyn Fn(&mut Edit)| {
            space.edits.get_mut(path).unwrap().change(change);
        };
        set(&mut space, "d", &|edit| edit.mode = Mode::Ours);
        set(&mut space, "e", &|edit| edit.mode = Mode::Theirs);
        set(&mut space, "b", &|edit| {
            edit.choices = vec![Choice::Custom("merged".into())]
        });
        set(&mut space, "c", &|edit| {
            (edit.mode, edit.text) = (Mode::Content, "<<<<<<< HEAD\n".into())
        });
        assert_eq!(payload(&space.snapshot, &space.edits), None);
        set(&mut space, "c", &|edit| edit.text = "fixed\n".into());
        let ready = serde_json::to_value(payload(&space.snapshot, &space.edits).unwrap()).unwrap();
        assert_eq!(
            ready,
            serde_json::json!([
                { "file_path": "a", "revision": "rev-a", "choice": "AcceptProposal" },
                { "file_path": "b", "revision": "rev-b", "choice": { "SessionChoice": { "Chunks": [{ "Custom": "merged" }] } } },
                { "file_path": "c", "revision": "rev-c", "choice": { "SessionChoice": { "Content": "fixed\n" } } },
                { "file_path": "d", "revision": "rev-d", "choice": { "SessionChoice": "Ours" } },
                { "file_path": "e", "revision": "rev-e", "choice": { "SessionChoice": "Theirs" } },
            ])
        );
        set(&mut space, "b", &|edit| {
            edit.choices = vec![Choice::Custom("<<<<<<< HEAD\n".into())]
        });
        assert_eq!(payload(&space.snapshot, &space.edits), None);
        set(&mut space, "b", &|edit| {
            edit.choices = vec![Choice::AcceptBothOursFirst]
        });
        set(&mut space, "c", &|edit| {
            edit.text = "x".repeat(MAX_CONTENT + 1)
        });
        assert_eq!(payload(&space.snapshot, &space.edits), None);
        assert_eq!(space.edited(), ["b", "c", "d", "e"]);
    }

    #[test]
    fn edits_go_back_and_forth() {
        let mut edit = open_file(&file("a"));
        assert!(!edit.is_edited() && !edit.undo());
        for n in 0..60 {
            edit.change(|now| now.text = n.to_string());
        }
        edit.change(|_| {});
        assert!(edit.undo());
        assert_eq!(edit.now.text, "58");
        assert!(edit.redo() && !edit.redo());
        assert_eq!(
            std::iter::from_fn(|| edit.undo().then_some(())).count(),
            MAX_HISTORY
        );
        assert!(edit.is_edited(), "what can be redone is not nothing");
        while edit.redo() {}
        for at in 1..40 {
            edit.type_in(at * 100, |now| now.text = "typed".repeat(at as usize));
        }
        assert!(edit.undo());
        assert_eq!(edit.now.text, "59");
    }

    #[test]
    fn the_source_document_stays_as_it_was() {
        let file = file("a");
        let edit = Edit {
            choices: vec![Choice::AcceptTheirs],
            ..open_file(&file).now
        };
        let made = materialize(&file, &edit).unwrap();
        assert_eq!(
            chunks(&made).next().unwrap().resolution,
            Choice::AcceptTheirs
        );
        let source = file.snapshot.document.as_ref().unwrap();
        assert_eq!(
            chunks(source).next().unwrap().resolution,
            Choice::Unresolved
        );
    }
}
