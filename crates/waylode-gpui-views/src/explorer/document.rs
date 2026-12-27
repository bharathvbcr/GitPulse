// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One open file: its draft, colours and save state. Every tab showing the
//! file shares it, so a split never holds two drafts.

use std::sync::Arc;
use std::time::Duration;

use gpui::{prelude::*, Context, EntityId, Image, ImageFormat, Task};
use waylode_explorer::buffer::{LineEnding, TextBuffer};
use waylode_explorer::formats::FilePreview;

use super::backend::{ExplorerBackend, FileContent, SaveError, Saved};
use super::text::{colours_by_line, LineColours};

/// Typing pauses this long before the text is coloured again.
pub const HIGHLIGHT_DELAY: Duration = Duration::from_millis(120);

pub enum Body {
    Loading,
    Failed(String),
    Text(Box<TextBuffer>),
    Image(Arc<Image>),
    Binary { mime: String, size: usize },
}

/// A save was refused, or a refresh found new bytes under an unsaved draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub message: String,
    /// The version on disk that Overwrite would replace.
    pub actual: String,
}

/// What a read brought back: the file, and its structured preview if any.
pub struct Loaded {
    pub content: Result<FileContent, String>,
    pub preview: Option<Result<FilePreview, String>>,
}

pub struct Document {
    path: String,
    backend: Arc<dyn ExplorerBackend>,
    body: Body,
    preview: Option<Arc<FilePreview>>,
    /// The person asked for the text behind a preview.
    show_text: bool,
    read_only: Option<String>,
    /// An old version is never edited, whatever the host allows.
    is_version: Option<&'static str>,
    base: Option<String>,
    conflict: Option<Conflict>,
    save_error: Option<String>,
    saving: bool,
    dirty: bool,
    /// Bumped by every edit, so a save knows whether typing went on.
    version: u64,
    /// Bumped by every read; only the latest one's answer is used.
    load: u64,
    /// The editor whose cursor the buffer now holds.
    cursor_owner: Option<EntityId>,
    colours: Vec<LineColours>,
    highlight_note: Option<String>,
    highlight_task: Option<Task<()>>,
    longest_line: usize,
}

impl Document {
    pub fn new(path: impl Into<String>, backend: Arc<dyn ExplorerBackend>) -> Self {
        Self {
            path: path.into(),
            backend,
            body: Body::Loading,
            preview: None,
            show_text: false,
            read_only: None,
            is_version: None,
            base: None,
            conflict: None,
            save_error: None,
            saving: false,
            dirty: false,
            version: 0,
            load: 0,
            cursor_owner: None,
            colours: Vec::new(),
            highlight_note: None,
            highlight_task: None,
            longest_line: 0,
        }
    }

    /// A document that shows an old version and says so when asked to change.
    pub fn version_of(
        path: impl Into<String>,
        backend: Arc<dyn ExplorerBackend>,
        why: &'static str,
    ) -> Self {
        Self {
            is_version: Some(why),
            read_only: Some(why.to_string()),
            ..Self::new(path, backend)
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn body(&self) -> &Body {
        &self.body
    }

    pub fn buffer(&self) -> Option<&TextBuffer> {
        match &self.body {
            Body::Text(buffer) => Some(buffer),
            _ => None,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    pub fn read_only(&self) -> Option<&str> {
        self.read_only.as_deref()
    }

    pub fn conflict(&self) -> Option<&Conflict> {
        self.conflict.as_ref()
    }

    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    /// Changes whenever the text does.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Why the text is not coloured, if it could not be.
    pub fn highlight_note(&self) -> Option<&str> {
        self.highlight_note.as_deref()
    }

    pub fn colours(&self, line: usize) -> &[(std::ops::Range<usize>, super::theme::TokenKind)] {
        self.colours.get(line).map_or(&[], Vec::as_slice)
    }

    /// The line whose width a horizontal scroll must reach.
    pub fn longest_line(&self) -> usize {
        self.longest_line
    }

    /// The preview to draw, unless the text was asked for instead.
    pub fn visible_preview(&self) -> Option<&Arc<FilePreview>> {
        self.preview.as_ref().filter(|_| !self.show_text)
    }

    /// A preview and its text are both available, so a switch makes sense.
    pub fn can_switch_view(&self) -> bool {
        self.preview.is_some() && self.buffer().is_some()
    }

    pub fn toggle_text(&mut self, cx: &mut Context<Self>) {
        self.show_text = !self.show_text;
        cx.notify();
    }

    pub fn line_ending(&self) -> Option<LineEnding> {
        self.buffer().map(TextBuffer::line_ending)
    }

    // Loading

    /// Starts a read and returns its number for [`Self::finish_load`].
    pub fn begin_load(&mut self) -> u64 {
        self.load += 1;
        self.load
    }

    /// Takes a read's answer; false when a newer read has replaced it.
    pub fn finish_load(&mut self, load: u64, loaded: Loaded, cx: &mut Context<Self>) -> bool {
        if load != self.load {
            return false;
        }
        match loaded.content {
            Ok(FileContent::Image { .. } | FileContent::Binary { .. }) if self.dirty => {
                self.save_error = Some(format!(
                    "'{}' is no longer a text file on disk. Your draft is kept here.",
                    self.path
                ));
            }
            Ok(FileContent::Text {
                text,
                base,
                read_only,
            }) => {
                if self.dirty {
                    self.disk_changed_under_draft(base);
                } else if self.base.is_none() || self.base != base || self.buffer().is_none() {
                    self.show_disk(&text, base, cx);
                }
                self.read_only = self
                    .is_version
                    .map(str::to_string)
                    .or_else(|| self.backend.save_unavailable())
                    .or(read_only);
            }
            Ok(FileContent::Image { mime, bytes }) => {
                self.body = match ImageFormat::from_mime_type(&mime) {
                    Some(format) => Body::Image(Arc::new(Image::from_bytes(format, bytes))),
                    None => Body::Binary {
                        size: bytes.len(),
                        mime,
                    },
                };
            }
            Ok(FileContent::Binary { mime, size }) => {
                self.body = Body::Binary { mime, size };
            }
            // A draft outlives a file that can no longer be read.
            Err(message) if self.dirty => self.save_error = Some(message),
            Err(message) => self.body = Body::Failed(message),
        }
        if !self.dirty {
            self.preview = match loaded.preview {
                Some(Ok(FilePreview::None)) | None => None,
                Some(Ok(preview)) => Some(Arc::new(preview)),
                Some(Err(reason)) => Some(Arc::new(FilePreview::Unreadable { reason })),
            };
        }
        cx.notify();
        true
    }

    fn disk_changed_under_draft(&mut self, base: Option<String>) {
        if base != self.base {
            self.conflict = Some(Conflict {
                message: format!("'{}' changed on disk while you were editing it.", self.path),
                actual: base.unwrap_or_default(),
            });
        }
    }

    /// Replaces the text, keeping the cursor's place as far as it exists.
    fn show_disk(&mut self, text: &str, base: Option<String>, cx: &mut Context<Self>) {
        let mut buffer = TextBuffer::new(text);
        if let Some(old) = self.buffer() {
            let selection = old.selection();
            buffer.set_selection(selection.anchor, selection.head);
        }
        self.body = Body::Text(Box::new(buffer));
        self.base = base;
        self.conflict = None;
        self.save_error = None;
        self.dirty = false;
        self.colours.clear();
        self.version += 1;
        self.measure();
        self.schedule_highlight(Duration::ZERO, cx);
    }

    /// Throws the draft away so the next read shows the file on disk.
    pub fn discard(&mut self) {
        self.dirty = false;
        self.conflict = None;
        self.save_error = None;
        self.base = None;
    }

    // Editing

    /// Puts `editor`'s own cursor in the buffer. Two editors on one file each
    /// keep a cursor, and the buffer holds the one last used.
    pub fn take_cursor(
        &mut self,
        editor: EntityId,
        selection: waylode_explorer::buffer::Selection,
    ) {
        if self.cursor_owner == Some(editor) {
            return;
        }
        self.cursor_owner = Some(editor);
        if let Body::Text(buffer) = &mut self.body {
            if buffer.selection() != selection {
                buffer.set_selection(selection.anchor, selection.head);
            }
        }
    }

    /// Moves the cursor or selects; the text does not change.
    pub fn navigate<R>(&mut self, f: impl FnOnce(&mut TextBuffer) -> R) -> Option<R> {
        match &mut self.body {
            Body::Text(buffer) => Some(f(buffer)),
            _ => None,
        }
    }

    /// Changes the text; `None`, and nothing happens, when it is read-only.
    pub fn edit<R>(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut TextBuffer) -> R,
    ) -> Option<R> {
        if self.read_only.is_some() {
            return None;
        }
        let Body::Text(buffer) = &mut self.body else {
            return None;
        };
        let lines = buffer.line_count();
        let from = buffer.selection().start().line;
        let result = f(buffer);
        let from = from.min(buffer.selection().start().line);
        let now = buffer.line_count();
        self.dirty = buffer.is_dirty();
        // Colours follow their lines until the next highlight arrives.
        let at = (from + 1).min(self.colours.len());
        if now > lines {
            let added = std::iter::repeat_with(LineColours::new).take(now - lines);
            self.colours.splice(at..at, added);
        } else {
            let end = (at + lines - now).min(self.colours.len());
            self.colours.drain(at..end);
        }
        self.version += 1;
        self.save_error = None;
        self.measure();
        self.schedule_highlight(HIGHLIGHT_DELAY, cx);
        cx.notify();
        Some(result)
    }

    fn measure(&mut self) {
        self.longest_line = self.buffer().map_or(0, |buffer| {
            (0..buffer.line_count())
                .max_by_key(|&line| buffer.line(line).len())
                .unwrap_or(0)
        });
    }

    fn schedule_highlight(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let path = self.path.clone();
        // Every change of the text comes here, and replacing the task cancels
        // the one about older text.
        self.highlight_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let text = this.read_with(cx, |this, _| this.buffer().map(TextBuffer::text));
            let Ok(Some(text)) = text else { return };
            let answer = cx
                .background_spawn(async move {
                    let spans = backend.highlight(&path, &text)?;
                    Ok::<_, String>(colours_by_line(&text, &spans))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(colours) => {
                        this.colours = colours;
                        this.highlight_note = None;
                    }
                    Err(reason) => {
                        this.colours.clear();
                        this.highlight_note = Some(format!("Not coloured: {reason}"));
                    }
                }
                cx.notify();
            });
        }));
    }

    // Saving

    /// The text, base and overwrite flag of a save, or `None` when there is
    /// nothing to save or one is running.
    pub fn begin_save(&mut self, overwrite: bool) -> Option<(String, Option<String>, u64)> {
        if self.saving || self.read_only.is_some() || !(self.dirty || overwrite) {
            return None;
        }
        let text = self.buffer()?.to_saved();
        let base = match (&self.conflict, overwrite) {
            (Some(conflict), true) => Some(conflict.actual.clone()),
            _ => self.base.clone(),
        };
        self.saving = true;
        self.save_error = None;
        Some((text, base, self.version))
    }

    /// Records how a save ended; true when it was written.
    pub fn finish_save(
        &mut self,
        version: u64,
        text: &str,
        answer: Result<Saved, SaveError>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.saving = false;
        // A read begun before this save may carry the bytes it replaced.
        self.load += 1;
        let saved = match answer {
            Ok(saved) => {
                self.base = Some(saved.base);
                self.conflict = None;
                let current = self.version == version;
                if let Body::Text(buffer) = &mut self.body {
                    if current {
                        buffer.mark_saved();
                    } else {
                        // Typed on while saving: the file has the older text.
                        buffer.set_base(text);
                    }
                    self.dirty = buffer.is_dirty();
                }
                true
            }
            Err(SaveError::ChangedOnDisk { message, actual }) => {
                self.conflict = Some(Conflict { message, actual });
                false
            }
            Err(SaveError::Refused(message)) => {
                self.save_error = Some(message);
                false
            }
        };
        cx.notify();
        saved
    }

    pub fn dismiss_save_error(&mut self, cx: &mut Context<Self>) {
        self.save_error = None;
        cx.notify();
    }
}
