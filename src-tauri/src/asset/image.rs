// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Still and animated pictures, from their headers only: no pixel is decoded
//! here, the WebView does that where it can.

use super::field::{u16be, u16le, u32be, u32le, u64be, u64le};
use super::{duration_text, AssetInspection, AssetKind, AssetPreview, Source};

/// Longest chain of chunks, boxes or directories followed.
const MAX_STEPS: usize = 4096;
/// Frames in a GIF have no count in the header, so they are counted only in
/// files small enough to read whole.
const MAX_GIF_WALK: u64 = 8 * 1024 * 1024;

pub(super) fn inspect(src: &mut Source, ext: &str) -> Option<AssetInspection> {
    let head = src.head().to_vec();
    match head.get(..4)? {
        [0x89, b'P', b'N', b'G'] => png(src, &head),
        [0xFF, 0xD8, 0xFF, _] => jpeg(src, &head),
        [0xFF, 0x4F, 0xFF, 0x51] => Some(jpeg2000_codestream(&head)),
        [0xFF, 0x0A, ..] => jxl_codestream(&head, ext),
        b"GIF8" => gif(src, &head),
        b"RIFF" => webp(src, &head),
        b"8BPS" => psd(&head),
        b"icns" => icns(src),
        b"gimp" => xcf(&head),
        [0, 0, 1 | 2, 0] => icon(src, &head),
        [0, 0, 0, 12] => jp2_or_jxl_container(src, &head),
        [b'I', b'I', 42 | 43, 0] => tiff(src, &head, true, ext),
        [b'M', b'M', 0, 42 | 43] => tiff(src, &head, false, ext),
        [b'B', b'M', ..] => bmp(&head),
        _ => heif(src, &head),
    }
}

fn image(format: &str, mime: &str, preview: AssetPreview) -> AssetInspection {
    AssetInspection::new(AssetKind::Image, format, mime).preview(preview)
}

/// Zero on either side means the header does not say.
fn dimensions(a: &mut AssetInspection, width: u32, height: u32) {
    if width > 0 && height > 0 {
        a.fact("Dimensions", format!("{width} × {height}"));
    }
}

fn bits(n: u32) -> String {
    match n {
        1 => "1 bit".into(),
        n => format!("{n} bits"),
    }
}

fn png(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if !head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut a = image("PNG image", "image/png", AssetPreview::Image);
    if head.get(12..16) != Some(b"IHDR") {
        return Some(a);
    }
    if let (Some(w), Some(h)) = (u32be(head, 16), u32be(head, 20)) {
        dimensions(&mut a, w, h);
    }
    if let (Some(&depth), Some(&colour)) = (head.get(24), head.get(25)) {
        let name = match colour {
            0 => "Greyscale",
            2 => "RGB",
            3 => "Indexed",
            4 => "Greyscale with alpha",
            6 => "RGB with alpha",
            _ => "",
        };
        a.fact("Colour", name);
        if matches!(depth, 1 | 2 | 4 | 8 | 16) {
            a.fact("Bit depth", format!("{} per channel", bits(depth.into())));
        }
    }
    // `acTL` must come before the first `IDAT`, so the walk stops there.
    let mut pos = 8u64;
    for _ in 0..MAX_STEPS {
        let Some(chunk) = src.read_at(pos, 8) else {
            break;
        };
        let (Some(len), Some(tag)) = (u32be(&chunk, 0), chunk.get(4..8)) else {
            break;
        };
        match tag {
            b"IDAT" | b"IEND" => break,
            b"acTL" => {
                let body = src.read_up_to(pos + 8, 8);
                if let Some(frames @ 1..) = u32be(&body, 0) {
                    a.format = "Animated PNG image".into();
                    a.fact("Frames", frames.to_string());
                }
                break;
            }
            _ => pos = pos.saturating_add(u64::from(len) + 12),
        }
    }
    if head.get(28) == Some(&1) {
        a.fact("Interlaced", "Yes");
    }
    Some(a)
}

fn jpeg(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    // Three bytes are a weak signature; the marker that follows is part of it.
    // 0xF7 is the JPEG-LS frame, which no browser engine shows.
    let mut a = match head.get(3)? {
        0xF7 => image("JPEG-LS image", "image/jls", AssetPreview::None),
        0xC0..=0xCF | 0xDB..=0xFE => image("JPEG image", "image/jpeg", AssetPreview::Image),
        _ => return None,
    };
    let mut pos = 2u64;
    for _ in 0..MAX_STEPS {
        let seg = src.read_up_to(pos, 10);
        let (Some(0xFF), Some(&marker)) = (seg.first(), seg.get(1)) else {
            break;
        };
        match marker {
            0xFF => {
                pos += 1; // fill byte
                continue;
            }
            0xD9 | 0xDA => break,
            0x01 | 0xD0..=0xD8 => {
                pos += 2;
                continue;
            }
            // Start of frame; C4, C8 and CC are tables that share the range.
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF | 0xF7 => {
                let (Some(&depth), Some(h), Some(w), Some(&parts)) =
                    (seg.get(4), u16be(&seg, 5), u16be(&seg, 7), seg.get(9))
                else {
                    break;
                };
                dimensions(&mut a, w.into(), h.into());
                a.fact(
                    "Colour",
                    match parts {
                        1 => "Greyscale",
                        4 => "CMYK",
                        _ => "",
                    },
                );
                a.fact(
                    "Encoding",
                    match marker {
                        0xC0 => "Baseline",
                        0xC1 => "Extended sequential",
                        0xC2 | 0xC6 | 0xCA | 0xCE => "Progressive",
                        0xC3 | 0xC7 | 0xCB | 0xCF => "Lossless",
                        _ => "",
                    },
                );
                if depth != 8 && (2..=16).contains(&depth) {
                    a.fact("Bit depth", format!("{} per channel", bits(depth.into())));
                }
                break;
            }
            _ => {
                let Some(len @ 2..) = u16be(&seg, 2) else {
                    break;
                };
                pos = pos.saturating_add(u64::from(len) + 2);
            }
        }
    }
    Some(a)
}

/// Sequential reads through one buffer, so that walking many small blocks does
/// not cost one read each.
struct Walker<'s, 'a> {
    src: &'s mut Source<'a>,
    buf: Vec<u8>,
    base: u64,
    pos: u64,
}

impl Walker<'_, '_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let mut at = usize::try_from(self.pos.checked_sub(self.base)?).ok()?;
        if at.checked_add(n)? > self.buf.len() {
            self.buf = self.src.read_up_to(self.pos, 64 * 1024);
            self.base = self.pos;
            at = 0;
        }
        self.pos = self.pos.checked_add(n as u64)?;
        self.buf.get(at..at.checked_add(n)?)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    fn skip_sub_blocks(&mut self) -> Option<()> {
        loop {
            let n = usize::from(self.byte()?);
            if n == 0 {
                return Some(());
            }
            self.take(n)?;
        }
    }
}

/// Bytes of a GIF colour table announced by a packed field.
fn gif_table(packed: u8) -> usize {
    if packed & 0x80 == 0 {
        0
    } else {
        3 << ((packed & 7) + 1)
    }
}

fn gif(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if !head.starts_with(b"GIF87a") && !head.starts_with(b"GIF89a") {
        return None;
    }
    let mut a = image("GIF image", "image/gif", AssetPreview::Image);
    let (Some(w), Some(h), Some(&packed)) = (u16le(head, 6), u16le(head, 8), head.get(10)) else {
        return Some(a);
    };
    dimensions(&mut a, w.into(), h.into());
    if packed & 0x80 != 0 {
        a.fact("Palette", format!("{} colours", 2u32 << (packed & 7)));
    }
    if src.len() <= MAX_GIF_WALK {
        if let Some((frames, hundredths)) = gif_frames(src, 13 + gif_table(packed) as u64) {
            if frames > 1 {
                a.format = "Animated GIF image".into();
                a.fact("Frames", frames.to_string());
                if hundredths > 0 {
                    a.fact("Duration", duration_text(hundredths as f64 / 100.0));
                }
            }
        }
    }
    Some(a)
}

/// Frames and the sum of their delays, only when the trailer is reached: a
/// partial count would look like a whole one.
fn gif_frames(src: &mut Source, start: u64) -> Option<(u32, u64)> {
    let mut w = Walker {
        src,
        buf: Vec::new(),
        base: start,
        pos: start,
    };
    let (mut frames, mut delay) = (0u32, 0u64);
    loop {
        match w.byte()? {
            0x3B => return Some((frames, delay)),
            0x21 => {
                if w.byte()? == 0xF9 {
                    let block = w.take(5)?;
                    if block.first() != Some(&4) {
                        return None;
                    }
                    delay = delay.saturating_add(u16le(block, 2)?.into());
                }
                w.skip_sub_blocks()?;
            }
            0x2C => {
                let packed = *w.take(9)?.get(8)?;
                w.take(gif_table(packed))?;
                w.byte()?;
                w.skip_sub_blocks()?;
                frames = frames.saturating_add(1);
            }
            _ => return None,
        }
    }
}

fn u24le(b: &[u8], at: usize) -> Option<u32> {
    let low = u16le(b, at)?;
    let high = *b.get(at.checked_add(2)?)?;
    Some(u32::from(low) | u32::from(high) << 16)
}

fn webp(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if head.get(8..12) != Some(b"WEBP") {
        return None;
    }
    let mut a = image("WebP image", "image/webp", AssetPreview::Image);
    match head.get(12..16) {
        Some(b"VP8 ") if head.get(23..26) == Some(&[0x9D, 0x01, 0x2A]) => {
            if let (Some(w), Some(h)) = (u16le(head, 26), u16le(head, 28)) {
                dimensions(&mut a, (w & 0x3FFF).into(), (h & 0x3FFF).into());
            }
            a.fact("Compression", "Lossy");
        }
        Some(b"VP8L") if head.get(20) == Some(&0x2F) => {
            if let Some(v) = u32le(head, 21) {
                dimensions(&mut a, (v & 0x3FFF) + 1, (v >> 14 & 0x3FFF) + 1);
                a.fact("Compression", "Lossless");
                if v >> 28 & 1 == 1 {
                    a.fact("Transparency", "Yes");
                }
            }
        }
        Some(b"VP8X") => {
            let Some(&flags) = head.get(20) else {
                return Some(a);
            };
            if let (Some(w), Some(h)) = (u24le(head, 24), u24le(head, 27)) {
                dimensions(&mut a, w + 1, h + 1);
            }
            if flags & 0x02 != 0 {
                a.format = "Animated WebP image".into();
                webp_frames(src, &mut a);
            }
            if flags & 0x10 != 0 {
                a.fact("Transparency", "Yes");
            }
        }
        _ => {}
    }
    Some(a)
}

fn webp_frames(src: &mut Source, a: &mut AssetInspection) {
    let (mut pos, mut frames, mut millis) = (12u64, 0u32, 0u64);
    for _ in 0..MAX_STEPS {
        if pos >= src.len() {
            if frames > 0 {
                a.fact("Frames", frames.to_string());
                if millis > 0 {
                    a.fact("Duration", duration_text(millis as f64 / 1000.0));
                }
            }
            return;
        }
        // The frame header is 16 bytes: offsets, size, then the duration.
        let chunk = src.read_up_to(pos, 24);
        let Some(len) = u32le(&chunk, 4) else {
            return;
        };
        if chunk.starts_with(b"ANMF") {
            frames += 1;
            let Some(shown) = u24le(&chunk, 20) else {
                return;
            };
            millis += u64::from(shown);
        }
        pos = pos.saturating_add(8 + u64::from(len) + u64::from(len & 1));
    }
}

/// Two bytes are no signature, so the DIB header has to hold together too.
fn bmp(head: &[u8]) -> Option<AssetInspection> {
    let size = u32le(head, 14)?;
    let (w, h, planes, depth) = match size {
        12 => (
            u16le(head, 18)?.into(),
            u16le(head, 20)?.into(),
            u16le(head, 22)?,
            u16le(head, 24)?,
        ),
        // A negative height only means the rows run from the top.
        16 | 40 | 52 | 56 | 64 | 108 | 124 => (
            u32le(head, 18)?,
            u32le(head, 22)?.cast_signed().unsigned_abs(),
            u16le(head, 26)?,
            u16le(head, 28)?,
        ),
        _ => return None,
    };
    let pixels = u32le(head, 10)?;
    if planes != 1
        || !matches!(depth, 0 | 1 | 2 | 4 | 8 | 16 | 24 | 32 | 64)
        || w == 0
        || w > i32::MAX as u32
        || h == 0
        || u64::from(pixels) < 14 + u64::from(size)
    {
        return None;
    }
    let mut a = image("BMP image", "image/bmp", AssetPreview::Image);
    dimensions(&mut a, w, h);
    if depth > 0 {
        a.fact("Bit depth", format!("{} per pixel", bits(depth.into())));
    }
    if size >= 40 {
        a.fact(
            "Compression",
            match u32le(head, 30) {
                Some(0 | 3 | 6) => "None",
                Some(1 | 2) => "Run-length",
                Some(4) => "JPEG",
                Some(5) => "PNG",
                _ => "",
            },
        );
    }
    Some(a)
}

/// ICO and CUR open with `00 00 01 00`, which many binaries do, so every
/// directory entry must point at something that starts like a picture.
fn icon(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    let cursor = head.get(2) == Some(&2);
    let count = u16le(head, 4)?;
    if !(1..=256).contains(&count) {
        return None;
    }
    let table = src.read_at(6, usize::from(count) * 16)?;
    let first_data = 6 + table.len() as u64;
    let (mut best, mut depth) = ((0u32, 0u32), 0u16);
    for entry in table.as_chunks::<16>().0 {
        let (bytes, offset) = (u32le(entry, 8)?, u32le(entry, 12)?);
        let end = u64::from(offset) + u64::from(bytes);
        if bytes < 40 || u64::from(offset) < first_data || end > src.len() {
            return None;
        }
        let data = src.read_at(offset.into(), 24)?;
        let size = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            (u32be(&data, 16)?, u32be(&data, 20)?)
        } else if u32le(&data, 0)? == 40 {
            // The bitmap is twice as tall as the picture: the mask follows it.
            (u32le(&data, 4)?, u32le(&data, 8)? / 2)
        } else {
            return None;
        };
        if size.0 > 4096 || size.1 > 4096 {
            return None;
        }
        if size.0 * size.1 >= best.0 * best.1 {
            best = size;
            depth = depth.max(u16le(entry, 6)?);
        }
    }
    let mut a = if cursor {
        image("Windows cursor", "image/x-icon", AssetPreview::Image)
    } else {
        image("Windows icon", "image/x-icon", AssetPreview::Image)
    };
    if best.0 > 0 && best.1 > 0 {
        a.fact("Largest size", format!("{} × {}", best.0, best.1));
    }
    a.fact("Images", count.to_string());
    // A cursor keeps its hot spot where an icon keeps its depth.
    if !cursor && matches!(depth, 1 | 4 | 8 | 16 | 24 | 32) {
        a.fact("Bit depth", format!("{} per pixel", bits(depth.into())));
    }
    Some(a)
}

/// A box of an ISO base media file: its type and where its body lies.
struct IsoBox {
    kind: [u8; 4],
    start: u64,
    end: u64,
}

fn iso_box(src: &mut Source, pos: u64) -> Option<IsoBox> {
    let head = src.read_up_to(pos, 16);
    let kind = head.get(4..8)?.try_into().ok()?;
    let (header, size) = match u32be(&head, 0)? {
        0 => (8, src.len().checked_sub(pos)?),
        1 => (16, u64be(&head, 8)?),
        n => (8, n.into()),
    };
    if size < header {
        return None;
    }
    Some(IsoBox {
        kind,
        start: pos.checked_add(header)?,
        end: pos.checked_add(size)?,
    })
}

fn find_box(src: &mut Source, mut pos: u64, kinds: &[&[u8; 4]]) -> Option<IsoBox> {
    for _ in 0..64 {
        let found = iso_box(src, pos)?;
        if kinds.contains(&&found.kind) {
            return Some(found);
        }
        pos = found.end;
    }
    None
}

/// The boxes laid end to end in `b`.
fn child_boxes(mut b: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    while let (Some(size), Some(kind)) = (u32be(b, 0), b.get(4..8)) {
        let size = if size == 0 { b.len() } else { size as usize };
        let (Some(body), Ok(kind)) = (b.get(8..size), kind.try_into()) else {
            break;
        };
        out.push((kind, body));
        if out.len() >= MAX_STEPS {
            break;
        }
        b = b.get(size..).unwrap_or_default();
    }
    out
}

fn heif(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if head.get(4..8)? != b"ftyp" {
        return None;
    }
    let size = usize::try_from(u32be(head, 0)?).ok()?;
    let compatible = head.get(16..size.min(head.len())).unwrap_or_default();
    let has = |brand: &[u8]| compatible.as_chunks::<4>().0.iter().any(|c| c == brand);
    let avif = || image("AVIF image", "image/avif", AssetPreview::Image);
    let heic = || image("HEIC image", "image/heic", AssetPreview::Image);
    let mut a = match head.get(8..12)? {
        b"avif" => avif(),
        b"avis" => image("Animated AVIF image", "image/avif", AssetPreview::Image),
        b"heic" | b"heix" | b"heim" | b"heis" => heic(),
        b"hevc" | b"hevx" => image("HEIC image sequence", "image/heic", AssetPreview::Image),
        // The structural brands leave the codec to the compatible list.
        b"mif1" | b"msf1" | b"miaf" => {
            if has(b"avif") || has(b"avis") {
                avif()
            } else if has(b"heic") || has(b"heix") {
                heic()
            } else {
                image("HEIF image", "image/heif", AssetPreview::Image)
            }
        }
        b"crx " => {
            return Some(image(
                "Canon raw image",
                "image/x-canon-cr3",
                AssetPreview::None,
            ))
        }
        _ => return None,
    };
    let meta = find_box(src, 0, &[b"meta"])
        .and_then(|b| {
            usize::try_from(b.end.saturating_sub(b.start))
                .ok()
                .map(|n| (b, n))
        })
        .filter(|(_, n)| *n <= 1024 * 1024)
        .and_then(|(b, n)| src.read_at(b.start, n));
    if let Some(p) = meta.as_deref().and_then(primary_item) {
        dimensions(&mut a, p.width, p.height);
        if p.depth > 0 {
            a.fact("Bit depth", format!("{} per channel", bits(p.depth.into())));
        }
    }
    Some(a)
}

struct PrimaryItem {
    width: u32,
    height: u32,
    depth: u8,
}

/// The size of the picture a HEIF file shows first. The file also holds sizes
/// for its tiles, thumbnail and alpha plane, so the property list of the
/// primary item has to be followed rather than the first `ispe` taken.
fn primary_item(meta: &[u8]) -> Option<PrimaryItem> {
    let children = child_boxes(meta.get(4..)?);
    let find = |boxes: &[([u8; 4], &[u8])], kind: &[u8; 4]| -> Option<Vec<u8>> {
        let (_, body) = boxes.iter().find(|(k, _)| k == kind)?;
        Some(body.to_vec())
    };
    let pitm = find(&children, b"pitm")?;
    let primary = if pitm.first()? == &0 {
        u16be(&pitm, 4)?.into()
    } else {
        u32be(&pitm, 4)?
    };
    let iprp = find(&children, b"iprp")?;
    let iprp = child_boxes(&iprp);
    let ipco = find(&iprp, b"ipco")?;
    let properties = child_boxes(&ipco);
    let ipma = find(&iprp, b"ipma")?;

    let (version, wide) = (*ipma.first()?, ipma.get(3)? & 1 == 1);
    let mut at = 8usize;
    for _ in 0..u32be(&ipma, 4)?.min(65_536) {
        let item = if version == 0 {
            at += 2;
            u16be(&ipma, at - 2)?.into()
        } else {
            at += 4;
            u32be(&ipma, at - 4)?
        };
        let count = usize::from(*ipma.get(at)?);
        at += 1;
        let step = if wide { 2 } else { 1 };
        let list = ipma.get(at..at + count * step)?;
        at += count * step;
        if item != primary {
            continue;
        }
        let mut out = PrimaryItem {
            width: 0,
            height: 0,
            depth: 0,
        };
        let mut changes = Vec::new();
        for link in list.chunks_exact(step) {
            // The top bit marks the property as essential.
            let index = match link {
                [one] => usize::from(one & 0x7F),
                [hi, lo] => usize::from(hi & 0x7F) << 8 | usize::from(*lo),
                _ => 0,
            };
            let Some((kind, body)) = index.checked_sub(1).and_then(|i| properties.get(i)) else {
                continue;
            };
            match kind {
                b"ispe" => (out.width, out.height) = (u32be(body, 4)?, u32be(body, 8)?),
                b"pixi" => out.depth = body.get(5).copied().unwrap_or(0),
                b"irot" | b"clap" => changes.push((kind, *body)),
                _ => {}
            }
        }
        // Cropping and turning apply to the decoded picture, in this order.
        for (kind, body) in changes {
            if kind == b"clap" {
                // A crop that makes no sense leaves the size unknown.
                (out.width, out.height) = clap_side(body, 0)
                    .zip(clap_side(body, 8))
                    .filter(|(w, h)| *w <= out.width && *h <= out.height)
                    .unwrap_or((0, 0));
            } else if body.first()? & 1 == 1 {
                (out.width, out.height) = (out.height, out.width);
            }
        }
        return Some(out);
    }
    None
}

/// One side of a clean aperture, stored as a fraction; whole pixels only.
fn clap_side(body: &[u8], at: usize) -> Option<u32> {
    let (n, d) = (u32be(body, at)?, u32be(body, at + 4)?);
    (n.checked_rem(d)? == 0).then(|| n / d)
}

const JP2: &[u8] = b"\0\0\0\x0cjP  \r\n\x87\n";
const JXL: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\n";

fn jxl() -> AssetInspection {
    image("JPEG XL image", "image/jxl", AssetPreview::Image)
}

fn jp2_or_jxl_container(src: &mut Source, head: &[u8]) -> Option<AssetInspection> {
    if head.starts_with(JXL) {
        let mut a = jxl();
        if let Some(b) = find_box(src, 12, &[b"jxlc", b"jxlp"]) {
            // A partial codestream starts with its sequence number.
            let skip = if &b.kind == b"jxlp" { 4 } else { 0 };
            let stream = src.read_up_to(b.start + skip, 32);
            if let Some((w, h)) = jxl_size(&stream) {
                dimensions(&mut a, w, h);
            }
        }
        return Some(a);
    }
    if !head.starts_with(JP2) {
        return None;
    }
    if head.get(20..24) == Some(b"mjp2") {
        return Some(AssetInspection::new(
            AssetKind::Video,
            "Motion JPEG 2000 video",
            "video/mj2",
        ));
    }
    let mut a = image("JPEG 2000 image", "image/jp2", AssetPreview::None);
    let header = find_box(src, 12, &[b"jp2h"])
        .and_then(|b| find_box(src, b.start, &[b"ihdr"]))
        .map(|b| src.read_up_to(b.start, 14))
        .unwrap_or_default();
    if let (Some(h), Some(w), Some(parts), Some(&depth)) = (
        u32be(&header, 0),
        u32be(&header, 4),
        u16be(&header, 8),
        header.get(10),
    ) {
        dimensions(&mut a, w, h);
        jpeg2000_samples(&mut a, parts, depth);
    }
    Some(a)
}

fn jpeg2000_samples(a: &mut AssetInspection, parts: u16, depth: u8) {
    if parts > 0 {
        a.fact("Channels", parts.to_string());
    }
    // The top bit is the sign; 255 means the depth varies between channels.
    let depth = u32::from(depth & 0x7F) + 1;
    if depth <= 38 {
        a.fact("Bit depth", format!("{} per channel", bits(depth)));
    }
}

fn jpeg2000_codestream(head: &[u8]) -> AssetInspection {
    let mut a = image("JPEG 2000 codestream", "image/j2c", AssetPreview::None);
    let at = |offset| u32be(head, offset);
    if let (Some(x1), Some(y1), Some(x0), Some(y0)) = (at(8), at(12), at(16), at(20)) {
        dimensions(&mut a, x1.saturating_sub(x0), y1.saturating_sub(y0));
    }
    if let (Some(parts), Some(&depth)) = (u16be(head, 40), head.get(42)) {
        jpeg2000_samples(&mut a, parts, depth);
    }
    a
}

/// A bare codestream opens with two bytes only, so the extension must agree.
fn jxl_codestream(head: &[u8], ext: &str) -> Option<AssetInspection> {
    if ext != "jxl" {
        return None;
    }
    let (w, h) = jxl_size(head)?;
    let mut a = jxl();
    dimensions(&mut a, w, h);
    Some(a)
}

/// The size header of a JPEG XL codestream: bit fields, lowest bit first.
fn jxl_size(b: &[u8]) -> Option<(u32, u32)> {
    if !b.starts_with(&[0xFF, 0x0A]) {
        return None;
    }
    let mut pos = 16usize;
    let mut take = |n: usize| -> Option<u32> {
        let mut v = 0u32;
        for i in 0..n {
            let byte = b.get(pos / 8)?;
            v |= u32::from(byte >> (pos % 8) & 1) << i;
            pos += 1;
        }
        Some(v)
    };
    let small = take(1)? == 1;
    let side = |first: bool, take: &mut dyn FnMut(usize) -> Option<u32>| -> Option<(u32, u32)> {
        let v = if small {
            (take(5)? + 1) * 8
        } else {
            let n = match take(2)? {
                0 => 9,
                1 => 13,
                2 => 18,
                _ => 30,
            };
            take(n)? + 1
        };
        let ratio = if first { take(3)? } else { 0 };
        Some((v, ratio))
    };
    let (height, ratio) = side(true, &mut take)?;
    let (num, den) = match ratio {
        1 => (1, 1),
        2 => (12, 10),
        3 => (4, 3),
        4 => (3, 2),
        5 => (16, 9),
        6 => (5, 4),
        7 => (2, 1),
        _ => return Some((side(false, &mut take)?.0, height)),
    };
    let width = u64::from(height) * num / den;
    Some((u32::try_from(width).ok()?, height))
}

struct Tiff {
    little: bool,
    big: bool,
}

impl Tiff {
    fn u16(&self, b: &[u8], at: usize) -> Option<u16> {
        if self.little {
            u16le(b, at)
        } else {
            u16be(b, at)
        }
    }

    fn u32(&self, b: &[u8], at: usize) -> Option<u32> {
        if self.little {
            u32le(b, at)
        } else {
            u32be(b, at)
        }
    }

    fn u64(&self, b: &[u8], at: usize) -> Option<u64> {
        if self.little {
            u64le(b, at)
        } else {
            u64be(b, at)
        }
    }

    /// An offset or count, which is wider in a BigTIFF.
    fn word(&self, b: &[u8], at: usize) -> Option<u64> {
        if self.big {
            self.u64(b, at)
        } else {
            self.u32(b, at).map(u64::from)
        }
    }

    /// Entries in the directory at `pos`, with the offset of the first.
    fn directory(&self, src: &mut Source, pos: u64) -> Option<(usize, u64)> {
        let width = if self.big { 8 } else { 2 };
        let raw = src.read_at(pos, width)?;
        let count = if self.big {
            self.u64(&raw, 0)?
        } else {
            self.u16(&raw, 0)?.into()
        };
        let count = usize::try_from(count)
            .ok()
            .filter(|n| (1..=4096).contains(n))?;
        Some((count, pos.checked_add(width as u64)?))
    }

    fn entry_size(&self) -> usize {
        if self.big {
            20
        } else {
            12
        }
    }

    fn first_value(&self, src: &mut Source, entry: &[u8]) -> Option<u64> {
        let (value, inline) = if self.big { (12, 8) } else { (8, 4) };
        let size = match self.u16(entry, 2)? {
            3 => 2,
            4 => 4,
            16 => 8,
            _ => return None,
        };
        let count = self.word(entry, 4)?;
        let raw = if count.checked_mul(size)? <= inline {
            entry.get(value..)?.to_vec()
        } else {
            src.read_at(self.word(entry, value)?, size as usize)?
        };
        match size {
            2 => self.u16(&raw, 0).map(u64::from),
            4 => self.u32(&raw, 0).map(u64::from),
            _ => self.u64(&raw, 0),
        }
    }
}

fn tiff(src: &mut Source, head: &[u8], little: bool, ext: &str) -> Option<AssetInspection> {
    let t = Tiff {
        little,
        big: head.contains(&43) && head.get(2..4)?.contains(&43),
    };
    let first = if t.big {
        if t.u16(head, 4)? != 8 || t.u16(head, 6)? != 0 {
            return None;
        }
        t.u64(head, 8)?
    } else {
        t.u32(head, 4)?.into()
    };
    if first < 8 {
        return None;
    }
    // Camera raw files are TIFFs whose first directory is a thumbnail, so its
    // size would be a wrong answer.
    let raw = match ext {
        _ if head.get(8..10) == Some(b"CR") => "Canon raw image",
        "nef" | "nrw" => "Nikon raw image",
        "arw" | "sr2" => "Sony raw image",
        "pef" => "Pentax raw image",
        "srw" => "Samsung raw image",
        "3fr" => "Hasselblad raw image",
        "dng" => "Digital negative",
        _ => "",
    };
    if !raw.is_empty() {
        return Some(image(raw, "image/tiff", AssetPreview::None));
    }
    let name = if t.big { "BigTIFF image" } else { "TIFF image" };
    let mut a = image(name, "image/tiff", AssetPreview::Image);
    let Some((count, start)) = t.directory(src, first) else {
        return Some(a);
    };
    let table = src.read_up_to(start, count * t.entry_size());
    let (mut w, mut h) = (0, 0);
    let (mut depth, mut compression, mut colour) = (None, None, None);
    for entry in table.chunks_exact(t.entry_size()) {
        let Some(tag @ (256..=259 | 262)) = t.u16(entry, 0) else {
            continue;
        };
        let Some(v) = t.first_value(src, entry) else {
            continue;
        };
        match tag {
            256 => w = u32::try_from(v).unwrap_or(0),
            257 => h = u32::try_from(v).unwrap_or(0),
            258 => depth = u32::try_from(v).ok().filter(|v| (1..=128).contains(v)),
            259 => compression = Some(v),
            _ => colour = Some(v),
        }
    }
    dimensions(&mut a, w, h);
    a.fact(
        "Colour",
        match colour {
            Some(0 | 1) => "Greyscale",
            Some(2) => "RGB",
            Some(3) => "Indexed",
            Some(5) => "CMYK",
            Some(6) => "YCbCr",
            Some(8 | 9) => "Lab",
            _ => "",
        },
    );
    if let Some(depth) = depth {
        a.fact("Bit depth", format!("{} per channel", bits(depth)));
    }
    a.fact(
        "Compression",
        match compression {
            Some(1) => "None",
            Some(2..=4) => "CCITT fax",
            Some(5) => "LZW",
            Some(6 | 7) => "JPEG",
            Some(8 | 32_946) => "Deflate",
            Some(32_773) => "PackBits",
            Some(34_712) => "JPEG 2000",
            Some(50_000) => "Zstandard",
            Some(50_001) => "WebP",
            _ => "",
        },
    );
    if let Some(pages @ 2..) = tiff_pages(src, &t, first) {
        a.fact("Pages", pages.to_string());
    }
    Some(a)
}

/// Pages in the chain of directories, or `None` when it does not end cleanly:
/// a chain that loops back on itself runs into the step limit. Smaller copies
/// and masks of a page are directories too, but not pages.
fn tiff_pages(src: &mut Source, t: &Tiff, mut pos: u64) -> Option<u32> {
    let mut pages = 0;
    for _ in 0..MAX_STEPS {
        let (count, start) = t.directory(src, pos)?;
        let size = count * t.entry_size();
        let raw = src.read_at(start, size + if t.big { 8 } else { 4 })?;
        let (table, next) = raw.split_at_checked(size)?;
        let mut page = true;
        for entry in table.chunks_exact(t.entry_size()) {
            match t.u16(entry, 0) {
                // Bit 0 marks a reduced copy and bit 2 a mask.
                Some(254) => page &= t.first_value(src, entry).is_none_or(|v| v & 5 == 0),
                // The older tag for the same: 2 is a reduced copy.
                Some(255) => page &= t.first_value(src, entry) != Some(2),
                _ => {}
            }
        }
        pages += u32::from(page);
        pos = t.word(next, 0)?;
        if pos == 0 {
            return Some(pages);
        }
    }
    None
}

fn psd(head: &[u8]) -> Option<AssetInspection> {
    let name = match u16be(head, 4)? {
        1 => "Photoshop document",
        2 => "Photoshop large document",
        _ => return None,
    };
    let mut a = image(name, "image/vnd.adobe.photoshop", AssetPreview::None);
    if let (Some(h), Some(w)) = (u32be(head, 14), u32be(head, 18)) {
        dimensions(&mut a, w, h);
    }
    a.fact(
        "Colour mode",
        match u16be(head, 24) {
            Some(0) => "Bitmap",
            Some(1) => "Greyscale",
            Some(2) => "Indexed",
            Some(3) => "RGB",
            Some(4) => "CMYK",
            Some(7) => "Multichannel",
            Some(8) => "Duotone",
            Some(9) => "Lab",
            _ => "",
        },
    );
    if let Some(channels @ 1..=56) = u16be(head, 12) {
        a.fact("Channels", channels.to_string());
    }
    if let Some(depth @ (1 | 8 | 16 | 32)) = u16be(head, 22) {
        a.fact("Bit depth", format!("{} per channel", bits(depth.into())));
    }
    Some(a)
}

/// Pixels across for each icon type that holds colour; masks and metadata are
/// not pictures of their own.
fn icns_size(kind: &[u8]) -> Option<u32> {
    Some(match kind {
        b"icp4" | b"ic04" | b"is32" | b"ics#" | b"ics4" | b"ics8" => 16,
        b"icsb" => 18,
        b"sb24" => 24,
        b"icp5" | b"ic05" | b"ic11" | b"il32" | b"ICN#" | b"icl4" | b"icl8" | b"ICON" => 32,
        b"icsB" => 36,
        b"SB24" | b"ih32" | b"ich#" | b"ich4" | b"ich8" => 48,
        b"icp6" | b"ic12" => 64,
        b"ic07" | b"it32" => 128,
        b"ic08" | b"ic13" => 256,
        b"ic09" | b"ic14" => 512,
        b"ic10" => 1024,
        _ => return None,
    })
}

fn icns(src: &mut Source) -> Option<AssetInspection> {
    let mut a = image("Apple icon", "image/icns", AssetPreview::None);
    let (mut pos, mut images, mut largest) = (8u64, 0u32, 0u32);
    for _ in 0..256 {
        if pos >= src.len() {
            break;
        }
        let entry = src.read_up_to(pos, 8);
        let (Some(kind), Some(size @ 8..)) = (entry.get(..4), u32be(&entry, 4)) else {
            break;
        };
        if let Some(pixels) = icns_size(kind) {
            images += 1;
            largest = largest.max(pixels);
        }
        pos = pos.saturating_add(size.into());
    }
    if images > 0 {
        a.fact("Largest size", format!("{largest} × {largest}"));
        // Only a walk that ended exactly at the end saw every image.
        if pos == src.len() {
            a.fact("Images", images.to_string());
        }
    }
    Some(a)
}

fn xcf(head: &[u8]) -> Option<AssetInspection> {
    if !head.starts_with(b"gimp xcf ") {
        return None;
    }
    let mut a = image("GIMP image", "image/x-xcf", AssetPreview::None);
    if let (Some(w), Some(h)) = (u32be(head, 14), u32be(head, 18)) {
        dimensions(&mut a, w, h);
    }
    a.fact(
        "Colour mode",
        match u32be(head, 22) {
            Some(0) => "RGB",
            Some(1) => "Greyscale",
            Some(2) => "Indexed",
            _ => "",
        },
    );
    let version = match head.get(9..13) {
        Some(b"file") => Some(0),
        Some([b'v', digits @ ..]) => std::str::from_utf8(digits)
            .ok()
            .and_then(|d| d.parse().ok()),
        _ => None,
    };
    if let Some(version @ 0u32..) = version {
        a.fact("File version", version.to_string());
    }
    Some(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn run(bytes: &[u8], ext: &str) -> Option<AssetInspection> {
        let mut file = Cursor::new(bytes.to_vec());
        inspect(&mut Source::new(&mut file).unwrap(), ext)
    }

    /// Format, preview and `label=value` facts, in order.
    fn seen(bytes: &[u8], ext: &str) -> String {
        let a = run(bytes, ext).expect("recognised");
        let mut out = format!("{} {:?}", a.format, a.preview);
        for f in a.facts {
            out.push_str(&format!("|{}={}", f.label, f.value));
        }
        out
    }

    fn cat(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    fn png_chunk(kind: &[u8], body: &[u8]) -> Vec<u8> {
        cat(&[&(body.len() as u32).to_be_bytes(), kind, body, &[0; 4]])
    }

    fn png_file(animated: bool) -> Vec<u8> {
        let ihdr = cat(&[
            &640u32.to_be_bytes(),
            &480u32.to_be_bytes(),
            &[8, 6, 0, 0, 1],
        ]);
        let mut out = cat(&[
            b"\x89PNG\r\n\x1a\n",
            &png_chunk(b"IHDR", &ihdr),
            &png_chunk(b"gAMA", &[0; 4]),
        ]);
        if animated {
            out.extend(png_chunk(b"acTL", &[0, 0, 0, 12, 0, 0, 0, 0]));
        }
        out.extend(png_chunk(b"IDAT", &[0; 5]));
        out.extend(png_chunk(b"IEND", &[]));
        out
    }

    fn jpeg_file() -> Vec<u8> {
        cat(&[
            &[0xFF, 0xD8, 0xFF, 0xE0, 0, 16],
            b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0",
            &[0xFF, 0xC4, 0, 4, 0, 0],
            &[0xFF, 0xFF, 0xC2, 0, 17, 8, 1, 0xE0, 2, 0x80, 3],
            &[0; 9],
            &[0xFF, 0xDA, 0, 2],
        ])
    }

    fn gif_file() -> Vec<u8> {
        let frame = [
            &[0x21, 0xF9, 4, 0, 50, 0, 0, 0][..],
            &[0x2C, 0, 0, 0, 0, 2, 0, 1, 0, 0, 2, 2, 0x44, 1, 0],
        ]
        .concat();
        cat(&[
            b"GIF89a",
            &[2, 0, 1, 0, 0x80, 0, 0],
            &[0; 6],
            &[0x21, 0xFE, 2, b'h', b'i', 0],
            &frame,
            &frame,
            &frame,
            &[0x3B],
        ])
    }

    fn webp_file() -> Vec<u8> {
        let frame = cat(&[
            b"ANMF",
            &17u32.to_le_bytes(),
            &[0; 12],
            &[100, 0, 0, 0],
            &[0; 2],
        ]);
        cat(&[
            b"RIFF\0\0\0\0WEBPVP8X",
            &10u32.to_le_bytes(),
            &[0x12, 0, 0, 0, 0x7F, 2, 0, 0xDF, 1, 0],
            &frame,
            &frame,
        ])
    }

    fn bmp_file() -> Vec<u8> {
        cat(&[
            b"BM",
            &[0; 8],
            &54u32.to_le_bytes(),
            &40u32.to_le_bytes(),
            &3u32.to_le_bytes(),
            &(-2i32).to_le_bytes(),
            &[1, 0, 24, 0],
            &[0; 24],
            &[0; 24],
        ])
    }

    fn icon_file(kind: u8) -> Vec<u8> {
        let mut png = png_file(false);
        png.truncate(60);
        let dib = cat(&[
            &40u32.to_le_bytes(),
            &16u32.to_le_bytes(),
            &32u32.to_le_bytes(),
            &[0; 40],
        ]);
        cat(&[
            &[0, 0, kind, 0, 2, 0],
            &[16, 16, 0, 0, 1, 0, 32, 0],
            &(dib.len() as u32).to_le_bytes(),
            &38u32.to_le_bytes(),
            &[0, 0, 0, 0, 1, 0, 32, 0],
            &(png.len() as u32).to_le_bytes(),
            &(38 + dib.len() as u32).to_le_bytes(),
            &dib,
            &png,
        ])
    }

    fn boxed(kind: &[u8], body: &[u8]) -> Vec<u8> {
        cat(&[&(body.len() as u32 + 8).to_be_bytes(), kind, body])
    }

    /// A HEIF whose first `ispe` is a tile, so only the association finds the
    /// real size; the primary item is turned by 90 degrees.
    fn heif_file(brand: &[u8], compatible: &[u8]) -> Vec<u8> {
        let ispe = |w: u32, h: u32| {
            boxed(
                b"ispe",
                &cat(&[&[0; 4], &w.to_be_bytes(), &h.to_be_bytes()]),
            )
        };
        let ipco = cat(&[
            &ispe(512, 512),
            &ispe(4032, 3024),
            &boxed(b"pixi", &[0, 0, 0, 0, 3, 10, 10, 10]),
            &boxed(b"irot", &[1]),
        ]);
        let ipma = [0, 0, 0, 0, 0, 0, 0, 2, 0, 1, 1, 0x81, 0, 7, 3, 2, 3, 0x84];
        let meta = cat(&[
            &[0; 4],
            &boxed(b"pitm", &[0, 0, 0, 0, 0, 7]),
            &boxed(
                b"iprp",
                &cat(&[&boxed(b"ipco", &ipco), &boxed(b"ipma", &ipma)]),
            ),
        ]);
        cat(&[
            &boxed(b"ftyp", &cat(&[brand, &[0; 4], compatible])),
            &boxed(b"meta", &meta),
        ])
    }

    fn tiff_file() -> Vec<u8> {
        let entry = |tag: u16, kind: u16, count: u32, value: u32| {
            cat(&[
                &tag.to_le_bytes(),
                &kind.to_le_bytes(),
                &count.to_le_bytes(),
                &value.to_le_bytes(),
            ])
        };
        let depths = 8 + 2 + 5 * 12 + 4;
        cat(&[
            b"II*\0",
            &8u32.to_le_bytes(),
            &5u16.to_le_bytes(),
            &entry(256, 3, 1, 30),
            &entry(257, 4, 1, 20),
            &entry(258, 3, 3, depths),
            &entry(259, 3, 1, 5),
            &entry(262, 3, 1, 2),
            &(depths + 6).to_le_bytes(),
            &[16, 0, 16, 0, 16, 0],
            &1u16.to_le_bytes(),
            &entry(256, 3, 1, 1),
            &[0; 4],
        ])
    }

    fn jp2_file() -> Vec<u8> {
        let ihdr = cat(&[
            &48u32.to_be_bytes(),
            &64u32.to_be_bytes(),
            &[0, 3, 7, 7, 0, 0],
        ]);
        cat(&[
            JP2,
            &boxed(b"ftyp", b"jp2 \0\0\0\0jp2 "),
            &boxed(b"jp2h", &boxed(b"ihdr", &ihdr)),
        ])
    }

    /// Height 480 with the 4:3 ratio, in the long form.
    fn jxl_stream() -> Vec<u8> {
        // Bits from the lowest: 0, 00, 479 in nine, 3 in three.
        let v: u32 = 479 << 3 | 3 << 12;
        cat(&[&[0xFF, 0x0A], &v.to_le_bytes()])
    }

    fn psd_file() -> Vec<u8> {
        cat(&[
            b"8BPS\0\x01",
            &[0; 6],
            &4u16.to_be_bytes(),
            &600u32.to_be_bytes(),
            &800u32.to_be_bytes(),
            &[0, 16, 0, 4],
        ])
    }

    fn icns_file() -> Vec<u8> {
        let body = cat(&[
            &boxed_icon(b"TOC ", 8),
            &boxed_icon(b"ic07", 3),
            &boxed_icon(b"ic09", 5),
            &boxed_icon(b"info", 1),
        ]);
        cat(&[b"icns", &(body.len() as u32 + 8).to_be_bytes(), &body])
    }

    fn boxed_icon(kind: &[u8], n: usize) -> Vec<u8> {
        cat(&[kind, &(n as u32 + 8).to_be_bytes(), &vec![0; n]])
    }

    fn xcf_file() -> Vec<u8> {
        cat(&[
            b"gimp xcf v011\0",
            &100u32.to_be_bytes(),
            &50u32.to_be_bytes(),
            &[0; 4],
        ])
    }

    #[test]
    fn web_formats() {
        assert_eq!(
            seen(&png_file(false), ""),
            "PNG image Image|Dimensions=640 × 480|Colour=RGB with alpha|Bit depth=8 bits per channel|Interlaced=Yes"
        );
        assert_eq!(
            seen(&png_file(true), "txt"),
            "Animated PNG image Image|Dimensions=640 × 480|Colour=RGB with alpha|Bit depth=8 bits per channel|Frames=12|Interlaced=Yes"
        );
        assert_eq!(
            seen(&jpeg_file(), ""),
            "JPEG image Image|Dimensions=640 × 480|Encoding=Progressive"
        );
        assert_eq!(
            seen(&gif_file(), ""),
            "Animated GIF image Image|Dimensions=2 × 1|Palette=2 colours|Frames=3|Duration=1.50 s"
        );
        assert_eq!(
            seen(&webp_file(), ""),
            "Animated WebP image Image|Dimensions=640 × 480|Frames=2|Duration=0.20 s|Transparency=Yes"
        );
    }

    #[test]
    fn a_gif_that_never_ends_states_no_frame_count() {
        let mut file = gif_file();
        file.pop();
        assert_eq!(
            seen(&file, ""),
            "GIF image Image|Dimensions=2 × 1|Palette=2 colours"
        );
    }

    #[test]
    fn windows_formats() {
        assert_eq!(
            seen(&bmp_file(), ""),
            "BMP image Image|Dimensions=3 × 2|Bit depth=24 bits per pixel|Compression=None"
        );
        assert_eq!(
            seen(&icon_file(1), ""),
            "Windows icon Image|Largest size=640 × 480|Images=2|Bit depth=32 bits per pixel"
        );
        assert_eq!(
            seen(&icon_file(2), ""),
            "Windows cursor Image|Largest size=640 × 480|Images=2"
        );
    }

    #[test]
    fn heif_reads_the_primary_item() {
        assert_eq!(
            seen(&heif_file(b"heic", b"mif1heic"), ""),
            "HEIC image Image|Dimensions=3024 × 4032|Bit depth=10 bits per channel"
        );
        let a = run(&heif_file(b"mif1", b"mif1avif"), "").unwrap();
        assert_eq!(
            (a.format.as_str(), a.mime.as_str()),
            ("AVIF image", "image/avif")
        );
        assert!(run(&heif_file(b"isom", b"isomavif"), "avif").is_none());
    }

    #[test]
    fn print_and_editor_formats() {
        assert_eq!(
            seen(&tiff_file(), ""),
            "TIFF image Image|Dimensions=30 × 20|Colour=RGB|Bit depth=16 bits per channel|Compression=LZW|Pages=2"
        );
        assert_eq!(seen(&tiff_file(), "nef"), "Nikon raw image None");
        assert_eq!(
            seen(&jp2_file(), ""),
            "JPEG 2000 image None|Dimensions=64 × 48|Channels=3|Bit depth=8 bits per channel"
        );
        assert_eq!(
            seen(&psd_file(), ""),
            "Photoshop document None|Dimensions=800 × 600|Colour mode=CMYK|Channels=4|Bit depth=16 bits per channel"
        );
        assert_eq!(
            seen(&icns_file(), ""),
            "Apple icon None|Largest size=512 × 512|Images=2"
        );
        assert_eq!(
            seen(&xcf_file(), ""),
            "GIMP image None|Dimensions=100 × 50|Colour mode=RGB|File version=11"
        );
    }

    #[test]
    fn jpeg_xl_bare_and_boxed() {
        let stream = jxl_stream();
        let want = "JPEG XL image Image|Dimensions=640 × 480";
        assert_eq!(seen(&stream, "jxl"), want);
        assert!(run(&stream, "bin").is_none());
        let parts = cat(&[&[0; 4], &stream]);
        let file = cat(&[
            JXL,
            &boxed(b"ftyp", b"jxl \0\0\0\0jxl "),
            &boxed(b"jxlp", &parts),
        ]);
        assert_eq!(seen(&file, ""), want);
    }

    #[test]
    fn a_heif_crop_and_turn_apply_in_the_order_listed() {
        let clap = |sides: [u32; 4]| {
            let mut body: Vec<u8> = sides.iter().flat_map(|n| n.to_be_bytes()).collect();
            body.resize(32, 0);
            boxed(b"clap", &body)
        };
        let file = |clap: &[u8], order: [u8; 3]| {
            let size = cat(&[&[0; 4], &1280u32.to_be_bytes(), &720u32.to_be_bytes()]);
            let ipco = cat(&[&boxed(b"ispe", &size), clap, &boxed(b"irot", &[1])]);
            let ipma = cat(&[&[0, 0, 0, 0, 0, 0, 0, 1, 0, 7, 3], &order]);
            let iprp = cat(&[&boxed(b"ipco", &ipco), &boxed(b"ipma", &ipma)]);
            let meta = cat(&[
                &[0; 4],
                &boxed(b"pitm", &[0, 0, 0, 0, 0, 7]),
                &boxed(b"iprp", &iprp),
            ]);
            cat(&[
                &boxed(b"ftyp", b"heic\0\0\0\0mif1heic"),
                &boxed(b"meta", &meta),
            ])
        };
        let want = "HEIC image Image|Dimensions=360 × 640";
        let before = clap([1280, 2, 360, 1]);
        assert_eq!(seen(&file(&before, [1, 0x82, 0x83]), ""), want);
        let after = clap([360, 1, 640, 1]);
        assert_eq!(seen(&file(&after, [1, 0x83, 0x82]), ""), want);
        // Division by zero, a fraction of a pixel, and more than there is.
        for bad in [[640, 0, 360, 1], [641, 2, 360, 1], [1281, 1, 360, 1]] {
            let file = file(&clap(bad), [1, 0x82, 0x83]);
            assert_eq!(seen(&file, ""), "HEIC image Image");
        }
    }

    #[test]
    fn tiff_overviews_and_masks_are_not_pages() {
        // One directory for each kind given, with the tag that states it.
        let file = |kinds: &[(u16, u32)]| {
            let mut out = cat(&[b"II*\0", &8u32.to_le_bytes()]);
            for (i, (tag, value)) in kinds.iter().enumerate() {
                out.extend(1u16.to_le_bytes());
                out.extend(tag.to_le_bytes());
                out.extend([4, 0, 1, 0, 0, 0]);
                out.extend(value.to_le_bytes());
                let last = i + 1 == kinds.len();
                let next = if last { 0 } else { out.len() as u32 + 4 };
                out.extend(next.to_le_bytes());
            }
            seen(&out, "tif")
        };
        let raster = [(254, 0), (254, 1), (254, 4), (254, 5), (255, 2)];
        assert_eq!(file(&raster), "TIFF image Image");
        // Page 2 of a scan, stated either way, is one.
        let scan = [(254, 2), (254, 1), (254, 2), (255, 3)];
        assert_eq!(file(&scan), "TIFF image Image|Pages=3");
    }

    #[test]
    fn a_looping_tiff_directory_ends() {
        let mut file = tiff_file();
        file[70..74].copy_from_slice(&8u32.to_le_bytes());
        assert!(!seen(&file, "").contains("Pages"));
    }

    #[test]
    fn unrelated_bytes_are_not_pictures() {
        for (bytes, ext) in [
            (&b""[..], "png"),
            (b"BM\0\0binary that merely starts with these letters", "bmp"),
            (
                b"\0\0\x01\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
                "ico",
            ),
            (b"\0\0\x02\0\0\0\0\0\0\0\0\0\x10\0\x10\0\x18\0", "tga"),
            (b"\xFF\xD8\xFF\0\0\0\0", "jpg"),
            (b"RIFF\0\0\0\0WAVEfmt ", "webp"),
            (b"\0\0\0\x18ftypisom\0\0\0\0", "heic"),
        ] {
            assert!(run(bytes, ext).is_none(), "{ext}");
        }
    }

    #[test]
    fn damage_never_panics() {
        let files = [
            png_file(true),
            jpeg_file(),
            gif_file(),
            webp_file(),
            bmp_file(),
            icon_file(1),
            heif_file(b"heic", b"mif1heic"),
            tiff_file(),
            jp2_file(),
            jxl_stream(),
            psd_file(),
            icns_file(),
            xcf_file(),
        ];
        let mut seed = 0x9E37_79B9u32;
        for file in files {
            for n in 0..file.len() {
                run(&file[..n], "jxl");
            }
            for _ in 0..400 {
                let mut bad = file.clone();
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = (seed >> 8) as usize % bad.len();
                bad[at] = match seed % 4 {
                    0 => 0xFF,
                    1 => 0,
                    _ => (seed >> 24) as u8,
                };
                run(&bad, "jxl");
            }
        }
    }
}
