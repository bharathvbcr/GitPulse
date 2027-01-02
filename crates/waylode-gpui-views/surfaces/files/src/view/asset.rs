// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A file that is not text: what it is, what can be shown of it, and its bytes.

use std::sync::Arc;

use gpui::{
    div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, Image, ImageFormat, Role,
    Window,
};
use waylode_gpui_views::kit::format::bytes;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::{
    button, caption, empty, fact, failure, loading, notice, toggle_chip, toolbar, Tone,
};
use waylode_gpui_views::kit::{Load, Theme};

use super::actions::Host;
use super::ask;
use super::hex::HexView;
use super::keys::ViewerEvent;
use super::picture::PictureView;
use crate::model::binary::{
    cannot_show, decode_texture, listing_summary, pdf_pages, preview_plan, PreviewPlan, Texture,
};
use crate::model::formats::{binary_format, BinaryFormat};
use crate::wire::{AssetInspection, AssetPreview};

/// Bytes the hex view holds of a large file.
const MAX_HEX_BYTES: usize = 8 * 1024 * 1024;

pub struct AssetView {
    host: Host,
    path: String,
    asset: Load<AssetInspection>,
    picture: Load<Entity<PictureView>>,
    /// The bytes view, and whether it has only the start of the file.
    hex: Load<(Entity<HexView>, bool)>,
    show_hex: bool,
    pages: Option<usize>,
    turn: Turn,
}

impl EventEmitter<ViewerEvent> for AssetView {}

/// A texture as a bitmap with alpha, which is the plainest format GPUI draws.
fn bitmap(texture: &Texture) -> Vec<u8> {
    const HEADERS: u32 = 14 + 108;
    let mut out = Vec::with_capacity(HEADERS as usize + texture.rgba.len());
    let mut put = |value: u32| out.extend_from_slice(&value.to_le_bytes());
    let size = HEADERS + texture.rgba.len() as u32;
    // The two letters come first, so the sizes after them are not aligned.
    put(u32::from_le_bytes([b'B', b'M', 0, 0]) | (size << 16));
    put(size >> 16);
    put(HEADERS << 16);
    put((HEADERS >> 16) | (108 << 16));
    put(texture.width << 16);
    // A negative height puts the top row first.
    let height = (texture.height as i32).wrapping_neg() as u32;
    put((texture.width >> 16) | (height << 16));
    put((height >> 16) | (1 << 16));
    put(32 | (3 << 16));
    put((texture.rgba.len() as u32) << 16);
    put((texture.rgba.len() as u32) >> 16);
    let mut rest = vec![0u8; HEADERS as usize - 40];
    // Masks for red, green, blue and alpha.
    rest[14..18].copy_from_slice(&0x0000_00ffu32.to_le_bytes());
    rest[18..22].copy_from_slice(&0x0000_ff00u32.to_le_bytes());
    rest[22..26].copy_from_slice(&0x00ff_0000u32.to_le_bytes());
    rest[26..30].copy_from_slice(&0xff00_0000u32.to_le_bytes());
    rest[30..34].copy_from_slice(b"BGRs");
    out.extend_from_slice(&rest);
    out.extend_from_slice(&texture.rgba);
    out
}

impl AssetView {
    pub fn new(host: Host, path: String, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            host,
            path,
            asset: Load::Idle,
            picture: Load::Idle,
            hex: Load::Idle,
            show_hex: false,
            pages: None,
            turn: Turn::default(),
        };
        this.inspect(cx);
        this
    }

    pub fn asset(&self) -> Option<&AssetInspection> {
        self.asset.value()
    }

    fn inspect(&mut self, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.asset.start();
        let (host, path) = (self.host.clone(), self.path.clone());
        let is_pdf = binary_format(&path) == Some(BinaryFormat::Pdf);
        ask(
            cx,
            move || {
                let root = host.root_text();
                let asset = host.files.inspect_asset(&root, host.folder, &path)?;
                let small = preview_plan(AssetPreview::Image, asset.size_bytes);
                let pages = if is_pdf && small == PreviewPlan::Auto {
                    let bytes = host.files.asset_bytes(&root, host.folder, &path);
                    bytes.ok().and_then(|it| pdf_pages(&it))
                } else {
                    None
                };
                Ok((asset, pages))
            },
            move |this, answer: Result<_, String>, cx| {
                if !this.turn.is_current(turn) {
                    return;
                }
                let asset = answer.map(|(asset, pages)| {
                    this.pages = pages;
                    asset
                });
                let failed = asset.is_err();
                this.asset.finish(asset);
                let plan = this
                    .asset
                    .value()
                    .map(|it| preview_plan(it.preview, it.size_bytes));
                if plan == Some(PreviewPlan::Auto) {
                    this.load_picture(cx);
                }
                if failed || this.is_unknown() {
                    this.load_hex(cx);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn is_unknown(&self) -> bool {
        self.asset.value().is_some_and(|it| it.kind == "unknown")
    }

    fn load_picture(&mut self, cx: &mut Context<Self>) {
        let Some(asset) = self.asset.value().cloned() else {
            return;
        };
        if cannot_show(&asset).is_some() || self.picture.is_loading() {
            return;
        }
        self.picture.start();
        let (host, path) = (self.host.clone(), self.path.clone());
        let mime = asset.mime.clone();
        ask(
            cx,
            move || {
                let root = host.root_text();
                if asset.preview == AssetPreview::Texture {
                    let payload = host.files.asset_texture(&root, host.folder, &path)?;
                    let texture = decode_texture(&payload)?;
                    return Ok(Image::from_bytes(ImageFormat::Bmp, bitmap(&texture)));
                }
                let format = ImageFormat::from_mime_type(&asset.mime)
                    .ok_or_else(|| format!("This system cannot show this {}.", asset.format))?;
                let bytes = host.files.asset_bytes(&root, host.folder, &path)?;
                Ok(Image::from_bytes(format, bytes))
            },
            move |this, answer: Result<Image, String>, cx| {
                let path = this.path.clone();
                let picture = answer
                    .map(|image| cx.new(|cx| PictureView::new(path, mime, Arc::new(image), cx)));
                this.picture.finish(picture);
                cx.notify();
            },
        );
        cx.notify();
    }

    fn load_hex(&mut self, cx: &mut Context<Self>) {
        if self.hex.is_loading() || self.hex.value().is_some() {
            return;
        }
        self.hex.start();
        let (host, path) = (self.host.clone(), self.path.clone());
        ask(
            cx,
            move || {
                let mut bytes = host
                    .files
                    .asset_bytes(&host.root_text(), host.folder, &path)?;
                let cut = bytes.len() > MAX_HEX_BYTES;
                bytes.truncate(MAX_HEX_BYTES);
                Ok((bytes, cut))
            },
            |this, answer: Result<(Vec<u8>, bool), String>, cx| {
                let path = this.path.clone();
                let hex = answer.map(|(bytes, cut)| {
                    (cx.new(|cx| HexView::new(Arc::new(bytes), path, cx)), cut)
                });
                this.hex.finish(hex);
                cx.notify();
            },
        );
    }

    fn draw_hex(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        match &self.hex {
            Load::Ready((view, cut)) => div()
                .size_full()
                .flex()
                .flex_col()
                .min_h_0()
                .when(*cut, |this| {
                    let most = bytes(MAX_HEX_BYTES as u64);
                    let text = format!("This file is large. Only its first {most} are shown.");
                    this.child(notice("asset-hex-cut", text, Tone::Warn, theme))
                })
                .child(div().flex_1().min_h_0().child(view.clone()))
                .into_any_element(),
            Load::Failed { message, .. } => failure(
                "asset-hex-failed",
                "Couldn't read the bytes",
                message,
                button("asset-hex-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.load_hex(cx))),
                theme,
            )
            .into_any_element(),
            _ => loading("asset-hex-loading", "Reading the file…", theme, cx).into_any_element(),
        }
    }

    fn draw_stage(
        &self,
        asset: &AssetInspection,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(why) = cannot_show(asset) {
            return Some(notice("asset-cannot", why, Tone::Info, theme).into_any_element());
        }
        let stage = match (&self.picture, preview_plan(asset.preview, asset.size_bytes)) {
            (Load::Ready(picture), _) => div()
                .h(px(380.))
                .flex_none()
                .child(picture.clone())
                .into_any_element(),
            (Load::Failed { message, .. }, _) => {
                notice("asset-preview-failed", message.clone(), Tone::Warn, theme)
                    .into_any_element()
            }
            (Load::Loading { .. }, _) => {
                loading("asset-preview-loading", "Loading preview…", theme, cx).into_any_element()
            }
            (_, PreviewPlan::Ask) => {
                let label = format!("Load preview ({})", bytes(asset.size_bytes));
                div()
                    .child(
                        button("asset-load", label, Tone::Neutral, theme)
                            .on_click(cx.listener(|this, _, _, cx| this.load_picture(cx))),
                    )
                    .into_any_element()
            }
            (_, PreviewPlan::TooLarge) => {
                caption("Too large to preview here.", theme).into_any_element()
            }
            _ => return None,
        };
        Some(stage)
    }

    fn draw_asset(
        &self,
        asset: &AssetInspection,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_pdf = binary_format(&self.path) == Some(BinaryFormat::Pdf);
        let pages = self.pages.map(|count| {
            let what = if count == 1 { "page" } else { "pages" };
            fact("Pages", format!("{count} {what}"), theme)
        });
        let listing = asset.listing.as_ref().map(|listing| {
            div()
                .id("asset-listing")
                .debug_selector(|| "asset-listing".into())
                .role(Role::Region)
                .aria_label("Contents")
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(caption(listing_summary(listing), theme))
                .child(
                    div()
                        .id("asset-entries")
                        .max_h(px(300.))
                        .overflow_y_scroll()
                        .children(listing.entries.iter().map(|entry| {
                            div()
                                .flex()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(entry.name.clone()),
                                )
                                .children(entry.size_bytes.map(|it| caption(bytes(it), theme)))
                        })),
                )
        });
        div()
            .id("asset-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(14.))
            .when(is_pdf, |this| {
                this.child(notice(
                    "pdf",
                    "PDF pages aren't shown here.",
                    Tone::Info,
                    theme,
                ))
            })
            .children(self.draw_stage(asset, theme, cx))
            .when(!asset.facts.is_empty() || pages.is_some(), |this| {
                this.child(
                    div()
                        .id("asset-facts")
                        .debug_selector(|| "asset-facts".into())
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .children(pages)
                        .children(
                            asset
                                .facts
                                .iter()
                                .map(|it| fact(it.label.clone(), it.value.clone(), theme)),
                        ),
                )
            })
            .children(listing)
            .into_any_element()
    }
}

impl Render for AssetView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let asset = self.asset.value().cloned();
        let only_hex = self.asset.error().is_some() || self.is_unknown();
        let words = match &asset {
            Some(it) => format!("{} • {} • {}", it.format, bytes(it.size_bytes), it.mime),
            None => "Binary file".into(),
        };
        let can_open = !self.host.folder;
        let bar = toolbar(&theme)
            .flex_wrap()
            .child(
                div()
                    .id("asset-words")
                    .debug_selector(|| "asset-words".into())
                    .child(caption(words, &theme)),
            )
            .child(div().flex_1())
            .when(!only_hex && asset.is_some(), |this| {
                this.child(
                    toggle_chip("asset-hex", "Hex", self.show_hex, &theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.show_hex = !this.show_hex;
                            if this.show_hex {
                                this.load_hex(cx);
                            }
                            cx.notify();
                        },
                    )),
                )
            })
            .when(can_open, |this| {
                this.child(
                    button("asset-open", "Open in external app", Tone::Neutral, &theme)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ViewerEvent::OpenOutside))),
                )
            });
        let failed = self.asset.error().map(|why| {
            failure(
                "asset-failed",
                "Couldn't inspect this file",
                why,
                button("asset-retry", "Try again", Tone::Neutral, &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.inspect(cx))),
                &theme,
            )
        });
        let body = match &asset {
            _ if only_hex || self.show_hex => self.draw_hex(&theme, cx),
            Some(asset) => self.draw_asset(asset, &theme, cx),
            None if self.asset.is_loading() => {
                loading("asset-loading", "Reading the file…", &theme, cx).into_any_element()
            }
            None => empty("asset-none", "Nothing to show", "", &theme).into_any_element(),
        };
        div()
            .id("asset")
            .debug_selector(|| "asset".into())
            .role(Role::Region)
            .aria_label(self.path.clone())
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(bar)
            .children(failed)
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bitmap_has_the_size_and_masks_of_its_texture() {
        let texture = Texture {
            width: 2,
            height: 1,
            rgba: vec![1, 2, 3, 4, 5, 6, 7, 8],
        };
        let out = bitmap(&texture);
        let word = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        assert_eq!(&out[..2], b"BM");
        assert_eq!(
            (word(2) as usize, word(10), word(14)),
            (out.len(), 122, 108)
        );
        assert_eq!((word(18), word(22) as i32), (2, -1));
        assert_eq!((word(26), word(30), word(34)), (1 | (32 << 16), 3, 8));
        assert_eq!(
            (word(54), word(58), word(62), word(66)),
            (0xff, 0xff00, 0xff_0000, 0xff00_0000)
        );
        assert_eq!(&out[122..], &texture.rgba[..]);
    }
}
