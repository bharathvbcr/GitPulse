// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One open file in one group: its text or a preview of it, and what stands
//! around that. The document itself is shared with the other groups.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, App, ClipboardItem, Context, Entity,
    EventEmitter, FocusHandle, Focusable, Pixels, Point, Role, Window,
};
use waylode_explorer::buffer::{IndentStyle, LineEnding, Position, TextBuffer};
use waylode_explorer::formats::FilePreview;
use waylode_explorer::margin::{body_length, change_marks};
use waylode_gpui_views::explorer::backend::{HistoryEntry, PatchText};
use waylode_gpui_views::explorer::diff_pane::DiffPane;
use waylode_gpui_views::explorer::document::{Body, Document};
use waylode_gpui_views::explorer::editor::{Beside, CodeEditor};
use waylode_gpui_views::explorer::history::{short_id, FileHistory, HistoryEvent};
use waylode_gpui_views::explorer::margin::Margin;
use waylode_gpui_views::explorer::settings::MarginSide;
use waylode_gpui_views::explorer::EditorEvent;
use waylode_gpui_views::kit::format::{bytes, plural};
use waylode_gpui_views::kit::menu::MenuEvent;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, disabled_button, empty, failure, icon_button, loading, notice, segment,
    segments, toggle_chip, toolbar, Tone,
};
use waylode_gpui_views::kit::{
    Destination, Icon, Load, Menu, MenuEntry, SurfaceEvent, Theme, ToastKind,
};

use super::actions::Host;
use super::asset::AssetView;
use super::blame::BlamePanel;
use super::find::{FindBar, FindEvent};
use super::hex::HexView;
use super::json::JsonView;
use super::keys::ViewerEvent;
use super::note::NoteView;
use super::picture::{PictureView, SvgView};
use super::structured::{ArchiveView, NotebookView};
use super::table::TableView;
use super::version::{PatchHost, VersionView};
use super::{ask, pressable};
use crate::model::file_ops::overwrite_note;
use crate::model::formats::{
    binary_format, is_json_lines, text_format, BinaryFormat, PreviewMode, TextFormat,
};
use crate::model::grouped;
use crate::model::line_search::{
    find_matches, first_match_from, step_match, LineMatch, SearchResult,
};
use crate::model::markdown::LinkAction;
use crate::model::replace::{replace_all, replace_match, Replacement};
use crate::model::text_diff::compare_texts;
use crate::model::web_page::file_page_of;
use crate::wire::{FileBlob, FileSymbols, LanguageInfo};

const HISTORY_WIDTH: Pixels = px(280.);
/// Narrower than this, the history stands under the file.
const HISTORY_BESIDE: Pixels = px(600.);

#[derive(Clone, Debug, PartialEq)]
pub enum PaneEvent {
    Save,
    Overwrite,
    /// Throw the draft away and read the file again. The area asks first.
    Reload,
    SaveAs,
    /// A line, a linked file, or this same file at another line.
    Open {
        path: String,
        line: Option<usize>,
        column: Option<usize>,
    },
    /// Text for an agent's prompt.
    Send(String),
    Tray(usize, usize),
    /// Put the file back as this commit has it.
    Restore(String),
    OpenOutside,
    Surface(SurfaceEvent),
    MarginChanged,
}

enum Viewer {
    Table(Entity<TableView>),
    Notebook(Entity<NotebookView>),
    Archive(Entity<ArchiveView>),
    Json(Entity<JsonView>),
    Svg(Entity<SvgView>),
    Note(Entity<NoteView>),
    Picture(Entity<PictureView>),
    Asset(Entity<AssetView>),
    Unreadable(String),
}

/// What a viewer was made from, to tell when it is out of date.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Made {
    Text(u64),
    /// The address of what the host parsed or decoded.
    Of(usize),
    Once,
}

#[derive(Clone)]
enum PaneMenu {
    Side(MarginSide),
    Overview,
    Checks,
    Step(bool),
    Focus,
    Retry,
}

/// What a diff of an old version was made from.
#[derive(Clone, PartialEq, Eq)]
struct DiffOf {
    view: VersionView,
    commit: String,
    path: String,
    /// The edit of the current text it was compared with.
    edit: u64,
}

struct VersionDiff {
    of: DiffOf,
    /// `None` when nothing differs.
    shown: Load<Option<Entity<DiffPane>>>,
    title: String,
    nothing: (&'static str, &'static str),
}

pub struct FilePane {
    host: Host,
    path: String,
    document: Entity<Document>,
    beside: Beside,
    editor: Entity<CodeEditor>,
    format: Option<TextFormat>,
    mode: PreviewMode,
    viewer: Option<(Viewer, Made)>,
    /// The bytes of a file shown as what they make up otherwise.
    show_bytes: bool,
    bytes: Load<Entity<HexView>>,
    find: Option<Entity<FindBar>>,
    found: SearchResult,
    current: usize,
    /// The text that was searched.
    searched: u64,
    blame: Option<Entity<BlamePanel>>,
    history: Option<Entity<FileHistory>>,
    version_view: VersionView,
    version_diff: Option<VersionDiff>,
    symbols: Load<FileSymbols>,
    show_outline: bool,
    /// The file as it is on disk, for what the editor cannot know from text.
    blob: Load<FileBlob>,
    compare: bool,
    language: Option<LanguageInfo>,
    /// A place to go to once there is text.
    wanted: Option<(usize, Option<usize>)>,
    menu: Option<Entity<Menu<PaneMenu>>>,
    width: Pixels,
}

impl EventEmitter<PaneEvent> for FilePane {}

impl Focusable for FilePane {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if let Some(blame) = &self.blame {
            return blame.focus_handle(cx);
        }
        if self.shows_viewer() {
            match self.viewer.as_ref().map(|(viewer, _)| viewer) {
                Some(Viewer::Table(it)) => return it.focus_handle(cx),
                Some(Viewer::Json(it)) => return it.focus_handle(cx),
                Some(Viewer::Svg(it)) => return it.focus_handle(cx),
                Some(Viewer::Note(it)) => return it.focus_handle(cx),
                Some(Viewer::Picture(it)) => return it.focus_handle(cx),
                _ => {}
            }
        }
        self.editor.focus_handle(cx)
    }
}

/// The place of a byte in a text whose lines end in `\n`.
fn position_of(text: &str, at: usize) -> Position {
    let before = &text[..at];
    let start = before.rfind('\n').map_or(0, |it| it + 1);
    Position::new(before.matches('\n').count(), at - start)
}

fn mode_name(format: TextFormat, mode: PreviewMode) -> &'static str {
    match (format, mode) {
        (TextFormat::Table, PreviewMode::Preview) => "Table",
        (TextFormat::Json, PreviewMode::Preview) => "Tree",
        (TextFormat::Notebook, PreviewMode::Preview) => "Notebook",
        (TextFormat::Markdown, PreviewMode::Preview) => "Rendered",
        (_, PreviewMode::Preview) => "Preview",
        (_, PreviewMode::Split) => "Split",
        (TextFormat::Markdown, PreviewMode::Source) => "Raw",
        (TextFormat::Svg, PreviewMode::Source) => "Code",
        (_, PreviewMode::Source) => "Source",
    }
}

impl FilePane {
    pub fn new(
        host: Host,
        document: Entity<Document>,
        beside: Beside,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = document.read(cx).path().to_string();
        let editor = cx.new(|cx| CodeEditor::new(document.clone(), beside.clone(), cx));
        cx.observe_in(&document, window, |this, _, window, cx| {
            this.document_changed(window, cx);
        })
        .detach();
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        cx.observe(&beside.margin, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&editor, |this, _, event, cx| match event.clone() {
            EditorEvent::Announce(text) => this.say(text, cx),
            EditorEvent::OpenRevision { commit, path } => this.open_revision(commit, path, cx),
        })
        .detach();
        // There is no web view to show a page in, so HTML is its source.
        let format = text_format(&path).filter(|it| *it != TextFormat::Html);
        let mode = format.map_or(PreviewMode::Source, |it| it.mode(&*host.prefs));
        let mut this = Self {
            host,
            path,
            document,
            beside,
            editor,
            format,
            mode,
            viewer: None,
            show_bytes: false,
            bytes: Load::Idle,
            find: None,
            found: SearchResult::default(),
            current: 0,
            searched: 0,
            blame: None,
            history: None,
            version_view: VersionView::File,
            version_diff: None,
            symbols: Load::Idle,
            show_outline: false,
            blob: Load::Idle,
            compare: false,
            language: None,
            wanted: None,
            menu: None,
            width: Pixels::ZERO,
        };
        this.read_about(cx);
        this.refresh_viewer(cx);
        this
    }

    // What others ask

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn document(&self) -> &Entity<Document> {
        &self.document
    }

    pub fn editor(&self) -> &Entity<CodeEditor> {
        &self.editor
    }

    pub fn mode(&self) -> PreviewMode {
        self.mode
    }

    pub fn blame(&self) -> Option<&Entity<BlamePanel>> {
        self.blame.as_ref()
    }

    pub fn history(&self) -> Option<&Entity<FileHistory>> {
        self.history.as_ref()
    }

    pub fn found(&self) -> &SearchResult {
        &self.found
    }

    fn say(&self, text: String, cx: &mut Context<Self>) {
        cx.emit(PaneEvent::Surface(SurfaceEvent::toast(
            ToastKind::Info,
            text,
        )));
    }

    /// What is read once for a file, besides its text.
    fn read_about(&mut self, cx: &mut Context<Self>) {
        let (host, path) = (self.host.clone(), self.path.clone());
        ask(
            cx,
            move || host.files.detect_language(&path),
            |this, answer, cx| {
                // A name is a nicety: without one the bar leaves it out.
                this.language = answer.ok();
                cx.notify();
            },
        );
        self.read_blob(cx);
    }

    fn read_blob(&mut self, cx: &mut Context<Self>) {
        if self.blob.is_loading() {
            return;
        }
        self.blob.start();
        let (host, path) = (self.host.clone(), self.path.clone());
        ask(
            cx,
            move || host.files.file_blob(&host.root_text(), host.folder, &path),
            |this, answer, cx| {
                this.blob.finish(answer);
                cx.notify();
            },
        );
    }

    /// The file may have changed on disk; its text was asked for already.
    pub fn refreshed(&mut self, cx: &mut Context<Self>) {
        self.read_blob(cx);
        if let Some(blame) = &self.blame {
            blame.update(cx, BlamePanel::reload);
        }
        if let Some(history) = &self.history {
            history.update(cx, FileHistory::reload);
        }
        if self.show_outline {
            self.read_symbols(cx);
        }
        if matches!(self.viewer, Some((Viewer::Asset(_), _))) {
            self.viewer = None;
            self.refresh_viewer(cx);
        }
    }

    fn document_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.document.read(cx).conflict().is_none() {
            self.compare = false;
        } else if !self.compare && self.blob.value().is_none() {
            self.read_blob(cx);
        }
        self.refresh_viewer(cx);
        self.sync_version(cx);
        if let Some((line, column)) = self.wanted {
            if self.document.read(cx).buffer().is_some() {
                self.wanted = None;
                self.go_to(line, column, window, cx);
            }
        }
        if self.searched != self.document.read(cx).version() {
            self.search(cx);
        }
        cx.notify();
    }

    // Previews

    fn shows_viewer(&self) -> bool {
        self.viewer.is_some() && self.mode != PreviewMode::Source
    }

    /// Makes or renews the preview when one is to be seen.
    fn refresh_viewer(&mut self, cx: &mut Context<Self>) {
        let document = self.document.read(cx);
        let version = document.version();
        let name = self.path.clone();
        let (viewer, made) = match document.body() {
            Body::Loading | Body::Failed(_) => {
                self.viewer = None;
                return;
            }
            Body::Image(image) => {
                let made = Made::Of(Arc::as_ptr(image) as usize);
                if self.is_made(made) {
                    return;
                }
                let image = image.clone();
                let mime = image.format().mime_type().to_string();
                let view = cx.new(|cx| PictureView::new(name, mime, image, cx));
                (Viewer::Picture(view), made)
            }
            Body::Binary { .. } => {
                let preview = document.visible_preview().cloned();
                let made = preview
                    .as_ref()
                    .map_or(Made::Once, |it| Made::Of(Arc::as_ptr(it) as usize));
                if self.is_made(made) {
                    return;
                }
                let archive = binary_format(&self.path) == Some(BinaryFormat::Archive);
                match preview.as_deref() {
                    Some(FilePreview::Archive(it)) => {
                        let it = Arc::new(it.clone());
                        let view = cx.new(|cx| ArchiveView::new(it, cx));
                        (Viewer::Archive(view), made)
                    }
                    Some(FilePreview::Unreadable { reason }) if archive => {
                        (Viewer::Unreadable(reason.clone()), made)
                    }
                    _ => {
                        let host = self.host.clone();
                        let view = cx.new(|cx| AssetView::new(host, name, cx));
                        self.listen(&view, cx);
                        (Viewer::Asset(view), made)
                    }
                }
            }
            Body::Text(buffer) => {
                let Some(format) = self.format else {
                    self.viewer = None;
                    return;
                };
                if matches!(format, TextFormat::Table | TextFormat::Notebook) {
                    let Some(preview) = document.visible_preview().cloned() else {
                        self.viewer = None;
                        return;
                    };
                    let made = Made::Of(Arc::as_ptr(&preview) as usize);
                    if self.is_made(made) {
                        return;
                    }
                    let viewer = match &*preview {
                        FilePreview::Table(it) => {
                            let it = Arc::new(it.clone());
                            Viewer::Table(cx.new(|cx| TableView::new(name, it, cx)))
                        }
                        FilePreview::Notebook(it) => {
                            let view = cx.new(|_| NotebookView::new(name, it));
                            self.listen(&view, cx);
                            Viewer::Notebook(view)
                        }
                        FilePreview::Unreadable { reason } => Viewer::Unreadable(reason.clone()),
                        _ => Viewer::Unreadable("There is no preview for this file.".into()),
                    };
                    self.viewer = Some((viewer, made));
                    return;
                }
                let made = Made::Text(version);
                // What nobody sees is not parsed again at every key.
                if self.mode == PreviewMode::Source || self.is_made(made) {
                    return;
                }
                let text = buffer.text();
                match &mut self.viewer {
                    Some((Viewer::Json(view), now)) => {
                        *now = made;
                        view.update(cx, |view, cx| view.set_text(text, cx));
                        return;
                    }
                    Some((Viewer::Svg(view), now)) => {
                        *now = made;
                        view.update(cx, |view, cx| view.set_text(text, cx));
                        return;
                    }
                    Some((Viewer::Note(view), now)) => {
                        *now = made;
                        view.update(cx, |view, cx| view.set_text(text, cx));
                        return;
                    }
                    _ => {}
                }
                let viewer = match format {
                    TextFormat::Json => {
                        let lines = is_json_lines(&self.path);
                        let view = cx.new(|cx| JsonView::new(name, lines, text, cx));
                        self.listen(&view, cx);
                        Viewer::Json(view)
                    }
                    TextFormat::Svg => {
                        let prefs = self.host.prefs.clone();
                        let view = cx.new(|cx| SvgView::new(name, text, prefs, cx));
                        self.listen(&view, cx);
                        Viewer::Svg(view)
                    }
                    _ => {
                        let host = self.host.clone();
                        let view = cx.new(|cx| NoteView::new(host, name, text, cx));
                        self.listen(&view, cx);
                        Viewer::Note(view)
                    }
                };
                (viewer, made)
            }
        };
        if matches!(
            viewer,
            Viewer::Picture(_) | Viewer::Archive(_) | Viewer::Asset(_)
        ) {
            // These have no source to show instead.
            self.mode = PreviewMode::Preview;
        }
        self.viewer = Some((viewer, made));
        cx.notify();
    }

    fn is_made(&self, made: Made) -> bool {
        self.viewer.as_ref().is_some_and(|(_, it)| *it == made)
    }

    fn listen<V: EventEmitter<ViewerEvent>>(&self, view: &Entity<V>, cx: &mut Context<Self>) {
        cx.subscribe(view, |this, _, event: &ViewerEvent, cx| {
            this.viewer_event(event.clone(), cx);
        })
        .detach();
    }

    fn viewer_event(&mut self, event: ViewerEvent, cx: &mut Context<Self>) {
        match event {
            ViewerEvent::GoTo { line, column } => {
                // The same file: the area sends it back here with a window.
                let path = self.path.clone();
                cx.emit(PaneEvent::Open {
                    path,
                    line: Some(line),
                    column,
                });
            }
            ViewerEvent::ShowSource => self.set_mode(PreviewMode::Source, cx),
            ViewerEvent::Open { path, line } => cx.emit(PaneEvent::Open {
                path,
                line,
                column: None,
            }),
            ViewerEvent::OpenOutside => cx.emit(PaneEvent::OpenOutside),
            ViewerEvent::Surface(event) => cx.emit(PaneEvent::Surface(event)),
            ViewerEvent::Follow(action) => match action {
                LinkAction::Fragment(_) => {}
                LinkAction::External(url) => {
                    cx.emit(PaneEvent::Surface(SurfaceEvent::OpenUrl(url)));
                }
                LinkAction::File {
                    path, line, column, ..
                } => cx.emit(PaneEvent::Open { path, line, column }),
                LinkAction::Refused(why) => {
                    cx.emit(PaneEvent::Surface(SurfaceEvent::toast(
                        ToastKind::Warning,
                        why,
                    )));
                }
            },
        }
    }

    pub fn set_mode(&mut self, mode: PreviewMode, cx: &mut Context<Self>) {
        let Some(format) = self.format else {
            return;
        };
        self.mode = mode;
        // The choice holds here even when it cannot be stored.
        let _ = format.remember(&*self.host.prefs, mode);
        self.refresh_viewer(cx);
        cx.notify();
    }

    fn set_bytes(&mut self, show: bool, cx: &mut Context<Self>) {
        self.show_bytes = show;
        if show && self.bytes.value().is_none() && !self.bytes.is_loading() {
            self.bytes.start();
            let (host, path) = (self.host.clone(), self.path.clone());
            ask(
                cx,
                move || {
                    host.files
                        .asset_bytes(&host.root_text(), host.folder, &path)
                },
                |this, answer: Result<Vec<u8>, String>, cx| {
                    let name = this.path.clone();
                    let view = answer.map(|it| cx.new(|cx| HexView::new(Arc::new(it), name, cx)));
                    this.bytes.finish(view);
                    cx.notify();
                },
            );
        }
        cx.notify();
    }

    // Going to a place, and finding one

    /// Shows a line of the file as it is now. Both count from 1.
    pub fn go_to(
        &mut self,
        line: usize,
        column: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.blame = None;
        if let Some(history) = &self.history {
            history.update(cx, FileHistory::back_to_current);
        }
        if self.document.read(cx).buffer().is_none() {
            self.wanted = Some((line, column));
            return;
        }
        if self.mode == PreviewMode::Preview {
            // Not remembered: the person asked for a place, not for this view.
            self.mode = PreviewMode::Source;
        }
        let at = Position::new(line.max(1) - 1, column.unwrap_or(1).max(1) - 1);
        self.editor
            .update(cx, |editor, cx| editor.select(at, at, window, cx));
        cx.notify();
    }

    pub fn open_find(&mut self, line: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(blame) = self.blame.clone() {
            blame.update(cx, |it, cx| it.open_find(line, window, cx));
            return;
        }
        if let (true, Some((Viewer::Note(note), _))) = (self.shows_viewer(), &self.viewer) {
            if !line && self.mode == PreviewMode::Preview {
                let note = note.clone();
                note.update(cx, |it, cx| it.open_find(false, window, cx));
                return;
            }
        }
        if self.document.read(cx).buffer().is_none() {
            return;
        }
        if self.mode == PreviewMode::Preview {
            self.mode = PreviewMode::Source;
        }
        let find = match &self.find {
            Some(find) => find.clone(),
            None => {
                let can_edit = self.document.read(cx).read_only().is_none();
                let find =
                    cx.new(|cx| FindBar::new("code-find", "Find in file", can_edit, window, cx));
                cx.subscribe_in(&find, window, |this, _, event, window, cx| {
                    this.find_event(*event, window, cx);
                })
                .detach();
                self.find.insert(find).clone()
            }
        };
        let picked = self.editor.read(cx).selected_text(cx);
        let seed = (!picked.is_empty() && !picked.contains('\n')).then_some(picked);
        find.update(cx, |find, cx| {
            if line {
                find.open_line(window, cx);
            } else {
                find.open(seed.as_deref(), window, cx);
            }
        });
        self.search(cx);
        cx.notify();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.find.clone() else {
            return;
        };
        let (query, options) = (find.read(cx).query(cx), find.read(cx).options());
        let document = self.document.read(cx);
        self.searched = document.version();
        let Some(buffer) = document.buffer() else {
            return;
        };
        let count = buffer.line_count();
        self.found = find_matches(count, |at| Cow::Borrowed(buffer.line(at)), &query, options);
        let last = self.found.matches.len().saturating_sub(1);
        self.current = self.current.min(last);
        self.show_found(count, cx);
    }

    fn show_found(&self, lines: usize, cx: &mut Context<Self>) {
        if let Some(find) = &self.find {
            find.update(cx, |it, cx| it.show(&self.found, self.current, lines, cx));
        }
    }

    fn select_match(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(found) = self.found.matches.get(at).copied() else {
            return;
        };
        self.current = at;
        let start = Position::new(found.line, found.start);
        let end = Position::new(found.line, found.start + found.len);
        self.editor
            .update(cx, |editor, cx| editor.select(start, end, window, cx));
        let lines = self
            .document
            .read(cx)
            .buffer()
            .map_or(0, TextBuffer::line_count);
        self.show_found(lines, cx);
    }

    fn find_event(&mut self, event: FindEvent, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.found.matches.len();
        match event {
            FindEvent::Changed => {
                self.search(cx);
                let from = self.editor.read(cx).selection(cx).start().line;
                if let Some(at) = first_match_from(&self.found.matches, from) {
                    self.select_match(at, window, cx);
                }
            }
            FindEvent::Step { back } => {
                if let Some(at) = step_match(self.current, count, back) {
                    self.select_match(at, window, cx);
                }
            }
            FindEvent::GoToLine(line) => {
                self.go_to(line, None, window, cx);
                self.close_find(window, cx);
            }
            FindEvent::Replace => self.replace_current(window, cx),
            FindEvent::ReplaceAll => self.replace_every(window, cx),
            FindEvent::Closed => self.close_find(window, cx),
        }
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        self.found = SearchResult::default();
        let focus = self.editor.focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn put(
        &mut self,
        range: Range<Position>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let done = self.document.update(cx, |document, cx| {
            document.edit(cx, |buffer| {
                let range =
                    buffer.position_to_utf16(range.start)..buffer.position_to_utf16(range.end);
                buffer.replace_utf16(Some(range), text);
                buffer.cursor()
            })
        });
        if let Some(at) = done {
            self.editor
                .update(cx, |editor, cx| editor.select(at, at, window, cx));
        }
        done.is_some()
    }

    fn replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(find), Some(found)) = (
            self.find.clone(),
            self.found.matches.get(self.current).copied(),
        ) else {
            return;
        };
        let find = find.read(cx);
        let (query, with, options) = (find.query(cx), find.replacement(cx), find.options());
        let change = self.document.read(cx).buffer().and_then(|buffer| {
            replace_match(buffer.line(found.line), found, &query, &with, options)
        });
        if let Some(Replacement { range, text }) = change {
            let range =
                Position::new(found.line, range.start)..Position::new(found.line, range.end);
            self.put(range, &text, window, cx);
        }
        self.search(cx);
        let cursor = self.editor.read(cx).selection(cx).head;
        let after = |it: &LineMatch| (it.line, it.start) >= (cursor.line, cursor.column);
        let next = self.found.matches.iter().position(after).unwrap_or(0);
        self.select_match(next, window, cx);
    }

    fn replace_every(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = self.find.clone() else {
            return;
        };
        let find = find.read(cx);
        let (query, with, options) = (find.query(cx), find.replacement(cx), find.options());
        let Some(text) = self.document.read(cx).buffer().map(TextBuffer::text) else {
            return;
        };
        let all = replace_all(&text, &query, &with, options);
        let Some(Replacement { range, text: new }) = all.edit else {
            return;
        };
        let range = position_of(&text, range.start)..position_of(&text, range.end);
        if self.put(range, &new, window, cx) {
            let count = plural(all.count, "match", "matches");
            let more = if all.truncated {
                " There are more: replace again to go on."
            } else {
                ""
            };
            self.say(format!("Replaced {count}.{more}"), cx);
        }
        self.search(cx);
    }

    // Blame, history, outline

    pub fn toggle_blame(&mut self, cx: &mut Context<Self>) {
        let shows_version = self
            .history
            .as_ref()
            .is_some_and(|it| it.read(cx).shown().is_some());
        if shows_version {
            // The blame is of the file as it is, so that is shown with it.
            if let Some(history) = &self.history {
                history.update(cx, FileHistory::back_to_current);
            }
            if self.blame.is_some() {
                return;
            }
        }
        if self.blame.take().is_none() {
            self.open_blame(cx);
        }
        cx.notify();
    }

    pub fn open_blame(&mut self, cx: &mut Context<Self>) {
        if self.host.folder || self.blame.is_some() {
            return;
        }
        let (host, path) = (self.host.clone(), self.path.clone());
        let blame = cx.new(|cx| BlamePanel::new(host, path, cx));
        cx.subscribe(&blame, |_, _, event: &SurfaceEvent, cx| {
            cx.emit(PaneEvent::Surface(event.clone()));
        })
        .detach();
        self.blame = Some(blame);
        cx.notify();
    }

    fn history_or_new(&mut self, cx: &mut Context<Self>) -> Option<Entity<FileHistory>> {
        if self.host.folder {
            return None;
        }
        if let Some(history) = &self.history {
            return Some(history.clone());
        }
        let (editor, settings) = (self.editor.clone(), self.beside.settings.clone());
        let backend = self.host.explorer.clone();
        let history = cx.new(|cx| FileHistory::new(editor, settings, backend, cx));
        cx.observe(&history, |this, _, cx| {
            this.sync_version(cx);
            cx.notify();
        })
        .detach();
        cx.subscribe(
            &history,
            |this, history, event: &HistoryEvent, cx| match event {
                HistoryEvent::Close => {
                    this.history = None;
                    cx.notify();
                }
                HistoryEvent::Announce(text) => this.say(text.clone(), cx),
                HistoryEvent::OpenRevision { commit, path } => {
                    let (commit, path) = (commit.clone(), path.clone());
                    history.update(cx, |it, cx| it.open_at(commit, path, cx));
                }
            },
        )
        .detach();
        self.history = Some(history.clone());
        cx.notify();
        Some(history)
    }

    pub fn toggle_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.take().is_some() {
            let focus = self.focus_handle(cx);
            window.focus(&focus, cx);
        } else if let Some(history) = self.history_or_new(cx) {
            let focus = history.focus_handle(cx);
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub fn step_history(&mut self, older: bool, cx: &mut Context<Self>) {
        if let Some(history) = self.history_or_new(cx) {
            history.update(cx, |it, cx| it.step(older, cx));
        }
    }

    pub fn open_revision(&mut self, commit: String, path: String, cx: &mut Context<Self>) {
        if let Some(history) = self.history_or_new(cx) {
            history.update(cx, |it, cx| it.open_at(commit, path, cx));
        }
    }

    fn set_version_view(&mut self, view: VersionView, cx: &mut Context<Self>) {
        self.version_view = view;
        self.sync_version(cx);
        cx.notify();
    }

    /// Reads the diff that the chosen view of the shown version needs.
    fn sync_version(&mut self, cx: &mut Context<Self>) {
        let history = self.history.clone();
        let entry = history.and_then(|it| Some(it.read(cx).shown()?.entry.clone()));
        let Some(entry) = entry else {
            // The next version opens as the file it was.
            self.version_diff = None;
            self.version_view = VersionView::File;
            return;
        };
        if self.version_view == VersionView::File {
            self.version_diff = None;
            return;
        }
        let compares = self.version_view == VersionView::Compare;
        let of = DiffOf {
            view: self.version_view,
            commit: entry.commit.clone(),
            path: entry.path.clone(),
            edit: if compares {
                self.document.read(cx).version()
            } else {
                0
            },
        };
        if self.version_diff.as_ref().is_some_and(|it| it.of == of) {
            return;
        }
        let id = short_id(&entry.commit).to_string();
        let (host, path) = (self.host.clone(), entry.path.clone());
        let mut diff = VersionDiff {
            of: of.clone(),
            shown: Load::default(),
            title: format!("Changes in {id}"),
            nothing: (
                "No line changes",
                "This commit changed the file's name or mode, or merged it, without changing a line.",
            ),
        };
        if compares {
            let Some((old, new)) = self.both_sides(cx) else {
                return self.version_diff = None;
            };
            let unsaved = self.document.read(cx).is_dirty();
            diff.shown.start();
            self.version_diff = Some(diff);
            ask(
                cx,
                move || compare_texts(&old, &new),
                move |this, compared, cx| {
                    let Some(diff) = this.version_diff.as_mut().filter(|it| it.of == of) else {
                        return;
                    };
                    let mut title = format!("{id} compared with the current file");
                    if unsaved {
                        title.push_str(", unsaved edits included");
                    }
                    diff.nothing.0 = "No differences";
                    diff.nothing.1 = "The current file is the same as this version.";
                    if compared.endings_ignored {
                        title.push_str(", line endings not compared");
                        diff.nothing.1 = "Every line is the same. Line endings are not compared.";
                    }
                    diff.title = title;
                    let patch = PatchText {
                        text: compared.text,
                        truncated: None,
                    };
                    this.put_version_diff(Ok(patch), cx);
                },
            );
            return;
        }
        diff.shown.start();
        self.version_diff = Some(diff);
        ask(
            cx,
            move || {
                let root = host.root_text();
                host.files.commit_file_diff(&root, &entry.commit, &path)
            },
            move |this, answer, cx| {
                if this.version_diff.as_ref().is_some_and(|it| it.of == of) {
                    let patch = answer.map(|it| PatchText {
                        text: it.text,
                        truncated: it.truncated.then(|| {
                            let why = it.truncation_reason;
                            why.unwrap_or_else(|| "it is larger than is read in one go".into())
                        }),
                    });
                    this.put_version_diff(patch, cx);
                }
            },
        );
    }

    fn put_version_diff(&mut self, patch: Result<PatchText, String>, cx: &mut Context<Self>) {
        let Some(diff) = &mut self.version_diff else {
            return;
        };
        let (inner, path) = (self.host.explorer.clone(), diff.of.path.clone());
        diff.shown.finish(patch.map(|patch| {
            let is_empty = patch.text.is_empty() && patch.truncated.is_none();
            (!is_empty).then(|| {
                let host = Arc::new(PatchHost { inner, patch });
                cx.new(|cx| DiffPane::new(path, host, cx))
            })
        }));
        cx.notify();
    }

    /// The text of the shown version and of the file as it is here now.
    fn both_sides(&self, cx: &App) -> Option<(String, String)> {
        let history = self.history.as_ref()?.read(cx);
        let old = history.shown_editor()?.read(cx).document().read(cx);
        let new = self.document.read(cx);
        Some((old.buffer()?.to_saved(), new.buffer()?.to_saved()))
    }

    fn open_on_web(&mut self, commit: String, path: String, cx: &mut Context<Self>) {
        let host = self.host.clone();
        ask(
            cx,
            move || host.files.remotes(&host.root_text()),
            move |this, answer, cx| {
                match answer {
                Ok(remotes) => match file_page_of(&remotes, &commit, &path) {
                    Some(page) => cx.emit(PaneEvent::Surface(SurfaceEvent::OpenUrl(page))),
                    None => this.say("No remote here has a web page for files that can be opened (GitHub, GitLab, Bitbucket or Codeberg).".into(), cx),
                },
                Err(why) => cx.emit(PaneEvent::Surface(SurfaceEvent::toast(
                    ToastKind::Error,
                    format!("Couldn't open the web page: {why}"),
                ))),
            }
            },
        );
    }

    fn read_symbols(&mut self, cx: &mut Context<Self>) {
        if self.symbols.is_loading() {
            return;
        }
        self.symbols.start();
        let (host, path) = (self.host.clone(), self.path.clone());
        ask(
            cx,
            move || host.files.file_symbols(&host.root_text(), &path),
            |this, answer, cx| {
                this.symbols.finish(answer);
                cx.notify();
            },
        );
    }

    fn toggle_outline(&mut self, cx: &mut Context<Self>) {
        self.show_outline = !self.show_outline;
        if self.show_outline {
            self.read_symbols(cx);
        }
        cx.notify();
    }

    /// Closes the nearest thing that is open; false when there was none.
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.editor.update(cx, |editor, cx| editor.close_card(cx)) {
            return true;
        }
        if self.find.is_some() {
            self.close_find(window, cx);
            return true;
        }
        false
    }

    // Selected lines

    /// The lines the selection is on, from 1, or `None` without one.
    pub fn picked_lines(&self, cx: &App) -> Option<(usize, usize)> {
        let selection = self.editor.read(cx).selection(cx);
        if selection.is_empty() || !self.shows_code(cx) {
            return None;
        }
        let (start, end) = (selection.start(), selection.end());
        // A selection that ends before the first letter has nothing of that line.
        let last = if end.column == 0 && end.line > start.line {
            end.line
        } else {
            end.line + 1
        };
        Some((start.line + 1, last))
    }

    /// The text of the lines and whether it is a draft.
    pub fn lines(&self, first: usize, last: usize, cx: &App) -> (Vec<String>, bool) {
        let document = self.document.read(cx);
        let lines = document.buffer().map_or(Vec::new(), |buffer| {
            let last = last.min(buffer.line_count());
            (first..=last)
                .map(|at| buffer.line(at - 1).to_string())
                .collect()
        });
        (lines, document.is_dirty())
    }

    fn shows_code(&self, cx: &App) -> bool {
        self.blame.is_none()
            && self.mode != PreviewMode::Preview
            && self.document.read(cx).buffer().is_some()
    }

    // The margin

    pub fn open_margin_menu(
        &mut self,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.beside.settings.read(cx);
        let margin = self.beside.margin.read(cx);
        let mut rows: Vec<MenuEntry<PaneMenu>> = MarginSide::ALL
            .iter()
            .map(|&side| {
                MenuEntry::new(side.label(), PaneMenu::Side(side)).checked(side == settings.side)
            })
            .collect();
        rows.push(
            MenuEntry::new("Overview of the whole file", PaneMenu::Overview)
                .checked(settings.overview)
                .apart(),
        );
        if self
            .beside
            .guards
            .as_ref()
            .is_some_and(|it| it.read(cx).applies(cx))
        {
            rows.push(MenuEntry::new("Language checks", PaneMenu::Checks).checked(settings.checks));
        }
        rows.push(MenuEntry::new("Next change", PaneMenu::Step(true)).apart());
        rows.push(MenuEntry::new("Previous change", PaneMenu::Step(false)));
        rows.push(MenuEntry::new("Go to the margin", PaneMenu::Focus));
        if margin.failed() {
            rows.push(MenuEntry::new("Read the margin again", PaneMenu::Retry));
        }
        let menu = cx.new(|cx| Menu::open("Margin", rows, at, window, cx));
        cx.subscribe_in(&menu, window, |this, _, event, window, cx| {
            if let MenuEvent::Chose(choice) = event {
                this.margin_chose(choice, window, cx);
            } else {
                this.menu = None;
            }
            cx.notify();
        })
        .detach();
        self.menu = Some(menu);
        cx.notify();
    }

    fn margin_chose(&mut self, choice: &PaneMenu, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.beside.settings.clone();
        match choice {
            PaneMenu::Side(side) => settings.update(cx, |it, cx| {
                it.side = *side;
                cx.notify();
            }),
            PaneMenu::Overview => settings.update(cx, |it, cx| {
                it.overview = !it.overview;
                cx.notify();
            }),
            PaneMenu::Checks => settings.update(cx, |it, cx| {
                it.checks = !it.checks;
                cx.notify();
            }),
            PaneMenu::Step(forward) => return self.step_change(*forward, window, cx),
            PaneMenu::Focus => {
                self.editor.update(cx, |it, cx| it.focus_margin(window, cx));
                return;
            }
            PaneMenu::Retry => {
                self.beside.margin.update(cx, Margin::reload);
                return;
            }
        }
        cx.emit(PaneEvent::MarginChanged);
    }

    pub fn step_change(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |it, cx| it.step_change(forward, window, cx));
    }

    // Drawing

    fn draw_modes(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some((Viewer::Archive(_), _)) = &self.viewer {
            let of = [
                ("preview-mode-preview", false, "Contents"),
                ("preview-mode-bytes", true, "Bytes"),
            ];
            return Some(
                segments("view-mode", "View mode", theme)
                    .children(of.map(|(id, show, label)| {
                        segment(id, label, self.show_bytes == show, theme)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_bytes(show, cx)))
                    }))
                    .into_any_element(),
            );
        }
        let format = self.format?;
        self.document.read(cx).buffer()?;
        let of = [
            ("preview-mode-preview", PreviewMode::Preview),
            ("preview-mode-split", PreviewMode::Split),
            ("preview-mode-source", PreviewMode::Source),
        ];
        let of = of
            .into_iter()
            .filter(|(_, mode)| *mode != PreviewMode::Split || format.can_split());
        Some(
            segments("view-mode", "View mode", theme)
                .children(of.map(|(id, mode)| {
                    segment(id, mode_name(format, mode), self.mode == mode, theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
                }))
                .into_any_element(),
        )
    }

    fn draw_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modes = self.draw_modes(theme, cx);
        let document = self.document.read(cx);
        let Some(buffer) = document.buffer().filter(|_| self.shows_code(cx)) else {
            return modes.map(|it| toolbar(theme).child(it).into_any_element());
        };
        let size = match self.blob.value().and_then(|it| it.text.as_ref()) {
            Some(text) => format!(" • {}", bytes(text.len() as u64)),
            None => String::new(),
        };
        let eol = match self.blob.value().and_then(|it| it.eol) {
            Some(crate::wire::LineEnding::Mixed) => "Mixed line endings",
            _ if buffer.line_ending() == LineEnding::CrLf => "CRLF",
            _ => "LF",
        };
        let language = self
            .language
            .as_ref()
            .map_or(String::new(), |it| format!(" • {}", it.name));
        let facts = format!(
            "{}{size}{language} • {eol}",
            plural(buffer.line_count(), "line", "lines")
        );
        let invalid = self.blob.value().map_or(0, |it| it.invalid_utf8_bytes);
        let (dirty, saving) = (document.is_dirty(), document.is_saving());
        let read_only = document.read_only().map(str::to_string);
        let picked = self.picked_lines(cx);
        let range = match picked {
            Some((a, b)) if a == b => Some(format!("L{a}")),
            Some((a, b)) => Some(format!("L{a}-L{b}")),
            None => None,
        };
        let send = range.map_or("Send @file".to_string(), |it| format!("Send {it}"));
        let tray = match self.host.files.tray_unavailable() {
            Some(why) => disabled_button("code-tray", "Tray", why, theme),
            None => button("code-tray", "Tray", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, _, cx| this.add_to_tray(cx))),
        };
        let ask_edit = match picked {
            Some(_) => button("code-ask-edit", "Ask to edit", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, _, cx| this.ask_to_edit(cx))),
            None => disabled_button("code-ask-edit", "Ask to edit", "Select lines first.", theme),
        };
        let symbols = self.symbols.value().map_or(0, |it| it.items.len());
        let outline = if symbols > 0 {
            format!("Outline ({symbols})")
        } else {
            "Outline".into()
        };
        let bar = toolbar(theme)
            .id("code-bar")
            .flex_wrap()
            .children(modes)
            .child(
                div()
                    .id("code-facts")
                    .debug_selector(|| "code-facts".into())
                    .child(caption(facts, theme)),
            )
            .when(invalid > 0, |this| {
                let what = if invalid == 1 { "byte" } else { "bytes" };
                let text = format!("Not UTF-8 · {} {what} shown as \u{fffd}", grouped(invalid));
                this.child(
                    div()
                        .id("code-lossy")
                        .debug_selector(|| "code-lossy".into())
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .text_color(theme.warn)
                        .child(text),
                )
            })
            .child(
                icon_button("code-open-find", Icon::Search, "Find in file", theme)
                    .on_click(cx.listener(|this, _, window, cx| this.open_find(false, window, cx))),
            )
            .child(
                button("code-send", send, Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.send_reference(cx))),
            )
            .child(tray)
            .child(ask_edit)
            .child(div().flex_1())
            .when(!self.host.folder, |this| {
                this.child(
                    toggle_chip("code-outline-toggle", outline, self.show_outline, theme)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_outline(cx))),
                )
            })
            .child(
                button("code-copy", "Copy", Tone::Neutral, theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        let text = this.document.read(cx).buffer().map(TextBuffer::text);
                        cx.write_to_clipboard(ClipboardItem::new_string(text.unwrap_or_default()));
                        this.say("Copied.".into(), cx);
                    },
                )),
            );
        let bar = match read_only {
            Some(why) => bar.child(
                div()
                    .id("code-read-only")
                    .debug_selector(|| "code-read-only".into())
                    .role(Role::Status)
                    .aria_label(why.clone())
                    .child(caption(why, theme)),
            ),
            None if dirty => bar
                .child(
                    button("code-cancel", "Cancel", Tone::Neutral, theme)
                        .aria_label("Discard the unsaved edits")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Reload))),
                )
                .child(if saving {
                    disabled_button("code-save", "Saving…", "The file is being saved.", theme)
                } else {
                    button("code-save", "Save", Tone::Primary, theme)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Save)))
                }),
            None => bar,
        };
        Some(bar.into_any_element())
    }

    /// Names the file, and the lines if some are selected.
    pub fn send_reference(&self, cx: &mut Context<Self>) {
        let lines = self.picked_lines(cx);
        let path = crate::model::agent_text::safe_text(&self.path);
        let text = crate::model::agent_text::selection_ref(&path, lines);
        cx.emit(PaneEvent::Send(text));
    }

    fn checkout(&self) -> String {
        let name = self.host.root.file_name();
        name.map_or(String::new(), |it| it.to_string_lossy().into_owned())
    }

    /// The selected lines themselves; `edit` adds a request to change them.
    pub fn send_lines(&self, edit: bool, cx: &mut Context<Self>) {
        use crate::model::agent_text::{compose_edit_request, compose_selection, Selected};
        let Some((first, last)) = self.picked_lines(cx) else {
            let text = "Select lines first: click a line number, shift-click to extend.";
            return self.say(text.into(), cx);
        };
        let (lines, unsaved) = self.lines(first, last, cx);
        let checkout = self.checkout();
        let input = Selected {
            path: &self.path,
            checkout: &checkout,
            first,
            lines: &lines,
            unsaved,
        };
        let out = if edit {
            compose_edit_request(&input)
        } else {
            compose_selection(&input)
        };
        if out.omitted > 0 {
            let left = plural(out.omitted, "line was", "lines were");
            let text = format!(
                "The selection is too long to send whole: {left} left out, and the text says so."
            );
            cx.emit(PaneEvent::Surface(SurfaceEvent::toast(
                ToastKind::Warning,
                text,
            )));
        }
        cx.emit(PaneEvent::Send(out.text));
    }

    fn ask_to_edit(&mut self, cx: &mut Context<Self>) {
        self.send_lines(true, cx);
    }

    pub fn add_to_tray(&mut self, cx: &mut Context<Self>) {
        let count = self.document.read(cx).buffer().map(TextBuffer::line_count);
        let Some(count) = count else {
            return;
        };
        let (first, last) = self.picked_lines(cx).unwrap_or((1, count));
        cx.emit(PaneEvent::Tray(first, last));
    }

    fn draw_status(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.shows_code(cx) {
            return None;
        }
        let buffer = self.document.read(cx).buffer()?;
        let selection = self.editor.read(cx).selection(cx);
        let head = selection.head;
        let column = buffer
            .line(head.line)
            .get(..head.column)
            .map_or(0, |it| it.chars().count());
        let place = format!("Ln {}, Col {}", head.line + 1, column + 1);
        let picked = (!selection.is_empty()).then(|| {
            let count = self.editor.read(cx).selected_text(cx).chars().count();
            format!("({} selected)", grouped(count))
        });
        let indent = match buffer.indent_style() {
            IndentStyle::Tabs => "Tabs".to_string(),
            IndentStyle::Spaces(size) => format!("Spaces: {size}"),
        };
        let margin = self.beside.margin.read(cx);
        let notes = margin.notes().join(" ");
        let side = self.beside.settings.read(cx).side.short();
        let marks = margin.changes().map(|it| it.marks.len());
        let changes = marks.map(|count| plural(count, "change", "changes"));
        Some(
            div()
                .id("code-status")
                .debug_selector(|| "code-status".into())
                .flex()
                .flex_wrap()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .py(px(2.))
                .border_t_1()
                .border_color(theme.border)
                .text_size(TEXT_META)
                .child(
                    pressable("code-place", format!("{place}. Go to line"), theme)
                        .child(place)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_find(true, window, cx)),
                        ),
                )
                .children(picked.map(|it| caption(it, theme)))
                .child(caption(indent, theme))
                .child(caption("UTF-8", theme))
                .child(caption("Escape, then Tab, leaves the editor", theme))
                .child(div().flex_1())
                .when(!notes.is_empty(), |this| {
                    this.child(
                        div()
                            .id("margin-notes")
                            .debug_selector(|| "margin-notes".into())
                            .role(Role::Status)
                            .aria_label(notes.clone())
                            .child(caption(notes.clone(), theme)),
                    )
                })
                .children(changes.map(|it| caption(it, theme)))
                .child(
                    pressable("code-margin", "What stands beside the code", theme)
                        .child(format!("Margin: {side}"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let at = window.mouse_position();
                            this.open_margin_menu(at, window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    fn draw_outline(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let count = self.symbols.value().map_or(0, |it| it.items.len());
        let body = match &self.symbols {
            Load::Failed { message, .. } => failure(
                "outline-failed",
                "Couldn't read the symbols",
                message,
                button("outline-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.read_symbols(cx))),
                theme,
            )
            .into_any_element(),
            Load::Ready(it) if !it.available => {
                let why = it.reason.clone();
                let why = why.unwrap_or("No DevMap symbols indexed for this file yet.".into());
                caption(why, theme).into_any_element()
            }
            Load::Ready(it) if it.items.is_empty() => {
                caption("No top-level symbols in this file.", theme).into_any_element()
            }
            Load::Ready(it) => {
                let cut = it.truncated.then(|| {
                    caption(
                        format!("The first {} of {} symbols.", it.shown, it.total),
                        theme,
                    )
                });
                let old = (!it.head_matches)
                    .then(|| caption("Indexed at an older commit; lines may have moved.", theme));
                div()
                    .flex()
                    .flex_col()
                    .children(old)
                    .children(it.items.iter().enumerate().map(|(i, symbol)| {
                        let line = symbol.span_start_line as usize;
                        let kind: String = symbol.kind.chars().take(3).collect();
                        let label = format!("{}, line {line}", symbol.qualified_name);
                        pressable(format!("outline-{i}"), label, theme)
                            .child(caption(kind, theme))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(symbol.symbol_name.clone()),
                            )
                            .child(caption(format!(":{line}"), theme))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.go_to(line, None, window, cx);
                            }))
                    }))
                    .children(cut)
                    .into_any_element()
            }
            _ => loading("outline-loading", "Reading the symbols…", theme, cx).into_any_element(),
        };
        div()
            .id("code-outline")
            .debug_selector(|| "code-outline".into())
            .role(Role::Navigation)
            .aria_label("Symbol outline")
            .w(px(220.))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .p(px(6.))
            .border_l_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(div().flex_1().child(format!("Symbols ({count})")))
                    .child(
                        icon_button("outline-close", Icon::X, "Close symbol outline", theme)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_outline(cx))),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn draw_banner(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let document = self.document.read(cx);
        let can_save_as = !self.host.folder;
        if let Some(conflict) = document.conflict() {
            let unknown = conflict.actual.is_empty();
            let text = if unknown {
                format!("Version unknown. {} has no recorded disk version, so a save cannot tell whether it changed. Your draft is kept and nothing was written.", self.path)
            } else {
                format!("Changed on disk. {} was changed after you started editing. Your draft is kept and nothing was written.", self.path)
            };
            let note = self.blob.value().and_then(overwrite_note);
            return Some(
                notice("editor-conflict", text, Tone::Warn, theme)
                    .child(
                        button("conflict-reload", "Refresh", Tone::Neutral, theme)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Reload))),
                    )
                    .child(
                        toggle_chip("conflict-compare", "Compare", self.compare, theme).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.compare = !this.compare;
                                if this.compare {
                                    this.read_blob(cx);
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        button("conflict-overwrite", "Overwrite", Tone::Danger, theme)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Overwrite))),
                    )
                    .children(note.map(|it| caption(it, theme)))
                    .into_any_element(),
            );
        }
        let why = document.save_error()?;
        let gone = self.blob.error().is_some();
        let text = if gone {
            format!("File unavailable. {} can't be read: {why}. Your unsaved text is kept here and nothing was written.", self.path)
        } else {
            format!("Not saved. {why}")
        };
        Some(
            notice("editor-gone", text, Tone::Danger, theme)
                .child(
                    button("gone-copy", "Copy", Tone::Neutral, theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            let text = this.document.read(cx).buffer().map(TextBuffer::text);
                            let text = text.unwrap_or_default();
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            this.say("Copied.".into(), cx);
                        },
                    )),
                )
                .when(can_save_as, |this| {
                    this.child(
                        button("gone-save-as", "Save as new file", Tone::Neutral, theme)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::SaveAs))),
                    )
                })
                .child(
                    button("gone-dismiss", "Dismiss", Tone::Neutral, theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.document.update(cx, |it, cx| it.dismiss_save_error(cx));
                        },
                    )),
                )
                .into_any_element(),
        )
    }

    fn draw_compare(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let disk = match &self.blob {
            Load::Ready(blob) => blob.text.clone(),
            Load::Failed { message, .. } => {
                let text = format!("Couldn't read the file on disk: {message}");
                return notice("compare-failed", text, Tone::Danger, theme).into_any_element();
            }
            _ => {
                return loading("compare-loading", "Reading the file…", theme, cx)
                    .into_any_element()
            }
        };
        let Some(disk) = disk else {
            let text = "The file on disk is no longer text.";
            return notice("compare-failed", text, Tone::Warn, theme).into_any_element();
        };
        let split = |text: &str| -> Arc<Vec<String>> {
            let lines = text.split('\n');
            Arc::new(
                lines
                    .map(|it| it.trim_end_matches('\r').to_string())
                    .collect(),
            )
        };
        let draft = self.document.read(cx).buffer().map(TextBuffer::text);
        let (disk, draft) = (split(&disk), split(&draft.unwrap_or_default()));
        let marks = change_marks(&disk, &draft);
        let side =
            |id: &'static str, title, lines: Arc<Vec<String>>, changed: Vec<Range<usize>>| {
                let count = body_length(&lines).max(1);
                let tint = theme.warn.opacity(0.22);
                let muted = theme.muted;
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(caption(title, theme))
                    .child(
                        uniform_list(id, count, move |range, _, _| {
                            range
                                .map(|at| {
                                    let is_changed = changed.iter().any(|it| it.contains(&at));
                                    div()
                                        .flex()
                                        .gap(px(8.))
                                        .h(px(18.))
                                        .whitespace_nowrap()
                                        .font_family(CODE_FONT)
                                        .text_size(TEXT_META)
                                        .when(is_changed, |this| this.bg(tint))
                                        .child(
                                            div()
                                                .w(px(40.))
                                                .flex_none()
                                                .text_color(muted)
                                                .child(format!("{}", at + 1)),
                                        )
                                        .child(lines[at].replace('\t', "    "))
                                })
                                .collect()
                        })
                        .with_horizontal_sizing_behavior(
                            gpui::ListHorizontalSizingBehavior::Unconstrained,
                        )
                        .flex_1(),
                    )
            };
        let (mut on_disk, mut in_draft) = (Vec::new(), Vec::new());
        for mark in marks.iter().flat_map(|it| &it.marks) {
            on_disk.push(mark.base.clone());
            in_draft.push(mark.lines.clone());
        }
        div()
            .id("conflict-sides")
            .debug_selector(|| "conflict-sides".into())
            .role(Role::Region)
            .aria_label("The file on disk beside your draft")
            .flex()
            .flex_none()
            .h(px(240.))
            .gap(px(8.))
            .p(px(8.))
            .border_b_1()
            .border_color(theme.border)
            .child(side("compare-disk", "On disk", disk, on_disk))
            .child(side("compare-draft", "Your draft", draft, in_draft))
            .into_any_element()
    }

    fn draw_viewer(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some((viewer, _)) = &self.viewer else {
            return loading("preview-loading", "Reading the file…", theme, cx).into_any_element();
        };
        if self.show_bytes {
            return match &self.bytes {
                Load::Ready(view) => view.clone().into_any_element(),
                Load::Failed { message, .. } => notice(
                    "bytes-unavailable",
                    format!("The bytes of this file aren't available here. {message}"),
                    Tone::Warn,
                    theme,
                )
                .into_any_element(),
                _ => loading("bytes-loading", "Reading the file…", theme, cx).into_any_element(),
            };
        }
        match viewer {
            Viewer::Table(it) => it.clone().into_any_element(),
            Viewer::Notebook(it) => it.clone().into_any_element(),
            Viewer::Archive(it) => it.clone().into_any_element(),
            Viewer::Json(it) => it.clone().into_any_element(),
            Viewer::Svg(it) => it.clone().into_any_element(),
            Viewer::Note(it) => it.clone().into_any_element(),
            Viewer::Picture(it) => it.clone().into_any_element(),
            Viewer::Asset(it) => it.clone().into_any_element(),
            Viewer::Unreadable(why) => {
                let text = format!("This file can't be shown this way. {why}");
                let has_source = self.document.read(cx).buffer().is_some();
                let label = if has_source {
                    "Show source"
                } else {
                    "Show bytes"
                };
                notice("preview-unreadable", text, Tone::Warn, theme)
                    .child(
                        button("preview-show-source", label, Tone::Neutral, theme).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if has_source {
                                    this.set_mode(PreviewMode::Source, cx);
                                } else {
                                    this.set_bytes(true, cx);
                                }
                            }),
                        ),
                    )
                    .into_any_element()
            }
        }
    }

    fn draw_code(&self, editor: &Entity<CodeEditor>, outline: Option<AnyElement>) -> AnyElement {
        div()
            .id("code")
            .debug_selector(|| "code".into())
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .font_family(CODE_FONT)
            .child(div().flex_1().min_w_0().h_full().child(editor.clone()))
            .children(outline)
            .into_any_element()
    }

    /// The file as it is now.
    fn draw_current(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if let Some(blame) = &self.blame {
            return blame.clone().into_any_element();
        }
        let document = self.document.read(cx);
        match document.body() {
            Body::Loading => {
                return loading("file-loading", "Loading file contents…", theme, cx)
                    .into_any_element()
            }
            Body::Failed(why) => {
                return failure(
                    "file-failed",
                    "Couldn't read this file.",
                    why,
                    button("file-retry", "Try again", Tone::Neutral, theme)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Reload))),
                    theme,
                )
                .into_any_element()
            }
            _ => {}
        }
        let is_text = document.buffer().is_some();
        // A table or a notebook is made of the saved file by the host.
        let saved_only = matches!(self.format, Some(TextFormat::Table | TextFormat::Notebook));
        let old = (is_text
            && saved_only
            && document.is_dirty()
            && self.mode == PreviewMode::Preview)
            .then(|| {
                let text = "This shows the saved file. Your unsaved edits are not in it.";
                notice("preview-draft", text, Tone::Warn, theme).child(
                    button("preview-show-edits", "Show my edits", Tone::Neutral, theme).on_click(
                        cx.listener(|this, _, _, cx| this.set_mode(PreviewMode::Source, cx)),
                    ),
                )
            });
        let outline = (self.show_outline && is_text).then(|| self.draw_outline(theme, cx));
        let code = |outline| self.draw_code(&self.editor, outline);
        let body = match self.mode {
            _ if !is_text => self.draw_viewer(theme, cx),
            PreviewMode::Source => code(outline),
            PreviewMode::Preview => self.draw_viewer(theme, cx),
            PreviewMode::Split => div()
                .flex()
                .flex_1()
                .min_h_0()
                .when(self.width < HISTORY_BESIDE, |this| this.flex_col())
                .child(code(None))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .border_l_1()
                        .border_color(theme.border)
                        .child(self.draw_viewer(theme, cx)),
                )
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .children(self.draw_bar(theme, cx))
            .children(self.find.clone().filter(|_| self.shows_code(cx)))
            .children(old)
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
            .children(self.draw_status(theme, cx))
            .into_any_element()
    }

    /// An older version, in the place of the file and marked as what it is.
    fn draw_version(
        &self,
        history: &Entity<FileHistory>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = history.read(cx);
        let text = state.banner_text().unwrap_or_default();
        let editor = state.shown_editor().cloned();
        let Some(entry) = state.shown().map(|it| it.entry.clone()) else {
            return div().into_any_element();
        };
        let is_gone = editor.is_none();
        let body = match &editor {
            _ if self.version_view == VersionView::Changes => self.draw_version_diff(theme, cx),
            None => empty(
                "version-deleted",
                "This commit deleted the file",
                "There is no version to show here. Its last lines are in the commit's changes.",
                theme,
            )
            .child(
                button(
                    "version-show-changes",
                    "Show changes in this commit",
                    Tone::Neutral,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_version_view(VersionView::Changes, cx);
                })),
            )
            .into_any_element(),
            _ if self.version_view == VersionView::Compare => self.draw_version_diff(theme, cx),
            Some(editor) => match editor.read(cx).document().read(cx).body() {
                Body::Loading => loading("version-loading", "Loading file contents…", theme, cx)
                    .into_any_element(),
                Body::Failed(why) => {
                    let text = format!("Couldn't read this file. {why}");
                    notice("version-failed", text, Tone::Danger, theme).into_any_element()
                }
                Body::Text(_) => self.draw_code(editor, None),
                Body::Image(image) => gpui::img(image.clone())
                    .max_w_full()
                    .max_h_full()
                    .into_any_element(),
                Body::Binary { mime, size } => {
                    let about = format!("{mime}, {}", bytes(*size as u64));
                    empty("version-binary", "This version is not text.", about, theme)
                        .into_any_element()
                }
            },
        };
        let back = history.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(notice("old-version", text, Tone::Info, theme).child(
                button("back-to-current", "Back to current", Tone::Neutral, theme).on_click(
                    cx.listener(move |this, _, window, cx| {
                        back.update(cx, FileHistory::back_to_current);
                        let focus = this.focus_handle(cx);
                        window.focus(&focus, cx);
                    }),
                ),
            ))
            .child(self.draw_version_bar(&entry, is_gone, theme, cx))
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn draw_version_bar(
        &self,
        entry: &HistoryEntry,
        is_gone: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let views = VersionView::ALL.map(|(view, id, label)| {
            segment(id, label, self.version_view == view, theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.set_version_view(view, cx);
                },
            ))
        });
        let (commit, path) = (entry.commit.clone(), entry.path.clone());
        let (to_copy, to_show, to_restore) = (commit.clone(), commit.clone(), commit.clone());
        let can_restore = if is_gone {
            Some("Deleted here")
        } else if path != self.path {
            // It would write the old file beside this one.
            Some("Had another name")
        } else {
            None
        };
        toolbar(theme)
            .flex_wrap()
            .child(segments("version-view", "What to show of this version", theme).children(views))
            .child(div().flex_1())
            .child(
                icon_button("version-copy-id", Icon::Copy, "Copy commit ID", theme).on_click(
                    cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(to_copy.clone()));
                        this.say(format!("Copied {}.", short_id(&to_copy)), cx);
                    }),
                ),
            )
            .child(
                icon_button(
                    "version-open-commit",
                    Icon::History,
                    "Open commit on the History page",
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let to = Destination::Commit {
                        repo: this.host.root.clone(),
                        oid: to_show.clone(),
                    };
                    cx.emit(PaneEvent::Surface(SurfaceEvent::Go(to)));
                })),
            )
            .when(!is_gone, |this| {
                this.child(
                    icon_button(
                        "version-web",
                        Icon::Globe,
                        "Open this version on the web",
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_on_web(commit.clone(), path.clone(), cx);
                    })),
                )
            })
            .child(match can_restore {
                Some(why) => {
                    disabled_button("version-restore", "Restore file at this commit", why, theme)
                }
                None => button(
                    "version-restore",
                    "Restore file at this commit",
                    Tone::Neutral,
                    theme,
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PaneEvent::Restore(to_restore.clone()));
                })),
            })
    }

    fn draw_version_diff(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(diff) = &self.version_diff else {
            return empty(
                "version-no-compare",
                "Nothing to compare line by line",
                "This version or the current file is not text.",
                theme,
            )
            .into_any_element();
        };
        let body = match &diff.shown {
            Load::Failed { message, .. } => failure(
                "version-diff-failed",
                "Couldn't read this file's changes.",
                message.clone(),
                button("version-diff-retry", "Try again", Tone::Neutral, theme).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.version_diff = None;
                        this.sync_version(cx);
                        cx.notify();
                    }),
                ),
                theme,
            )
            .into_any_element(),
            shown => match shown.value() {
                Some(Some(pane)) => pane.clone().into_any_element(),
                Some(None) => {
                    empty("version-same", diff.nothing.0, diff.nothing.1, theme).into_any_element()
                }
                None => loading("version-diff-loading", "Loading changes…", theme, cx)
                    .into_any_element(),
            },
        };
        div()
            .id("version-diff")
            .debug_selector(|| "version-diff".into())
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(div().p(px(6.)).child(caption(diff.title.clone(), theme)))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

impl Render for FilePane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let version = self
            .history
            .clone()
            .filter(|it| it.read(cx).shown().is_some());
        let body = match &version {
            Some(history) => self.draw_version(history, &theme, cx),
            None => self.draw_current(&theme, cx),
        };
        let below = self.width > Pixels::ZERO && self.width < HISTORY_BESIDE;
        let (weak, known) = (cx.weak_entity(), self.width);
        let measure = gpui::canvas(
            move |bounds, window, cx| {
                // A change noted while drawing would not draw again.
                if bounds.size.width != known {
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.width = bounds.size.width;
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        );
        let compares = self.compare && self.document.read(cx).conflict().is_some();
        div()
            .id("file-pane")
            .debug_selector(|| "file-pane".into())
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(measure.absolute().size_full())
            .children(self.draw_banner(&theme, cx))
            .children(compares.then(|| self.draw_compare(&theme, cx)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(below, |this| this.flex_col())
                    .child(div().flex_1().min_w_0().min_h_0().child(body))
                    .children(self.history.clone().map(|history| {
                        div()
                            .id("file-history")
                            .debug_selector(|| "file-history".into())
                            .flex_none()
                            .border_color(theme.border)
                            .map(|this| {
                                if below {
                                    this.w_full().h(gpui::relative(0.4)).border_t_1()
                                } else {
                                    this.w(HISTORY_WIDTH).h_full().border_l_1()
                                }
                            })
                            .child(history)
                    })),
            )
            .children(self.menu.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_byte_has_the_line_and_column_it_is_in() {
        let text = "ab\ncdé\n\nf";
        assert_eq!(position_of(text, 0), Position::new(0, 0));
        assert_eq!(position_of(text, 2), Position::new(0, 2));
        assert_eq!(position_of(text, 3), Position::new(1, 0));
        assert_eq!(position_of(text, 7), Position::new(1, 4));
        assert_eq!(position_of(text, text.len()), Position::new(3, 1));
    }
}
