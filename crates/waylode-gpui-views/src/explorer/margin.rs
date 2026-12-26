// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeps the marks beside one open file in step with its text.
//!
//! Each kind of mark comes from one committed version, read when somebody
//! looks, and is lined up again with the text as it is typed. Nothing is read
//! or compared while its marks are turned off.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{prelude::*, Context, Entity, Subscription, Task};
use waylode_explorer::buffer::TextBuffer;
use waylode_explorer::margin::{
    blame_runs, change_marks, change_ticks, BlameLine, BlameRun, ChangeKind, ChangeMark, Marks,
    Tick, MAX_DIFF_LINES,
};

use super::backend::{AtHead, ExplorerBackend, FileContent};
use super::document::Document;
use super::settings::EditorSettings;
use super::text::grouped;

/// Files up to this many lines are lined up on every change, on the spot.
const IMMEDIATE_LINES: usize = 2_000;
/// How long marks may trail the typing in a longer one.
pub const PACE: Duration = Duration::from_millis(200);

const READING: &str = "Reading the committed version\u{2026}";
const NOT_COMMITTED: &str = "This file isn't in a commit yet, so every line is new.";
const NOT_TEXT: &str = "The committed version isn't text, so changes can't be marked.";
const APART: &str = "Part of this file differs too much from the committed version to line up, so ";

fn too_long() -> String {
    format!(
        "This file is over {} lines, too long to mark.",
        grouped(MAX_DIFF_LINES)
    )
}

/// Which text the marks stand beside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    /// The file as it is now, compared with HEAD.
    Working { path: String },
    /// The file as a commit has it, compared with the version it came from.
    Version {
        path: String,
        commit: String,
        /// Its path before the commit; `None` when the commit added the file.
        previous_path: Option<String>,
    },
}

/// Marks and the committed version they were made from.
pub struct Drawn<S, M> {
    pub source: Arc<Vec<S>>,
    pub marks: Vec<M>,
}

/// One committed version, followed by the marks it gives the current text.
struct Track<S, M> {
    /// Somebody looks at these marks.
    wanted: bool,
    source: Option<Arc<Vec<S>>>,
    drawn: Option<Drawn<S, M>>,
    /// Why there are no marks, or what to know about them.
    note: Option<String>,
    /// The last read failed, so asking again may help.
    failed: bool,
    pending: bool,
    read: Option<Task<()>>,
    line_up: Option<Task<()>>,
    /// The text the marks were made for, by its version.
    marked: Option<u64>,
}

impl<S, M> Default for Track<S, M> {
    fn default() -> Self {
        Self {
            wanted: false,
            source: None,
            drawn: None,
            note: None,
            failed: false,
            pending: false,
            read: None,
            line_up: None,
            marked: None,
        }
    }
}

enum Answer<S> {
    Is(Vec<S>),
    /// There is nothing to draw, for a reason.
    Nothing(String),
    Failed(String),
}

type Read<S> = fn(&dyn ExplorerBackend, &Subject) -> Answer<S>;

/// How the two kinds of marks differ.
trait Kind: Sized + 'static {
    type Source: Send + Sync + 'static;
    type Mark: Send + 'static;
    const READ: Read<Self::Source>;
    /// What a comparison that could not be exact leaves out.
    const NOT_EXACT: &'static str;

    fn track(margin: &mut Margin) -> &mut Track<Self::Source, Self::Mark>;
    fn line_up(source: &[Self::Source], text: &[&str]) -> Option<Marks<Self::Mark>>;
    fn finish(margin: &mut Margin, line_count: usize);
}

struct Changes;
struct Blame;

fn failure(what: &str, message: &str) -> String {
    format!(
        "Couldn't read {what}: {}.",
        message.trim_end().trim_end_matches('.')
    )
}

fn read_changes(backend: &dyn ExplorerBackend, subject: &Subject) -> Answer<String> {
    let text = match subject {
        Subject::Working { path } => backend.text_at_head(path),
        Subject::Version {
            previous_path: None,
            ..
        } => return Answer::Is(Vec::new()),
        Subject::Version {
            commit,
            previous_path: Some(path),
            ..
        } => backend
            .read_at(path, &format!("{commit}^"))
            .map(|content| match content {
                FileContent::Text { text, .. } => AtHead::Is(text),
                FileContent::Image { .. } | FileContent::Binary { .. } => AtHead::NotText,
            }),
    };
    match text {
        Ok(AtHead::Is(text)) => Answer::Is(text.split('\n').map(str::to_string).collect()),
        Ok(AtHead::NotCommitted) => Answer::Nothing(NOT_COMMITTED.to_string()),
        Ok(AtHead::NotText) => Answer::Nothing(NOT_TEXT.to_string()),
        Err(message) => Answer::Failed(failure("the committed version", &message)),
    }
}

fn read_blame(backend: &dyn ExplorerBackend, subject: &Subject) -> Answer<BlameLine> {
    let lines = match subject {
        Subject::Working { path } => backend.blame_at_head(path),
        Subject::Version { path, commit, .. } => backend.blame_at(path, commit).map(AtHead::Is),
    };
    match lines {
        Ok(AtHead::Is(lines)) => Answer::Is(lines),
        Ok(AtHead::NotCommitted) => Answer::Nothing(NOT_COMMITTED.to_string()),
        Ok(AtHead::NotText) => Answer::Nothing(NOT_TEXT.to_string()),
        Err(message) => Answer::Failed(failure("who changed these lines", &message)),
    }
}

impl Kind for Changes {
    type Source = String;
    type Mark = ChangeMark;
    const READ: Read<String> = read_changes;
    const NOT_EXACT: &'static str = "all of that part is marked as changed.";

    fn track(margin: &mut Margin) -> &mut Track<String, ChangeMark> {
        &mut margin.changes
    }

    fn line_up(source: &[String], text: &[&str]) -> Option<Marks<ChangeMark>> {
        change_marks(source, text)
    }

    fn finish(margin: &mut Margin, line_count: usize) {
        let drawn = margin.changes.drawn.as_ref();
        margin.ticks = drawn
            .map(|drawn| change_ticks(&drawn.marks, line_count))
            .unwrap_or_default();
    }
}

impl Kind for Blame {
    type Source = BlameLine;
    type Mark = BlameRun;
    const READ: Read<BlameLine> = read_blame;
    const NOT_EXACT: &'static str = "that part has no blame.";

    fn track(margin: &mut Margin) -> &mut Track<BlameLine, BlameRun> {
        &mut margin.blame
    }

    fn line_up(source: &[BlameLine], text: &[&str]) -> Option<Marks<BlameRun>> {
        blame_runs(source, text)
    }

    fn finish(_: &mut Margin, _: usize) {}
}

pub struct Margin {
    subject: Subject,
    backend: Arc<dyn ExplorerBackend>,
    document: Entity<Document>,
    settings: Entity<EditorSettings>,
    changes: Track<String, ChangeMark>,
    blame: Track<BlameLine, BlameRun>,
    /// The changes down the whole file.
    ticks: Vec<Tick<ChangeKind>>,
    /// Ages are measured from when the blame was read, so they do not shift
    /// under the reader.
    now: i64,
    /// The commit whose message was last asked for, and the answer.
    summary: Option<(String, Option<Result<String, String>>)>,
    summary_read: Option<Task<()>>,
    _changed: [Subscription; 2],
}

impl Margin {
    pub fn new(
        subject: Subject,
        document: Entity<Document>,
        settings: Entity<EditorSettings>,
        backend: Arc<dyn ExplorerBackend>,
        cx: &mut Context<Self>,
    ) -> Self {
        let _changed = [
            cx.observe(&document, |this, _, cx| {
                this.line_up::<Changes>(cx);
                this.line_up::<Blame>(cx);
            }),
            cx.observe(&settings, |this, _, cx| this.follow_settings(cx)),
        ];
        let mut this = Self {
            subject,
            backend,
            document,
            settings,
            changes: Track::default(),
            blame: Track::default(),
            ticks: Vec::new(),
            now: 0,
            summary: None,
            summary_read: None,
            _changed,
        };
        this.follow_settings(cx);
        this
    }

    pub fn changes(&self) -> Option<&Drawn<String, ChangeMark>> {
        self.changes.drawn.as_ref()
    }

    pub fn blame(&self) -> Option<&Drawn<BlameLine, BlameRun>> {
        self.blame.drawn.as_ref()
    }

    pub fn ticks(&self) -> &[Tick<ChangeKind>] {
        &self.ticks
    }

    pub fn now(&self) -> i64 {
        self.now
    }

    /// The first line of a commit's message, once it has been read.
    pub fn summary(&self, commit: &str) -> Option<&Result<String, String>> {
        let (of, answer) = self.summary.as_ref()?;
        answer.as_ref().filter(|_| of == commit)
    }

    /// Reads a commit's message. Blame does not carry it.
    pub fn ask_summary(&mut self, commit: &str, cx: &mut Context<Self>) {
        let known = self.summary.as_ref();
        if known.is_some_and(|(of, answer)| of == commit && !matches!(answer, Some(Err(_)))) {
            return;
        }
        self.summary = Some((commit.to_string(), None));
        let (backend, commit) = (self.backend.clone(), commit.to_string());
        self.summary_read = Some(cx.spawn(async move |this, cx| {
            let asked = commit.clone();
            let answer = cx
                .background_spawn(async move { backend.commit_summary(&asked) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.summary = Some((commit, Some(answer)));
                cx.notify();
            });
        }));
    }

    /// Whether the left side has marks, or soon will.
    pub fn has_side(&self, cx: &gpui::App) -> bool {
        let side = self.settings.read(cx).side;
        if side.is_blame() {
            self.blame.drawn.is_some() || self.blame.pending
        } else {
            self.changes.wanted
                && side == super::settings::MarginSide::Changes
                && (self.changes.drawn.is_some() || self.changes.pending)
        }
    }

    /// Why marks are missing or partial.
    pub fn notes(&self) -> Vec<&str> {
        let mut notes: Vec<&str> = [&self.changes.note, &self.blame.note]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        notes.dedup();
        notes
    }

    /// Why there are no change marks, when that is known.
    pub fn changes_note(&self) -> Option<&str> {
        self.changes.note.as_deref()
    }

    pub fn follows_changes(&self) -> bool {
        self.changes.wanted
    }

    /// A read failed and can be asked again.
    pub fn failed(&self) -> bool {
        self.changes.failed || self.blame.failed
    }

    /// Reads the committed version again: HEAD may have moved, or the last
    /// read failed. Marks stay until the answer is in.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.read::<Changes>(cx);
        self.read::<Blame>(cx);
    }

    fn follow_settings(&mut self, cx: &mut Context<Self>) {
        let settings = self.settings.read(cx);
        let changes = settings.overview || settings.side == super::settings::MarginSide::Changes;
        let blame = settings.side.is_blame();
        self.want::<Changes>(changes, cx);
        self.want::<Blame>(blame, cx);
    }

    fn want<K: Kind>(&mut self, wanted: bool, cx: &mut Context<Self>) {
        let track = K::track(self);
        if track.wanted == wanted {
            return;
        }
        *track = Track {
            wanted,
            ..Track::default()
        };
        K::finish(self, 0);
        self.read::<K>(cx);
        cx.notify();
    }

    fn read<K: Kind>(&mut self, cx: &mut Context<Self>) {
        let (backend, subject) = (self.backend.clone(), self.subject.clone());
        let track = K::track(self);
        if !track.wanted {
            return;
        }
        track.failed = false;
        if track.source.is_none() {
            track.pending = true;
            track.note = Some(READING.to_string());
        }
        // A newer read drops the answer of one still running.
        track.read = Some(cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move { K::READ(&*backend, &subject) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let track = K::track(this);
                track.pending = false;
                track.note = None;
                track.marked = None;
                track.line_up = None;
                match answer {
                    Answer::Is(source) if source.len() <= MAX_DIFF_LINES => {
                        track.source = Some(Arc::new(source));
                    }
                    Answer::Is(_) => track.has_nothing(too_long(), false),
                    Answer::Nothing(note) => track.has_nothing(note, false),
                    Answer::Failed(note) => track.has_nothing(note, true),
                }
                this.now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs().cast_signed());
                K::finish(this, 0);
                this.line_up::<K>(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Makes the marks fit the text as it is now. A long file is compared in
    /// the background, and at most once per [`PACE`] however fast one types.
    fn line_up<K: Kind>(&mut self, cx: &mut Context<Self>) {
        let entity = self.document.clone();
        let document = entity.read(cx);
        let (version, Some(buffer)) = (document.version(), document.buffer()) else {
            return;
        };
        let count = buffer.line_count();
        let track = K::track(self);
        let Some(source) = track.source.clone() else {
            return;
        };
        if track.marked == Some(version) || track.line_up.is_some() {
            return;
        }
        if count.max(source.len()) <= IMMEDIATE_LINES {
            let lines: Vec<&str> = (0..count).map(|line| buffer.line(line)).collect();
            let found = K::line_up(&source, &lines);
            self.take_marks::<K>(source, version, count, found);
            cx.notify();
            return;
        }
        let first = track.drawn.is_none();
        track.line_up = Some(cx.spawn(async move |this, cx| {
            if !first {
                cx.background_executor().timer(PACE).await;
            }
            let text = this.read_with(cx, |this, cx| {
                let document = this.document.read(cx);
                let text = document.buffer().map(TextBuffer::text);
                text.map(|text| (document.version(), text))
            });
            let Ok(Some((version, text))) = text else {
                return;
            };
            let from = source.clone();
            let (count, found) = cx
                .background_spawn(async move {
                    let lines: Vec<&str> = text.split('\n').collect();
                    (lines.len(), K::line_up(&from, &lines))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                K::track(this).line_up = None;
                this.take_marks::<K>(source, version, count, found);
                // Typed on meanwhile: once more, for the text as it is now.
                this.line_up::<K>(cx);
                cx.notify();
            });
        }));
    }

    fn take_marks<K: Kind>(
        &mut self,
        source: Arc<Vec<K::Source>>,
        version: u64,
        line_count: usize,
        found: Option<Marks<K::Mark>>,
    ) {
        let track = K::track(self);
        track.marked = Some(version);
        track.note = match &found {
            None => Some(too_long()),
            Some(marks) if !marks.exact => Some(format!("{APART}{}", K::NOT_EXACT)),
            Some(_) => None,
        };
        track.drawn = found.map(|found| Drawn {
            source,
            marks: found.marks,
        });
        K::finish(self, line_count);
    }
}

impl<S, M> Track<S, M> {
    fn has_nothing(&mut self, note: String, failed: bool) {
        self.source = None;
        self.drawn = None;
        self.note = Some(note);
        self.failed = failed;
    }
}
