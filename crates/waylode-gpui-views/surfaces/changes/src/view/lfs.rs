// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A file that Git LFS keeps: what the pointers of a diff stand for, and
//! getting the files themselves.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{div, prelude::*, px, Context, Div, FontWeight};
use waylode_gpui_views::kit::format::grouped;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, card, chip, disabled_button, notice, Tone,
};
use waylode_gpui_views::kit::{Load, SurfaceEvent, Theme};

use super::ChangesView;
use crate::model::lfs_pointer::{task_metrics, transfer_bytes, LfsPointer, LfsPointerDiff};
use crate::wire::{LfsObjectPreview, RepoTaskProgressEvent};

const WATCH_EVERY: Duration = Duration::from_millis(150);

#[derive(Default)]
pub(super) struct Lfs {
    /// The text of the pointers is shown in place of what they stand for.
    pub raw: bool,
    previews: Load<[Option<LfsObjectPreview>; 2]>,
    turn: Turn,
    pulling: bool,
    progress: Option<RepoTaskProgressEvent>,
    error: Option<String>,
}

impl Lfs {
    /// Another diff is on screen. A pull goes on, since it is of the whole
    /// repository.
    pub fn forget(&mut self) {
        self.raw = false;
        self.error = None;
        self.previews = Load::Idle;
        self.turn.next();
    }
}

impl ChangesView {
    fn pointers(&self) -> Option<&LfsPointerDiff> {
        self.document()?.pointers.as_ref()
    }

    pub(super) fn shows_lfs_card(&self) -> bool {
        self.pointers().is_some() && !self.lfs.raw && !self.shows_image()
    }

    /// Asks which of the objects are on this computer.
    pub(super) fn read_previews(&mut self, cx: &mut Context<Self>) {
        let turn = self.lfs.turn.next();
        self.lfs.previews = Load::Idle;
        let Some(pointers) = self.pointers().cloned() else {
            return;
        };
        self.lfs.previews.start();
        let path = self.only_path().map(str::to_string);
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let read = cx.background_spawn(async move {
            let one = |pointer: Option<LfsPointer>| {
                pointer
                    .map(|pointer| {
                        backend.lfs_read_object_preview(&repo, &pointer.oid, path.as_deref(), false)
                    })
                    .transpose()
            };
            Ok([one(pointers.old)?, one(pointers.new)?])
        });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if this.lfs.turn.is_current(turn) {
                    this.lfs.previews.finish(answer);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn needs_pull(&self) -> bool {
        let previews = self.lfs.previews.value();
        previews.is_some_and(|sides| sides.iter().flatten().any(|side| !side.downloaded))
    }

    fn pull_lfs(&mut self, cx: &mut Context<Self>) {
        if self.lfs.pulling {
            return;
        }
        self.lfs.pulling = true;
        self.lfs.error = None;
        self.lfs.progress = None;
        let id = self.fresh_id(cx);
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let latest: Arc<Mutex<Option<RepoTaskProgressEvent>>> = Arc::default();
        let (put, put_id) = (latest.clone(), id.clone());
        let pull = cx.background_spawn(async move {
            let progress = |event: RepoTaskProgressEvent| {
                if event.operation_id == put_id {
                    *put.lock().unwrap_or_else(|e| e.into_inner()) = Some(event);
                }
            };
            let answer = backend.lfs_pull(&repo, &put_id, &progress);
            (repo, answer)
        });
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(WATCH_EVERY).await;
            let goes_on = this.update(cx, |this, cx| {
                let event = latest.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(event) = event.filter(|_| this.lfs.pulling) {
                    this.lfs.progress = Some(event);
                    cx.notify();
                }
                this.lfs.pulling
            });
            if !matches!(goes_on, Ok(true)) {
                return;
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let (repo, answer) = pull.await;
            this.update(cx, |this, cx| {
                this.lfs.pulling = false;
                this.lfs.progress = None;
                match answer {
                    Ok(_) => {
                        cx.emit(SurfaceEvent::success("Git LFS objects pulled"));
                        this.changed(&repo, cx);
                        this.read_previews(cx);
                        this.read_images(cx);
                    }
                    Err(why) => {
                        cx.emit(SurfaceEvent::error(format!("Git LFS pull failed: {why}")));
                        if this.repo == repo {
                            this.lfs.error = Some(why);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(super) fn show_pointers(&mut self, raw: bool, cx: &mut Context<Self>) {
        self.lfs.raw = raw;
        self.read_images(cx);
        cx.notify();
    }

    fn lfs_buttons(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let pull = if self.lfs.pulling {
            disabled_button("lfs-pull", "Pulling LFS…", "a pull is under way", theme)
        } else {
            let tone = if self.needs_pull() {
                Tone::Primary
            } else {
                Tone::Neutral
            };
            button("lfs-pull", "Pull LFS objects", tone, theme)
                .on_click(cx.listener(|this, _, _, cx| this.pull_lfs(cx)))
        };
        div().flex().flex_none().gap(px(6.)).child(pull).child(
            button("lfs-raw", "Raw pointer", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, _, cx| this.show_pointers(true, cx))),
        )
    }

    fn progress_text(&self) -> Option<String> {
        let event = self.lfs.progress.as_ref().filter(|_| self.lfs.pulling)?;
        let metrics = task_metrics(event);
        Some(if metrics.is_empty() {
            event.message.clone()
        } else {
            format!("{} ({metrics})", event.message)
        })
    }

    fn pull_notes(&self, theme: &Theme) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(
                self.progress_text()
                    .map(|text| notice("lfs-progress", text, Tone::Info, theme)),
            )
            .children(
                self.lfs
                    .error
                    .as_ref()
                    .map(|why| notice("lfs-error", why.clone(), Tone::Danger, theme)),
            )
            .children(self.lfs.previews.error().map(|why| {
                let text = format!("Couldn't check the local cache: {why}");
                notice("lfs-preview-error", text, Tone::Danger, theme)
            }))
    }

    /// Over the images of an LFS file.
    pub(super) fn render_lfs_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let pointers = self.pointers()?;
        let side = |name: &str, pointer: &LfsPointer| {
            let oid = pointer.oid.get(..12).unwrap_or(&pointer.oid);
            format!("{name} {oid} ({})", transfer_bytes(pointer.size))
        };
        let sides = [
            pointers.old.as_ref().map(|old| side("old", old)),
            pointers.new.as_ref().map(|new| side("new", new)),
        ];
        let sides: Vec<String> = sides.into_iter().flatten().collect();
        let bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(chip("Git LFS", Tone::Primary, theme))
            .child(
                div()
                    .flex_1()
                    .font_family(CODE_FONT)
                    .text_size(TEXT_META)
                    .text_color(theme.muted)
                    .child(sides.join(" → ")),
            )
            .child(self.lfs_buttons(theme, cx));
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(6.))
                .px(px(12.))
                .py(px(8.))
                .bg(theme.surface)
                .child(bar)
                .child(self.pull_notes(theme)),
        )
    }

    pub(super) fn render_lfs_card(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(pointers) = self.pointers() else {
            return div();
        };
        let path = self.only_path().unwrap_or("LFS object").to_string();
        let previews = self.lfs.previews.value();
        let sides = [
            ("Previous object", &pointers.old, 0),
            ("New object", &pointers.new, 1),
        ];
        let sides = sides.map(|(name, pointer, at)| {
            let preview = previews.and_then(|sides| sides[at].as_ref());
            self.render_object(name, pointer.as_ref(), preview, theme)
        });
        let body = div()
            .id("lfs-card")
            .debug_selector(|| "lfs-card".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(chip("Git LFS Pointer", Tone::Primary, theme))
                    .child(chip(pointers.kind(), Tone::Neutral, theme))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .truncate()
                            .font_family(CODE_FONT)
                            .child(path),
                    )
                    .child(self.lfs_buttons(theme, cx)),
            )
            .child(self.pull_notes(theme))
            .child(div().flex().flex_wrap().gap(px(12.)).children(sides));
        div().flex().flex_1().min_h_0().child(body)
    }

    fn render_object(
        &self,
        name: &'static str,
        pointer: Option<&LfsPointer>,
        preview: Option<&LfsObjectPreview>,
        theme: &Theme,
    ) -> Div {
        let state = match (pointer, preview) {
            (None, _) => None,
            (_, None) if self.lfs.previews.is_loading() => {
                Some(("Checking local cache…", Tone::Muted))
            }
            (_, None) => None,
            (_, Some(preview)) if preview.oversize => Some(("Oversize", Tone::Warn)),
            (_, Some(preview)) if preview.downloaded => Some(("Downloaded locally", Tone::Ok)),
            _ => Some(("Not downloaded", Tone::Warn)),
        };
        let base = card(theme)
            .flex_1()
            .min_w(px(220.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                    .children(state.map(|(text, tone)| chip(text, tone, theme))),
            );
        let Some(pointer) = pointer else {
            return base.child(caption("Absent on this side", theme));
        };
        let size = format!(
            "{} ({} bytes)",
            transfer_bytes(pointer.size),
            grouped(pointer.size)
        );
        let note = preview.and_then(|preview| {
            if preview.oversize {
                let most = transfer_bytes(preview.max_bytes);
                Some(format!("Exceeds the {most} local preview ceiling."))
            } else if preview.downloaded {
                None
            } else {
                Some(
                    "Object is not in the local LFS cache. Click Pull LFS objects to download."
                        .to_string(),
                )
            }
        });
        base.child(caption("Size", theme))
            .child(size)
            .child(caption("SHA-256 OID", theme))
            .child(
                div()
                    .font_family(CODE_FONT)
                    .text_size(TEXT_META)
                    .child(pointer.oid.clone()),
            )
            .children(note.map(|note| caption(note, theme)))
    }
}
